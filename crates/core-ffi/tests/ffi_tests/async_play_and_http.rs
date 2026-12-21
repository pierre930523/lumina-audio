use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_play_async_non_blocking_and_superseding_cancellation() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Local stalled TCP listener that accepts connections and never sends HTTP bytes.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stalled_port = listener.local_addr().unwrap().port();
    let server_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_stop_bg = server_stop.clone();
    listener.set_nonblocking(true).unwrap();
    let server_handle = std::thread::spawn(move || {
        let mut held_sockets = Vec::new();
        while !server_stop_bg.load(std::sync::atomic::Ordering::SeqCst) {
            if let Ok((sock, _)) = listener.accept() {
                held_sockets.push(sock);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    });

    let slow_payload = serde_json::json!({
        "id": "trk-slow-101",
        "title": "Slow Hung Stream",
        "stream_url": format!("http://127.0.0.1:{stalled_port}/hung.flac"),
        "duration_ms": 120_000,
    })
    .to_string();
    let c_slow = CString::new(slow_payload).unwrap();

    let t0 = std::time::Instant::now();
    assert_eq!(lumina_playback_play_async(c_slow.as_ptr(), 101), 0);
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(
        elapsed_ms < 50,
        "lumina_playback_play_async blocked for {elapsed_ms}ms (expected < 50ms)"
    );
    assert_eq!(lumina_playback_get_active_request_id(), 101);
    assert_eq!(lumina_playback_get_state(), 5);

    let state_ptr1 = lumina_playback_get_state_json();
    let state_str1 = unsafe { CStr::from_ptr(state_ptr1).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(state_ptr1) };
    let v1: serde_json::Value = serde_json::from_str(&state_str1).unwrap();
    assert_eq!(v1["state_code"], 5);
    assert_eq!(v1["state_name"], "Loading");
    assert_eq!(v1["play_request_id"], 101);
    assert_eq!(v1["loaded_request_id"], 0);

    // Supersede request 101 immediately with a fast local WAV track (request 102).
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_async_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav_file = tmp_dir.join("fast_track.wav");
    write_test_wav(&wav_file, 44_100, 2, 44_100);

    let fast_payload = serde_json::json!({
        "id": "trk-fast-102",
        "title": "Fast Local Track",
        "file_path": wav_file.to_string_lossy(),
    })
    .to_string();
    let c_fast = CString::new(fast_payload).unwrap();

    let t1 = std::time::Instant::now();
    assert_eq!(lumina_playback_play_async(c_fast.as_ptr(), 102), 0);
    assert!(t1.elapsed().as_millis() < 50);
    assert_eq!(lumina_playback_get_active_request_id(), 102);

    let mut settled = None;
    for _ in 0..80 {
        let p = lumina_playback_get_state_json();
        let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(p) };
        let val: serde_json::Value = serde_json::from_str(&s).unwrap();
        if val["loaded_request_id"] == 102 && val["state_code"] == 2 {
            settled = Some(val);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let settled = settled.expect("request 102 should settle into Playing state");
    assert_eq!(settled["current_track_id"], "trk-fast-102");
    assert_eq!(settled["play_request_id"], 102);

    // Verify explicit cancel_pending exits Loading cleanly.
    assert_eq!(lumina_playback_play_async(c_slow.as_ptr(), 103), 0);
    assert_eq!(lumina_playback_get_state(), 5);
    assert_eq!(lumina_playback_cancel_pending(103), 0);
    assert_eq!(lumina_playback_get_state(), 1);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(lumina_playback_get_state(), 1);

    server_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = server_handle.join();
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(tmp_dir);
}

#[test]
fn test_ffi_sync_play_followed_by_async_request_id_one_and_zero_rejection() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_sync_then_async_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav1 = tmp_dir.join("sync_1.wav");
    let wav2 = tmp_dir.join("sync_2.wav");
    write_test_wav(&wav1, 44_100, 2, 44_100);
    write_test_wav(&wav2, 44_100, 2, 44_100);

    for (id, path) in [("trk-sync-1", &wav1), ("trk-sync-2", &wav2)] {
        let sync_json = serde_json::json!({
            "id": id,
            "title": id,
            "file_path": path.to_string_lossy(),
        })
        .to_string();
        let c_sync = CString::new(sync_json).unwrap();
        assert_eq!(lumina_playback_play(c_sync.as_ptr()), 0);
    }

    // request_id == 0 must be rejected cleanly.
    let bad_json = CString::new(r#"{"id":"bad","title":"Bad"}"#).unwrap();
    assert_ne!(lumina_playback_play_async(bad_json.as_ptr(), 0), 0);

    // Local stalled TCP listener to keep request_id = 1 in Loading while checking state.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stalled_port = listener.local_addr().unwrap().port();
    let server_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_stop_bg = server_stop.clone();
    listener.set_nonblocking(true).unwrap();
    let server_handle = std::thread::spawn(move || {
        let mut held = Vec::new();
        while !server_stop_bg.load(std::sync::atomic::Ordering::SeqCst) {
            if let Ok((sock, _)) = listener.accept() {
                held.push(sock);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    });

    // After sync play calls, coordinator's first async request_id = 1 MUST still report Loading (5).
    let async_json = serde_json::json!({
        "id": "trk-async-1",
        "title": "Async After Sync",
        "stream_url": format!("http://127.0.0.1:{stalled_port}/stalled.flac"),
        "duration_ms": 90_000,
    })
    .to_string();
    let c_async = CString::new(async_json).unwrap();
    assert_eq!(lumina_playback_play_async(c_async.as_ptr(), 1), 0);
    assert_eq!(lumina_playback_get_active_request_id(), 1);
    assert_eq!(lumina_playback_get_state(), 5);

    let p = lumina_playback_get_state_json();
    let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(p) };
    let val: serde_json::Value = serde_json::from_str(&s).unwrap();
    assert_eq!(val["state_code"], 5);
    assert_eq!(val["state_name"], "Loading");
    assert_eq!(val["play_request_id"], 1);
    assert_eq!(val["loaded_request_id"], 0);

    assert_eq!(lumina_playback_cancel_pending(1), 0);
    assert_eq!(lumina_playback_get_state(), 1);

    server_stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = server_handle.join();
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(tmp_dir);
}

#[test]
fn test_ffi_http_headers_and_403_surfacing_sync_and_async() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Build a 384 KiB WAV (> 2 chunks of 128 KiB) for multi-Range verification.
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_http_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav_path = tmp_dir.join("fixture.wav");
    write_test_wav(&wav_path, 48_000, 2, 96_000);
    let wav_bytes = Arc::new(std::fs::read(&wav_path).unwrap());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server_stop = Arc::new(AtomicBool::new(false));
    let server_stop_bg = Arc::clone(&server_stop);
    let valid_range_hits = Arc::new(AtomicUsize::new(0));
    let valid_range_hits_srv = Arc::clone(&valid_range_hits);

    let server_handle = std::thread::spawn(move || {
        while !server_stop_bg.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let wav_bytes = Arc::clone(&wav_bytes);
            let range_hits = Arc::clone(&valid_range_hits_srv);
            std::thread::spawn(move || {
                let mut buf = [0u8; 16384];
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
                        if let Some(end_pos) =
                            buf[..total_read].windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            total_read = end_pos + 4;
                            break;
                        }
                        if total_read == buf.len() {
                            break;
                        }
                    }
                    let req_str = String::from_utf8_lossy(&buf[..total_read]);
                    let first_line = req_str.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    let mut hdrs = std::collections::HashMap::new();
                    for line in req_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }

                    let headers_ok = hdrs.get("user-agent").map(String::as_str)
                        == Some("YtmTestAgent/1.0")
                        && hdrs.get("accept").map(String::as_str)
                            == Some("text/html,application/xhtml+xml,*/*;q=0.8")
                        && hdrs.get("accept-language").map(String::as_str)
                            == Some("en-US,en;q=0.9");

                    let total_len = wav_bytes.len();
                    if path == "/open-403.wav" || !headers_ok {
                        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
                        if stream.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    } else if path == "/ok.wav" || path == "/mid-403.wav" {
                        if method == "HEAD" {
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: audio/wav\r\nContent-Length: {total_len}\r\n\r\n"
                            );
                            if stream.write_all(resp.as_bytes()).is_err() {
                                return;
                            }
                        } else if let Some(range_val) = hdrs.get("range")
                            && let Some(spec) = range_val.strip_prefix("bytes=")
                            && let Some((s_str, e_str)) = spec.split_once('-')
                        {
                            let start = s_str.parse::<usize>().unwrap_or(0);
                            if path == "/mid-403.wav" && start >= 131_072 {
                                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
                                if stream.write_all(resp.as_bytes()).is_err() {
                                    return;
                                }
                            } else {
                                let start = start.min(total_len - 1);
                                let end = e_str
                                    .parse::<usize>()
                                    .unwrap_or(total_len - 1)
                                    .min(total_len - 1);
                                range_hits.fetch_add(1, Ordering::Relaxed);
                                let slice = &wav_bytes[start..=end];
                                let resp = format!(
                                    "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Type: audio/wav\r\nContent-Range: bytes {start}-{end}/{total_len}\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                );
                                if stream.write_all(resp.as_bytes()).is_err()
                                    || stream.write_all(slice).is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                    let _ = stream.flush();
                }
            });
        }
    });

    let valid_headers = serde_json::json!({
        "User-Agent": "YtmTestAgent/1.0",
        "Accept": "text/html,application/xhtml+xml,*/*;q=0.8",
        "Accept-Language": "en-US,en;q=0.9",
    });

    let read_state_json = || -> serde_json::Value {
        let p = lumina_playback_get_state_json();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(p) };
        serde_json::from_str(&s).unwrap()
    };

    // 1. Async play with valid headers succeeds (server rejects missing headers with 403).
    let ok_payload = serde_json::json!({
        "id": "ytm:ok-1",
        "title": "Valid Header Stream",
        "stream_url": format!("http://{addr}/ok.wav"),
        "headers": valid_headers,
        "hint_extension": "wav",
        "source": "YouTube Music",
    })
    .to_string();
    let c_ok = CString::new(ok_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_ok.as_ptr(), 1), 0);

    let mut settled_ok = None;
    for _ in 0..80 {
        let st = read_state_json();
        if st["loaded_request_id"] == 1 && st["state_code"] == 2 {
            settled_ok = Some(st);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(
        settled_ok.is_some(),
        "Expected async stream with valid headers to reach Playing state"
    );
    assert!(valid_range_hits.load(Ordering::Relaxed) >= 1);
    assert_eq!(playback::lumina_playback_stop(), 0);

    // 2. Async play with open-time 403 surfaces state_code == 4 and "HTTP 403" in last_error.
    let open_403_payload = serde_json::json!({
        "id": "ytm:open-403",
        "title": "Open 403",
        "stream_url": format!("http://{addr}/open-403.wav"),
        "headers": valid_headers,
        "hint_extension": "wav",
        "source": "YouTube Music",
    })
    .to_string();
    let c_open_403 = CString::new(open_403_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_open_403.as_ptr(), 2), 0);

    let mut settled_open_err = None;
    for _ in 0..80 {
        let st = read_state_json();
        if st["loaded_request_id"] == 2 && st["state_code"] == 4 {
            settled_open_err = Some(st);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let open_err_state = settled_open_err.expect("open 403 must reach Error state (4)");
    assert_eq!(open_err_state["state_name"], "Error");
    let open_err_str = open_err_state["last_error"].as_str().unwrap_or("");
    assert!(
        open_err_str.contains("HTTP 403"),
        "Expected 'HTTP 403' in async open last_error, got: {open_err_str}"
    );
    let err_msg_ptr = lumina_last_error_message();
    assert!(!err_msg_ptr.is_null());
    let err_msg = unsafe { CStr::from_ptr(err_msg_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(err_msg_ptr) };
    assert!(err_msg.contains("HTTP 403"));
    assert!(lumina_last_error_message().is_null());

    // 3. Async play that opens OK on chunk 0 then hits HTTP 403 on mid-stream Range chunk 1.
    let mid_403_payload = serde_json::json!({
        "id": "ytm:mid-403",
        "title": "Mid 403",
        "stream_url": format!("http://{addr}/mid-403.wav"),
        "headers": valid_headers,
        "hint_extension": "wav",
        "source": "YouTube Music",
    })
    .to_string();
    let c_mid_403 = CString::new(mid_403_payload).unwrap();
    assert_eq!(lumina_playback_play_async(c_mid_403.as_ptr(), 3), 0);

    let mut settled_mid_err = None;
    for _ in 0..100 {
        let st = read_state_json();
        if st["loaded_request_id"] == 3 && st["state_code"] == 4 {
            settled_mid_err = Some(st);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let mid_err_state = settled_mid_err.expect("mid-stream Range 403 must reach Error state (4)");
    assert_eq!(mid_err_state["state_name"], "Error");
    let mid_err_str = mid_err_state["last_error"].as_str().unwrap_or("");
    assert!(
        mid_err_str.contains("HTTP 403"),
        "Expected 'HTTP 403' in mid-stream last_error, got: {mid_err_str}"
    );

    // 4. Sync play with open-time 403 returns non-zero and preserves "HTTP 403" in last error & state JSON.
    let rc_sync = playback::lumina_playback_play(c_open_403.as_ptr());
    assert_eq!(rc_sync, error::LUMINA_ERR_AUDIO_BACKEND);
    let sync_state = read_state_json();
    assert_eq!(sync_state["state_code"], 4);
    assert!(
        sync_state["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("HTTP 403")
    );
    let sync_err_ptr = lumina_last_error_message();
    assert!(!sync_err_ptr.is_null());
    let sync_err = unsafe { CStr::from_ptr(sync_err_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(sync_err_ptr) };
    assert!(sync_err.contains("HTTP 403"));
    assert!(lumina_last_error_message().is_null());

    server_stop.store(true, Ordering::SeqCst);
    let _ = server_handle.join();
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(tmp_dir);
}
