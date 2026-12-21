use core_types::*;

#[test]
fn test_canonical_album_and_track_source_metadata_compat_and_roundtrip() {
    let legacy_album_json = r#"{
        "id": "alb-legacy",
        "title": "Kind of Blue",
        "sort_title": "Kind of Blue",
        "artist_name": "Miles Davis",
        "release_year": 1959,
        "musicbrainz_release_group_id": null,
        "cover_url": null,
        "versions": []
    }"#;
    let legacy_album: CanonicalAlbum = serde_json::from_str(legacy_album_json).unwrap();
    assert_eq!(legacy_album.album_artist, None);

    let album = CanonicalAlbum::new("Compilation Vol. 1", "Various Artists")
        .unwrap()
        .with_album_artist("  Various Artists  ");
    assert_eq!(album.album_artist.as_deref(), Some("Various Artists"));
    let album_json = serde_json::to_string(&album).unwrap();
    let album_back: CanonicalAlbum = serde_json::from_str(&album_json).unwrap();
    assert_eq!(album, album_back);

    let cleared_album = album.with_album_artist("   ");
    assert_eq!(cleared_album.album_artist, None);

    let legacy_track_json = r#"{
        "id": "t-legacy",
        "version_id": "v1",
        "provider": "local",
        "external_track_id": "C:/Music/01.flac",
        "title": "Legacy",
        "disc_number": 1,
        "track_number": 1,
        "duration_ms": 120000,
        "format": {
            "codec": "flac",
            "sample_rate_hz": 44100,
            "bit_depth": 16,
            "channels": 2,
            "is_dsd": false
        },
        "isrc": null
    }"#;
    let legacy_track: TrackSource = serde_json::from_str(legacy_track_json).unwrap();
    assert_eq!(legacy_track.artist_name, None);
    assert_eq!(legacy_track.album_artist, None);
    assert_eq!(legacy_track.genre, None);
    assert_eq!(legacy_track.composer, None);
    assert_eq!(legacy_track.cover_url, None);
    assert_eq!(legacy_track.artwork_cache_key, None);
    assert!(!legacy_track.has_lyrics);

    let full_track = TrackSource::new(
        "v1",
        ProviderKind::Local,
        "D:/Music/坂本龍一/01.flac",
        "Merry Christmas Mr. Lawrence",
        1,
        1,
        280_000,
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
    )
    .unwrap()
    .with_artist_name("坂本龍一")
    .with_album_artist("Ryuichi Sakamoto")
    .with_genre("Soundtrack")
    .with_composer("坂本龍一")
    .with_cover_url("/cache/art/123.jpg")
    .with_artwork_cache_key("trk:abc:512")
    .with_has_lyrics(true);

    let full_json = serde_json::to_string(&full_track).unwrap();
    let full_back: TrackSource = serde_json::from_str(&full_json).unwrap();
    assert_eq!(full_track, full_back);
    assert_eq!(full_back.artist_name.as_deref(), Some("坂本龍一"));
    assert_eq!(full_back.album_artist.as_deref(), Some("Ryuichi Sakamoto"));
    assert_eq!(full_back.genre.as_deref(), Some("Soundtrack"));
    assert_eq!(full_back.composer.as_deref(), Some("坂本龍一"));
    assert_eq!(full_back.cover_url.as_deref(), Some("/cache/art/123.jpg"));
    assert_eq!(full_back.artwork_cache_key.as_deref(), Some("trk:abc:512"));
    assert!(full_back.has_lyrics);
}

#[test]
fn test_artwork_and_rescan_types_serde_and_helpers() {
    let kinds = [
        (ArtworkSourceKind::Embedded, "embedded"),
        (ArtworkSourceKind::Cover, "cover"),
        (ArtworkSourceKind::Folder, "folder"),
        (ArtworkSourceKind::Front, "front"),
        (ArtworkSourceKind::User, "user"),
        (ArtworkSourceKind::Placeholder, "placeholder"),
    ];
    for (kind, expected) in kinds {
        assert_eq!(kind.as_str(), expected);
        assert_eq!(kind.to_string(), expected);
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{expected}\""));
        let back: ArtworkSourceKind = serde_json::from_str(&json).unwrap();
        assert_eq!(back, kind);
    }

    let default_res = ArtworkResult::default();
    assert!(!default_res.found);
    assert_eq!(default_res.source_kind, ArtworkSourceKind::Placeholder);
    let default_val = serde_json::to_value(&default_res).unwrap();
    assert!(default_val.get("found").is_some());
    assert!(default_val.get("cache_path").is_some());
    assert!(default_val.get("mime_type").is_some());
    assert!(default_val.get("width").is_some());
    assert!(default_val.get("height").is_some());
    assert!(default_val.get("source_kind").is_some());
    assert!(default_val.get("error").is_some());

    let populated_res = ArtworkResult {
        found: true,
        cache_path: Some("C:/cache/cover.webp".into()),
        mime_type: Some("image/webp".into()),
        width: Some(512),
        height: Some(512),
        source_kind: ArtworkSourceKind::Embedded,
        cache_key: Some("trk:1:512".into()),
        error: None,
    };
    let res_back: ArtworkResult =
        serde_json::from_str(&serde_json::to_string(&populated_res).unwrap()).unwrap();
    assert_eq!(populated_res, res_back);

    assert_eq!(PictureType::from_apic_byte(3), PictureType::FrontCover);
    assert!(PictureType::from_apic_byte(3).is_front_cover());
    assert_eq!(PictureType::from_apic_byte(4), PictureType::BackCover);
    assert!(!PictureType::from_apic_byte(4).is_front_cover());
    assert_eq!(PictureType::from_apic_byte(255), PictureType::Other);

    let pic = ExtractedPicture {
        picture_type: PictureType::FrontCover,
        mime_type: "image/jpeg".into(),
        data: vec![0xFF, 0xD8, 0xFF, 0xE0],
    };
    let pic_back: ExtractedPicture =
        serde_json::from_str(&serde_json::to_string(&pic).unwrap()).unwrap();
    assert_eq!(pic, pic_back);

    let report = RescanReport {
        scanned: 100,
        updated: 12,
        unchanged_cached: 85,
        pruned: 3,
        errors: vec!["corrupt header".into()],
    };
    let report_back: RescanReport =
        serde_json::from_str(&serde_json::to_string(&report).unwrap()).unwrap();
    assert_eq!(report, report_back);
    let empty_report: RescanReport =
        serde_json::from_str(r#"{"scanned":1,"updated":0,"unchanged_cached":1,"pruned":0}"#)
            .unwrap();
    assert!(empty_report.errors.is_empty());
}
