use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_rapid_30_skips_latest_wins_non_blocking_and_epoch_monotonic() {
    use core_types::{StreamKey, StreamSourceSpec};
    use std::collections::BTreeMap;
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let _guard = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_rapid30_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav_44 = tmp_dir.join("local_44k.wav");
    let wav_48 = tmp_dir.join("local_48k.wav");
    let wav_96 = tmp_dir.join("local_96k.wav");
    write_test_wav(&wav_44, 44_100, 2, 44_100 * 2);
    write_test_wav(&wav_48, 48_000, 2, 48_000 * 2);
    write_test_wav(&wav_96, 96_000, 2, 96_000 * 2);
    let wav_96_bytes = Arc::new(std::fs::read(&wav_96).unwrap());

    // Local mock HTTP server: /stalled hangs open sockets; /ok.wav serves 96kHz WAV with range support.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_srv);
    let http_hits = Arc::new(AtomicUsize::new(0));
    let http_hits_bg = Arc::clone(&http_hits);
    let wav_bg = Arc::clone(&wav_96_bytes);
    let srv_handle = std::thread::spawn(move || {
        let mut workers = Vec::new();
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let stop_conn = Arc::clone(&stop_bg);
                    let hits_conn = Arc::clone(&http_hits_bg);
                    let wav_conn = Arc::clone(&wav_bg);
                    workers.push(std::thread::spawn(move || {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let mut req_buf = Vec::with_capacity(2048);
                        let mut chunk = [0u8; 1024];
                        'conn: while !stop_conn.load(Ordering::Relaxed) {
                            let mut header_end = None;
                            while !stop_conn.load(Ordering::Relaxed) {
                                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    header_end = Some(pos + 4);
                                    break;
                                }
                                match stream.read(&mut chunk) {
                                    Ok(0) => break 'conn,
                                    Ok(n) => req_buf.extend_from_slice(&chunk[..n]),
                                    Err(ref e)
                                        if matches!(
                                            e.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) =>
                                    {
                                        continue;
                                    }
                                    Err(_) => break 'conn,
                                }
                            }
                            let Some(end_idx) = header_end else {
                                break 'conn;
                            };
                            let req_bytes: Vec<u8> = req_buf.drain(..end_idx).collect();
                            let req_str = String::from_utf8_lossy(&req_bytes);
                            hits_conn.fetch_add(1, Ordering::SeqCst);
                            if req_str.contains("/stalled") {
                                while !stop_conn.load(Ordering::Relaxed) {
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                break 'conn;
                            } else if req_str.contains("/ok.wav") {
                                let is_head = req_str.starts_with("HEAD ");
                                let wants_close = req_str
                                    .to_ascii_lowercase()
                                    .contains("connection: close");
                                let body = &wav_conn[..];
                                let total = body.len();
                                let (status, slice, range_hdr) = if let Some(line) = req_str
                                    .lines()
                                    .find(|l| l.to_ascii_lowercase().starts_with("range: bytes="))
                                {
                                    let spec = line
                                        .split_once('=')
                                        .map(|(_, r)| r.trim())
                                        .unwrap_or("0-");
                                    let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                                    let start: usize = s_str.parse().unwrap_or(0).min(total - 1);
                                    let end: usize = if e_str.is_empty() {
                                        total - 1
                                    } else {
                                        e_str.parse().unwrap_or(total - 1).min(total - 1)
                                    };
                                    (
                                        "206 Partial Content",
                                        &body[start..=end],
                                        format!("Content-Range: bytes {start}-{end}/{total}\r\n"),
                                    )
                                } else {
                                    ("200 OK", body, String::new())
                                };
                                let conn_hdr = if wants_close { "close" } else { "keep-alive" };
                                let hdr = format!(
                                    "HTTP/1.1 {status}\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\n{range_hdr}Content-Length: {}\r\nConnection: {conn_hdr}\r\n\r\n",
                                    slice.len()
                                );
                                if stream.write_all(hdr.as_bytes()).is_err()
                                    || (!is_head && stream.write_all(slice).is_err())
                                    || stream.flush().is_err()
                                {
                                    break 'conn;
                                }
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                let _ = stream.flush();
                                break 'conn;
                            }
                        }
                    }));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
    });

    let read_state_json = || -> serde_json::Value {
        let p = lumina_playback_get_state_json();
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(p) };
        serde_json::from_str(&s).unwrap()
    };

    let mut max_call_ms: u128 = 0;
    let mut last_pb_epoch: u64 = 0;

    // Fire 30 rapid skips across stalled HTTP, local 44.1/48/96kHz, and Tidal/YTM DirectRange specs,
    // interleaved with cancel_pending, prepare_standby_async, and get_state_json polls.
    for i in 1u64..=30 {
        let track_id = format!("rapid-track-{i}");
        let payload = if i == 30 {
            serde_json::json!({
                "id": track_id,
                "title": "Settled Final Track 30",
                "provider_id": "tidal",
                "playback_epoch": i,
                "duration_ms": 2000,
                "source_spec": StreamSourceSpec::DirectRange {
                    key: StreamKey::new("tidal", "rapid-track-30", "HI_RES"),
                    url: format!("http://{addr}/ok.wav"),
                    headers: BTreeMap::new(),
                    bitrate_bps: Some(4_608_000),
                    mime_type: Some("audio/wav".to_string()),
                    hint_extension: Some("wav".to_string()),
                    content_length: Some(wav_96_bytes.len() as u64),
                    expire_at: None,
                    init_range_end: None,
                    index_range_start: None,
                    index_range_end: None,
                    loudness: None,
                    album_loudness: None,
                }
            })
        } else if i % 3 == 1 {
            // Stalled YTM-like stream
            serde_json::json!({
                "id": track_id,
                "title": format!("YTM Stalled {i}"),
                "provider_id": "youtube_music",
                "playback_epoch": i,
                "stream_url": format!("http://{addr}/stalled/{i}"),
                "duration_ms": 180_000,
            })
        } else if i % 3 == 2 {
            // Local lossless 44.1kHz or 48kHz
            let p = if i % 2 == 0 { &wav_44 } else { &wav_48 };
            serde_json::json!({
                "id": track_id,
                "title": format!("Local Lossless {i}"),
                "provider_id": "local",
                "playback_epoch": i,
                "source_spec": StreamSourceSpec::LocalFile {
                    key: StreamKey::new("local", format!("rapid-track-{i}"), "native"),
                    path: p.to_string_lossy().to_string(),
                    loudness: None,
                    album_loudness: None,
                }
            })
        } else {
            // Stalled Tidal-like DirectRange
            serde_json::json!({
                "id": track_id,
                "title": format!("Tidal Stalled {i}"),
                "provider_id": "tidal",
                "playback_epoch": i,
                "source_spec": StreamSourceSpec::DirectRange {
                    key: StreamKey::new("tidal", format!("rapid-track-{i}"), "HI_RES"),
                    url: format!("http://{addr}/stalled/{i}"),
                    headers: BTreeMap::new(),
                    bitrate_bps: Some(4_608_000),
                    mime_type: Some("audio/wav".to_string()),
                    hint_extension: Some("wav".to_string()),
                    content_length: None,
                    expire_at: None,
                    init_range_end: None,
                    index_range_start: None,
                    index_range_end: None,
                    loudness: None,
                    album_loudness: None,
                }
            })
        }
        .to_string();

        let c_payload = CString::new(payload).unwrap();
        let t0 = Instant::now();
        assert_eq!(lumina_playback_play_async(c_payload.as_ptr(), i), 0);
        let elapsed_ms = t0.elapsed().as_millis();
        max_call_ms = max_call_ms.max(elapsed_ms);

        // Interleave non-blocking standby prep & cancel mid-burst
        if i == 10 {
            let sb_payload = CString::new(
                serde_json::json!({
                    "id": "sb-mid",
                    "epoch": i,
                    "source_spec": StreamSourceSpec::LocalFile {
                        key: StreamKey::new("local", "sb-mid", "native"),
                        path: wav_48.to_string_lossy().to_string(),
                        loudness: None,
                        album_loudness: None,
                    }
                })
                .to_string(),
            )
            .unwrap();
            let t_sb = Instant::now();
            assert_eq!(
                lumina_playback_prepare_standby_async(sb_payload.as_ptr(), i),
                0
            );
            assert!(
                t_sb.elapsed().as_millis() < 25,
                "prepare_standby_async must be non-blocking"
            );
        }
        if i == 15 {
            let t_cancel = Instant::now();
            assert_eq!(lumina_playback_cancel_pending(i), 0);
            assert!(
                t_cancel.elapsed().as_millis() < 25,
                "cancel_pending must be non-blocking"
            );
        }

        let st = read_state_json();
        let pb_ep = st["playback_epoch"].as_u64().unwrap_or(0);
        assert_eq!(pb_ep, st["playbackEpoch"].as_u64().unwrap_or(0));
        assert!(
            pb_ep >= last_pb_epoch,
            "playback_epoch must be monotonic: prev={last_pb_epoch} cur={pb_ep}"
        );
        last_pb_epoch = pb_ep;
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        max_call_ms < 25,
        "lumina_playback_play_async took {max_call_ms}ms during 30 rapid skips (expected non-blocking)"
    );

    // Wait for track #30 to settle via Latest-Wins
    let mut settled = None;
    for _ in 0..120 {
        let st = read_state_json();
        if st["loaded_request_id"] == 30 && st["state_code"] == 2 {
            settled = Some(st);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let settled = settled.unwrap_or_else(|| {
        panic!(
            "Final track 30 should settle into Playing after 30 rapid skips, got: {}",
            read_state_json()
        )
    });
    assert_eq!(settled["current_track_id"], "rapid-track-30");
    assert!(settled["playback_epoch"].as_u64().unwrap_or(0) >= 30);
    assert!(settled["epoch"].as_u64().unwrap_or(0) >= 30);

    // Stale epoch (12 < 30) must be ignored without disturbing track 30
    let stale_payload = CString::new(
        serde_json::json!({
            "id": "stale-12",
            "playback_epoch": 12,
            "file_path": wav_44.to_string_lossy(),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(lumina_playback_play_async(stale_payload.as_ptr(), 12), 0);
    let after_stale = read_state_json();
    assert_eq!(after_stale["current_track_id"], "rapid-track-30");
    assert_eq!(after_stale["state_code"], 2);

    // Epoch-less stalled play right after epoched track 30 must:
    // 1. Report Loading (5) with NEW track 31 metadata (never flashing back to Old Track 30!)
    // 2. Advance playback_epoch monotonically (> 30)
    let ep30 = after_stale["playback_epoch"].as_u64().unwrap();
    let epochless_stalled = CString::new(
        serde_json::json!({
            "id": "rapid-track-31",
            "title": "Loading Track 31",
            "artist": "Artist 31",
            "provider_id": "youtube_music",
            "stream_url": format!("http://{addr}/stalled/31"),
            "duration_ms": 180_000,
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        lumina_playback_play_async(epochless_stalled.as_ptr(), 31),
        0
    );
    let loading_31 = read_state_json();
    assert_eq!(loading_31["state_code"], 5);
    assert_eq!(loading_31["current_track_id"], "rapid-track-31");
    assert_eq!(loading_31["current_track"]["track_id"], "rapid-track-31");
    assert_eq!(loading_31["current_track"]["title"], "Loading Track 31");
    assert!(
        loading_31["playback_epoch"].as_u64().unwrap_or(0) > ep30,
        "epoch-less play after epoched play must advance playback_epoch past {ep30}"
    );

    // Epoch-less fast play right after epoched play must NOT be silently dropped (must settle to Playing)
    let epochless_fast = CString::new(
        serde_json::json!({
            "id": "rapid-track-32",
            "title": "Epochless Settled 32",
            "file_path": wav_48.to_string_lossy(),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(lumina_playback_play_async(epochless_fast.as_ptr(), 32), 0);
    let mut settled_32 = None;
    for _ in 0..100 {
        let st = read_state_json();
        if st["loaded_request_id"] == 32 && st["state_code"] == 2 {
            settled_32 = Some(st);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let settled_32 = settled_32.unwrap_or_else(|| {
        panic!(
            "Epoch-less play 32 after epoched play 30 must settle into Playing, got: {}",
            read_state_json()
        )
    });
    assert_eq!(settled_32["current_track_id"], "rapid-track-32");
    assert!(settled_32["playback_epoch"].as_u64().unwrap_or(0) > ep30);

    // Non-blocking stop must return rapidly and bump playback_epoch
    let ep_before_stop = settled_32["playback_epoch"].as_u64().unwrap();
    let t_stop = Instant::now();
    assert_eq!(lumina_playback_stop(), 0);
    assert!(
        t_stop.elapsed().as_millis() < 25,
        "lumina_playback_stop must be non-blocking"
    );
    let after_stop = read_state_json();
    assert_eq!(after_stop["state_code"], 1);
    assert!(after_stop["current_track"].is_null());
    assert!(after_stop["playback_epoch"].as_u64().unwrap() > ep_before_stop);

    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
