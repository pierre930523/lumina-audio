use core_ffi::*;
use core_types::{StreamKey, StreamSourceSpec};
use std::ffi::{CStr, CString};
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

fn regression_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn write_test_wav(path: &std::path::Path, sample_rate: u32, channels: u16, num_frames: u32) {
    let mut buf = Vec::new();
    let block_align = channels * 2;
    let byte_rate = sample_rate * (block_align as u32);
    let data_len = num_frames * (block_align as u32);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());
    for n in 0..num_frames {
        let t = n as f64 / sample_rate as f64;
        let sample = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 20000.0) as i16;
        for _ in 0..channels {
            buf.extend_from_slice(&sample.to_le_bytes());
        }
    }
    std::fs::write(path, buf).unwrap();
}

fn read_state_json() -> serde_json::Value {
    let ptr = lumina_playback_get_state_json();
    assert!(!ptr.is_null());
    let raw = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(ptr) };
    serde_json::from_str(&raw).unwrap()
}

fn wait_until_playing(expected_req_id: u64) -> serde_json::Value {
    for _ in 0..100 {
        let st = read_state_json();
        if st["loaded_request_id"] == expected_req_id && st["state_code"] == 2 {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "Timed out waiting for loaded_request_id={expected_req_id} Playing, got: {}",
        read_state_json()
    );
}

fn wait_until_standby_ready() -> serde_json::Value {
    for _ in 0..100 {
        let st = read_state_json();
        let standby_key = if st["active_deck"] == "deck_b" {
            "deck_a_state"
        } else {
            "deck_b_state"
        };
        if st[standby_key] == "STANDBY_READY" {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "Timed out waiting for Standby deck STANDBY_READY, got: {}",
        read_state_json()
    );
}

fn local_spec_payload(id: &str, path: &std::path::Path, epoch: u64) -> CString {
    CString::new(
        serde_json::json!({
            "id": id,
            "title": format!("Title {id}"),
            "provider_id": "local",
            "playback_epoch": epoch,
            "duration_ms": 3000,
            "source_spec": StreamSourceSpec::LocalFile {
                key: StreamKey::new("local", id, "native"),
                path: path.to_string_lossy().to_string(),
                loudness: None,
                album_loudness: None,
            }
        })
        .to_string(),
    )
    .unwrap()
}

#[test]
fn test_ffi_standby_skip_from_paused_clears_pause_state_same_and_cross_rate() {
    let _g = regression_lock();
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_reg_standby_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let wav_44a = tmp_dir.join("a_44.wav");
    let wav_44b = tmp_dir.join("b_44.wav");
    let wav_48c = tmp_dir.join("c_48.wav");
    write_test_wav(&wav_44a, 44_100, 2, 44_100 * 3);
    write_test_wav(&wav_44b, 44_100, 2, 44_100 * 3);
    write_test_wav(&wav_48c, 48_000, 2, 48_000 * 3);

    // 1. Same-rate standby skip from Paused (ManualSkipFlip path).
    let p_a = local_spec_payload("reg-a", &wav_44a, 1);
    assert_eq!(playback::lumina_playback_play_async(p_a.as_ptr(), 1), 0);
    wait_until_playing(1);

    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);

    let p_b = local_spec_payload("reg-b", &wav_44b, 2);
    assert_eq!(
        playback::lumina_playback_prepare_standby_async(p_b.as_ptr(), 2),
        0
    );
    wait_until_standby_ready();

    assert_eq!(playback::lumina_playback_skip_to_standby_at_epoch(3), 1);
    assert_eq!(playback::lumina_playback_get_state(), 2);
    let st_same = read_state_json();
    assert_eq!(st_same["state_code"], 2);
    assert_eq!(st_same["current_track_id"], "reg-b");
    assert!(st_same["playback_epoch"].as_u64().unwrap_or(0) >= 3);
    assert_eq!(st_same["play_request_id"], st_same["loaded_request_id"]);

    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(playback::lumina_playback_get_state(), 2);

    // 2. Cross-rate standby skip from Paused (ReopenOntoStandby path: 44.1k -> 48k).
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);

    let p_c = local_spec_payload("reg-c", &wav_48c, 4);
    assert_eq!(
        playback::lumina_playback_prepare_standby_async(p_c.as_ptr(), 4),
        0
    );
    wait_until_standby_ready();

    assert_eq!(playback::lumina_playback_skip_to_standby_at_epoch(5), 1);
    assert_eq!(playback::lumina_playback_get_state(), 2);
    let st_cross = read_state_json();
    assert_eq!(st_cross["state_code"], 2);
    assert_eq!(st_cross["current_track_id"], "reg-c");
    assert!(st_cross["playback_epoch"].as_u64().unwrap_or(0) >= 5);

    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(playback::lumina_playback_get_state(), 2);

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_ffi_seek_at_epoch_updates_epoch_and_rejects_stale_epoch() {
    let _g = regression_lock();
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_reg_seek_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav = tmp_dir.join("seek.wav");
    write_test_wav(&wav, 44_100, 2, 44_100 * 3);

    let p = local_spec_payload("reg-seek", &wav, 1);
    assert_eq!(playback::lumina_playback_play_async(p.as_ptr(), 1), 0);
    wait_until_playing(1);
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);

    assert_eq!(playback::lumina_playback_seek_at_epoch(1_500, 5), 0);
    assert_eq!(playback::lumina_playback_get_position_ms(), 1_500);
    let st = read_state_json();
    assert!(st["epoch"].as_u64().unwrap_or(0) >= 5);
    assert!(st["playback_epoch"].as_u64().unwrap_or(0) >= 5);

    // Stale seek epoch (< 5) must be ignored without overwriting position_ms.
    assert_eq!(playback::lumina_playback_seek_at_epoch(200, 4), 0);
    assert_eq!(playback::lumina_playback_get_position_ms(), 1_500);

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_ffi_pause_during_loading_cancels_pending_and_stays_paused() {
    let _g = regression_lock();
    let _ = lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_srv);
    let srv_handle = std::thread::spawn(move || {
        let mut held = Vec::new();
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                    let mut buf = [0u8; 512];
                    let _ = stream.read(&mut buf);
                    held.push(stream);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let stalled_payload = CString::new(
        serde_json::json!({
            "id": "ytm:stalled-pause-test",
            "title": "Stalled YTM Stream",
            "provider_id": "youtube_music",
            "playback_epoch": 10,
            "duration_ms": 180_000,
            "stream_url": format!("http://{addr}/stalled"),
        })
        .to_string(),
    )
    .unwrap();

    assert_eq!(
        playback::lumina_playback_play_async(stalled_payload.as_ptr(), 10),
        0
    );
    assert_eq!(playback::lumina_playback_get_state(), 5);

    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);

    let st = read_state_json();
    assert_eq!(st["state_code"], 3);
    assert_eq!(st["state_name"], "Paused");
    assert_eq!(st["play_request_id"], st["loaded_request_id"]);
    assert!(st["playback_epoch"].as_u64().unwrap_or(0) >= 10);

    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(playback::lumina_playback_get_state(), 3);

    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
    assert_eq!(lumina_shutdown(), 0);
}
