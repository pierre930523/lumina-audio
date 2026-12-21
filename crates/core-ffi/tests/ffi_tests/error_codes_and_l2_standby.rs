use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_phase3_ffi_error_codes_provider_cancel_and_clean_shutdown() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    let _guard = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let read_state_json = || -> serde_json::Value {
        let ptr = playback::lumina_playback_get_state_json();
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(ptr) };
        serde_json::from_str(&s).unwrap()
    };

    // Build a valid 48 kHz WAV in memory and serve both 200/206 and 401 endpoints
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_phase3_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav_tmp = tmp_dir.join("stream.wav");
    write_test_wav(&wav_tmp, 48_000, 2, 48_000 * 3);
    let wav_bytes = std::fs::read(&wav_tmp).unwrap();
    let wav_len = wav_bytes.len() as u64;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_srv);
    let srv_bytes = Arc::new(wav_bytes);
    let srv_handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                    let body = Arc::clone(&srv_bytes);
                    thread::spawn(move || {
                        let mut buf = [0u8; 8192];
                        loop {
                            let mut total_read = 0;
                            loop {
                                let Ok(n) = s.read(&mut buf[total_read..]) else {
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
                                if total_read >= buf.len() {
                                    return;
                                }
                            }
                            let req = String::from_utf8_lossy(&buf[..total_read]);
                            let first = req.lines().next().unwrap_or("");
                            let mut parts = first.split_whitespace();
                            let method = parts.next().unwrap_or("GET");
                            let path = parts.next().unwrap_or("/");
                            if path == "/401.wav" {
                                if s.write_all(
                                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
                                )
                                .is_err()
                                {
                                    return;
                                }
                                let _ = s.flush();
                                continue;
                            }
                            let total = body.len();
                            let range_hdr = req.lines().find_map(|l| {
                                l.to_ascii_lowercase()
                                    .starts_with("range:")
                                    .then(|| l.split_once(':').map(|(_, v)| v.trim().to_string()))
                                    .flatten()
                            });
                            let (start, end, partial) = if let Some(rh) = range_hdr
                                && let Some(spec) = rh.strip_prefix("bytes=")
                            {
                                let (a, b) = spec.split_once('-').unwrap_or(("0", ""));
                                let st = a.parse::<usize>().unwrap_or(0);
                                let en = if b.is_empty() {
                                    total - 1
                                } else {
                                    b.parse::<usize>().unwrap_or(total - 1).min(total - 1)
                                };
                                (st, en, true)
                            } else {
                                (0, total - 1, false)
                            };
                            let slice = &body[start..=end];
                            let hdr = if partial {
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                )
                            } else {
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                )
                            };
                            if s.write_all(hdr.as_bytes()).is_err() {
                                return;
                            }
                            if method != "HEAD" && s.write_all(slice).is_err() {
                                return;
                            }
                            let _ = s.flush();
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });

    // 1. Play youtube_music DirectRange spec via lumina_playback_play_async
    let ytm_payload = serde_json::json!({
        "id": "ytm-p3-1",
        "source": "YouTube Music",
        "source_spec": {
            "kind": "direct_range",
            "key": {
                "provider_id": "youtube_music",
                "track_id": "ytm-p3-1",
                "quality_key": "251"
            },
            "url": format!("http://127.0.0.1:{port}/ok.wav"),
            "headers": {},
            "content_length": wav_len,
            "mime_type": "audio/wav",
            "hint_extension": "wav",
            "loudness": { "gain_db": -4.0, "peak": 0.9 }
        }
    })
    .to_string();
    let c_ytm = CString::new(ytm_payload).unwrap();
    assert_eq!(playback::lumina_playback_play_async(c_ytm.as_ptr(), 101), 0);

    for _ in 0..80 {
        let st = read_state_json();
        if st["loaded_request_id"] == 101 && st["state_code"] == 2 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let playing_st = read_state_json();
    assert_eq!(
        playing_st["state_code"], 2,
        "Expected Playing: {playing_st}"
    );
    assert!(playing_st.get("last_error_code").is_some());
    assert!(playing_st.get("last_error_provider").is_some());
    assert!(playing_st["last_error_code"].is_null());
    assert!(playing_st["last_error_provider"].is_null());

    // 2. Cancel provider via FFI circuit breaker -> surfaces AUTH_REQUIRED + youtube_music
    let c_ytm_pid = CString::new("youtube_music").unwrap();
    assert_eq!(lumina_streaming_cancel_provider(c_ytm_pid.as_ptr()), 0);
    let cancelled_st = read_state_json();
    assert_eq!(
        cancelled_st["state_code"], 4,
        "Expected Error: {cancelled_st}"
    );
    assert_eq!(cancelled_st["last_error_code"], "AUTH_REQUIRED");
    assert_eq!(cancelled_st["last_error_provider"], "youtube_music");

    // 3. HTTP 401 during lumina_playback_play_async surfaces AUTH_REQUIRED + qobuz
    let qb_401_payload = serde_json::json!({
        "id": "qb-401-1",
        "source": "Qobuz",
        "source_spec": {
            "kind": "direct_range",
            "key": {
                "provider_id": "qobuz",
                "track_id": "qb-401-1",
                "quality_key": "27"
            },
            "url": format!("http://127.0.0.1:{port}/401.wav"),
            "headers": {},
            "mime_type": "audio/wav",
            "hint_extension": "wav"
        }
    })
    .to_string();
    let c_qb = CString::new(qb_401_payload).unwrap();
    assert_eq!(playback::lumina_playback_play_async(c_qb.as_ptr(), 102), 0);

    for _ in 0..80 {
        let st = read_state_json();
        if st["loaded_request_id"] == 102 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let err_401_st = read_state_json();
    assert_eq!(err_401_st["state_code"], 4, "Expected Error: {err_401_st}");
    assert_eq!(err_401_st["last_error_code"], "AUTH_REQUIRED");
    assert_eq!(err_401_st["last_error_provider"], "qobuz");

    // 4. Clean shutdown flushes pending L1 SQLite writes & runs WAL TRUNCATE checkpoint
    let db_path = tmp_dir.join("shutdown_wal.db");
    let c_db_path = CString::new(db_path.to_str().unwrap()).unwrap();
    assert_eq!(lumina_library_init(c_db_path.as_ptr()), 0);
    let rec_json = serde_json::json!({
        "provider_id": "qobuz",
        "track_id": "persist-shutdown-1",
        "quality_key": "27",
        "stream_type": "direct_range",
        "url_or_manifest": "https://cdn.qobuz.com/persist.flac",
        "headers_json": "{}",
        "expire_at": 2_500_000_000i64,
        "network_epoch": 1,
        "updated_at": 1_800_000_000i64,
    })
    .to_string();
    let c_rec = CString::new(rec_json).unwrap();
    assert_eq!(lumina_l1_cache_upsert(c_rec.as_ptr()), 0);

    // Immediately shut down WITHOUT calling lumina_l1_cache_load_unexpired first!
    assert_eq!(lumina_shutdown(), 0);

    // Reopen DB in a fresh engine lifecycle -> record must be durably persisted!
    assert_eq!(lumina_init_headless(), 0);
    assert_eq!(lumina_library_init(c_db_path.as_ptr()), 0);
    let ptr = lumina_l1_cache_load_unexpired(2_000_000_000);
    assert!(!ptr.is_null());
    let loaded_str = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(ptr) };
    let rows: Vec<serde_json::Value> = serde_json::from_str(&loaded_str).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "Pending L1 write must be flushed on shutdown: {rows:?}"
    );
    assert_eq!(rows[0]["track_id"], "persist-shutdown-1");

    assert_eq!(lumina_shutdown(), 0);
    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_phase4_ffi_l2_cache_and_dual_deck_standby_skip() {
    use core_types::{StreamKey, StreamSourceSpec};
    use std::thread;
    use std::time::Duration;

    let _guard = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = lumina_shutdown();

    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_phase4_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let l2_root = tmp_dir.join("l2_custom");
    let c_l2_root = CString::new(l2_root.to_str().unwrap()).unwrap();

    // 1. Before library DB init, L2 cache FFI functions must return LUMINA_ERR_NOT_INITIALIZED.
    let mut total_bytes: u64 = 999;
    assert_eq!(
        lumina_l2_cache_init(c_l2_root.as_ptr(), 0, 0),
        error::LUMINA_ERR_NOT_INITIALIZED
    );
    assert_eq!(
        lumina_l2_cache_total_bytes(&mut total_bytes),
        error::LUMINA_ERR_NOT_INITIALIZED
    );
    assert_eq!(
        lumina_l2_cache_init(std::ptr::null(), 0, 0),
        error::LUMINA_ERR_NULL_POINTER
    );
    assert_eq!(
        lumina_l2_cache_total_bytes(std::ptr::null_mut()),
        error::LUMINA_ERR_NULL_POINTER
    );

    assert_eq!(lumina_init_headless(), 0);
    let db_path = tmp_dir.join("phase4.db");
    let c_db_path = CString::new(db_path.to_str().unwrap()).unwrap();
    assert_eq!(lumina_library_init(c_db_path.as_ptr()), 0);

    // 2. Auto-initialized default L2CacheManager works immediately after lumina_library_init.
    assert_eq!(lumina_l2_cache_total_bytes(&mut total_bytes), 0);
    assert_eq!(total_bytes, 0);

    // 3. Explicit lumina_l2_cache_init reconfigures root_dir & watermarks cleanly.
    assert_eq!(lumina_l2_cache_init(c_l2_root.as_ptr(), 2000, 1000), 0);
    let eng = engine::get_engine();
    let mgr = eng
        .l2_cache_manager
        .read()
        .unwrap()
        .clone()
        .expect("l2_cache_manager must be initialized");
    let key1 = StreamKey::new("qobuz", "ffi_t1", "27");
    let key2 = StreamKey::new("qobuz", "ffi_t2", "27");
    eng.runtime
        .block_on(mgr.store_direct_head(&key1, &vec![1u8; 900], Some(9000), 0))
        .unwrap();
    assert_eq!(lumina_l2_cache_total_bytes(&mut total_bytes), 0);
    assert_eq!(total_bytes, 900);

    // Lookup queues pending access; lumina_l2_cache_flush_access flushes in one transaction.
    let hit = eng
        .runtime
        .block_on(mgr.lookup_direct_head(&key1))
        .unwrap()
        .unwrap();
    drop(hit);
    assert_eq!(lumina_l2_cache_flush_access(), 0);
    assert_eq!(lumina_l2_cache_run_orphan_sweep(), 0);
    assert_eq!(lumina_l2_cache_evict_now(), 0);

    // Push above high watermark (2000) and verify eviction reduces total_bytes <= 1000.
    eng.runtime
        .block_on(mgr.store_direct_head(&key2, &vec![2u8; 1400], Some(9000), 0))
        .unwrap();
    assert_eq!(lumina_l2_cache_evict_now(), 0);
    assert_eq!(lumina_l2_cache_total_bytes(&mut total_bytes), 0);
    assert!(
        total_bytes <= 1000,
        "Expected total_bytes <= 1000, got {total_bytes}"
    );

    // 4. Dual-Deck FFI: play Active track, prepare Standby track, and skip_to_standby().
    let wav1 = tmp_dir.join("active_deck.wav");
    let wav2 = tmp_dir.join("standby_deck.wav");
    write_test_wav(&wav1, 48_000, 2, 48_000 * 4);
    write_test_wav(&wav2, 48_000, 2, 48_000 * 4);

    let read_state_json = || -> serde_json::Value {
        let ptr = lumina_playback_get_state_json();
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
        unsafe { lumina_string_free(ptr) };
        serde_json::from_str(&s).unwrap()
    };

    // Apple Music ExternalBackend must be rejected by lumina_playback_prepare_standby_async!
    let apple_spec = StreamSourceSpec::ExternalBackend {
        key: StreamKey::new("apple_music", "am-999", "lossless"),
        provider_id: "apple_music".to_string(),
        track_uri: "apple:am-999".to_string(),
        external_web_url: None,
        preview_url: None,
        notice: None,
    };
    let apple_payload = serde_json::json!({
        "id": "am-999",
        "epoch": 1,
        "source_spec": apple_spec,
    })
    .to_string();
    let c_apple = CString::new(apple_payload).unwrap();
    assert_eq!(
        lumina_playback_prepare_standby_async(c_apple.as_ptr(), 1),
        error::LUMINA_ERR_AUDIO_BACKEND
    );

    // Before standby is prepared, skip_to_standby returns 0.
    assert_eq!(lumina_playback_skip_to_standby(), 0);

    // Start playing wav1 on Active deck.
    let play1_json = serde_json::json!({
        "id": "trk-deck-1",
        "title": "Deck 1",
        "epoch": 10,
        "source_spec": StreamSourceSpec::LocalFile {
            key: StreamKey::new("local", "trk-deck-1", "native"),
            path: wav1.to_string_lossy().to_string(),
            loudness: None,
            album_loudness: None,
        }
    })
    .to_string();
    let c_play1 = CString::new(play1_json).unwrap();
    assert_eq!(lumina_playback_play(c_play1.as_ptr()), 0);

    let st_playing = read_state_json();
    assert_eq!(st_playing["state_code"], 2);
    assert_eq!(st_playing["active_deck"], "deck_a");
    assert_eq!(st_playing["activeDeck"], "deck_a");
    assert_eq!(st_playing["deck_a_state"], "PLAYING");
    assert_eq!(st_playing["deck_b_state"], "IDLE");

    // Prepare wav2 on Standby deck (Deck B).
    let standby2_json = serde_json::json!({
        "id": "trk-deck-2",
        "title": "Deck 2",
        "epoch": 10,
        "source_spec": StreamSourceSpec::LocalFile {
            key: StreamKey::new("local", "trk-deck-2", "native"),
            path: wav2.to_string_lossy().to_string(),
            loudness: None,
            album_loudness: None,
        }
    })
    .to_string();
    let c_standby2 = CString::new(standby2_json).unwrap();
    assert_eq!(
        lumina_playback_prepare_standby_async(c_standby2.as_ptr(), 10),
        0
    );

    let mut standby_ready = false;
    for _ in 0..80 {
        let st = read_state_json();
        if st["deck_b_state"] == "STANDBY_READY" {
            assert!(st["standby_buffered_ms"].as_u64().unwrap_or(0) >= 1500);
            standby_ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        standby_ready,
        "Expected Deck B to reach STANDBY_READY: {}",
        read_state_json()
    );

    // Zero-latency manual skip to standby flips active_deck to deck_b and returns 1.
    assert_eq!(lumina_playback_skip_to_standby(), 1);
    let st_after_skip = read_state_json();
    assert_eq!(st_after_skip["active_deck"], "deck_b");
    assert_eq!(st_after_skip["deck_b_state"], "PLAYING");
    assert!(
        st_after_skip["manual_zero_latency_switches"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    );

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
