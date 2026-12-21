use super::{
    AudioPlayer, PlaybackLifecycleState, make_synth_stream, wait_for_standby_ready,
    write_test_wav_16bit,
};
use core_types::{DeckId, DeckState, DeckTrackMetadata, StreamKey, StreamSourceSpec};
use std::time::{Duration, Instant};

#[test]
fn test_dual_deck_state_transitions_and_external_backend_skip() {
    let player = AudioPlayer::new_headless();
    assert_eq!(player.active_deck(), DeckId::DeckA);
    assert_eq!(player.standby_deck(), DeckId::DeckB);
    assert_eq!(player.deck_state(DeckId::DeckA), DeckState::Idle);
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::Idle);

    player
        .play_stream(
            make_synth_stream("dd-trk-1", "Track 1", 4_000, 48_000, 2),
            "Synth A",
        )
        .expect("play synth A");
    assert_eq!(player.active_deck(), DeckId::DeckA);
    assert_eq!(player.deck_state(DeckId::DeckA), DeckState::Playing);
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::Idle);

    // ExternalBackend (Apple Music) must skip Native pre-decoding cleanly
    let apple_spec = StreamSourceSpec::ExternalBackend {
        key: StreamKey::new("apple_music", "am-100", "aac_256"),
        provider_id: "apple_music".to_string(),
        track_uri: "applemusic://track/am-100".to_string(),
        external_web_url: None,
        preview_url: None,
        notice: None,
    };
    player
        .prepare_standby_spec(apple_spec.clone())
        .expect("external backend prepare standby is no-op");
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::Idle);
    assert!(!player.skip_to_standby().expect("skip_to_standby when idle"));

    // Prepare real Standby track (2-3s pre-decode + Condvar parking)
    player
        .prepare_standby(
            make_synth_stream("dd-trk-2", "Track 2", 4_000, 48_000, 2),
            "Synth B",
        )
        .expect("prepare standby B");
    assert!(
        wait_for_standby_ready(&player, Duration::from_secs(2)),
        "Standby deck did not reach StandbyReady"
    );
    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckA);
    assert_eq!(status.deck_a_state, DeckState::Playing);
    assert_eq!(status.deck_b_state, DeckState::StandbyReady);
    assert!(
        status.standby_buffered_ms >= 2_000,
        "expected >= 2000ms prebuffered, got {}",
        status.standby_buffered_ms
    );
    player.shutdown();
}

#[test]
fn test_dual_deck_same_rate_single_callback_gapless_transition() {
    let player = AudioPlayer::new_headless();

    player
        .play_stream(
            make_synth_stream("gap-1", "Gapless Track 1", 600, 48_000, 2),
            "Gapless 1",
        )
        .expect("play gapless 1");
    player
        .prepare_standby(
            make_synth_stream("gap-2", "Gapless Track 2", 3_000, 48_000, 2),
            "Gapless 2",
        )
        .expect("prepare standby gapless 2");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));

    let deadline = Instant::now() + Duration::from_secs(3);
    while player.active_deck() != DeckId::DeckB && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckB);
    assert_eq!(status.deck_b_state, DeckState::Playing);
    assert_eq!(status.deck_a_state, DeckState::Idle);
    assert!(
        status.gapless_transitions >= 1,
        "expected gapless_transitions >= 1, got {}",
        status.gapless_transitions
    );
    assert_eq!(
        player.format_reinit_count(),
        0,
        "same-rate gapless transition must splice in single RT callback without device reinit"
    );
    let deadline_meta = Instant::now() + Duration::from_millis(500);
    while player
        .active_meta()
        .map(|m| m.source_label != "Gapless 2")
        .unwrap_or(true)
        && Instant::now() < deadline_meta
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.active_meta().unwrap().source_label, "Gapless 2");
    player.shutdown();
}

#[test]
fn test_dual_deck_cross_rate_eof_draining_and_reopen_onto_standby() {
    let player = AudioPlayer::new_headless();

    player
        .play_stream(
            make_synth_stream("xr-48k", "Track 48k", 600, 48_000, 2),
            "Track 48k",
        )
        .expect("play 48k");
    player
        .prepare_standby(
            make_synth_stream("xr-96k", "Track 96k", 3_000, 96_000, 2),
            "Track 96k",
        )
        .expect("prepare standby 96k");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));

    let deadline = Instant::now() + Duration::from_secs(3);
    while player.active_deck() != DeckId::DeckB && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckB);
    assert_eq!(status.deck_b_state, DeckState::Playing);
    assert_eq!(status.deck_a_state, DeckState::Idle);
    assert!(status.gapless_transitions >= 1);
    assert!(
        player.format_reinit_count() >= 1,
        "cross-rate 48k -> 96k must reopen output bound to Standby ring buffer"
    );
    assert_eq!(player.active_meta().unwrap().format.sample_rate_hz, 96_000);
    player.shutdown();
}

#[test]
fn test_dual_deck_zero_latency_manual_skip_and_ping_pong() {
    let player = AudioPlayer::new_headless();
    player
        .play_stream(
            make_synth_stream("skip-1", "Skip Track 1", 5_000, 48_000, 2),
            "Skip 1",
        )
        .expect("play skip 1");
    player
        .prepare_standby(
            make_synth_stream("skip-2", "Skip Track 2", 5_000, 48_000, 2),
            "Skip 2",
        )
        .expect("prepare skip 2");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));

    let switched = player.skip_to_standby().expect("skip_to_standby 1->2");
    assert!(switched, "expected fast zero-latency switch to Deck B");
    let st1 = player.dual_deck_status();
    assert_eq!(st1.active_deck, DeckId::DeckB);
    assert_eq!(st1.deck_b_state, DeckState::Playing);
    assert_eq!(st1.manual_zero_latency_switches, 1);
    assert_eq!(player.active_meta().unwrap().source_label, "Skip 2");

    // Ping-pong back from Deck B -> Deck A
    player
        .prepare_standby(
            make_synth_stream("skip-3", "Skip Track 3", 5_000, 48_000, 2),
            "Skip 3",
        )
        .expect("prepare skip 3 on Deck A");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));
    assert_eq!(player.standby_deck(), DeckId::DeckA);

    let switched_back = player.skip_to_standby().expect("skip_to_standby 2->3");
    assert!(
        switched_back,
        "expected fast zero-latency switch back to Deck A"
    );
    let st2 = player.dual_deck_status();
    assert_eq!(st2.active_deck, DeckId::DeckA);
    assert_eq!(st2.deck_a_state, DeckState::Playing);
    assert_eq!(st2.manual_zero_latency_switches, 2);
    assert_eq!(player.active_meta().unwrap().source_label, "Skip 3");
    player.shutdown();
}

#[test]
fn test_dual_deck_format_mismatch_recovery_and_auto_predecode() {
    let dir = std::env::temp_dir().join(format!("lumina_dual_deck_test_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let wav_a = dir.join("mismatch_a.wav");
    let wav_b = dir.join("mismatch_b.wav");
    write_test_wav_16bit(&wav_a, 48_000, 3_500, 440.0);
    write_test_wav_16bit(&wav_b, 48_000, 3_500, 880.0);

    let key = StreamKey::new("youtube", "yt-mismatch-1", "opus_160");
    let spec_a = StreamSourceSpec::LocalFile {
        key: key.clone(),
        path: wav_a.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };
    let spec_b = StreamSourceSpec::LocalFile {
        key: key.clone(),
        path: wav_b.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };

    let player = AudioPlayer::new_headless();
    let cancel = tokio_util::sync::CancellationToken::new();
    player
        .play_source_spec_with_label(spec_a, "Cached Head Track", 1, cancel)
        .expect("play spec_a");
    std::thread::sleep(Duration::from_millis(80));

    player
        .trigger_format_mismatch_recovery(key.clone(), spec_b)
        .expect("trigger format mismatch recovery");

    let deadline = Instant::now() + Duration::from_secs(3);
    while player.dual_deck_status().format_mismatch_recoveries < 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }

    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckB);
    assert_eq!(status.deck_b_state, DeckState::Playing);
    assert!(
        status.format_mismatch_recoveries >= 1,
        "expected format_mismatch_recoveries >= 1, got {}",
        status.format_mismatch_recoveries
    );
    assert!(
        player.position_ms() >= 750,
        "expected playback clock aligned to >= 750ms after +800ms mismatch crossfade, got {}ms",
        player.position_ms()
    );

    // Verify auto-predecode trigger when remaining duration <= 20s
    let next_key = StreamKey::new("youtube", "yt-auto-next", "opus_160");
    let next_spec = StreamSourceSpec::LocalFile {
        key: next_key.clone(),
        path: wav_a.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };
    player.queue_next_spec(next_spec, Some("Auto Queued Next".to_string()));
    assert!(
        wait_for_standby_ready(&player, Duration::from_secs(2)),
        "Queued next spec with remaining duration <= 20s should auto-predecode onto Standby"
    );
    assert_eq!(player.dual_deck_status().deck_a_key, Some(next_key));

    player.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_hardware_non_dual_feeder_eof_promotes_standby_and_bumps_swap_generation() {
    let player = AudioPlayer::new_headless();
    let meta_a = DeckTrackMetadata {
        track_id: "hw-a".to_string(),
        provider_id: "local".to_string(),
        title: "HW Track A".to_string(),
        artist: "Artist A".to_string(),
        album: "Album A".to_string(),
        cover_url: Some("https://cdn.example.com/hw-a.jpg".to_string()),
        duration_ms: 4_000,
    };
    let meta_b = DeckTrackMetadata {
        track_id: "hw-b".to_string(),
        provider_id: "qobuz".to_string(),
        title: "HW Track B".to_string(),
        artist: "Artist B".to_string(),
        album: "Album B".to_string(),
        cover_url: Some("https://cdn.example.com/hw-b.jpg".to_string()),
        duration_ms: 3_000,
    };

    player
        .play_stream_with_metadata(
            make_synth_stream("hw-a", "HW Track A", 4_000, 48_000, 2),
            "HW A",
            Some(meta_a),
        )
        .expect("play hw-a");
    player
        .prepare_standby_with_metadata(
            make_synth_stream("hw-b", "HW Track B", 3_000, 48_000, 2),
            "HW B",
            Some(meta_b),
        )
        .expect("prepare standby hw-b");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));
    assert_eq!(player.swap_generation(), 0);

    // Simulate hardware WASAPI Exclusive / ASIO profile (uses_dual_feeder = false) reaching EOF
    if let Ok(mut pg) = player.inner.dual_deck.active_profile.write()
        && let Some(ref mut prof) = *pg
    {
        prof.uses_dual_feeder = false;
    }
    player.inner.state_code.store(
        PlaybackLifecycleState::Ended as i32,
        std::sync::atomic::Ordering::SeqCst,
    );
    player.inner.dual_deck.unpark_relay();

    let deadline = Instant::now() + Duration::from_secs(3);
    while (player.swap_generation() < 1 || player.active_deck() != DeckId::DeckB)
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(15));
    }

    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckB);
    assert_eq!(status.deck_b_state, DeckState::Playing);
    assert_eq!(status.swap_generation, 1);
    let active_tm = status
        .active_track
        .expect("active_track populated after hardware EOF promotion");
    assert_eq!(active_tm.track_id, "hw-b");
    assert_eq!(active_tm.provider_id, "qobuz");
    assert_eq!(active_tm.title, "HW Track B");
    assert_eq!(
        active_tm.cover_url.as_deref(),
        Some("https://cdn.example.com/hw-b.jpg")
    );
    player.shutdown();
}
