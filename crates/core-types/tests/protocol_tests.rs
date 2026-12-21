use core_types::*;

#[test]
fn test_playback_lifecycle_state_discriminants_and_serde() {
    let cases = [
        (
            PlaybackLifecycleState::Uninitialized,
            0,
            "uninitialized",
            "Uninitialized",
        ),
        (PlaybackLifecycleState::Stopped, 1, "stopped", "Stopped"),
        (PlaybackLifecycleState::Playing, 2, "playing", "Playing"),
        (PlaybackLifecycleState::Paused, 3, "paused", "Paused"),
        (PlaybackLifecycleState::Error, 4, "error", "Error"),
        (PlaybackLifecycleState::Loading, 5, "loading", "Loading"),
        (PlaybackLifecycleState::Seeking, 6, "seeking", "Seeking"),
        (
            PlaybackLifecycleState::Buffering,
            7,
            "buffering",
            "Buffering",
        ),
        (PlaybackLifecycleState::Ended, 8, "ended", "Ended"),
    ];
    for (state, code, snake, legacy) in cases {
        assert_eq!(state.as_i32(), code);
        assert_eq!(PlaybackLifecycleState::from_i32(code), state);
        assert_eq!(state.as_snake_str(), snake);
        assert_eq!(state.as_legacy_state_name(), legacy);
        assert_eq!(state.as_str(), legacy);
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, format!("\"{snake}\""));
        let back: PlaybackLifecycleState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, state);
    }
    assert_eq!(
        PlaybackLifecycleState::from_i32(999),
        PlaybackLifecycleState::Error
    );
}

#[test]
fn test_deck_track_metadata_conversions() {
    let deck = DeckTrackMetadata {
        track_id: "trk-42".into(),
        provider_id: "qobuz".into(),
        title: "Time".into(),
        artist: "Pink Floyd".into(),
        album: "The Dark Side of the Moon".into(),
        cover_url: Some("https://cdn.example.com/dsotm.jpg".into()),
        duration_ms: 413_000,
    };
    let meta = TrackMetadata::from(&deck);
    assert_eq!(meta.track_id, "trk-42");
    assert_eq!(meta.provider_id, "qobuz");
    assert_eq!(meta.duration_ms, 413_000);
    let roundtrip = DeckTrackMetadata::from(&meta);
    assert_eq!(roundtrip, deck);
}

#[test]
fn test_audio_device_description_conversion() {
    let desc = AudioDeviceDescription {
        id: "wasapi-excl::dac-1".into(),
        name: "FiiO K9 Pro".into(),
        backend: OutputBackendKind::WindowsWasapiExclusive,
        is_default: true,
        is_exclusive: true,
        supported_sample_rates: vec![44_100, 96_000, 192_000],
        supported_bit_depths: vec![16, 24, 32],
        supports_native_dsd: true,
    };
    let info = AudioDeviceInfo::from(&desc);
    assert_eq!(info.id, desc.id);
    assert_eq!(info.backend, OutputBackendKind::WindowsWasapiExclusive);
    assert!(info.supports_exclusive);
    assert!(info.supports_dsd);
    assert_eq!(info.max_channels, 2);
}

#[test]
fn test_zone_info_backwards_compatible_deserialization() {
    let legacy_json = r#"{
        "id": "zone-local",
        "name": "Local DAC",
        "backend": "windows_wasapi_shared",
        "device_id": null,
        "endpoint_url": null,
        "control_url": null,
        "rendering_url": null,
        "clock_sync_addr": null,
        "group_id": null,
        "exclusive_mode": false,
        "dsp_bypass": false,
        "volume": 0.8,
        "is_active": true,
        "clock_offset_us": 0,
        "rtt_us": 0,
        "drift_ppm": 0.0
    }"#;
    let zone: ZoneInfo = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(zone.id, "zone-local");
    assert!(!zone.is_muted);
    assert_eq!(zone.active_device_id, None);
    assert_eq!(zone.playback_status, None);
}
