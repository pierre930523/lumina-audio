use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_contract1_playback_state_json_resume_and_reconnect() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Initial state JSON
    let state_ptr = playback::lumina_playback_get_state_json();
    assert!(!state_ptr.is_null());
    let state_str = unsafe { CStr::from_ptr(state_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(state_ptr) };
    let st: serde_json::Value = serde_json::from_str(&state_str).unwrap();
    assert_eq!(st["state_code"], 1); // Stopped
    assert_eq!(st["state_name"], "Stopped");
    assert_eq!(st["clock_source"], "stream_frames");
    assert_eq!(st["volume"], 1.0);
    assert_eq!(st["is_seeking"], false);
    assert_eq!(st["device_lost"], false);

    // Play demo track
    let track_json = CString::new(r#"{"id": "trk-c1", "title": "Contract Track"}"#).unwrap();
    assert_eq!(playback::lumina_playback_play(track_json.as_ptr()), 0);

    let state_ptr2 = playback::lumina_playback_get_state_json();
    assert!(!state_ptr2.is_null());
    let state_str2 = unsafe { CStr::from_ptr(state_ptr2).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(state_ptr2) };
    let st2: serde_json::Value = serde_json::from_str(&state_str2).unwrap();
    assert_eq!(st2["state_code"], 2); // Playing
    assert_eq!(st2["current_track_id"], "trk-c1");

    // Pause and Resume via lumina_playback_resume()
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);
    assert_eq!(playback::lumina_playback_resume(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 2);

    // Pause and Resume via lumina_playback_play(null)
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3);
    assert_eq!(playback::lumina_playback_play(std::ptr::null()), 0);
    assert_eq!(playback::lumina_playback_get_state(), 2);

    // Seek
    assert_eq!(playback::lumina_playback_seek(10_000), 0);
    assert_eq!(playback::lumina_playback_get_position_ms(), 10_000);

    // Reconnect device
    assert_eq!(playback::lumina_playback_reconnect_device(), 0);

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
}

#[test]
fn test_ffi_contract2_artwork_and_rescan() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_c2_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("library.db");
    let c_db = CString::new(db_path.to_string_lossy().to_string()).unwrap();
    assert_eq!(library::lumina_library_init(c_db.as_ptr()), 0);

    // Write a dummy wav and dummy cover.jpg
    let wav_file = tmp_dir.join("test_art.wav");
    write_test_wav(&wav_file, 44_100, 2, 44_100);
    let cover_file = tmp_dir.join("cover.jpg");
    // Minimal valid JPEG header bytes
    let dummy_jpg = [
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00,
        0x48, 0x00, 0x48, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0A, 0x0C, 0x14, 0x0D, 0x0C, 0x0B, 0x0B,
        0x0C, 0x19, 0x12, 0x13, 0x0F, 0x14, 0x1D, 0x1A, 0x1F, 0x1E, 0x1D, 0x1A, 0x1C, 0x1C, 0x20,
        0x24, 0x2E, 0x27, 0x20, 0x22, 0x2C, 0x23, 0x1C, 0x1C, 0x28, 0x37, 0x29, 0x2C, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1F, 0x27, 0x39, 0x3D, 0x38, 0x32, 0x3C, 0x2E, 0x33, 0x34, 0x32, 0xFF,
        0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xC4, 0x00,
        0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, 0xBF, 0x00, 0xFF, 0xD9,
    ];
    std::fs::write(&cover_file, dummy_jpg).unwrap();

    // Scan dir
    let c_dir = CString::new(tmp_dir.to_string_lossy().to_string()).unwrap();
    let scan_ptr = library::lumina_library_scan_dir(c_dir.as_ptr());
    assert!(!scan_ptr.is_null());
    unsafe { lumina_string_free(scan_ptr) };

    // Query tracks
    let tracks_ptr = library::lumina_library_get_tracks(10);
    assert!(!tracks_ptr.is_null());
    let tracks_str = unsafe { CStr::from_ptr(tracks_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(tracks_ptr) };
    let tracks_val: serde_json::Value = serde_json::from_str(&tracks_str).unwrap();
    assert!(tracks_val.as_array().is_some_and(|arr| !arr.is_empty()));
    let trk0 = &tracks_val[0];
    assert!(trk0.get("bit_depth").is_some());
    assert!(trk0.get("sample_rate_hz").is_some());
    assert!(trk0.get("channels").is_some());
    assert!(trk0.get("codec").is_some());
    assert!(trk0.get("is_dsd").is_some());
    assert!(trk0.get("has_lyrics").is_some());

    // Artwork get
    let target = serde_json::json!({
        "file_path": wav_file.to_string_lossy(),
    })
    .to_string();
    let c_target = CString::new(target).unwrap();
    let art_ptr = library::lumina_artwork_get(c_target.as_ptr(), 256);
    assert!(!art_ptr.is_null());
    let art_str = unsafe { CStr::from_ptr(art_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(art_ptr) };
    let art_val: serde_json::Value = serde_json::from_str(&art_str).unwrap();
    assert!(art_val.get("found").is_some());
    assert!(art_val.get("source_kind").is_some());

    // User cover set and clear
    let manual_cover = tmp_dir.join("manual_cover.png");
    // Minimal 1x1 PNG bytes
    let dummy_png = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(&manual_cover, dummy_png).unwrap();
    let c_manual = CString::new(manual_cover.to_string_lossy().to_string()).unwrap();

    assert_eq!(
        library::lumina_artwork_set_user_cover(c_target.as_ptr(), c_manual.as_ptr()),
        0
    );
    assert_eq!(
        library::lumina_artwork_clear_user_cover(c_target.as_ptr()),
        0
    );

    // Rescan tags
    let rescan_ptr = library::lumina_library_rescan_tags(c_dir.as_ptr(), 0);
    assert!(!rescan_ptr.is_null());
    let rescan_str = unsafe { CStr::from_ptr(rescan_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(rescan_ptr) };
    let rescan_val: serde_json::Value = serde_json::from_str(&rescan_str).unwrap();
    assert!(rescan_val.get("scanned").is_some());

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(tmp_dir);
}

#[test]
fn test_ffi_contract3_lyrics() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_ffi_c3_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("library.db");
    let c_db = CString::new(db_path.to_string_lossy().to_string()).unwrap();
    assert_eq!(library::lumina_library_init(c_db.as_ptr()), 0);

    // Write a dummy audio file and sidecar LRC
    let wav_file = tmp_dir.join("track_lyr.wav");
    write_test_wav(&wav_file, 44_100, 2, 44_100);
    let lrc_file = tmp_dir.join("track_lyr.lrc");
    let lrc_content = "[00:01.00]First line of lyric\n[00:03.50]Second line of lyric\n";
    std::fs::write(&lrc_file, lrc_content).unwrap();

    let target = serde_json::json!({
        "file_path": wav_file.to_string_lossy(),
    })
    .to_string();
    let c_target = CString::new(target).unwrap();

    // Query lyrics -> sidecar_lrc
    let lyr_ptr = lyrics::lumina_lyrics_get(c_target.as_ptr());
    assert!(!lyr_ptr.is_null());
    let lyr_str = unsafe { CStr::from_ptr(lyr_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(lyr_ptr) };
    let lyr_val: serde_json::Value = serde_json::from_str(&lyr_str).unwrap();
    assert_eq!(lyr_val["found"], true);
    assert_eq!(lyr_val["source"], "sidecar_lrc");
    assert_eq!(lyr_val["kind"], "synced");
    assert!(lyr_val["lines"].as_array().is_some_and(|l| l.len() >= 2));

    // User lyrics override
    let user_lrc = tmp_dir.join("user_override.lrc");
    std::fs::write(&user_lrc, "[00:00.50]User lyric override\n").unwrap();
    let c_user_lrc = CString::new(user_lrc.to_string_lossy().to_string()).unwrap();

    assert_eq!(
        lyrics::lumina_lyrics_set_user_file(c_target.as_ptr(), c_user_lrc.as_ptr()),
        0
    );

    let lyr_ptr2 = lyrics::lumina_lyrics_get(c_target.as_ptr());
    assert!(!lyr_ptr2.is_null());
    let lyr_str2 = unsafe { CStr::from_ptr(lyr_ptr2).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(lyr_ptr2) };
    let lyr_val2: serde_json::Value = serde_json::from_str(&lyr_str2).unwrap();
    assert_eq!(lyr_val2["source"], "user_file");

    // Clear override
    assert_eq!(lyrics::lumina_lyrics_clear_user_file(c_target.as_ptr()), 0);

    let lyr_ptr3 = lyrics::lumina_lyrics_get(c_target.as_ptr());
    assert!(!lyr_ptr3.is_null());
    let lyr_str3 = unsafe { CStr::from_ptr(lyr_ptr3).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(lyr_ptr3) };
    let lyr_val3: serde_json::Value = serde_json::from_str(&lyr_str3).unwrap();
    assert_eq!(lyr_val3["source"], "sidecar_lrc");

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(tmp_dir);
}

#[test]
fn test_ffi_playback_get_fast_state_struct_and_parity() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    assert_eq!(
        std::mem::size_of::<playback::LuminaPlaybackFastState>(),
        64,
        "LuminaPlaybackFastState must stay a compact 64-byte #[repr(C)] struct"
    );

    // Null pointer guard
    assert_eq!(
        playback::lumina_playback_get_fast_state(std::ptr::null_mut()),
        error::LUMINA_ERR_NULL_POINTER
    );

    let mut fast = playback::LuminaPlaybackFastState::default();
    assert_eq!(playback::lumina_playback_get_fast_state(&mut fast), 0);
    assert_eq!(fast.status, 1); // Stopped
    assert_eq!(fast.position_ms, 0);
    assert_eq!(fast.device_lost, 0);
    assert_eq!(fast.has_error, 0);
    assert_eq!(fast.is_seeking, 0);

    // Play synthetic track -> fast state matches JSON snapshot
    let track_json = CString::new(r#"{"id": "trk-fast-1", "title": "Fast Poll"}"#).unwrap();
    assert_eq!(playback::lumina_playback_play(track_json.as_ptr()), 0);
    std::thread::sleep(std::time::Duration::from_millis(80));

    assert_eq!(playback::lumina_playback_get_fast_state(&mut fast), 0);
    let json_ptr = playback::lumina_playback_get_state_json();
    let json_str = unsafe { CStr::from_ptr(json_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(json_ptr) };
    let json_val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

    assert_eq!(fast.status, 2); // Playing
    assert_eq!(fast.status as i64, json_val["state_code"].as_i64().unwrap());
    assert!(fast.duration_ms > 0);
    assert!(fast.position_ms > 0);
    assert_eq!(
        fast.playback_epoch,
        json_val["playback_epoch"].as_u64().unwrap()
    );
    assert_eq!(
        fast.swap_generation,
        json_val["swap_generation"].as_u64().unwrap()
    );

    // Seek -> position_ms & seek_epoch match JSON
    assert_eq!(playback::lumina_playback_seek(12_345), 0);
    assert_eq!(playback::lumina_playback_get_fast_state(&mut fast), 0);
    let json_ptr2 = playback::lumina_playback_get_state_json();
    let json_str2 = unsafe { CStr::from_ptr(json_ptr2).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(json_ptr2) };
    let json_val2: serde_json::Value = serde_json::from_str(&json_str2).unwrap();
    assert_eq!(fast.position_ms, 12_345);
    assert_eq!(fast.seek_epoch, json_val2["seek_epoch"].as_u64().unwrap());

    // Pause & Stop transitions
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_fast_state(&mut fast), 0);
    assert_eq!(fast.status, 3);

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(playback::lumina_playback_get_fast_state(&mut fast), 0);
    assert_eq!(fast.status, 1);
    assert_eq!(fast.position_ms, 0);

    assert_eq!(lumina_shutdown(), 0);
}
