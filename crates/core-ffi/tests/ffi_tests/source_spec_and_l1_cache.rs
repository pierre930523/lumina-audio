use super::common::*;
use core_ffi::*;
use std::f64::consts::PI;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_source_spec_epoch_and_external_backend_rejection() {
    use core_types::{StreamKey, StreamSourceSpec};
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Build an in-memory WAV (~1.5s stereo 44.1 kHz) served over HTTP Range
    let sample_rate = 44_100u32;
    let channels = 2u16;
    let num_frames = 66_150u32;
    let mut wav_bytes = Vec::new();
    let block_align = channels * 2;
    let byte_rate = sample_rate * (block_align as u32);
    let data_len = num_frames * (block_align as u32);
    wav_bytes.extend_from_slice(b"RIFF");
    wav_bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav_bytes.extend_from_slice(b"WAVEfmt ");
    wav_bytes.extend_from_slice(&16u32.to_le_bytes());
    wav_bytes.extend_from_slice(&1u16.to_le_bytes());
    wav_bytes.extend_from_slice(&channels.to_le_bytes());
    wav_bytes.extend_from_slice(&sample_rate.to_le_bytes());
    wav_bytes.extend_from_slice(&byte_rate.to_le_bytes());
    wav_bytes.extend_from_slice(&block_align.to_le_bytes());
    wav_bytes.extend_from_slice(&16u16.to_le_bytes());
    wav_bytes.extend_from_slice(b"data");
    wav_bytes.extend_from_slice(&data_len.to_le_bytes());
    for n in 0..num_frames {
        let t = n as f64 / sample_rate as f64;
        let sample = ((2.0 * PI * 440.0 * t).sin() * 20000.0) as i16;
        for _ in 0..channels {
            wav_bytes.extend_from_slice(&sample.to_le_bytes());
        }
    }
    let wav_bytes = Arc::new(wav_bytes);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server_stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&server_stop);
    let server_handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let wav = Arc::clone(&wav_bytes);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    let mut total_read = 0;
                    loop {
                        let Ok(n) = stream.read(&mut buf[total_read..]) else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        total_read += n;
                        if let Some(pos) =
                            buf[..total_read].windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            total_read = pos + 4;
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf[..total_read]);
                    let first = req.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    if path == "/stalled.wav" && method == "GET" {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        return;
                    }
                    let total_len = wav.len();
                    if method == "HEAD" {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: audio/wav\r\nContent-Length: {total_len}\r\n\r\n"
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                    } else if let Some(range_line) = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        && let Some(spec) = range_line.split_once(':').map(|(_, v)| v.trim())
                        && let Some((s, e)) =
                            spec.strip_prefix("bytes=").and_then(|r| r.split_once('-'))
                    {
                        let start = s.parse::<usize>().unwrap_or(0).min(total_len - 1);
                        let end = e
                            .parse::<usize>()
                            .unwrap_or(total_len - 1)
                            .min(total_len - 1);
                        let slice = &wav[start..=end];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Type: audio/wav\r\nContent-Range: bytes {start}-{end}/{total_len}\r\nContent-Length: {}\r\n\r\n",
                            slice.len()
                        );
                        if stream.write_all(hdr.as_bytes()).is_err()
                            || stream.write_all(slice).is_err()
                        {
                            return;
                        }
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: audio/wav\r\nContent-Length: {total_len}\r\n\r\n"
                        );
                        if stream.write_all(hdr.as_bytes()).is_err()
                            || stream.write_all(&wav).is_err()
                        {
                            return;
                        }
                    }
                    let _ = stream.flush();
                }
            });
        }
    });

    let read_state_json = || -> serde_json::Value {
        let p = lumina_playback_get_state_json();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(p) };
        serde_json::from_str(&s).unwrap()
    };

    // 1. ExternalBackend must be explicitly rejected by both play_async and sync play.
    let ext_spec = StreamSourceSpec::ExternalBackend {
        key: StreamKey::new("spotify", "sp-track-ffi", "very_high"),
        provider_id: "spotify".to_string(),
        track_uri: "spotify:track:sp-track-ffi".to_string(),
        external_web_url: None,
        notice: None,
        preview_url: None,
    };
    let ext_payload = serde_json::json!({
        "id": "sp-track-ffi",
        "epoch": 1,
        "source_spec": ext_spec,
    })
    .to_string();
    let c_ext = CString::new(ext_payload).unwrap();
    assert_ne!(lumina_playback_play_async(c_ext.as_ptr(), 1), 0);
    let err_ptr = lumina_last_error_message();
    assert!(!err_ptr.is_null());
    let err_str = unsafe { CStr::from_ptr(err_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(err_ptr) };
    assert!(err_str.contains("ExternalBackend"));

    assert_ne!(playback::lumina_playback_play(c_ext.as_ptr()), 0);
    let err_ptr2 = lumina_last_error_message();
    assert!(!err_ptr2.is_null());
    unsafe { lumina_string_free(err_ptr2) };

    // 2. Async play with DirectRange StreamSourceSpec + explicit epoch superseded by higher epoch.
    let stalled_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-stalled-ffi", "27"),
        url: format!("http://{addr}/stalled.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let stalled_payload = serde_json::json!({
        "id": "qb-stalled-ffi",
        "epoch": 10,
        "source": "Qobuz",
        "duration_ms": 1500,
        "source_spec": stalled_spec,
    })
    .to_string();
    let c_stalled = CString::new(stalled_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_stalled.as_ptr(), 10), 0);
    let loading_state = read_state_json();
    assert_eq!(loading_state["state_code"], 5);
    assert_eq!(loading_state["epoch"], 10);

    let ok_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-ok-ffi", "27"),
        url: format!("http://{addr}/ok.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let ok_payload = serde_json::json!({
        "id": "qb-ok-ffi",
        "epoch": 25,
        "source": "Qobuz",
        "duration_ms": 1500,
        "source_spec": ok_spec,
    })
    .to_string();
    let c_ok = CString::new(ok_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_ok.as_ptr(), 25), 0);

    let mut settled = None;
    for _ in 0..100 {
        let st = read_state_json();
        if st["loaded_request_id"] == 25 && st["state_code"] == 2 {
            settled = Some(st);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let settled = settled.unwrap_or_else(|| {
        panic!(
            "DirectRange source_spec play_async should settle into Playing, got: {}",
            read_state_json()
        )
    });
    assert_eq!(settled["current_track_id"], "qb-ok-ffi");
    assert!(settled["epoch"].as_u64().unwrap_or(0) >= 25);

    // Seeking must advance epoch monotonically and surface in get_state_json
    let epoch_before_seek = settled["epoch"].as_u64().unwrap();
    assert_eq!(playback::lumina_playback_seek(500), 0);
    let after_seek = read_state_json();
    assert!(
        after_seek["epoch"].as_u64().unwrap() > epoch_before_seek,
        "Seek must increment exposed state JSON epoch"
    );

    // Sync play with DirectRange StreamSourceSpec + higher epoch also succeeds cleanly
    let sync_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-sync-ffi", "27"),
        url: format!("http://{addr}/sync.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let sync_payload = serde_json::json!({
        "id": "qb-sync-ffi",
        "epoch": 40,
        "source": "Qobuz",
        "source_spec": sync_spec,
    })
    .to_string();
    let c_sync = CString::new(sync_payload).unwrap();
    assert_eq!(playback::lumina_playback_play(c_sync.as_ptr()), 0);
    let after_sync = read_state_json();
    assert_eq!(after_sync["state_code"], 2);
    assert_eq!(after_sync["current_track_id"], "qb-sync-ffi");
    assert!(after_sync["epoch"].as_u64().unwrap() >= 40);

    // Out-of-order stale explicit epoch (5 < 40) must be silently dropped without disturbing qb-sync-ffi.
    let stale_payload = serde_json::json!({
        "id": "qb-stale-ffi",
        "epoch": 5,
        "source": "Qobuz",
        "source_spec": sync_spec,
    })
    .to_string();
    let c_stale = CString::new(stale_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_stale.as_ptr(), 5), 0);
    let after_stale = read_state_json();
    assert_eq!(after_stale["state_code"], 2);
    assert_eq!(after_stale["current_track_id"], "qb-sync-ffi");
    assert!(after_stale["epoch"].as_u64().unwrap() >= 40);

    assert_eq!(playback::lumina_playback_stop(), 0);
    let after_stop = read_state_json();
    assert!(after_stop["epoch"].as_u64().unwrap() > 40);

    server_stop.store(true, Ordering::SeqCst);
    let _ = server_handle.join();
    assert_eq!(lumina_shutdown(), 0);
}

#[test]
fn test_phase2_l1_cache_and_sidecar_ffi() {
    let _guard = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_l1_test_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("l1_ffi.db");
    let c_db_path = CString::new(db_path.to_str().unwrap()).unwrap();
    assert_eq!(lumina_library_init(c_db_path.as_ptr()), 0);

    let rec_fresh = serde_json::json!({
        "provider_id": "youtube_music",
        "track_id": "dQw4w9WgXcQ",
        "quality_key": "default",
        "stream_type": "direct_range",
        "url_or_manifest": "https://rr1.googlevideo.com/videoplayback?itag=251",
        "headers_json": r#"{"User-Agent":"Lumina/2.0"}"#,
        "mime_type": r#"audio/webm; codecs="opus""#,
        "bitrate_bps": 160000,
        "content_length": 5200000,
        "init_range_end": 740,
        "index_range_start": 741,
        "index_range_end": 1105,
        "expire_at": 2_000_000_000i64,
        "network_epoch": 1,
        "updated_at": 1_700_000_000i64,
        "extra_json": r#"{"hint_extension":"webm"}"#,
    })
    .to_string();
    let c_fresh = CString::new(rec_fresh).unwrap();
    assert_eq!(lumina_l1_cache_upsert(c_fresh.as_ptr()), 0);

    let rec_expired = serde_json::json!({
        "provider_id": "qobuz",
        "track_id": "999",
        "quality_key": "27",
        "stream_type": "direct_range",
        "url_or_manifest": "https://cdn.qobuz.com/expired.flac",
        "headers_json": "{}",
        "expire_at": 1_600_000_000i64,
        "network_epoch": 1,
        "updated_at": 1_599_000_000i64,
    })
    .to_string();
    let c_expired = CString::new(rec_expired).unwrap();
    assert_eq!(lumina_l1_cache_upsert(c_expired.as_ptr()), 0);

    // Load unexpired flushes FIFO writes and filters expired rows
    let ptr = lumina_l1_cache_load_unexpired(1_900_000_000);
    assert!(!ptr.is_null());
    let json_str = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(ptr) };
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json_str).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["provider_id"], "youtube_music");
    assert_eq!(rows[0]["track_id"], "dQw4w9WgXcQ");
    assert_eq!(rows[0]["init_range_end"], 740);
    assert_eq!(rows[0]["index_range_start"], 741);
    assert_eq!(rows[0]["index_range_end"], 1105);

    // Delete removes the entry
    let c_pid = CString::new("youtube_music").unwrap();
    let c_tid = CString::new("dQw4w9WgXcQ").unwrap();
    let c_qk = CString::new("default").unwrap();
    assert_eq!(
        lumina_l1_cache_delete(c_pid.as_ptr(), c_tid.as_ptr(), c_qk.as_ptr()),
        0
    );

    let ptr_after = lumina_l1_cache_load_unexpired(1_900_000_000);
    assert!(!ptr_after.is_null());
    let after_str = unsafe { CStr::from_ptr(ptr_after).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(ptr_after) };
    let rows_after: Vec<serde_json::Value> = serde_json::from_str(&after_str).unwrap();
    assert!(rows_after.is_empty());

    // Sidecar job validation & H2 warmup smoke check
    assert_ne!(lumina_sidecar_assign_job(0), 0);
    assert_eq!(lumina_streaming_warmup_h2(), 0);

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
