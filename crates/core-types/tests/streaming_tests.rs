use core_types::*;
use std::collections::{BTreeMap, HashSet};

#[test]
fn test_stream_key_equality_and_hashing() {
    let k1 = StreamKey::new("qobuz", "12345", "hi_res_192");
    let k2 = StreamKey::new("qobuz", "12345", "hi_res_192");
    let k3 = StreamKey::new("qobuz", "12345", "lossless");
    let k4 = StreamKey::new("tidal", "12345", "hi_res_192");

    assert_eq!(k1, k2);
    assert_ne!(k1, k3);
    assert_ne!(k1, k4);
    assert_eq!(k1.to_string(), "qobuz:12345:hi_res_192");

    let mut set = HashSet::new();
    set.insert(k1.clone());
    assert!(set.contains(&k2));
    assert!(!set.contains(&k3));
    assert!(!set.contains(&k4));
}

#[test]
fn test_stream_provider_capabilities_presets() {
    assert_eq!(
        StreamProviderCapabilities::youtube_music(),
        StreamProviderCapabilities {
            supports_l1_url_cache: true,
            supports_l2_head_cache: true,
            requires_range_chunking: true,
            needs_network_epoch_reset: true,
            default_l1_safety_margin_sec: 1800,
        }
    );
    assert_eq!(
        StreamProviderCapabilities::qobuz(),
        StreamProviderCapabilities {
            supports_l1_url_cache: true,
            supports_l2_head_cache: true,
            requires_range_chunking: true,
            needs_network_epoch_reset: false,
            default_l1_safety_margin_sec: 60,
        }
    );
    assert_eq!(
        StreamProviderCapabilities::tidal(),
        StreamProviderCapabilities {
            supports_l1_url_cache: true,
            supports_l2_head_cache: true,
            requires_range_chunking: true,
            needs_network_epoch_reset: false,
            default_l1_safety_margin_sec: 60,
        }
    );
    assert_eq!(
        StreamProviderCapabilities::deezer(),
        StreamProviderCapabilities {
            supports_l1_url_cache: true,
            supports_l2_head_cache: true,
            requires_range_chunking: true,
            needs_network_epoch_reset: false,
            default_l1_safety_margin_sec: 120,
        }
    );
    assert_eq!(
        StreamProviderCapabilities::apple_music(),
        StreamProviderCapabilities::default()
    );
    assert_eq!(
        StreamProviderCapabilities::local(),
        StreamProviderCapabilities::default()
    );

    let caps_json = serde_json::to_string(&StreamProviderCapabilities::youtube_music()).unwrap();
    let caps_back: StreamProviderCapabilities = serde_json::from_str(&caps_json).unwrap();
    assert_eq!(caps_back, StreamProviderCapabilities::youtube_music());
}

#[test]
fn test_stream_source_spec_all_variants_serde_roundtrip() {
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), "Bearer tok".to_string());

    let direct = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "99", "27"),
        url: "https://cdn.example.com/99.flac".to_string(),
        headers: headers.clone(),
        content_length: Some(42_000_000),
        bitrate_bps: Some(4_608_000),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
        expire_at: Some(1_760_000_000),
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let direct_val = serde_json::to_value(&direct).unwrap();
    assert_eq!(direct_val["kind"], "direct_range");
    assert!(direct_val.get("init_range_end").is_none());
    assert!(direct_val.get("loudness").is_none());
    assert!(direct_val.get("album_loudness").is_none());
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(direct_val).unwrap(),
        direct
    );

    let direct_with_ranges = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "dQw4w9WgXcQ", "default"),
        url: "https://rr1.googlevideo.com/videoplayback?itag=251".to_string(),
        headers: BTreeMap::new(),
        content_length: Some(4_194_304),
        bitrate_bps: Some(160_000),
        mime_type: Some("audio/webm; codecs=\"opus\"".to_string()),
        hint_extension: Some("webm".to_string()),
        expire_at: Some(1_760_000_000),
        init_range_end: Some(740),
        index_range_start: Some(741),
        index_range_end: Some(1105),
        loudness: None,
        album_loudness: None,
    };
    let ranged_val = serde_json::to_value(&direct_with_ranges).unwrap();
    assert_eq!(ranged_val["init_range_end"], 740);
    assert_eq!(ranged_val["index_range_start"], 741);
    assert_eq!(ranged_val["index_range_end"], 1105);
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(ranged_val).unwrap(),
        direct_with_ranges
    );

    let segmented = StreamSourceSpec::SegmentedManifest {
        key: StreamKey::new("tidal", "123", "HI_RES_LOSSLESS"),
        manifest_url_or_xml: "<MPD/>".to_string(),
        format: ManifestFormat::Dash,
        headers: headers.clone(),
        bitrate_bps: Some(3_200_000),
        mime_type: Some("application/dash+xml".to_string()),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };
    let seg_val = serde_json::to_value(&segmented).unwrap();
    assert_eq!(seg_val["kind"], "segmented_manifest");
    assert_eq!(seg_val["format"], "dash");
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(seg_val).unwrap(),
        segmented
    );

    let hls: ManifestFormat = serde_json::from_str(r#""hls""#).unwrap();
    assert_eq!(hls, ManifestFormat::Hls);

    let encrypted = StreamSourceSpec::EncryptedRange {
        key: StreamKey::new("deezer", "554433", "FLAC"),
        url: "https://e-cdns-proxy.dzcdn.net/stream".to_string(),
        headers,
        content_length: Some(30_000_000),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
        cipher: StreamCipher::DeezerBlowfish {
            track_id: "554433".to_string(),
            block_size: DEFAULT_DEEZER_BLOCK_SIZE,
            stride: DEFAULT_DEEZER_STRIDE,
        },
        expire_at: Some(1_760_001_000),
        loudness: None,
        album_loudness: None,
    };
    let enc_val = serde_json::to_value(&encrypted).unwrap();
    assert_eq!(enc_val["kind"], "encrypted_range");
    assert_eq!(enc_val["cipher"]["kind"], "deezer_blowfish");
    assert_eq!(enc_val["cipher"]["block_size"], 2048);
    assert_eq!(enc_val["cipher"]["stride"], 3);
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(enc_val).unwrap(),
        encrypted
    );

    let minimal_cipher_json = r#"{
        "kind": "encrypted_range",
        "key": { "provider_id": "deezer", "track_id": "777", "quality_key": "MP3_320" },
        "url": "https://cdn.dzcdn.net/777",
        "cipher": { "kind": "deezer_blowfish", "track_id": "777" }
    }"#;
    let minimal_enc: StreamSourceSpec = serde_json::from_str(minimal_cipher_json).unwrap();
    match minimal_enc {
        StreamSourceSpec::EncryptedRange {
            cipher, headers, ..
        } => {
            assert!(headers.is_empty());
            assert_eq!(
                cipher,
                StreamCipher::DeezerBlowfish {
                    track_id: "777".to_string(),
                    block_size: 2048,
                    stride: 3,
                }
            );
        }
        other => panic!("expected EncryptedRange, got {other:?}"),
    }

    let local = StreamSourceSpec::LocalFile {
        key: StreamKey::new("local", "C:/Music/01.flac", "native"),
        path: "C:/Music/01.flac".to_string(),
        loudness: None,
        album_loudness: None,
    };
    let local_val = serde_json::to_value(&local).unwrap();
    assert_eq!(local_val["kind"], "local_file");
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(local_val).unwrap(),
        local
    );

    let external = StreamSourceSpec::ExternalBackend {
        key: StreamKey::new("apple_music", "1440857781", "lossless"),
        provider_id: "apple_music".to_string(),
        track_uri: "apple:1440857781".to_string(),
        external_web_url: Some("https://music.apple.com/us/song/1440857781".to_string()),
        preview_url: Some("https://audio-ssl.itunes.apple.com/preview.m4a".to_string()),
        notice: Some("FairPlay external playback".to_string()),
    };
    let ext_val = serde_json::to_value(&external).unwrap();
    assert_eq!(ext_val["kind"], "external_backend");
    assert_eq!(
        serde_json::from_value::<StreamSourceSpec>(ext_val).unwrap(),
        external
    );
    assert_eq!(
        external.key(),
        &StreamKey::new("apple_music", "1440857781", "lossless")
    );
    assert_eq!(external.loudness(), None);
    assert_eq!(external.album_loudness(), None);
}

#[test]
fn test_normalized_loudness_helpers_and_sanitization() {
    assert_eq!(NormalizedLoudness::TARGET_LUFS, -14.0);

    assert_eq!(
        NormalizedLoudness::new(-40.0, 0.95),
        NormalizedLoudness {
            gain_db: -24.0,
            peak: 0.95
        }
    );
    assert_eq!(
        NormalizedLoudness::new(25.0, 1.02),
        NormalizedLoudness {
            gain_db: 6.0,
            peak: 1.02
        }
    );
    let deser_capped: NormalizedLoudness =
        serde_json::from_str(r#"{"gain_db":18.5,"peak":-2.0}"#).unwrap();
    assert_eq!(
        deser_capped,
        NormalizedLoudness {
            gain_db: 6.0,
            peak: 1.0
        }
    );
    let deser_floor: NormalizedLoudness = serde_json::from_str(r#"{"gain_db":-48.0}"#).unwrap();
    assert_eq!(
        deser_floor,
        NormalizedLoudness {
            gain_db: -24.0,
            peak: 1.0
        }
    );
    assert_eq!(
        NormalizedLoudness::new(f32::NAN, 0.0),
        NormalizedLoudness {
            gain_db: 0.0,
            peak: 1.0
        }
    );
    assert_eq!(
        NormalizedLoudness::new(f32::INFINITY, -0.5),
        NormalizedLoudness {
            gain_db: 0.0,
            peak: 1.0
        }
    );
    assert_eq!(
        NormalizedLoudness::new(-3.0, f32::NAN),
        NormalizedLoudness {
            gain_db: -3.0,
            peak: 1.0
        }
    );

    assert_eq!(
        NormalizedLoudness::from_ytm_loudness_db(3.5),
        NormalizedLoudness {
            gain_db: -3.5,
            peak: 1.0
        }
    );
    assert_eq!(
        NormalizedLoudness::from_ytm_loudness_db(-2.25),
        NormalizedLoudness {
            gain_db: 2.25,
            peak: 1.0
        }
    );

    assert_eq!(
        NormalizedLoudness::from_replay_gain(-7.5, Some(0.988)),
        NormalizedLoudness {
            gain_db: -3.5,
            peak: 0.988
        }
    );
    assert_eq!(
        NormalizedLoudness::from_replay_gain(-6.0, None),
        NormalizedLoudness {
            gain_db: -2.0,
            peak: 1.0
        }
    );

    let dz = NormalizedLoudness::from_deezer_gain(-4.2);
    assert!((dz.gain_db - (-3.2)).abs() < 1e-5);
    assert_eq!(dz.peak, 1.0);

    assert_eq!(
        NormalizedLoudness::from_r128_q78(-2304),
        NormalizedLoudness {
            gain_db: 0.0,
            peak: 1.0
        }
    );
    assert_eq!(
        NormalizedLoudness::from_r128_q78(-3072),
        NormalizedLoudness {
            gain_db: -3.0,
            peak: 1.0
        }
    );
}

#[test]
fn test_stream_source_spec_loudness_serde_and_backward_compat() {
    let track_loudness = NormalizedLoudness::from_replay_gain(-8.0, Some(0.95));
    let album_loudness = NormalizedLoudness::from_replay_gain(-6.5, Some(0.99));

    let spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("local", "/music/track.flac", "native"),
        path: "/music/track.flac".to_string(),
        loudness: Some(track_loudness),
        album_loudness: Some(album_loudness),
    };
    assert_eq!(spec.loudness(), Some(track_loudness));
    assert_eq!(spec.album_loudness(), Some(album_loudness));
    let val = serde_json::to_value(&spec).unwrap();
    assert_eq!(val["loudness"]["gain_db"], -4.0);
    assert!((val["loudness"]["peak"].as_f64().unwrap() - 0.95).abs() < 1e-6);
    assert_eq!(val["album_loudness"]["gain_db"], -2.5);
    let decoded: StreamSourceSpec = serde_json::from_value(val).unwrap();
    assert_eq!(decoded, spec);

    let legacy_payloads = [
        r#"{"kind":"direct_range","key":{"provider_id":"qobuz","track_id":"1","quality_key":"27"},"url":"https://cdn.example.com/1.flac"}"#,
        r#"{"kind":"segmented_manifest","key":{"provider_id":"tidal","track_id":"2","quality_key":"HI_RES"},"manifest_url_or_xml":"<MPD/>","format":"dash"}"#,
        r#"{"kind":"encrypted_range","key":{"provider_id":"deezer","track_id":"3","quality_key":"FLAC"},"url":"https://cdn.dzcdn.net/3","cipher":{"kind":"deezer_blowfish","track_id":"3"}}"#,
        r#"{"kind":"local_file","key":{"provider_id":"local","track_id":"4","quality_key":"native"},"path":"C:/Music/4.flac"}"#,
    ];
    for raw in legacy_payloads {
        let parsed: StreamSourceSpec = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.loudness(), None);
        assert_eq!(parsed.album_loudness(), None);
        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert!(reserialized.get("loudness").is_none());
        assert!(reserialized.get("album_loudness").is_none());
    }
}

#[test]
fn test_stream_provider_capabilities_for_provider() {
    assert_eq!(
        StreamProviderCapabilities::for_provider("youtube_music"),
        StreamProviderCapabilities::youtube_music()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider("ytm"),
        StreamProviderCapabilities::youtube_music()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider(" YTM "),
        StreamProviderCapabilities::youtube_music()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider("qobuz"),
        StreamProviderCapabilities::qobuz()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider("tidal"),
        StreamProviderCapabilities::tidal()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider("Deezer"),
        StreamProviderCapabilities::deezer()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider("apple_music"),
        StreamProviderCapabilities::apple_music()
    );
    assert!(!StreamProviderCapabilities::for_provider("apple_music").supports_l2_head_cache);
    assert_eq!(
        StreamProviderCapabilities::for_provider("local"),
        StreamProviderCapabilities::local()
    );
    assert!(!StreamProviderCapabilities::for_provider("local").supports_l2_head_cache);
    assert_eq!(
        StreamProviderCapabilities::for_provider("spotify"),
        StreamProviderCapabilities::default()
    );
    assert_eq!(
        StreamProviderCapabilities::for_provider(""),
        StreamProviderCapabilities::default()
    );
}

#[test]
fn test_deck_id_state_and_snapshot_roundtrip() {
    assert_eq!(DeckId::DeckA.other(), DeckId::DeckB);
    assert_eq!(DeckId::DeckB.other(), DeckId::DeckA);
    assert_eq!(DeckId::DeckA.index(), 0);
    assert_eq!(DeckId::DeckB.index(), 1);
    assert_eq!(DeckId::from_index(0), DeckId::DeckA);
    assert_eq!(DeckId::from_index(1), DeckId::DeckB);
    assert_eq!(DeckId::from_index(255), DeckId::DeckA);
    assert_eq!(DeckId::DeckA.as_str(), "deck_a");
    assert_eq!(DeckId::DeckB.as_str(), "deck_b");
    assert_eq!(
        serde_json::to_string(&DeckId::DeckA).unwrap(),
        r#""deck_a""#
    );
    assert_eq!(
        serde_json::to_string(&DeckId::DeckB).unwrap(),
        r#""deck_b""#
    );
    assert_eq!(
        serde_json::from_str::<DeckId>(r#""deck_b""#).unwrap(),
        DeckId::DeckB
    );

    let expected_states = [
        (0u8, DeckState::Idle, "IDLE"),
        (1, DeckState::Resolving, "RESOLVING"),
        (2, DeckState::Prebuffering, "PREBUFFERING"),
        (3, DeckState::StandbyReady, "STANDBY_READY"),
        (4, DeckState::Playing, "PLAYING"),
        (5, DeckState::Seeking, "SEEKING"),
        (6, DeckState::Recovering403, "RECOVERING_403"),
        (7, DeckState::Draining, "DRAINING"),
    ];
    for (raw, state, label) in expected_states {
        assert_eq!(DeckState::from_u8(raw), state);
        assert_eq!(state as u8, raw);
        assert_eq!(state.as_str(), label);
        assert_eq!(state.to_string(), label);
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(json, format!(r#""{label}""#));
        assert_eq!(serde_json::from_str::<DeckState>(&json).unwrap(), state);
    }
    assert_eq!(DeckState::from_u8(8), DeckState::Idle);
    assert_eq!(DeckState::from_u8(255), DeckState::Idle);
    assert_eq!(
        serde_json::from_str::<DeckState>(r#""RECOVERING403""#).unwrap(),
        DeckState::Recovering403
    );

    let track_meta = DeckTrackMetadata {
        track_id: "200".to_string(),
        provider_id: "qobuz".to_string(),
        title: "Track 200".to_string(),
        artist: "Artist B".to_string(),
        album: "Album B".to_string(),
        cover_url: Some("https://cdn.example.com/200.jpg".to_string()),
        duration_ms: 215_000,
    };
    let snapshot = DualDeckStatusSnapshot {
        active_deck: DeckId::DeckB,
        deck_a_state: DeckState::StandbyReady,
        deck_b_state: DeckState::Playing,
        deck_a_key: Some(StreamKey::new("tidal", "100", "HI_RES")),
        deck_b_key: Some(StreamKey::new("qobuz", "200", "27")),
        standby_buffered_ms: 2_850,
        gapless_transitions: 4,
        manual_zero_latency_switches: 2,
        format_mismatch_recoveries: 1,
        swap_generation: 3,
        playback_epoch: 7,
        active_track: Some(track_meta),
    };
    let snap_json = serde_json::to_string(&snapshot).unwrap();
    let snap_back: DualDeckStatusSnapshot = serde_json::from_str(&snap_json).unwrap();
    assert_eq!(snap_back, snapshot);

    let legacy_snap_json = r#"{
        "active_deck": "deck_a",
        "deck_a_state": "PLAYING",
        "deck_b_state": "IDLE",
        "deck_a_key": null,
        "deck_b_key": null,
        "standby_buffered_ms": 0,
        "gapless_transitions": 0,
        "manual_zero_latency_switches": 0,
        "format_mismatch_recoveries": 0
    }"#;
    let legacy_back: DualDeckStatusSnapshot = serde_json::from_str(legacy_snap_json).unwrap();
    assert_eq!(legacy_back.swap_generation, 0);
    assert_eq!(legacy_back.playback_epoch, 0);
    assert_eq!(legacy_back.active_track, None);
}

#[test]
fn test_l2_cache_kind_and_compute_l2_target_bytes() {
    assert_eq!(L2CacheKind::DirectHead.as_str(), "direct_head");
    assert_eq!(L2CacheKind::DashInitSegs.as_str(), "dash_init_segs");
    assert_eq!(
        L2CacheKind::parse("direct_head"),
        Some(L2CacheKind::DirectHead)
    );
    assert_eq!(
        L2CacheKind::parse(" DASH_INIT_SEGS "),
        Some(L2CacheKind::DashInitSegs)
    );
    assert_eq!(L2CacheKind::parse("unknown"), None);
    assert_eq!(
        serde_json::to_string(&L2CacheKind::DashInitSegs).unwrap(),
        r#""dash_init_segs""#
    );

    assert_eq!(
        compute_l2_target_bytes("youtube_music", Some(128_000), None, false),
        L2_MIN_TARGET_BYTES
    );
    assert_eq!(
        compute_l2_target_bytes("ytm", Some(160_000), Some(3_500_000), false),
        524_288
    );
    assert_eq!(
        compute_l2_target_bytes("qobuz", None, None, false),
        L2_MIN_TARGET_BYTES
    );

    assert_eq!(
        compute_l2_target_bytes("qobuz", Some(1_411_200), Some(30_000_000), false),
        1_411_200
    );

    assert_eq!(
        compute_l2_target_bytes("tidal", Some(4_608_000), Some(120_000_000), false),
        L2_MAX_TARGET_BYTES
    );

    let dz_lossy = compute_l2_target_bytes("deezer", Some(320_000), Some(8_000_000), false);
    assert_eq!(dz_lossy, 86 * L2_DEEZER_STRIPE_ALIGNMENT);
    assert_eq!(dz_lossy % L2_DEEZER_STRIPE_ALIGNMENT, 0);

    let dz_cd = compute_l2_target_bytes("deezer", Some(1_411_200), Some(30_000_000), false);
    assert_eq!(dz_cd, 230 * L2_DEEZER_STRIPE_ALIGNMENT);
    assert_eq!(dz_cd % L2_DEEZER_STRIPE_ALIGNMENT, 0);

    let dz_hires = compute_l2_target_bytes("qobuz", Some(4_608_000), Some(90_000_000), true);
    assert_eq!(dz_hires, 682 * L2_DEEZER_STRIPE_ALIGNMENT);
    assert_eq!(dz_hires % L2_DEEZER_STRIPE_ALIGNMENT, 0);
    assert!(dz_hires <= L2_MAX_TARGET_BYTES);

    assert_eq!(
        compute_l2_target_bytes("qobuz", Some(1_411_200), Some(200_000), false),
        200_000
    );
    assert_eq!(
        compute_l2_target_bytes("deezer", Some(320_000), Some(123_456), false),
        123_456
    );
}

#[test]
fn test_stream_source_spec_headers_and_http_headers_alias() {
    let json_alias = r#"{
        "kind": "direct_range",
        "key": { "provider_id": "youtube_music", "track_id": "abc12345678", "quality_key": "251" },
        "url": "https://rr1.googlevideo.com/videoplayback?itag=251",
        "http_headers": { "User-Agent": "LuminaAgent/1.0", "Origin": "https://music.youtube.com" },
        "mime_type": "audio/webm; codecs=\"opus\""
    }"#;
    let parsed: StreamSourceSpec = serde_json::from_str(json_alias).unwrap();
    match &parsed {
        StreamSourceSpec::DirectRange { headers, .. } => {
            assert_eq!(
                headers.get("User-Agent").map(String::as_str),
                Some("LuminaAgent/1.0")
            );
            assert_eq!(
                headers.get("Origin").map(String::as_str),
                Some("https://music.youtube.com")
            );
        }
        other => panic!("expected DirectRange, got {other:?}"),
    }
    let serialized = serde_json::to_value(&parsed).unwrap();
    assert!(
        serialized.get("headers").is_some(),
        "canonical wire key must remain 'headers'"
    );
    assert!(serialized.get("http_headers").is_none());
}
