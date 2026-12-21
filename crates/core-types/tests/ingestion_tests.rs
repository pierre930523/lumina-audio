use core_types::*;
use std::str::FromStr;

#[test]
fn test_metadata_layer_precedence_and_roundtrip() {
    // Local file tags are authoritative over online enrichment; only UserEdit overrides FileTag.
    assert!(MetadataLayer::CloudEnrichment < MetadataLayer::FileTag);
    assert!(MetadataLayer::FileTag < MetadataLayer::UserEdit);
    assert_eq!(MetadataLayer::CloudEnrichment.rank(), 0);
    assert_eq!(MetadataLayer::FileTag.rank(), 1);
    assert_eq!(MetadataLayer::UserEdit.rank(), 2);

    assert!(MetadataLayer::is_core_identity_field("title"));
    assert!(MetadataLayer::is_core_identity_field("artist"));
    assert!(MetadataLayer::is_core_identity_field("album_artist"));
    assert!(MetadataLayer::is_core_identity_field("album"));
    assert!(MetadataLayer::is_core_identity_field("track_number"));
    assert!(MetadataLayer::is_core_identity_field("disc_number"));
    assert!(!MetadataLayer::is_core_identity_field("editorial_bio"));

    assert!(!MetadataLayer::CloudEnrichment.can_override(MetadataLayer::FileTag, "artist"));
    assert!(MetadataLayer::FileTag.can_override(MetadataLayer::CloudEnrichment, "artist"));
    assert!(MetadataLayer::UserEdit.can_override(MetadataLayer::FileTag, "artist"));
    assert!(!MetadataLayer::FileTag.can_override(MetadataLayer::UserEdit, "artist"));
    assert!(!MetadataLayer::CloudEnrichment.can_override(MetadataLayer::UserEdit, "editorial_bio"));

    for layer in [
        MetadataLayer::CloudEnrichment,
        MetadataLayer::FileTag,
        MetadataLayer::UserEdit,
    ] {
        let s = layer.as_str();
        assert_eq!(MetadataLayer::from_str(s).unwrap(), layer);
        let json = serde_json::to_string(&layer).unwrap();
        assert_eq!(serde_json::from_str::<MetadataLayer>(&json).unwrap(), layer);
    }
}

#[test]
fn test_toc_signature_determinism_and_order_sensitivity() {
    let t1 = TocSignature::from_durations(2, vec![180_000, 245_120, 312_500]);
    let t2 = TocSignature::from_durations(2, vec![180_000, 245_120, 312_500]);
    let t3 = TocSignature::from_durations(2, vec![180_000, 312_500, 245_120]);
    let t4 = TocSignature::from_durations(1, vec![180_000, 245_120, 312_500]);

    assert_eq!(t1, t2);
    assert_eq!(t1.track_count, 3);
    assert_ne!(t1.digest, t3.digest);
    assert_ne!(t1.digest, t4.digest);
}

#[test]
fn test_ingestion_dto_snake_case_serde() {
    let skipped = SkippedFile {
        id: "skip-1".to_string(),
        provider_id: "local".to_string(),
        file_path: "D:/Music/album.cue".to_string(),
        reason: SkipReason::UnsplitCueOrIso,
        detail: "Unsplit CUE sheet".to_string(),
        file_size: Some(2048),
        file_mtime: Some(1_700_000_000),
        first_seen_at: "2026-01-01T00:00:00Z".to_string(),
        last_seen_at: "2026-01-01T00:00:00Z".to_string(),
        dismissed: false,
    };
    let v = serde_json::to_value(&skipped).unwrap();
    assert_eq!(v["reason"], "unsplit_cue_or_iso");
    assert_eq!(serde_json::from_value::<SkippedFile>(v).unwrap(), skipped);

    let batch = ExternalCatalogIngestBatch {
        provider: ProviderKind::YouTubeMusic,
        albums: vec![ExternalAlbumIngest {
            external_album_id: "MPREb_123".to_string(),
            title: "Test Album".to_string(),
            artist_name: "Test Artist".to_string(),
            album_artist: None,
            release_year: Some(2025),
            upc: None,
            cover_url: Some("https://img.example/1.jpg".to_string()),
            edition_label: None,
            disc_count: 1,
            tracks: vec![ExternalTrackIngest {
                external_track_id: "dQw4w9WgXcQ".to_string(),
                title: "Track 1".to_string(),
                artist_name: Some("Test Artist".to_string()),
                album_artist: None,
                disc_number: 1,
                track_number: 1,
                duration_ms: 212_000,
                isrc: Some("USRC17607839".to_string()),
                genre: None,
                composer: None,
                codec: Some(AudioCodec::Opus),
                sample_rate_hz: Some(48000),
                bit_depth: None,
                bitrate_kbps: Some(160),
            }],
        }],
    };
    let bj = serde_json::to_value(&batch).unwrap();
    assert_eq!(bj["provider"], "youtube_music");
    assert_eq!(
        serde_json::from_value::<ExternalCatalogIngestBatch>(bj).unwrap(),
        batch
    );
}
