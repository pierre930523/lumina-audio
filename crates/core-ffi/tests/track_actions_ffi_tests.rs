use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::{c_char, c_int, c_uint};
use std::path::{Path, PathBuf};

use core_db::{ImmediateTx, LibraryRepository, open_database};
use core_ffi::{
    lumina_library_delete_track, lumina_library_get_album_detail_filtered,
    lumina_library_get_track_file_info, lumina_library_get_tracks_filtered, lumina_library_init,
    lumina_library_reanalyze_track, lumina_library_rescan_track, lumina_library_set_track_hidden,
    lumina_string_free,
};
use core_types::{
    AlbumDetail, AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, DeleteTrackResult,
    ProviderKind, TrackAnalysisResult, TrackCorruptionStatus, TrackFileInfo, TrackSource,
    TrackVisibilityResult,
};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "Expected non-null CString from FFI");
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("FFI returned invalid UTF-8")
        .to_string();
    unsafe { lumina_string_free(ptr) };
    s
}

fn write_pcm_wav(path: &Path, sample_rate: u32, frames: usize) {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * block_align as u32;
    let data_bytes = (frames * block_align as usize) as u32;
    let riff_size = 36 + data_bytes;

    let mut wav = Vec::with_capacity((44 + data_bytes) as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    for i in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (sample_rate as f32);
        let sample = (phase.sin() * 12000.0) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
        wav.extend_from_slice(&sample.to_le_bytes());
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, wav).unwrap();
}

#[test]
fn test_track_actions_ffi_end_to_end() {
    let guard = TempDirGuard::new("lumina_ffi_track_actions");
    let db_path = guard.0.join("ffi_track_actions.db");
    let wav_path = guard.0.join("audio").join("01 - Sine.wav");
    write_pcm_wav(&wav_path, 44_100, 8_820);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let (album_id, track_id) = rt.block_on(async {
        let pool = open_database(&db_path).await.unwrap();
        let art =
            LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "FFI Artist", None, None, None)
                .await
                .unwrap();
        let alb = CanonicalAlbum::new("FFI Album", "FFI Artist")
            .unwrap()
            .with_album_artist("FFI Artist")
            .with_release_year(2023)
            .unwrap();
        let saved_alb = LibraryRepository::insert_canonical_album(&pool, &alb, Some(&art.id))
            .await
            .unwrap();
        let fmt = AudioFormat::new(AudioCodec::Wav, 44_100, 16, 2).unwrap();
        let ver = AlbumVersion::new(&saved_alb.id, ProviderKind::Local, "local:ffi", fmt.clone())
            .unwrap();
        let saved_ver = LibraryRepository::insert_album_version(&pool, &ver)
            .await
            .unwrap();
        let trk = TrackSource::new(
            &saved_ver.id,
            ProviderKind::Local,
            wav_path.to_string_lossy().to_string(),
            "FFI Sine Track",
            1,
            1,
            200,
            fmt,
        )
        .unwrap()
        .with_artist_name("FFI Artist")
        .with_album_artist("FFI Artist");
        let mut tx = ImmediateTx::begin(&pool).await.unwrap();
        let saved_tid = LibraryRepository::upsert_track_source_with_cache_tx(
            tx.conn(),
            &trk,
            None,
            Some(1_700_000_000),
            Some(fs::metadata(&wav_path).unwrap().len() as i64),
            Some("wav-hash"),
            None,
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        LibraryRepository::resolve_primary_version(&pool, &saved_alb.id)
            .await
            .unwrap();
        pool.close().await;
        (saved_alb.id, saved_tid)
    });

    let c_db = CString::new(db_path.to_string_lossy().as_ref()).unwrap();
    assert_eq!(lumina_library_init(c_db.as_ptr()), 0);

    let c_track = CString::new(track_id.as_str()).unwrap();
    let c_album = CString::new(album_id.as_str()).unwrap();

    // 1. File info
    let info_json = take_c_string(lumina_library_get_track_file_info(c_track.as_ptr()));
    let info: TrackFileInfo = serde_json::from_str(&info_json).unwrap();
    assert_eq!(info.track_id, track_id);
    assert_eq!(info.format.sample_rate_hz, 44_100);
    assert_eq!(info.format.bit_depth, 16);
    assert!(info.file_size_bytes.unwrap_or(0) > 0);

    // 2. Re-analyze real WAV via core-audio
    let analysis_json = take_c_string(lumina_library_reanalyze_track(c_track.as_ptr()));
    let analysis: TrackAnalysisResult = serde_json::from_str(&analysis_json).unwrap();
    assert_eq!(analysis.track_id, track_id);
    assert_eq!(analysis.corruption_status, TrackCorruptionStatus::Ok);
    assert_eq!(analysis.waveform_peaks.len(), 64);
    assert!(analysis.waveform_peaks.iter().any(|&p| p > 0.0));
    assert!(analysis.integrated_lufs.is_some());
    assert!(analysis.analyzed_at.is_some());

    // 3. Hide track & test filtered queries
    let hide_json = take_c_string(lumina_library_set_track_hidden(
        c_track.as_ptr(),
        1 as c_int,
    ));
    let vis: TrackVisibilityResult = serde_json::from_str(&hide_json).unwrap();
    assert!(vis.is_hidden);

    let visible_tracks_json = take_c_string(lumina_library_get_tracks_filtered(50 as c_uint, 0));
    let visible_tracks: Vec<serde_json::Value> =
        serde_json::from_str(&visible_tracks_json).unwrap();
    assert!(visible_tracks.is_empty());

    let all_tracks_json = take_c_string(lumina_library_get_tracks_filtered(50 as c_uint, 1));
    let all_tracks: Vec<serde_json::Value> = serde_json::from_str(&all_tracks_json).unwrap();
    assert_eq!(all_tracks.len(), 1);

    let hidden_detail_json = take_c_string(lumina_library_get_album_detail_filtered(
        c_album.as_ptr(),
        0,
    ));
    let hidden_detail: Option<AlbumDetail> = serde_json::from_str(&hidden_detail_json).unwrap();
    assert!(hidden_detail.is_none());

    let shown_detail_json = take_c_string(lumina_library_get_album_detail_filtered(
        c_album.as_ptr(),
        1,
    ));
    let shown_detail: AlbumDetail = serde_json::from_str(&shown_detail_json).unwrap();
    assert_eq!(
        shown_detail
            .versions
            .iter()
            .map(|v| v.tracks.len())
            .sum::<usize>(),
        1
    );

    // 4. Unhide + rescan
    let unhide_json = take_c_string(lumina_library_set_track_hidden(
        c_track.as_ptr(),
        0 as c_int,
    ));
    let vis2: TrackVisibilityResult = serde_json::from_str(&unhide_json).unwrap();
    assert!(!vis2.is_hidden);

    let rescan_json = take_c_string(lumina_library_rescan_track(c_track.as_ptr()));
    let rescanned: TrackFileInfo = serde_json::from_str(&rescan_json).unwrap();
    assert_eq!(rescanned.track_id, track_id);
    assert_eq!(rescanned.corruption_status, TrackCorruptionStatus::Ok);

    // 5. Delete (library_only)
    let c_mode = CString::new("library_only").unwrap();
    let del_json = take_c_string(lumina_library_delete_track(
        c_track.as_ptr(),
        c_mode.as_ptr(),
    ));
    let del: DeleteTrackResult = serde_json::from_str(&del_json).unwrap();
    assert!(del.deleted_from_library);
    assert!(!del.moved_to_trash);
    assert!(wav_path.exists());
}
