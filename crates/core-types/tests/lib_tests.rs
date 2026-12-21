use core_types::*;
use std::str::FromStr;

#[test]
fn test_provider_kind_roundtrip() {
    for provider in ProviderKind::ALL {
        let s = provider.to_string();
        let parsed = ProviderKind::from_str(&s).unwrap();
        assert_eq!(provider, parsed);

        let json = serde_json::to_string(&provider).unwrap();
        let de: ProviderKind = serde_json::from_str(&json).unwrap();
        assert_eq!(provider, de);
    }

    assert_eq!(
        ProviderKind::from_str("webdav").unwrap(),
        ProviderKind::WebDav
    );
    assert_eq!(
        ProviderKind::from_str("web-dav").unwrap(),
        ProviderKind::WebDav
    );
    assert_eq!(
        ProviderKind::from_str("WEB_DAV").unwrap(),
        ProviderKind::WebDav
    );
    assert!(ProviderKind::from_str("unknown_prov").is_err());

    assert!(ProviderKind::Qobuz.is_streaming());
    assert!(!ProviderKind::Local.is_streaming());
    assert!(ProviderKind::Local.is_local_or_network());
    assert!(ProviderKind::Smb.is_local_or_network());
    assert!(ProviderKind::WebDav.is_local_or_network());
    assert!(!ProviderKind::Tidal.is_local_or_network());
    assert!(ProviderKind::Qobuz.requires_auth());
    assert!(!ProviderKind::Local.requires_auth());
}

#[test]
fn test_qobuz_auth_mode_validation() {
    let token_mode = QobuzAuthMode::from_token("test_token_123").unwrap();
    assert!(token_mode.is_token());
    assert!(!token_mode.is_credentials());
    assert!(token_mode.validate().is_ok());

    assert_eq!(
        QobuzAuthMode::from_token("   ").unwrap_err(),
        ValidationError::EmptyQobuzToken
    );

    let cred_mode = QobuzAuthMode::from_credentials("user@example.com", "pass123").unwrap();
    assert!(cred_mode.is_credentials());
    assert!(!cred_mode.is_token());
    assert!(cred_mode.validate().is_ok());

    assert_eq!(
        QobuzAuthMode::from_credentials("", "pass").unwrap_err(),
        ValidationError::EmptyQobuzCredentials
    );
    assert_eq!(
        QobuzAuthMode::from_credentials("user", "  ").unwrap_err(),
        ValidationError::EmptyQobuzCredentials
    );

    let json = serde_json::to_string(&token_mode).unwrap();
    assert!(json.contains(r#""mode":"token""#));
    let de: QobuzAuthMode = serde_json::from_str(&json).unwrap();
    assert_eq!(token_mode, de);
}

#[test]
fn test_audio_codec_display_and_parse() {
    for codec in AudioCodec::ALL {
        let disp = codec.to_string();
        let parsed = AudioCodec::from_str(&disp).unwrap();
        assert_eq!(codec, parsed);
    }

    assert_eq!(AudioCodec::from_str("wave").unwrap(), AudioCodec::Wav);
    assert_eq!(AudioCodec::from_str("aif").unwrap(), AudioCodec::Aiff);
    assert_eq!(AudioCodec::from_str("dff").unwrap(), AudioCodec::Dsdiff);
    assert!(AudioCodec::from_str("mp4").is_err());

    assert!(AudioCodec::Flac.is_lossless());
    assert!(AudioCodec::Dsf.is_dsd());
    assert!(AudioCodec::Dsdiff.is_dsd());
    assert!(!AudioCodec::Flac.is_dsd());
    assert!(AudioCodec::Mp3.is_lossy());
    assert!(AudioCodec::Aac.is_lossy());
}

#[test]
fn test_audio_format_validation_and_display() {
    let flac = AudioFormat::pcm(AudioCodec::Flac, 96000, 24, 2).unwrap();
    assert_eq!(flac.to_string(), "FLAC 24-bit/96kHz 2ch");
    assert!(flac.is_hi_res());
    assert!(!flac.is_cd_quality());
    assert!(!flac.is_dsd());

    let cd = AudioFormat::cd_quality();
    assert_eq!(cd.to_string(), "FLAC 16-bit/44.1kHz 2ch");
    assert!(cd.is_cd_quality());
    assert!(!cd.is_hi_res());

    let dsd64 = AudioFormat::dsd(AudioCodec::Dsf, 2_822_400, 2).unwrap();
    assert_eq!(dsd64.to_string(), "DSF DSD64 2.82MHz 2ch");
    assert!(dsd64.is_dsd());
    assert!(dsd64.is_hi_res());
    assert_eq!(dsd64.dsd_rate_label(), Some("DSD64"));

    assert!(AudioFormat::pcm(AudioCodec::Dsf, 2_822_400, 1, 2).is_err());
    assert!(AudioFormat::dsd(AudioCodec::Flac, 96000, 2).is_err());
    assert_eq!(
        AudioFormat::new(AudioCodec::Dsf, 2_822_400, 24, 2).unwrap_err(),
        ValidationError::InvalidDsdFormat
    );

    assert_eq!(
        AudioFormat::new(AudioCodec::Flac, 0, 16, 2).unwrap_err(),
        ValidationError::InvalidSampleRate(0)
    );
    assert_eq!(
        AudioFormat::new(AudioCodec::Flac, 44100, 16, 0).unwrap_err(),
        ValidationError::InvalidChannels(0)
    );
    assert_eq!(
        AudioFormat::new(AudioCodec::Flac, 44100, 0, 2).unwrap_err(),
        ValidationError::InvalidBitDepth {
            bit_depth: 0,
            codec: AudioCodec::Flac
        }
    );
}

#[test]
fn test_canonical_album_and_versions() {
    let album = CanonicalAlbum::new("The Dark Side of the Moon", "Pink Floyd")
        .unwrap()
        .with_release_year(1973)
        .unwrap()
        .with_musicbrainz_id("mb-rg-1234")
        .with_cover_url("https://example.com/cover.jpg");

    assert_eq!(album.title, "The Dark Side of the Moon");
    assert_eq!(album.sort_title, "Dark Side of the Moon");
    assert_eq!(album.artist_name, "Pink Floyd");
    assert_eq!(album.release_year, Some(1973));
    assert_eq!(
        album.musicbrainz_release_group_id.as_deref(),
        Some("mb-rg-1234")
    );
    assert_eq!(
        album.cover_url.as_deref(),
        Some("https://example.com/cover.jpg")
    );

    assert_eq!(
        CanonicalAlbum::derive_sort_title("A Hard Day's Night"),
        "Hard Day's Night"
    );
    assert_eq!(
        CanonicalAlbum::derive_sort_title("An American in Paris"),
        "American in Paris"
    );
    assert_eq!(CanonicalAlbum::derive_sort_title("The Beatles"), "Beatles");
    assert_eq!(
        CanonicalAlbum::derive_sort_title("Kind of Blue"),
        "Kind of Blue"
    );

    assert!(
        CanonicalAlbum::new("Title", "Artist")
            .unwrap()
            .with_release_year(999)
            .is_err()
    );
    assert!(
        CanonicalAlbum::new("Title", "Artist")
            .unwrap()
            .with_release_year(3001)
            .is_err()
    );

    assert!(CanonicalAlbum::new("  ", "Artist").is_err());
    assert!(CanonicalAlbum::new("Title", "").is_err());

    let format = AudioFormat::cd_quality();
    let version = AlbumVersion::new(&album.id, ProviderKind::Qobuz, "qobuz-alb-01", format)
        .unwrap()
        .with_edition_label("2011 Remaster");

    assert_eq!(version.canonical_album_id, album.id);
    assert_eq!(version.edition_label.as_deref(), Some("2011 Remaster"));
}

#[test]
fn test_track_source_and_duration() {
    let format = AudioFormat::cd_quality();
    let track = TrackSource::new(
        "ver-1",
        ProviderKind::Local,
        "trk-1",
        "Breathe",
        1,
        2,
        163_000,
        format,
    )
    .unwrap()
    .with_isrc("GB-AYE-73-00002")
    .unwrap();

    assert_eq!(track.title, "Breathe");
    assert_eq!(track.formatted_duration(), "2:43");
    assert_eq!(track.isrc.as_deref(), Some("GBAYE7300002"));

    let long_track = TrackSource::new(
        "ver-1",
        ProviderKind::Local,
        "trk-2",
        "Symphony No. 9",
        1,
        1,
        3_945_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    assert_eq!(long_track.formatted_duration(), "1:05:45");

    assert!(
        TrackSource::new(
            "v",
            ProviderKind::Local,
            "e",
            "t",
            0,
            1,
            1000,
            AudioFormat::cd_quality()
        )
        .is_err()
    );
    assert!(
        TrackSource::new(
            "v",
            ProviderKind::Local,
            "e",
            "t",
            1,
            0,
            1000,
            AudioFormat::cd_quality()
        )
        .is_err()
    );
    assert!(
        TrackSource::new(
            "v",
            ProviderKind::Local,
            "e",
            "t",
            1,
            1,
            0,
            AudioFormat::cd_quality()
        )
        .is_err()
    );
    assert!(track.with_isrc("short").is_err());
}

#[test]
fn test_signal_path_quality_derivation() {
    assert_eq!(SignalQuality::Lossless.hex_color(), "#A259FF");
    assert_eq!(SignalQuality::Enhanced.hex_color(), "#2ED573");
    assert_eq!(SignalQuality::HighQuality.hex_color(), "#FFA502");

    let n1 = SignalPathNode::new("Source", "FLAC 24/96", SignalQuality::Lossless).unwrap();
    let n2 = SignalPathNode::new("DSP", "PEQ Active", SignalQuality::Enhanced).unwrap();
    let n3 = SignalPathNode::new("Output", "WASAPI Shared", SignalQuality::HighQuality).unwrap();

    let path1 = SignalPath::new(vec![n1.clone()]).unwrap();
    assert_eq!(path1.overall, SignalQuality::Lossless);

    let path2 = SignalPath::new(vec![n1.clone(), n2.clone()]).unwrap();
    assert_eq!(path2.overall, SignalQuality::Enhanced);

    let path3 = SignalPath::new(vec![n1, n2, n3]).unwrap();
    assert_eq!(path3.overall, SignalQuality::HighQuality);

    assert_eq!(
        SignalPath::new(vec![]).unwrap_err(),
        ValidationError::EmptySignalPath
    );
}

#[test]
fn test_backend_and_profiles() {
    assert!(OutputBackendKind::WindowsAsio.is_bit_perfect_capable());
    assert!(OutputBackendKind::WindowsAsio.is_exclusive());
    assert!(!OutputBackendKind::WindowsWasapiShared.is_exclusive());
    assert!(OutputBackendKind::NetworkAirPlay.is_network());

    assert_eq!(
        OutputBackendKind::from_str("asio").unwrap(),
        OutputBackendKind::WindowsAsio
    );

    let zone = AudioZone::new("Living Room", OutputBackendKind::WindowsAsio).unwrap();
    assert!(zone.exclusive_mode);
    assert_eq!(zone.name, "Living Room");

    let def_p = Profile::default_profile();
    assert!(def_p.is_default);
    assert_eq!(def_p.avatar_color, "#007AFF");

    let p = Profile::new("Alice", "#ff5500", false).unwrap();
    assert_eq!(p.avatar_color, "#FF5500");

    assert!(Profile::new("Bob", "red", false).is_err());
    assert!(Profile::new("Bob", "#12345", false).is_err());
    assert!(Profile::new("Bob", "#GG0000", false).is_err());
}

#[test]
fn test_track_source_replay_gain_and_legacy_serde_compat() {
    let track = TrackSource::new(
        "ver-1",
        ProviderKind::Local,
        "trk-rg",
        "Time",
        1,
        3,
        413_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_replay_gain(Some(-4.25), Some(-5.10), Some(0.98), Some(0.99));

    assert_eq!(track.replay_gain_track_db, Some(-4.25));
    assert_eq!(track.replay_gain_album_db, Some(-5.10));
    assert_eq!(track.replay_gain_track_peak, Some(0.98));
    assert_eq!(track.replay_gain_album_peak, Some(0.99));

    let json = serde_json::to_string(&track).unwrap();
    let decoded: TrackSource = serde_json::from_str(&json).unwrap();
    assert_eq!(track, decoded);

    let legacy_json = r#"{
        "id": "t1",
        "version_id": "v1",
        "provider": "local",
        "external_track_id": "ext1",
        "title": "Legacy Track",
        "disc_number": 1,
        "track_number": 1,
        "duration_ms": 180000,
        "format": {
            "codec": "flac",
            "sample_rate_hz": 44100,
            "bit_depth": 16,
            "channels": 2,
            "is_dsd": false
        },
        "isrc": null
    }"#;
    let legacy: TrackSource = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy.replay_gain_track_db, None);
    assert_eq!(legacy.replay_gain_album_db, None);
    assert_eq!(legacy.replay_gain_track_peak, None);
    assert_eq!(legacy.replay_gain_album_peak, None);
}

#[test]
fn test_dsp_and_detail_dtos_serde_roundtrip() {
    let minimal_band: PeqBandConfig =
        serde_json::from_str(r#"{"frequency_hz": 120.0, "gain_db": 3.5}"#).unwrap();
    assert_eq!(minimal_band.filter_type, PeqFilterKind::Peaking);
    assert!(minimal_band.enabled);
    assert!((minimal_band.q_factor - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);

    let cfg = DspPipelineConfig {
        bypass: false,
        peq_bands: vec![PeqBandConfig {
            filter_type: PeqFilterKind::LowShelf,
            frequency_hz: 80.0,
            gain_db: 2.0,
            q_factor: 0.707,
            enabled: true,
        }],
        crossfeed: CrossfeedConfig {
            enabled: true,
            cutoff_hz: 700.0,
            feed_level_db: -6.0,
        },
        replay_gain: ReplayGainConfig {
            mode: ReplayGainMode::Album,
            preamp_db: -1.5,
            prevent_clipping: true,
        },
    };
    let cfg_json = serde_json::to_string(&cfg).unwrap();
    let cfg_back: DspPipelineConfig = serde_json::from_str(&cfg_json).unwrap();
    assert_eq!(cfg, cfg_back);

    let default_cfg: DspPipelineConfig = serde_json::from_str("{}").unwrap();
    assert!(!default_cfg.bypass);
    assert!(default_cfg.peq_bands.is_empty());
    assert!(!default_cfg.crossfeed.enabled);
    assert_eq!(default_cfg.replay_gain.mode, ReplayGainMode::Off);
    assert!(default_cfg.replay_gain.prevent_clipping);

    let device = AudioDeviceDescription {
        id: "wasapi:dev-1".to_string(),
        name: "DAC".to_string(),
        backend: OutputBackendKind::WindowsWasapiShared,
        is_default: true,
        is_exclusive: false,
        supported_sample_rates: vec![44_100, 48_000, 96_000],
        supported_bit_depths: vec![16, 24],
        supports_native_dsd: false,
    };
    let dev_back: AudioDeviceDescription =
        serde_json::from_str(&serde_json::to_string(&device).unwrap()).unwrap();
    assert_eq!(device, dev_back);

    let album = CanonicalAlbum::new("Blue Train", "John Coltrane").unwrap();
    let version = AlbumVersion::new(
        &album.id,
        ProviderKind::Qobuz,
        "qobuz-1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let track = TrackSource::new(
        &version.id,
        ProviderKind::Qobuz,
        "q-trk-1",
        "Blue Train",
        1,
        1,
        643_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let credit = AlbumCreditDetail {
        artist_id: "art-1".to_string(),
        artist_name: "John Coltrane".to_string(),
        role: "Tenor Saxophone".to_string(),
        album_id: Some(album.id.clone()),
        album_title: Some(album.title.clone()),
    };
    let detail = AlbumDetail {
        album: album.clone(),
        versions: vec![AlbumVersionDetail {
            version,
            tracks: vec![track],
        }],
        credits: vec![credit.clone()],
        meta_policy: MetadataPolicy::Inherit,
        has_user_edits: false,
        primary_version_id: None,
        is_primary_locked: false,
        hidden_version_count: 0,
    };
    let detail_back: AlbumDetail =
        serde_json::from_str(&serde_json::to_string(&detail).unwrap()).unwrap();
    assert_eq!(detail, detail_back);

    let artist_detail = ArtistDetail {
        id: "art-1".to_string(),
        name: "John Coltrane".to_string(),
        sort_name: "Coltrane, John".to_string(),
        musicbrainz_id: Some("mb-coltrane".to_string()),
        biography: None,
        image_path: None,
        preference: 0,
        albums: vec![album],
        credits: vec![credit],
    };
    let artist_back: ArtistDetail =
        serde_json::from_str(&serde_json::to_string(&artist_detail).unwrap()).unwrap();
    assert_eq!(artist_detail, artist_back);
}
