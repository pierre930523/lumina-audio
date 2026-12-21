use super::common::*;
use core_ffi::*;
use std::ffi::{CStr, CString};

#[test]
fn test_ffi_m7c_and_phase4_exports_roundtrip() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // 1. Profiles CRUD & switch
    let p_json = CString::new(r##"{"name":"Audiophile","avatar_color":"#8B5CF6"}"##).unwrap();
    let p_ptr = profiles::lumina_profile_create(p_json.as_ptr());
    assert!(!p_ptr.is_null());
    let p_str = unsafe { CStr::from_ptr(p_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(p_ptr) };
    let created: serde_json::Value = serde_json::from_str(&p_str).unwrap();
    let pid = created["id"].as_str().unwrap().to_string();

    let p2_json = CString::new(r##"{"name":"NightMode","avatar_color":"#10B981"}"##).unwrap();
    let p2_ptr = profiles::lumina_profile_create(p2_json.as_ptr());
    let p2_str = unsafe { CStr::from_ptr(p2_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(p2_ptr) };
    let p2_id = serde_json::from_str::<serde_json::Value>(&p2_str).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let p2_c = CString::new(p2_id.clone()).unwrap();
    assert_eq!(profiles::lumina_profile_switch(p2_c.as_ptr()), 0);
    let act_ptr = profiles::lumina_profile_get_active();
    let act_str = unsafe { CStr::from_ptr(act_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(act_ptr) };
    assert!(act_str.contains(&p2_id));

    let upd_c =
        CString::new(r##"{"name":"NightModeV2","avatar_color":"#10B981","is_default":false}"##)
            .unwrap();
    assert_eq!(
        profiles::lumina_profile_update(p2_c.as_ptr(), upd_c.as_ptr()),
        0
    );
    assert_eq!(profiles::lumina_profile_delete(p2_c.as_ptr()), 0);

    let list_ptr = profiles::lumina_profile_list();
    let list_str = unsafe { CStr::from_ptr(list_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(list_ptr) };
    assert!(list_str.contains(&pid));

    // 2. Audio device listing & selection
    let devs_ptr = playback::lumina_audio_list_devices();
    assert!(!devs_ptr.is_null());
    let devs_str = unsafe { CStr::from_ptr(devs_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(devs_ptr) };
    let devs: Vec<serde_json::Value> = serde_json::from_str(&devs_str).unwrap();
    assert!(!devs.is_empty());
    let dev_id = CString::new(devs[0]["id"].as_str().unwrap()).unwrap();
    assert_eq!(playback::lumina_audio_select_device(dev_id.as_ptr(), 1), 0);

    // 3. DSP Config & AutoEQ import
    let autoeq_c =
        CString::new("Preamp: -4.2 dB\nFilter 1: ON PK Fc 250 Hz Gain 2.5 dB Q 1.2\n").unwrap();
    let bands_ptr = signal_path::lumina_dsp_import_autoeq(autoeq_c.as_ptr());
    assert!(!bands_ptr.is_null());
    let bands_str = unsafe { CStr::from_ptr(bands_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(bands_ptr) };
    assert!(bands_str.contains("250.0"));

    let dsp_ptr = signal_path::lumina_dsp_get_config();
    let dsp_str = unsafe { CStr::from_ptr(dsp_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(dsp_ptr) };
    assert!(dsp_str.contains("250.0"));

    // 4. Library dedup & albums
    let dedup_ptr = library::lumina_library_deduplicate();
    let dedup_str = unsafe { CStr::from_ptr(dedup_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(dedup_ptr) };
    assert!(dedup_str.contains("merged_albums"));

    let albums_ptr = library::lumina_library_get_albums(10);
    assert!(!albums_ptr.is_null());
    unsafe { lumina_string_free(albums_ptr) };

    // 5. Providers & Tidal PKCE
    let pkce_ptr = providers::lumina_provider_tidal_pkce_start();
    assert!(!pkce_ptr.is_null());
    let pkce_str = unsafe { CStr::from_ptr(pkce_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(pkce_ptr) };
    assert!(pkce_str.contains("auth_url"));
    assert!(pkce_str.contains("verifier"));

    // 6. Zones
    let z_ptr = zones::lumina_zone_discover();
    assert!(!z_ptr.is_null());
    let z_str = unsafe { CStr::from_ptr(z_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(z_ptr) };
    assert!(z_str.contains("zone-local"));

    let z_id = CString::new("zone-local").unwrap();
    assert_eq!(zones::lumina_zone_set_volume(z_id.as_ptr(), 0.75), 0);
    let grp_c = CString::new(r#"{"group_id":"grp-1","zone_ids":["zone-local"]}"#).unwrap();
    assert_eq!(zones::lumina_zone_group(grp_c.as_ptr()), 0);
    let sync_ptr = zones::lumina_zone_sync_status(z_id.as_ptr());
    let sync_str = unsafe { CStr::from_ptr(sync_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(sync_ptr) };
    assert!(sync_str.contains("zone-local"));

    assert_eq!(lumina_shutdown(), 0);
}

#[test]
fn test_ffi_demo_track_synth_playback_advances_position() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    let track_json =
        CString::new(r#"{"id":"trk-001","title":"Time","source":"Qobuz Hi-Res"}"#).unwrap();
    assert_eq!(playback::lumina_playback_play(track_json.as_ptr()), 0);
    assert_eq!(playback::lumina_playback_get_state(), 2);
    assert_eq!(playback::lumina_playback_get_duration_ms(), 245_000);

    std::thread::sleep(std::time::Duration::from_millis(120));
    assert!(
        playback::lumina_playback_get_position_ms() > 0,
        "Expected demo track synth playback to advance position_ms"
    );

    let sp_ptr = signal_path::lumina_signal_path_get();
    assert!(!sp_ptr.is_null());
    let sp_str = unsafe { CStr::from_ptr(sp_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(sp_ptr) };
    assert!(sp_str.contains("Qobuz Hi-Res"));
    assert!(!sp_str.contains("FiiO K9 Pro USB ASIO"));

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
}

#[test]
fn test_ffi_non_headless_wasapi_playback_and_zone_default() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init(), 0);

    let devs_ptr = playback::lumina_audio_list_devices();
    assert!(!devs_ptr.is_null());
    let devs_str = unsafe { CStr::from_ptr(devs_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(devs_ptr) };
    let devs: Vec<serde_json::Value> = serde_json::from_str(&devs_str).unwrap();
    let has_real_hw = devs
        .iter()
        .any(|d| d["id"].as_str() != Some("virtual-exclusive-dac"));

    let z_ptr = zones::lumina_zone_list();
    assert!(!z_ptr.is_null());
    let z_str = unsafe { CStr::from_ptr(z_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(z_ptr) };
    let z_list: Vec<serde_json::Value> = serde_json::from_str(&z_str).unwrap();
    let local_zone = z_list
        .iter()
        .find(|z| z["id"].as_str() == Some("zone-local"))
        .expect("zone-local must exist");
    if has_real_hw {
        assert_ne!(
            local_zone["device_id"].as_str(),
            Some("virtual-exclusive-dac"),
            "zone-local must not default to virtual-exclusive-dac when real hardware exists"
        );
    }

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let wav_path = std::env::temp_dir().join(format!("lumina_ffi_wasapi_{ts}.wav"));
    write_test_wav(&wav_path, 48_000, 2, 96_000);

    let play_payload = serde_json::json!({
        "id": "wasapi-wav-1",
        "title": "WASAPI Test",
        "file_path": wav_path.to_string_lossy(),
        "source": "Local Library"
    })
    .to_string();
    let play_cstr = CString::new(play_payload).unwrap();
    assert_eq!(playback::lumina_playback_play(play_cstr.as_ptr()), 0);

    let start = std::time::Instant::now();
    let mut pos = 0;
    while start.elapsed() < std::time::Duration::from_millis(1500) {
        pos = playback::lumina_playback_get_position_ms();
        if pos > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert!(pos > 0, "Playback position should advance within 1.5s");

    let sp_ptr = signal_path::lumina_signal_path_get();
    let sp_str = unsafe { CStr::from_ptr(sp_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(sp_ptr) };
    if has_real_hw {
        assert!(
            !sp_str.contains("Virtual Exclusive DAC"),
            "Non-headless WASAPI playback must not report Virtual Exclusive DAC: {sp_str}"
        );
    }

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_file(wav_path);
}

#[test]
fn test_ffi_invalid_file_path_returns_error_and_last_error() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // Drain any prior error
    let prev = lumina_last_error_message();
    if !prev.is_null() {
        unsafe { lumina_string_free(prev) };
    }

    let bad_json = CString::new(
        r#"{"id":"bad-1","title":"Missing","file_path":"/definitely/missing/audio_12345.wav"}"#,
    )
    .unwrap();
    let rc1 = playback::lumina_playback_play(bad_json.as_ptr());
    assert_eq!(rc1, error::LUMINA_ERR_AUDIO_BACKEND);
    let err1 = lumina_last_error_message();
    assert!(!err1.is_null());
    let err1_str = unsafe { CStr::from_ptr(err1).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(err1) };
    assert!(!err1_str.is_empty());

    let bad_raw = CString::new("/definitely/missing/raw_12345.wav").unwrap();
    let rc2 = playback::lumina_playback_play(bad_raw.as_ptr());
    assert_eq!(rc2, error::LUMINA_ERR_AUDIO_BACKEND);
    let err2 = lumina_last_error_message();
    assert!(!err2.is_null());
    unsafe { lumina_string_free(err2) };

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let corrupt_path = std::env::temp_dir().join(format!("lumina_ffi_corrupt_{ts}.wav"));
    std::fs::write(&corrupt_path, b"NOT_A_VALID_AUDIO_FILE_1234567890").unwrap();
    let corrupt_json = serde_json::json!({
        "id": "bad-corrupt",
        "title": "Corrupt",
        "file_path": corrupt_path.to_string_lossy(),
    })
    .to_string();
    let corrupt_cstr = CString::new(corrupt_json).unwrap();
    let rc3 = playback::lumina_playback_play(corrupt_cstr.as_ptr());
    assert_eq!(rc3, error::LUMINA_ERR_AUDIO_BACKEND);
    let err3 = lumina_last_error_message();
    assert!(!err3.is_null());
    unsafe { lumina_string_free(err3) };

    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_file(corrupt_path);
}

#[test]
fn test_ffi_phase10_strict_mode_output_info_and_device_caps() {
    let _g = FFI_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), 0);

    // 1. Device capabilities JSON
    let caps_ptr = playback::lumina_audio_list_device_capabilities();
    assert!(!caps_ptr.is_null());
    let caps_str = unsafe { CStr::from_ptr(caps_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(caps_ptr) };
    let caps_val: serde_json::Value = serde_json::from_str(&caps_str).unwrap();
    assert!(caps_val.as_array().is_some_and(|a| !a.is_empty()));

    // 2. Write a 48kHz / 16-bit WAV file & enable Strict Bit-Perfect Mode
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let wav_path = std::env::temp_dir().join(format!("lumina_ffi_strict_{ts}.wav"));
    write_test_wav(&wav_path, 48_000, 2, 48_000);

    assert_eq!(playback::lumina_playback_set_volume(0.40), 0);
    assert!((playback::lumina_playback_get_volume() - 0.40).abs() < 1e-4);

    assert_eq!(playback::lumina_audio_set_strict_mode(1), 0);
    // Strict mode forces SW volume to 1.0 and rejects attenuation
    assert!((playback::lumina_playback_get_volume() - 1.0).abs() < 1e-4);
    assert_eq!(playback::lumina_playback_set_volume(0.25), 0);
    assert!((playback::lumina_playback_get_volume() - 1.0).abs() < 1e-4);

    assert_eq!(playback::lumina_audio_set_dsd_mode(2), 0); // DoP

    let payload = serde_json::json!({
        "id": "strict-wav",
        "title": "Strict 48k",
        "file_path": wav_path.to_string_lossy(),
    })
    .to_string();
    let c_payload = CString::new(payload).unwrap();
    assert_eq!(playback::lumina_playback_play(c_payload.as_ptr()), 0);

    std::thread::sleep(std::time::Duration::from_millis(120));
    let info_ptr = playback::lumina_audio_get_output_info();
    assert!(!info_ptr.is_null());
    let info_str = unsafe { CStr::from_ptr(info_ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(info_ptr) };
    let info_val: serde_json::Value = serde_json::from_str(&info_str).unwrap();
    assert_eq!(info_val["output"]["strict_mode"], serde_json::json!(true));
    assert_eq!(
        info_val["verification"]["sample_hash_match"],
        serde_json::json!(true)
    );
    assert_eq!(
        info_val["verification"]["status"],
        serde_json::json!("PCM UNMODIFIED")
    );

    // Exit Strict Mode -> restores previous SW volume (0.25)
    assert_eq!(playback::lumina_audio_set_strict_mode(0), 0);
    assert!((playback::lumina_playback_get_volume() - 0.25).abs() < 1e-4);

    assert_eq!(playback::lumina_playback_stop(), 0);
    assert_eq!(lumina_shutdown(), 0);
    let _ = std::fs::remove_file(wav_path);
}
