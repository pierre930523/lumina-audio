use super::artwork::ArtworkResolverCache;
use super::backend::{OsMediaBackend, SouvlakiBackend};
use super::types::{
    MediaEventPayload, MediaMetadataInput, MediaPlaybackInput, MediaPlaybackKind, MediaSyncTracker,
    NormalizedMetadata, map_souvlaki_event,
};
use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use souvlaki::{MediaControlEvent, MediaPosition, SeekDirection};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct RecordingBackend {
    metadata_calls: Vec<NormalizedMetadata>,
    playback_calls: Vec<(MediaPlaybackKind, Option<u64>)>,
    shutdown_count: usize,
}

impl OsMediaBackend for RecordingBackend {
    fn set_metadata(&mut self, meta: &NormalizedMetadata) -> Result<(), String> {
        self.metadata_calls.push(meta.clone());
        Ok(())
    }

    fn set_playback(
        &mut self,
        kind: MediaPlaybackKind,
        position_ms: Option<u64>,
    ) -> Result<(), String> {
        self.playback_calls.push((kind, position_ms));
        Ok(())
    }

    fn shutdown(&mut self) {
        self.shutdown_count += 1;
    }
}

struct SharedRecordingBackend(Arc<Mutex<RecordingBackend>>);

impl OsMediaBackend for SharedRecordingBackend {
    fn set_metadata(&mut self, meta: &NormalizedMetadata) -> Result<(), String> {
        self.0.lock().unwrap().set_metadata(meta)
    }

    fn set_playback(
        &mut self,
        kind: MediaPlaybackKind,
        position_ms: Option<u64>,
    ) -> Result<(), String> {
        self.0.lock().unwrap().set_playback(kind, position_ms)
    }

    fn shutdown(&mut self) {
        self.0.lock().unwrap().shutdown();
    }
}

#[test]
fn test_map_souvlaki_event_variants() {
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Play),
        Some(MediaEventPayload {
            action: "play".into(),
            delta_ms: None,
            position_ms: None,
        })
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Pause).map(|p| p.action),
        Some("pause".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Toggle).map(|p| p.action),
        Some("toggle".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Next).map(|p| p.action),
        Some("next".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Previous).map(|p| p.action),
        Some("previous".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Stop).map(|p| p.action),
        Some("stop".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Raise).map(|p| p.action),
        Some("raise".into())
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::Seek(SeekDirection::Forward)),
        Some(MediaEventPayload {
            action: "seek_by".into(),
            delta_ms: Some(10_000),
            position_ms: None,
        })
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::SeekBy(
            SeekDirection::Backward,
            Duration::from_millis(4500),
        )),
        Some(MediaEventPayload {
            action: "seek_by".into(),
            delta_ms: Some(-4500),
            position_ms: None,
        })
    );
    assert_eq!(
        map_souvlaki_event(&MediaControlEvent::SetPosition(MediaPosition(
            Duration::from_millis(62_500),
        ))),
        Some(MediaEventPayload {
            action: "set_position".into(),
            delta_ms: None,
            position_ms: Some(62_500),
        })
    );
}

#[test]
fn test_media_sync_tracker_deduplicates_and_detects_drift() {
    let mut tracker = MediaSyncTracker::default();
    let meta = NormalizedMetadata {
        title: Some("Time".into()),
        artist: Some("Pink Floyd".into()),
        album: Some("DSOTM".into()),
        duration_ms: Some(413_000),
        cover_url: Some("https://example.com/cover.jpg".into()),
    };

    assert!(tracker.should_push_metadata(&meta));
    assert!(!tracker.should_push_metadata(&meta));

    // Initial playback push succeeds; steady tick within drift threshold is skipped.
    assert!(tracker.should_push_playback(MediaPlaybackKind::Playing, 1_000, 10_000, false));
    assert!(!tracker.should_push_playback(MediaPlaybackKind::Playing, 1_500, 10_500, false));

    // Seek drift >= 1500ms pushes immediately.
    assert!(tracker.should_push_playback(MediaPlaybackKind::Playing, 25_000, 10_600, false));
    // Status transition pushes immediately; repeated Stopped is deduplicated.
    assert!(tracker.should_push_playback(MediaPlaybackKind::Paused, 25_000, 10_700, false));
    assert!(!tracker.should_push_playback(MediaPlaybackKind::Paused, 25_000, 11_000, false));
    assert!(tracker.should_push_playback(MediaPlaybackKind::Stopped, 0, 11_100, false));
    assert!(!tracker.should_push_playback(MediaPlaybackKind::Stopped, 0, 11_200, false));
}

#[test]
fn test_artwork_resolver_dedups_and_manages_temp_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cover_file = dir.path().join("local_cover.png");
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    std::fs::write(&cover_file, png_bytes).expect("write cover");

    let temp_cache_dir = dir.path().join("smtc_cache");
    let mut cache = ArtworkResolverCache::new(temp_cache_dir.clone());

    let local_input = MediaMetadataInput {
        track_id: Some("trk-1".into()),
        cover_path: Some(cover_file.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let uri1 = cache
        .resolve_cover_url(&local_input, None)
        .expect("local cover URI");
    assert!(uri1.starts_with("file://"));

    // UNC prefix stripping helper
    let unc = PathBuf::from(r"\\?\C:\Music\cover.jpg");
    assert_eq!(
        ArtworkResolverCache::strip_windows_unc_prefix(&unc),
        PathBuf::from(r"C:\Music\cover.jpg")
    );

    // Base64 cover writes once and reuses identical file; cleanup removes temp file.
    let b64 = BASE64_STANDARD.encode(png_bytes);
    let b64_input = MediaMetadataInput {
        track_id: Some("trk-2".into()),
        cover_base64: Some(b64),
        cover_mime: Some("image/png".into()),
        ..Default::default()
    };
    let uri_b64_first = cache.resolve_cover_url(&b64_input, None).expect("b64 URI");
    let entries_before: Vec<_> = std::fs::read_dir(&temp_cache_dir).unwrap().collect();
    assert_eq!(entries_before.len(), 1);
    let temp_path = entries_before[0].as_ref().unwrap().path();
    let mtime_before = std::fs::metadata(&temp_path).unwrap().modified().unwrap();

    let uri_b64_second = cache
        .resolve_cover_url(&b64_input, None)
        .expect("cached b64 URI");
    assert_eq!(uri_b64_first, uri_b64_second);
    let mtime_after = std::fs::metadata(&temp_path).unwrap().modified().unwrap();
    assert_eq!(mtime_before, mtime_after);

    cache.cleanup_temp_files();
    assert!(!temp_path.exists());
}

#[test]
fn test_media_host_dedup_and_ffi_null_and_enable_gating() {
    let _guard = crate::streaming_bridge::TEST_BRIDGE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // Host state with mock recording backend
    let rec = Arc::new(Mutex::new(RecordingBackend::default()));
    let mut host = MediaHostState {
        backend: Some(Box::new(SharedRecordingBackend(Arc::clone(&rec)))),
        ..Default::default()
    };
    let meta = MediaMetadataInput {
        track_id: Some("t1".into()),
        title: Some("Money".into()),
        artist: Some("Pink Floyd".into()),
        duration_ms: Some(382_000),
        ..Default::default()
    };
    host.update_metadata(meta.clone(), None).unwrap();
    host.update_metadata(meta, None).unwrap();
    assert_eq!(rec.lock().unwrap().metadata_calls.len(), 1);

    host.update_playback(&MediaPlaybackInput {
        status: "playing".into(),
        position_ms: Some(1_000),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(rec.lock().unwrap().playback_calls.len(), 1);
    host.shutdown();
    assert_eq!(rec.lock().unwrap().shutdown_count, 1);

    // FFI null pointer guards
    assert_eq!(
        lumina_media_controls_update_metadata(std::ptr::null()),
        LUMINA_ERR_NULL_POINTER
    );
    assert_eq!(
        lumina_media_controls_update_playback(std::ptr::null()),
        LUMINA_ERR_NULL_POINTER
    );

    // Enable/disable gating + real SouvlakiBackend lifecycle on Windows
    assert_eq!(lumina_media_controls_set_enabled(1), LUMINA_OK);
    let meta_c = std::ffi::CString::new(
        r#"{"track_id":"w1","title":"Echoes","artist":"Pink Floyd","duration_ms":60000}"#,
    )
    .unwrap();
    let pb_c =
        std::ffi::CString::new(r#"{"status":"playing","position_ms":5000,"duration_ms":60000}"#)
            .unwrap();
    assert_eq!(
        lumina_media_controls_update_metadata(meta_c.as_ptr()),
        LUMINA_OK
    );
    assert_eq!(
        lumina_media_controls_update_playback(pb_c.as_ptr()),
        LUMINA_OK
    );

    // Disabling shuts down backend and ignores OS events.
    assert_eq!(lumina_media_controls_set_enabled(0), LUMINA_OK);
    assert!(!MEDIA_ENABLED.load(Ordering::SeqCst));
    assert_eq!(lumina_media_controls_set_enabled(1), LUMINA_OK);
    assert_eq!(crate::lumina_shutdown(), LUMINA_OK);
}

#[cfg(target_os = "windows")]
#[test]
fn test_windows_souvlaki_backend_lifecycle() {
    let mut backend = SouvlakiBackend::new(|_| {}).expect("SouvlakiBackend::new");
    let meta = NormalizedMetadata {
        title: Some("Shine On".into()),
        artist: Some("Pink Floyd".into()),
        album: Some("WYWH".into()),
        duration_ms: Some(120_000),
        cover_url: None,
    };
    backend.set_metadata(&meta).expect("set_metadata");
    backend
        .set_playback(MediaPlaybackKind::Playing, Some(10_000))
        .expect("set_playback playing");
    backend
        .set_playback(MediaPlaybackKind::Paused, Some(15_000))
        .expect("set_playback paused");
    backend.shutdown();
}
