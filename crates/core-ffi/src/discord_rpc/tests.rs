use std::collections::VecDeque;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::format::{
    BuiltPresence, DEFAULT_LARGE_IMAGE_KEY, DEFAULT_PAUSED_IMAGE_KEY, DISCORD_TEXT_MAX_UTF16,
    DiscordPresenceUpdateInput, DiscordRpcConfigInput, build_presence, is_public_https_url,
    sanitize_discord_text, truncate_utf16, utf16_len,
};
use super::worker::{
    DiscordIpcTransport, DiscordRpcWorker, DiscordWorkerTiming, compute_reconnect_backoff,
};
use super::{
    lumina_discord_rpc_set_config, lumina_discord_rpc_shutdown, lumina_discord_rpc_update,
};

#[test]
fn utf16_truncation_and_min_length_guard() {
    // ASCII > 128 UTF-16 units
    let long_ascii = "A".repeat(160);
    let trimmed = sanitize_discord_text(&long_ascii, DISCORD_TEXT_MAX_UTF16).unwrap();
    assert_eq!(utf16_len(&trimmed), 128);
    assert!(trimmed.ends_with('…'));

    // Surrogate-pair emoji (2 UTF-16 code units per char): boundary at 128 must never split.
    let long_emoji = "🎵".repeat(70); // 140 UTF-16 units
    let clipped_emoji = truncate_utf16(&long_emoji, 128);
    // 63 emojis = 126 units + '…' (1 unit) = 127 units <= 128
    assert_eq!(utf16_len(&clipped_emoji), 127);
    assert!(clipped_emoji.ends_with('…'));

    // Mixed CJK + emoji
    let long_cjk = "東京夜景".repeat(40); // 160 units
    let clipped_cjk = sanitize_discord_text(&long_cjk, DISCORD_TEXT_MAX_UTF16).unwrap();
    assert_eq!(utf16_len(&clipped_cjk), 128);

    // 1 UTF-16 code-unit input gets padded to 2; single 2-unit emoji is left as-is.
    let single_ascii = sanitize_discord_text("A", DISCORD_TEXT_MAX_UTF16).unwrap();
    assert_eq!(utf16_len(&single_ascii), 2);
    let single_cjk = sanitize_discord_text("愛", DISCORD_TEXT_MAX_UTF16).unwrap();
    assert_eq!(utf16_len(&single_cjk), 2);
    let single_emoji = sanitize_discord_text("🎵", DISCORD_TEXT_MAX_UTF16).unwrap();
    assert_eq!(utf16_len(&single_emoji), 2);
    assert!(sanitize_discord_text("   ", DISCORD_TEXT_MAX_UTF16).is_none());
}

#[test]
fn public_https_url_validation() {
    assert!(is_public_https_url(
        "https://e-cdns-images.dzcdn.net/cover.jpg"
    ));
    assert!(!is_public_https_url("http://example.com/cover.jpg"));
    assert!(!is_public_https_url("file:///C:/Music/cover.jpg"));
    assert!(!is_public_https_url(r"C:\Music\cover.jpg"));
    assert!(!is_public_https_url("https://localhost/cover.jpg"));
    assert!(!is_public_https_url("https://nas.local/cover.jpg"));
    assert!(!is_public_https_url("https://127.0.0.1/cover.jpg"));
    assert!(!is_public_https_url("https://192.168.1.50/cover.jpg"));
    let oversized = format!("https://cdn.example.com/{}.jpg", "a".repeat(250));
    assert!(!is_public_https_url(&oversized));
}

#[test]
fn build_presence_handles_playing_paused_stopped_and_platform_toggle() {
    let base = DiscordPresenceUpdateInput {
        status: "playing".to_string(),
        title: "Innerbloom".to_string(),
        artist: "RÜFÜS DU SOL".to_string(),
        album: "Bloom".to_string(),
        cover_url: Some("file:///C:/Music/cover.jpg".to_string()),
        provider_id: Some("local".to_string()),
        provider_name: Some("Local Library".to_string()),
        uri: Some(r"\\nas\music\bloom\01.flac".to_string()),
        position_ms: 45_000,
        duration_ms: 578_000,
        captured_at_unix_ms: Some(1_700_000_100_000),
    };

    // Playing with resolved public cover & platform shown:
    let built = build_presence(
        &base,
        Some("https://cdn.example.com/bloom.jpg"),
        true,
        1_700_000_200_000,
    )
    .expect("playing presence");
    assert_eq!(built.details, "Innerbloom");
    assert_eq!(built.state, "RÜFÜS DU SOL · Local Library");
    assert_eq!(built.large_image, "https://cdn.example.com/bloom.jpg");
    assert_eq!(built.large_text, "Bloom");
    assert_eq!(built.small_image.as_deref(), Some(DEFAULT_LARGE_IMAGE_KEY));
    assert_eq!(built.start_timestamp_ms, Some(1_700_000_055_000));
    assert_eq!(built.end_timestamp_ms, Some(1_700_000_633_000));

    let json = serde_json::to_value(built.to_activity()).expect("serialize activity");
    assert_eq!(json["type"], 2);
    assert_eq!(json["status_display_type"], 2);
    assert_eq!(json["timestamps"]["start"], 1_700_000_055_000i64);
    assert_eq!(json["timestamps"]["end"], 1_700_000_633_000i64);

    // Fallback to default large image key + hide platform source:
    let no_cover = build_presence(&base, None, false, 1_700_000_200_000).unwrap();
    assert_eq!(no_cover.large_image, DEFAULT_LARGE_IMAGE_KEY);
    assert_eq!(no_cover.state, "RÜFÜS DU SOL");
    assert!(no_cover.small_image.is_none());

    // Paused clears timestamps and shows paused badge:
    let mut paused_in = base.clone();
    paused_in.status = "paused".to_string();
    let paused = build_presence(&paused_in, None, true, 1_700_000_200_000).unwrap();
    assert!(paused.start_timestamp_ms.is_none());
    assert!(paused.end_timestamp_ms.is_none());
    assert_eq!(
        paused.small_image.as_deref(),
        Some(DEFAULT_PAUSED_IMAGE_KEY)
    );
    assert!(paused.state.contains("Paused"));

    let paused_json = serde_json::to_value(paused.to_activity()).expect("serialize paused");
    assert!(paused_json.get("timestamps").is_none());

    // Stopped clears presence:
    let mut stopped_in = base;
    stopped_in.status = "stopped".to_string();
    assert!(build_presence(&stopped_in, None, true, 1_700_000_200_000).is_none());
}

#[derive(Default)]
struct MockTransportLog {
    connect_attempts: AtomicUsize,
    set_calls: Mutex<Vec<BuiltPresence>>,
    clear_count: AtomicUsize,
    disconnect_count: AtomicUsize,
    fail_connect: AtomicBool,
    connect_outcomes: Mutex<VecDeque<Result<(), String>>>,
}

struct MockDiscordTransport {
    log: Arc<MockTransportLog>,
    connected: bool,
}

impl DiscordIpcTransport for MockDiscordTransport {
    fn connect(&mut self) -> Result<(), String> {
        self.log.connect_attempts.fetch_add(1, Ordering::SeqCst);
        if let Some(next) = self.log.connect_outcomes.lock().unwrap().pop_front() {
            next?;
        } else if self.log.fail_connect.load(Ordering::SeqCst) {
            return Err("mock ipc offline".to_string());
        }
        self.connected = true;
        Ok(())
    }

    fn set_activity(&mut self, presence: &BuiltPresence) -> Result<(), String> {
        if !self.connected {
            return Err("not connected".to_string());
        }
        self.log.set_calls.lock().unwrap().push(presence.clone());
        Ok(())
    }

    fn clear_activity(&mut self) -> Result<(), String> {
        self.log.clear_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn disconnect(&mut self) {
        if self.connected {
            self.connected = false;
            self.log.disconnect_count.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[test]
fn worker_debounces_resolves_local_cover_and_recovers_with_backoff() {
    assert_eq!(
        compute_reconnect_backoff(0, Duration::from_secs(2), Duration::from_secs(60)),
        Duration::from_secs(2)
    );
    assert_eq!(
        compute_reconnect_backoff(3, Duration::from_secs(2), Duration::from_secs(60)),
        Duration::from_secs(16)
    );
    assert_eq!(
        compute_reconnect_backoff(10, Duration::from_secs(2), Duration::from_secs(60)),
        Duration::from_secs(60)
    );

    let log = Arc::new(MockTransportLog::default());
    log.connect_outcomes.lock().unwrap().extend([
        Err("offline 1".into()),
        Err("offline 2".into()),
        Ok(()),
    ]);

    let resolver_calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls_c = Arc::clone(&resolver_calls);

    let log_factory = Arc::clone(&log);
    let mut worker = DiscordRpcWorker::spawn(
        DiscordRpcConfigInput::default(),
        "test-client".to_string(),
        DiscordWorkerTiming {
            debounce: Duration::from_millis(35),
            backoff_base: Duration::from_millis(20),
            backoff_max: Duration::from_millis(50),
        },
        Box::new(move |_| {
            Box::new(MockDiscordTransport {
                log: Arc::clone(&log_factory),
                connected: false,
            })
        }),
        Box::new(move |_artist, _album, _title| {
            resolver_calls_c.fetch_add(1, Ordering::SeqCst);
            Some("https://cdn.example.com/resolved.jpg".to_string())
        }),
    );

    // Rapid burst of updates coalesces to final local track after debounce.
    for i in 1..=3 {
        worker.update(DiscordPresenceUpdateInput {
            status: "playing".to_string(),
            title: format!("Track {i}"),
            artist: "Local Artist".to_string(),
            album: "Local Album".to_string(),
            provider_id: Some("local".to_string()),
            duration_ms: 180_000,
            ..Default::default()
        });
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while log.set_calls.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }

    {
        let sets = log.set_calls.lock().unwrap();
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].details, "Track 3");
        assert_eq!(sets[0].large_image, "https://cdn.example.com/resolved.jpg");
    }
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
    assert!(log.connect_attempts.load(Ordering::SeqCst) >= 3);

    // Streaming track with public https cover skips resolver.
    worker.update(DiscordPresenceUpdateInput {
        status: "playing".to_string(),
        title: "Stream Track".to_string(),
        artist: "Qobuz Artist".to_string(),
        album: "Hi-Res Album".to_string(),
        cover_url: Some("https://static.qobuz.com/images/cover.jpg".to_string()),
        provider_id: Some("qobuz".to_string()),
        duration_ms: 200_000,
        ..Default::default()
    });
    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    while log.set_calls.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline2 {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        log.set_calls.lock().unwrap()[1].large_image,
        "https://static.qobuz.com/images/cover.jpg"
    );

    // Disabling RPC clears activity and disconnects cleanly.
    worker.set_config(
        DiscordRpcConfigInput {
            enabled: false,
            show_platform_source: true,
            client_id: None,
        },
        "test-client".to_string(),
    );
    let deadline3 = std::time::Instant::now() + Duration::from_secs(2);
    while log.clear_count.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline3 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(log.clear_count.load(Ordering::SeqCst) >= 1);
    assert!(log.disconnect_count.load(Ordering::SeqCst) >= 1);

    worker.shutdown();
}

#[test]
fn ffi_discord_exports_reject_null_and_invalid_json_safely() {
    assert_ne!(lumina_discord_rpc_set_config(std::ptr::null()), 0);
    assert_ne!(lumina_discord_rpc_update(std::ptr::null()), 0);

    let bad = CString::new("{not json").unwrap();
    assert_ne!(lumina_discord_rpc_set_config(bad.as_ptr()), 0);
    assert_ne!(lumina_discord_rpc_update(bad.as_ptr()), 0);

    let disabled = CString::new(r#"{"enabled":false,"show_platform_source":true}"#).unwrap();
    assert_eq!(lumina_discord_rpc_set_config(disabled.as_ptr()), 0);
    assert_eq!(lumina_discord_rpc_shutdown(), 0);
}
