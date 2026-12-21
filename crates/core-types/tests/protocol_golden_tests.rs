use core_types::{
    AudioDeviceInfo, LuminaError, LuminaErrorCode, OutputBackendKind, PlaybackCommand,
    PlaybackLifecycleState, PlaybackState, ProtocolSnapshot, QueueState, RepeatMode, WsServerEvent,
    ZoneInfo,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct ProtocolGoldenFixture {
    audio_device_info: AudioDeviceInfo,
    zone_info: ZoneInfo,
    lumina_error: LuminaError,
    playback_state: PlaybackState,
    queue_state: QueueState,
    playback_commands: Vec<PlaybackCommand>,
    protocol_snapshot: ProtocolSnapshot,
    ws_server_events: Vec<WsServerEvent>,
}

#[test]
fn test_protocol_golden_fixture_deserializes_and_roundtrips() {
    let raw = include_str!("protocol_golden.json");
    let fixture: ProtocolGoldenFixture =
        serde_json::from_str(raw).expect("deserialize protocol_golden.json");

    // 1. AudioDeviceInfo
    assert_eq!(fixture.audio_device_info.id, "wasapi-excl::usb-dac-01");
    assert_eq!(
        fixture.audio_device_info.backend,
        OutputBackendKind::WindowsWasapiExclusive
    );
    assert!(fixture.audio_device_info.supports_exclusive);
    assert!(fixture.audio_device_info.supports_dsd);
    assert!(fixture.audio_device_info.supports_dop);
    let dev_rt: AudioDeviceInfo =
        serde_json::from_str(&serde_json::to_string(&fixture.audio_device_info).unwrap()).unwrap();
    assert_eq!(dev_rt, fixture.audio_device_info);

    // 2. ZoneInfo
    assert_eq!(fixture.zone_info.id, "zone-local");
    assert_eq!(
        fixture.zone_info.active_device_id.as_deref(),
        Some("wasapi-excl::usb-dac-01")
    );
    assert_eq!(
        fixture.zone_info.playback_status,
        Some(PlaybackLifecycleState::Playing)
    );
    let zone_rt: ZoneInfo =
        serde_json::from_str(&serde_json::to_string(&fixture.zone_info).unwrap()).unwrap();
    assert_eq!(zone_rt, fixture.zone_info);

    // 3. LuminaError
    assert_eq!(
        fixture.lumina_error.code,
        LuminaErrorCode::StreamAuthRequired
    );
    assert_eq!(fixture.lumina_error.http_status, Some(401));
    assert_eq!(fixture.lumina_error.provider.as_deref(), Some("qobuz"));
    assert!(!fixture.lumina_error.retryable);
    let err_rt: LuminaError =
        serde_json::from_str(&serde_json::to_string(&fixture.lumina_error).unwrap()).unwrap();
    assert_eq!(err_rt, fixture.lumina_error);

    // 4. PlaybackState
    assert_eq!(
        fixture.playback_state.status,
        PlaybackLifecycleState::Playing
    );
    assert_eq!(fixture.playback_state.state_code, 2);
    assert_eq!(fixture.playback_state.state_name, "Playing");
    assert_eq!(fixture.playback_state.repeat_mode, RepeatMode::All);
    assert!(fixture.playback_state.shuffle);
    assert_eq!(fixture.playback_state.position_ms, 42_500);
    assert_eq!(fixture.playback_state.timestamp_ms, 1_732_610_000_123);
    assert_eq!(
        fixture.playback_state.track.as_ref().unwrap().track_id,
        "trk-qobuz-9901"
    );
    let state_rt: PlaybackState =
        serde_json::from_str(&serde_json::to_string(&fixture.playback_state).unwrap()).unwrap();
    assert_eq!(state_rt, fixture.playback_state);

    // 5. QueueState
    assert_eq!(fixture.queue_state.items.len(), 2);
    assert_eq!(fixture.queue_state.current_index, Some(0));
    assert_eq!(fixture.queue_state.queue_epoch, 5);
    assert!(fixture.queue_state.items[1].is_user_queued);
    assert!(
        fixture.queue_state.items[1]
            .track
            .audio_quality
            .as_ref()
            .unwrap()
            .is_dsd
    );
    let queue_rt: QueueState =
        serde_json::from_str(&serde_json::to_string(&fixture.queue_state).unwrap()).unwrap();
    assert_eq!(queue_rt, fixture.queue_state);

    // 6. All 19 PlaybackCommand variants
    assert_eq!(fixture.playback_commands.len(), 19);
    for cmd in &fixture.playback_commands {
        let json = serde_json::to_string(cmd).unwrap();
        let back: PlaybackCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, cmd);
    }

    // 7. ProtocolSnapshot
    assert_eq!(fixture.protocol_snapshot.sequence, 42);
    assert!(fixture.protocol_snapshot.signal_path.is_some());
    assert_eq!(fixture.protocol_snapshot.devices.len(), 1);
    assert_eq!(fixture.protocol_snapshot.zones.len(), 1);
    let snap_rt: ProtocolSnapshot =
        serde_json::from_str(&serde_json::to_string(&fixture.protocol_snapshot).unwrap()).unwrap();
    assert_eq!(snap_rt, fixture.protocol_snapshot);

    // 8. All 7 WsServerEvent variants
    assert_eq!(fixture.ws_server_events.len(), 7);
    for ev in &fixture.ws_server_events {
        let json = serde_json::to_string(ev).unwrap();
        let back: WsServerEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(&back, ev);
    }
}

#[test]
fn test_all_lumina_error_codes_roundtrip() {
    let all_codes = [
        LuminaErrorCode::DeviceOpenFailed,
        LuminaErrorCode::ExclusiveModeConflict,
        LuminaErrorCode::DeviceNotFound,
        LuminaErrorCode::DeviceLost,
        LuminaErrorCode::StreamResolveTimeout,
        LuminaErrorCode::StreamAuthRequired,
        LuminaErrorCode::NetworkDisconnected,
        LuminaErrorCode::HttpError,
        LuminaErrorCode::DecodeFailed,
        LuminaErrorCode::UnsupportedFormat,
        LuminaErrorCode::InvalidCommand,
        LuminaErrorCode::InvalidState,
        LuminaErrorCode::NotInitialized,
        LuminaErrorCode::DatabaseError,
        LuminaErrorCode::Internal,
    ];
    for code in all_codes {
        let json = serde_json::to_string(&code).unwrap();
        assert_eq!(json, format!("\"{}\"", code.as_str()));
        let back: LuminaErrorCode = serde_json::from_str(&json).unwrap();
        assert_eq!(back, code);
    }
}
