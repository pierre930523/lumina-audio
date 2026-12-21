use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_core_version_export() {
    assert_eq!(core_version(), env!("CARGO_PKG_VERSION"));

    let c_ver = lumina_version();
    assert!(!c_ver.is_null());
    let s = unsafe { CStr::from_ptr(c_ver).to_str().unwrap() };
    assert_eq!(s, env!("CARGO_PKG_VERSION"));
}

#[test]
fn test_ffi_lifecycle_and_playback_control() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Initial state is Stopped (1)
    assert_eq!(playback::lumina_playback_get_state(), 1);

    // Set volume
    assert_eq!(playback::lumina_playback_set_volume(0.85), 0);
    assert!((playback::lumina_playback_get_volume() - 0.85).abs() < 1e-4);

    // Play track (synthetic metadata)
    let track_json = CString::new(r#"{"id": "trk-001", "title": "Time"}"#).unwrap();
    assert_eq!(playback::lumina_playback_play(track_json.as_ptr()), 0);
    assert_eq!(playback::lumina_playback_get_state(), 2); // 2 = Playing

    // Seek
    assert_eq!(playback::lumina_playback_seek(45_000), 0);
    assert_eq!(playback::lumina_playback_get_position_ms(), 45_000);

    // Pause
    assert_eq!(playback::lumina_playback_pause(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 3); // 3 = Paused

    // Stop
    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 1); // 1 = Stopped
    assert_eq!(playback::lumina_playback_get_position_ms(), 0);

    // Shutdown
    assert_eq!(lumina_shutdown(), 0);
    assert_eq!(playback::lumina_playback_get_state(), 0); // 0 = Uninit
}

#[test]
fn test_ffi_signal_path_query_and_bypass_toggle() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    lumina_init_headless();

    // With DSP active: quality should be Enhanced (1)
    let q1 = signal_path::lumina_signal_path_get_quality();
    assert_eq!(q1, 1);

    let sp_ptr1 = signal_path::lumina_signal_path_get();
    assert!(!sp_ptr1.is_null());
    let sp_str1 = unsafe { CStr::from_ptr(sp_ptr1).to_str().unwrap() };
    assert!(sp_str1.contains("\"overall_quality\":\"enhanced\""));
    unsafe { lumina_string_free(sp_ptr1) };

    // Toggle DSP Bypass
    assert_eq!(signal_path::lumina_signal_path_toggle_dsp_bypass(), 0);

    // With DSP bypassed: quality should be Lossless (0)
    let q2 = signal_path::lumina_signal_path_get_quality();
    assert_eq!(q2, 0);

    let sp_ptr2 = signal_path::lumina_signal_path_get();
    assert!(!sp_ptr2.is_null());
    let sp_str2 = unsafe { CStr::from_ptr(sp_ptr2).to_str().unwrap() };
    assert!(sp_str2.contains("\"overall_quality\":\"lossless\""));
    assert!(sp_str2.contains("\"dsp_bypassed\":true"));
    unsafe { lumina_string_free(sp_ptr2) };

    // Toggle back
    signal_path::lumina_signal_path_toggle_dsp_bypass();
    lumina_shutdown();
}

#[test]
fn test_ffi_signal_path_inspect() {
    let source = CString::new("Tidal Hi-Fi").unwrap();
    let dev = CString::new("ASIO Driver").unwrap();

    let ptr = signal_path::lumina_signal_path_inspect(
        source.as_ptr(),
        std::ptr::null(),
        1, // bypass = 1 -> lossless
        0, // backend = ASIO
        dev.as_ptr(),
    );

    assert!(!ptr.is_null());
    let json_str = unsafe { CStr::from_ptr(ptr).to_str().unwrap() };
    assert!(json_str.contains("\"overall_quality\":\"lossless\""));
    unsafe { lumina_string_free(ptr) };
}

#[test]
fn test_ffi_library_search() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();

    let q = CString::new("Pink").unwrap();
    let res_ptr = library::lumina_library_search(q.as_ptr(), 10);
    assert!(!res_ptr.is_null());

    let res_str = unsafe { CStr::from_ptr(res_ptr).to_str().unwrap() };
    assert!(res_str.contains("Pink Floyd"));
    assert!(res_str.contains("Time"));
    unsafe { lumina_string_free(res_ptr) };

    // Empty query returns empty array
    let empty_q = CString::new("").unwrap();
    let empty_ptr = library::lumina_library_search(empty_q.as_ptr(), 10);
    let empty_str = unsafe { CStr::from_ptr(empty_ptr).to_str().unwrap() };
    assert_eq!(empty_str, "[]");
    unsafe { lumina_string_free(empty_ptr) };
}

#[test]
fn test_ffi_server_lifecycle() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(server::lumina_server_start(0, 1), 0);
    assert!(server::lumina_server_get_port() > 0);
    assert_eq!(server::lumina_server_stop(), 0);
    assert_eq!(server::lumina_server_get_port(), 0);
}

#[test]
fn test_ffi_error_message_and_panic_catch() {
    error::set_last_error("Test custom error");
    let err_ptr = lumina_last_error_message();
    assert!(!err_ptr.is_null());
    let err_str = unsafe { CStr::from_ptr(err_ptr).to_str().unwrap() };
    assert_eq!(err_str, "Test custom error");
    unsafe { lumina_string_free(err_ptr) };

    // Once taken, next call returns null
    let next_err_ptr = lumina_last_error_message();
    assert!(next_err_ptr.is_null());
}

#[test]
fn test_ffi_real_sqlite_scan_search_and_headless_playback() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root_dir = std::env::temp_dir().join(format!("lumina_ffi_e2e_{ts}"));
    let album_dir = root_dir.join("Miles Davis").join("Kind of Blue");
    std::fs::create_dir_all(&album_dir).unwrap();
    write_test_wav(&album_dir.join("01 - So What.wav"), 48_000, 2, 96_000);
    let db_path = root_dir.join("library.db");

    assert_eq!(lumina_init_headless(), 0);

    let db_cstr = CString::new(db_path.to_string_lossy().as_ref()).unwrap();
    assert_eq!(library::lumina_library_init(db_cstr.as_ptr()), 0);

    let dir_cstr = CString::new(root_dir.to_string_lossy().as_ref()).unwrap();
    let scan_ptr = library::lumina_library_scan_dir(dir_cstr.as_ptr());
    assert!(!scan_ptr.is_null());
    let scan_str = unsafe { CStr::from_ptr(scan_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(scan_ptr) };
    let scan_val: serde_json::Value = serde_json::from_str(&scan_str).unwrap();
    assert_eq!(scan_val["tracks_count"], 1);
    assert_eq!(scan_val["albums_count"], 1);

    let tracks_ptr = library::lumina_library_get_tracks(50);
    assert!(!tracks_ptr.is_null());
    let tracks_str = unsafe { CStr::from_ptr(tracks_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(tracks_ptr) };
    let tracks_val: serde_json::Value = serde_json::from_str(&tracks_str).unwrap();
    assert_eq!(tracks_val.as_array().unwrap().len(), 1);
    assert_eq!(tracks_val[0]["artist"], "Miles Davis");
    assert_eq!(tracks_val[0]["album"], "Kind of Blue");

    let q_cstr = CString::new("Miles").unwrap();
    let search_ptr = library::lumina_library_search(q_cstr.as_ptr(), 20);
    assert!(!search_ptr.is_null());
    let search_str = unsafe { CStr::from_ptr(search_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(search_ptr) };
    let search_val: serde_json::Value = serde_json::from_str(&search_str).unwrap();
    assert_eq!(search_val.as_array().unwrap().len(), 1);

    let play_payload = serde_json::json!({
        "id": tracks_val[0]["id"],
        "file_path": tracks_val[0]["file_path"],
        "source": "Local Library"
    })
    .to_string();
    let play_cstr = CString::new(play_payload).unwrap();
    assert_eq!(playback::lumina_playback_play(play_cstr.as_ptr()), 0);
    assert_eq!(playback::lumina_playback_get_state(), 2);
    assert!(playback::lumina_playback_get_duration_ms() >= 1900);

    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(playback::lumina_playback_get_position_ms() > 0);

    // Signal Path reflects real WAV stream: Enhanced -> Lossless on bypass toggle
    assert_eq!(signal_path::lumina_signal_path_get_quality(), 1);
    assert_eq!(signal_path::lumina_signal_path_toggle_dsp_bypass(), 0);
    assert_eq!(signal_path::lumina_signal_path_get_quality(), 0);

    let sp_ptr = signal_path::lumina_signal_path_get();
    let sp_str = unsafe { CStr::from_ptr(sp_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(sp_ptr) };
    assert!(sp_str.contains("Local Library"));
    assert!(sp_str.contains("\"overall_quality\":\"lossless\""));

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_dir_all(root_dir);
}
