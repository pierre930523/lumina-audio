use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_play_async_uses_l2_head_cache_and_commits_adopted_refresh_spec() {
    use core_types::{StreamKey, StreamSourceSpec};
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    static ADOPTED_TEST_URL: Mutex<Option<(String, u64)>> = Mutex::new(None);

    extern "C" fn refresh_to_v2_cb(req_id: u64, req_json_ptr: *mut std::os::raw::c_char) {
        let raw = unsafe { CStr::from_ptr(req_json_ptr).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(req_json_ptr) };
        let req: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let (target_url, target_len) = ADOPTED_TEST_URL
            .lock()
            .unwrap()
            .clone()
            .expect("ADOPTED_TEST_URL must be set");
        let spec = StreamSourceSpec::DirectRange {
            key: StreamKey::new(
                req["provider_id"].as_str().unwrap_or("youtube_music"),
                req["track_id"].as_str().unwrap_or("adopted"),
                req["quality_key"].as_str().unwrap_or("default"),
            ),
            url: target_url,
            headers: BTreeMap::new(),
            content_length: Some(target_len),
            bitrate_bps: Some(1_411_200),
            mime_type: Some("audio/wav".to_string()),
            hint_extension: Some("wav".to_string()),
            expire_at: None,
            init_range_end: None,
            index_range_start: None,
            index_range_end: None,
            loudness: None,
            album_loudness: None,
        };
        let reply = serde_json::json!({
            "status": "refreshed",
            "spec": spec,
        })
        .to_string();
        let c_reply = CString::new(reply).unwrap();
        assert_eq!(lumina_stream_complete_refresh(req_id, c_reply.as_ptr()), 0);
    }

    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumina_shutdown();

    let tmp_dir =
        std::env::temp_dir().join(format!("lumina_ffi_async_l2_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav1_path = tmp_dir.join("l2_source.wav");
    let wav2_path = tmp_dir.join("v2_refreshed.wav");
    write_test_wav(&wav1_path, 44_100, 2, 44_100 * 2); // ~352 KiB
    write_test_wav(&wav2_path, 44_100, 2, 44_100 * 3); // ~529 KiB (different content_length)
    let wav1_bytes = Arc::new(std::fs::read(&wav1_path).unwrap());
    let wav2_bytes = Arc::new(std::fs::read(&wav2_path).unwrap());

    let l2_ranges_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let l2_ranges_srv = Arc::clone(&l2_ranges_seen);
    let w1_srv = Arc::clone(&wav1_bytes);
    let w2_srv = Arc::clone(&wav2_bytes);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_flag);
    let srv_handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let w1 = Arc::clone(&w1_srv);
            let w2 = Arc::clone(&w2_srv);
            let ranges = Arc::clone(&l2_ranges_srv);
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
                    let _method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    if path == "/expired-403.wav" {
                        let _ = stream
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                        let _ = stream.flush();
                        continue;
                    }
                    let payload = if path == "/refreshed-v2.wav" {
                        &w2
                    } else {
                        &w1
                    };
                    let total_len = payload.len();
                    let range_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim().to_string());
                    if path == "/l2-track.wav"
                        && let Some(ref rh) = range_hdr
                    {
                        ranges.lock().unwrap().push(rh.clone());
                    }
                    if let Some(spec) = range_hdr
                        && let Some((s, e)) =
                            spec.strip_prefix("bytes=").and_then(|r| r.split_once('-'))
                    {
                        let start = s.parse::<usize>().unwrap_or(0).min(total_len - 1);
                        let end = e
                            .parse::<usize>()
                            .unwrap_or(total_len - 1)
                            .min(total_len - 1);
                        let slice = &payload[start..=end];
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
                            || stream.write_all(payload).is_err()
                        {
                            return;
                        }
                    }
                    let _ = stream.flush();
                }
            });
        }
    });

    assert_eq!(lumina_init_headless(), 0);
    let db_path = tmp_dir.join("async_l2.db");
    let c_db_path = CString::new(db_path.to_str().unwrap()).unwrap();
    assert_eq!(lumina_library_init(c_db_path.as_ptr()), 0);
    let l2_root = tmp_dir.join("l2_dir");
    let c_l2_root = CString::new(l2_root.to_str().unwrap()).unwrap();
    assert_eq!(lumina_l2_cache_init(c_l2_root.as_ptr(), 0, 0), 0);

    let eng = engine::get_engine();
    let mgr = eng
        .l2_cache_manager
        .read()
        .unwrap()
        .clone()
        .expect("l2_cache_manager must be initialized");

    // Pre-populate L2 head cache with first 131_072 bytes of wav1.
    let cached_prefix_len = 131_072usize;
    let l2_key = StreamKey::new("qobuz", "ffi-async-l2", "27");
    eng.runtime
        .block_on(mgr.store_direct_head(
            &l2_key,
            &wav1_bytes[..cached_prefix_len],
            Some(wav1_bytes.len() as u64),
            0,
        ))
        .unwrap();

    let read_state_json = || -> serde_json::Value {
        let p = lumina_playback_get_state_json();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(p) };
        serde_json::from_str(&s).unwrap()
    };

    // 1. lumina_playback_play_async must hit HybridByteStream L2 head cache (overlap starts at 131072 - 64).
    let l2_spec = StreamSourceSpec::DirectRange {
        key: l2_key.clone(),
        url: format!("http://{addr}/l2-track.wav"),
        headers: BTreeMap::new(),
        content_length: Some(wav1_bytes.len() as u64),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let l2_payload = serde_json::json!({
        "id": "ffi-async-l2",
        "epoch": 50,
        "source": "Qobuz",
        "source_spec": l2_spec,
    })
    .to_string();
    let c_l2_payload = CString::new(l2_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_l2_payload.as_ptr(), 1), 0);

    let mut settled_l2 = false;
    for _ in 0..100 {
        let st = read_state_json();
        if st["loaded_request_id"] == 1 && st["state_code"] == 2 {
            settled_l2 = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        settled_l2,
        "L2 async play should settle into Playing: {}",
        read_state_json()
    );

    // Wait briefly for HybridByteStream background overlap verification request.
    let expected_overlap_prefix = format!("bytes={}-", cached_prefix_len - 64);
    let mut saw_overlap = false;
    for _ in 0..50 {
        let seen = l2_ranges_seen.lock().unwrap().clone();
        if seen.iter().any(|r| r.starts_with(&expected_overlap_prefix)) {
            saw_overlap = true;
            assert!(
                !seen.iter().any(|r| r.starts_with("bytes=0-")),
                "L2 hit must serve [0, cached_prefix) locally instead of fetching bytes=0-*: {seen:?}"
            );
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(
        saw_overlap,
        "Expected HybridByteStream overlap Range starting at {expected_overlap_prefix}, got {:?}",
        l2_ranges_seen.lock().unwrap()
    );

    // 2. lumina_playback_play_async must commit the adopted StreamSourceSpec after initial 403 StreamFormatChanged.
    let v2_url = format!("http://{addr}/refreshed-v2.wav");
    *ADOPTED_TEST_URL.lock().unwrap() = Some((v2_url.clone(), wav2_bytes.len() as u64));
    assert_eq!(
        lumina_stream_set_refresh_callback(Some(refresh_to_v2_cb)),
        0
    );

    let expired_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "ffi-adopted-v2", "default"),
        url: format!("http://{addr}/expired-403.wav"),
        headers: BTreeMap::new(),
        content_length: Some(wav1_bytes.len() as u64), // differs from wav2_bytes.len() -> StreamFormatChanged!
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let expired_payload = serde_json::json!({
        "id": "ffi-adopted-v2",
        "epoch": 60,
        "source": "YouTube Music",
        "source_spec": expired_spec,
    })
    .to_string();
    let c_exp = CString::new(expired_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_exp.as_ptr(), 2), 0);

    let mut settled_v2 = false;
    for _ in 0..150 {
        let st = read_state_json();
        if st["loaded_request_id"] == 2 && st["state_code"] == 2 {
            settled_v2 = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        settled_v2,
        "Refreshed StreamFormatChanged async play must settle into Playing: {}",
        read_state_json()
    );

    let committed_spec = eng
        .player
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .active_source_spec()
        .expect("active_source_spec must be committed");
    match committed_spec {
        StreamSourceSpec::DirectRange {
            url,
            content_length,
            ..
        } => {
            assert_eq!(
                url, v2_url,
                "must commit adopted refreshed URL, not stale pre-refresh URL"
            );
            assert_eq!(content_length, Some(wav2_bytes.len() as u64));
        }
        other => panic!("Expected DirectRange adopted spec, got {other:?}"),
    }

    assert_eq!(lumina_stream_set_refresh_callback(None), 0);
    stop_flag.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
