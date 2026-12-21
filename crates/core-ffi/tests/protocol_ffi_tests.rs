use core_ffi::error::{
    LUMINA_ERR_AUDIO_BACKEND, LUMINA_ERR_GENERAL, LUMINA_ERR_NOT_INITIALIZED,
    LUMINA_ERR_NULL_POINTER, LUMINA_OK,
};
use core_ffi::{
    lumina_audio_list_devices, lumina_init_headless, lumina_last_error_json,
    lumina_playback_dispatch_command, lumina_playback_get_state_json,
    lumina_protocol_snapshot_json, lumina_queue_get_state_json, lumina_shutdown,
    lumina_string_free, zones,
};
use core_types::{
    AudioDeviceDescription, AudioDeviceInfo, LuminaError, LuminaErrorCode, PlaybackCommand,
    PlaybackLifecycleState, PlaybackState, ProtocolSnapshot, QueueState, RepeatMode, TrackMetadata,
    ZoneInfo,
};
use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Mutex, OnceLock};

fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn take_c_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap().to_string() };
    unsafe { lumina_string_free(ptr) };
    Some(s)
}

fn dispatch(cmd: &PlaybackCommand) -> i32 {
    let raw = serde_json::to_string(cmd).unwrap();
    let cstr = CString::new(raw).unwrap();
    lumina_playback_dispatch_command(cstr.as_ptr())
}

fn sample_track(id: &str, title: &str) -> TrackMetadata {
    TrackMetadata {
        track_id: id.to_string(),
        provider_id: "local".to_string(),
        title: title.to_string(),
        artist: "Pink Floyd".to_string(),
        album: "The Dark Side of the Moon".to_string(),
        duration_ms: 180_000,
        ..Default::default()
    }
}

#[test]
fn test_protocol_dispatch_command_queue_snapshot_and_state_backwards_compat() {
    let _g = test_lock();
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), LUMINA_OK);

    // 1. LoadQueue with auto_play=true
    let t1 = sample_track("trk-q1", "Breathe");
    let t2 = sample_track("trk-q2", "Time");
    let t3 = sample_track("trk-q3", "Money");
    assert_eq!(
        dispatch(&PlaybackCommand::LoadQueue {
            items: vec![t1.clone(), t2.clone()],
            start_index: 0,
            auto_play: true,
        }),
        LUMINA_OK
    );

    // Verify QueueState JSON
    let queue_json = take_c_string(lumina_queue_get_state_json()).expect("queue json");
    let q: QueueState = serde_json::from_str(&queue_json).expect("parse QueueState");
    assert_eq!(q.items.len(), 2);
    assert_eq!(q.current_index, Some(0));
    assert_eq!(q.items[0].track.track_id, "trk-q1");
    assert!(q.queue_epoch >= 1);

    // 2. Enqueue play_next + Reorder + Remove
    assert_eq!(
        dispatch(&PlaybackCommand::Enqueue {
            items: vec![t3.clone()],
            play_next: true,
        }),
        LUMINA_OK
    );
    let q: QueueState =
        serde_json::from_str(&take_c_string(lumina_queue_get_state_json()).unwrap()).unwrap();
    assert_eq!(q.items.len(), 3);
    assert_eq!(q.items[1].track.track_id, "trk-q3");
    assert!(q.items[1].is_user_queued);

    assert_eq!(
        dispatch(&PlaybackCommand::ReorderQueue {
            from_index: 2,
            to_index: 1,
        }),
        LUMINA_OK
    );
    let q: QueueState =
        serde_json::from_str(&take_c_string(lumina_queue_get_state_json()).unwrap()).unwrap();
    assert_eq!(q.items[1].track.track_id, "trk-q2");
    assert_eq!(q.items[2].track.track_id, "trk-q3");

    assert_eq!(
        dispatch(&PlaybackCommand::RemoveQueueItem { index: 2 }),
        LUMINA_OK
    );
    let q: QueueState =
        serde_json::from_str(&take_c_string(lumina_queue_get_state_json()).unwrap()).unwrap();
    assert_eq!(q.items.len(), 2);

    // 3. Repeat, Shuffle, Volume, Mute, Pause, Resume, Seek, Next, Previous
    assert_eq!(
        dispatch(&PlaybackCommand::SetRepeatMode {
            mode: RepeatMode::All,
        }),
        LUMINA_OK
    );
    assert_eq!(
        dispatch(&PlaybackCommand::SetShuffle { enabled: true }),
        LUMINA_OK
    );
    assert_eq!(
        dispatch(&PlaybackCommand::SetVolume { volume: 0.65 }),
        LUMINA_OK
    );
    assert_eq!(
        dispatch(&PlaybackCommand::SetMute { muted: true }),
        LUMINA_OK
    );
    assert_eq!(dispatch(&PlaybackCommand::Pause), LUMINA_OK);

    // Verify lumina_playback_get_state_json parses BOTH as canonical PlaybackState AND keeps legacy keys
    let raw_state = take_c_string(lumina_playback_get_state_json()).expect("state json");
    let canonical: PlaybackState =
        serde_json::from_str(&raw_state).expect("parse canonical PlaybackState");
    assert_eq!(canonical.status, PlaybackLifecycleState::Paused);
    assert_eq!(canonical.state_code, 3);
    assert_eq!(canonical.state_name, "Paused");
    assert_eq!(canonical.repeat_mode, RepeatMode::All);
    assert!(canonical.shuffle);
    assert!(canonical.is_muted);
    assert!(canonical.timestamp_ms > 0);
    assert_eq!(canonical.active_zone_id.as_deref(), Some("zone-local"));
    assert_eq!(canonical.track_id.as_deref(), Some("trk-q1"));
    assert_eq!(canonical.current_track_id.as_deref(), Some("trk-q1"));

    let legacy_val: serde_json::Value = serde_json::from_str(&raw_state).unwrap();
    for key in [
        "state_code",
        "state_name",
        "position_ms",
        "duration_ms",
        "epoch",
        "playback_epoch",
        "playbackEpoch",
        "swap_generation",
        "swapGeneration",
        "active_deck",
        "activeDeck",
        "deck_a_state",
        "deckAState",
        "current_track",
        "last_error",
    ] {
        assert!(
            legacy_val.get(key).is_some(),
            "Legacy key '{key}' missing from lumina_playback_get_state_json: {raw_state}"
        );
    }

    // Unmute restores volume, Resume + Next moves to trk-q2
    assert_eq!(
        dispatch(&PlaybackCommand::SetMute { muted: false }),
        LUMINA_OK
    );
    assert_eq!(dispatch(&PlaybackCommand::Resume), LUMINA_OK);
    assert_eq!(dispatch(&PlaybackCommand::Next), LUMINA_OK);

    // 4. ProtocolSnapshot JSON
    let snap_raw = take_c_string(lumina_protocol_snapshot_json()).expect("snapshot json");
    let snap: ProtocolSnapshot =
        serde_json::from_str(&snap_raw).expect("parse canonical ProtocolSnapshot");
    assert_eq!(snap.playback.status, PlaybackLifecycleState::Playing);
    assert_eq!(snap.queue.current_index, Some(1));
    assert_eq!(snap.playback.current_track_id.as_deref(), Some("trk-q2"));
    assert!(snap.signal_path.is_some());
    assert!(!snap.devices.is_empty());
    assert!(!snap.zones.is_empty());
    assert!(snap.server_time_ms > 0);
    assert!(snap.sequence > 0);

    // 5. Device list & Zone list backwards compat + canonical types
    let devs_raw = take_c_string(lumina_audio_list_devices()).expect("devices json");
    let desc_list: Vec<AudioDeviceDescription> =
        serde_json::from_str(&devs_raw).expect("parse legacy AudioDeviceDescription");
    let info_list: Vec<AudioDeviceInfo> =
        serde_json::from_str(&devs_raw).expect("parse canonical AudioDeviceInfo");
    assert_eq!(desc_list.len(), info_list.len());
    assert!(!info_list.is_empty());

    let zones_raw = take_c_string(zones::lumina_zone_list()).expect("zones json");
    let zone_list: Vec<ZoneInfo> = serde_json::from_str(&zones_raw).expect("parse ZoneInfo");
    let local_zone = zone_list
        .iter()
        .find(|z| z.id == "zone-local")
        .expect("zone-local present");
    assert_eq!(
        local_zone.playback_status,
        Some(PlaybackLifecycleState::Playing)
    );

    // 6. ClearQueue & Stop
    assert_eq!(dispatch(&PlaybackCommand::ClearQueue), LUMINA_OK);
    let q: QueueState =
        serde_json::from_str(&take_c_string(lumina_queue_get_state_json()).unwrap()).unwrap();
    assert!(q.items.is_empty());
    assert_eq!(q.current_index, None);

    assert_eq!(dispatch(&PlaybackCommand::Stop), LUMINA_OK);
    lumina_shutdown();
}

#[test]
fn test_structured_last_error_json_for_invalid_commands_and_missing_devices() {
    let _g = test_lock();
    lumina_shutdown();

    // 1. Null command pointer -> InvalidCommand
    assert_eq!(
        lumina_playback_dispatch_command(std::ptr::null()),
        LUMINA_ERR_NULL_POINTER
    );
    let err1: LuminaError =
        serde_json::from_str(&take_c_string(lumina_last_error_json()).expect("err1")).unwrap();
    assert_eq!(err1.code, LuminaErrorCode::InvalidCommand);
    assert!(lumina_last_error_json().is_null());

    // 2. Dispatch while uninitialized -> NotInitialized
    assert_eq!(
        dispatch(&PlaybackCommand::Pause),
        LUMINA_ERR_NOT_INITIALIZED
    );
    let err2: LuminaError =
        serde_json::from_str(&take_c_string(lumina_last_error_json()).expect("err2")).unwrap();
    assert_eq!(err2.code, LuminaErrorCode::NotInitialized);
    assert!(lumina_last_error_json().is_null());

    // 3. Init headless, test malformed JSON, invalid queue index, missing zone & device
    assert_eq!(lumina_init_headless(), LUMINA_OK);

    let bad_json = CString::new("{not valid json").unwrap();
    assert_eq!(
        lumina_playback_dispatch_command(bad_json.as_ptr()),
        LUMINA_ERR_GENERAL
    );
    let err3: LuminaError =
        serde_json::from_str(&take_c_string(lumina_last_error_json()).expect("err3")).unwrap();
    assert_eq!(err3.code, LuminaErrorCode::InvalidCommand);

    assert_eq!(
        dispatch(&PlaybackCommand::SetActiveZone {
            zone_id: "non-existent-zone".into(),
        }),
        LUMINA_ERR_AUDIO_BACKEND
    );
    let err4: LuminaError =
        serde_json::from_str(&take_c_string(lumina_last_error_json()).expect("err4")).unwrap();
    assert_eq!(err4.code, LuminaErrorCode::DeviceNotFound);

    assert_eq!(
        dispatch(&PlaybackCommand::SetOutputDevice {
            device_id: "missing-dac-999".into(),
            backend: None,
        }),
        LUMINA_ERR_AUDIO_BACKEND
    );
    let err5: LuminaError =
        serde_json::from_str(&take_c_string(lumina_last_error_json()).expect("err5")).unwrap();
    assert_eq!(err5.code, LuminaErrorCode::DeviceNotFound);

    lumina_shutdown();
}

#[test]
fn test_clear_upcoming_queue_preserves_playing_track_and_history() {
    let _g = test_lock();
    lumina_shutdown();
    assert_eq!(lumina_init_headless(), LUMINA_OK);

    let t1 = sample_track("trk-u1", "Track 1");
    let t2 = sample_track("trk-u2", "Track 2");
    let t3 = sample_track("trk-u3", "Track 3");
    let t4 = sample_track("trk-u4", "Track 4");
    let t5 = sample_track("trk-u5", "Track 5");

    assert_eq!(
        dispatch(&PlaybackCommand::LoadQueue {
            items: vec![t1, t2, t3],
            start_index: 0,
            auto_play: true,
        }),
        LUMINA_OK
    );
    assert_eq!(dispatch(&PlaybackCommand::Next), LUMINA_OK);
    assert_eq!(
        dispatch(&PlaybackCommand::Enqueue {
            items: vec![t4, t5],
            play_next: false,
        }),
        LUMINA_OK
    );

    let before_snap: ProtocolSnapshot =
        serde_json::from_str(&take_c_string(lumina_protocol_snapshot_json()).expect("before snap"))
            .unwrap();
    assert_eq!(before_snap.playback.status, PlaybackLifecycleState::Playing);
    assert_eq!(
        before_snap.playback.current_track_id.as_deref(),
        Some("trk-u2")
    );
    assert_eq!(before_snap.queue.current_index, Some(1));
    assert_eq!(before_snap.queue.items.len(), 5);

    assert_eq!(dispatch(&PlaybackCommand::ClearUpcomingQueue), LUMINA_OK);

    let after_snap: ProtocolSnapshot =
        serde_json::from_str(&take_c_string(lumina_protocol_snapshot_json()).expect("after snap"))
            .unwrap();
    assert_eq!(after_snap.playback.status, PlaybackLifecycleState::Playing);
    assert_eq!(
        after_snap.playback.current_track_id.as_deref(),
        Some("trk-u2")
    );
    assert_eq!(after_snap.queue.current_index, Some(1));
    assert_eq!(after_snap.queue.items.len(), 2);
    assert_eq!(after_snap.queue.items[0].track.track_id, "trk-u1");
    assert_eq!(after_snap.queue.items[1].track.track_id, "trk-u2");

    // Enqueue with play_next: true places new track directly after current_index
    let t_next = sample_track("trk-next", "Next Track");
    assert_eq!(
        dispatch(&PlaybackCommand::Enqueue {
            items: vec![t_next],
            play_next: true,
        }),
        LUMINA_OK
    );
    let q_enq: QueueState = serde_json::from_str(
        &take_c_string(lumina_queue_get_state_json()).expect("queue after enqueue"),
    )
    .unwrap();
    assert_eq!(q_enq.items.len(), 3);
    assert_eq!(q_enq.items[2].track.track_id, "trk-next");

    assert_eq!(dispatch(&PlaybackCommand::ClearUpcomingQueue), LUMINA_OK);
    let q_final: QueueState = serde_json::from_str(
        &take_c_string(lumina_queue_get_state_json()).expect("queue after second clear"),
    )
    .unwrap();
    assert_eq!(q_final.items.len(), 2);
    assert_eq!(q_final.current_index, Some(1));

    assert_eq!(dispatch(&PlaybackCommand::Stop), LUMINA_OK);
    lumina_shutdown();
}
