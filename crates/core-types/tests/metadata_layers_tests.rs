use core_types::{
    AlbumMetadataLayer, BatchRescanSkippedResult, CanonicalAlbum, LayeredMetadata,
    LibraryCleanupOptions, LibraryCleanupPreview, LibraryCleanupResult, MetadataPolicy,
    TrackMetadataLayer, resolve_effective_album_metadata, resolve_effective_track_metadata,
};
use std::str::FromStr;

#[test]
fn test_metadata_policy_parsing_and_resolution() {
    assert_eq!(MetadataPolicy::default(), MetadataPolicy::Inherit);
    assert_eq!(
        MetadataPolicy::from_str("inherit").unwrap(),
        MetadataPolicy::Inherit
    );
    assert_eq!(
        MetadataPolicy::from_str("FILE").unwrap(),
        MetadataPolicy::File
    );
    assert_eq!(
        MetadataPolicy::from_str(" Cloud ").unwrap(),
        MetadataPolicy::Cloud
    );
    assert!(MetadataPolicy::from_str("unknown").is_err());

    assert_eq!(
        MetadataPolicy::Inherit.resolve_effective(MetadataPolicy::File),
        MetadataPolicy::File
    );
    assert_eq!(
        MetadataPolicy::Inherit.resolve_effective(MetadataPolicy::Cloud),
        MetadataPolicy::Cloud
    );
    assert_eq!(
        MetadataPolicy::Inherit.resolve_effective(MetadataPolicy::Inherit),
        MetadataPolicy::File
    );
    assert_eq!(
        MetadataPolicy::File.resolve_effective(MetadataPolicy::Cloud),
        MetadataPolicy::File
    );
    assert_eq!(
        MetadataPolicy::Cloud.resolve_effective(MetadataPolicy::File),
        MetadataPolicy::Cloud
    );
}

#[test]
fn test_resolve_effective_album_metadata_precedence_and_whitespace() {
    let file = AlbumMetadataLayer {
        title: Some("Local Title".to_string()),
        album_artist: Some("Local Artist".to_string()),
        release_year: Some(1999),
        upc: Some("   ".to_string()),
        ..Default::default()
    };
    let cloud = AlbumMetadataLayer {
        title: Some("Cloud Title".to_string()),
        album_artist: Some("Cloud Artist".to_string()),
        release_year: Some(2001),
        upc: Some("012345678905".to_string()),
        editorial_bio: Some("Cloud Bio".to_string()),
        ..Default::default()
    };
    let user = AlbumMetadataLayer {
        title: Some("User Title".to_string()),
        album_artist: Some("   ".to_string()), // blank -> falls through
        ..Default::default()
    };

    let eff_file = resolve_effective_album_metadata(
        Some(&file),
        Some(&cloud),
        Some(&user),
        MetadataPolicy::File,
    );
    assert_eq!(eff_file.title.as_deref(), Some("User Title"));
    assert_eq!(eff_file.album_artist.as_deref(), Some("Local Artist"));
    assert_eq!(eff_file.release_year, Some(1999));
    assert_eq!(eff_file.upc.as_deref(), Some("012345678905"));
    assert_eq!(eff_file.editorial_bio.as_deref(), Some("Cloud Bio"));

    let eff_cloud = resolve_effective_album_metadata(
        Some(&file),
        Some(&cloud),
        Some(&user),
        MetadataPolicy::Cloud,
    );
    assert_eq!(eff_cloud.title.as_deref(), Some("User Title"));
    assert_eq!(eff_cloud.album_artist.as_deref(), Some("Cloud Artist"));
    assert_eq!(eff_cloud.release_year, Some(2001));
    assert_eq!(eff_cloud.upc.as_deref(), Some("012345678905"));

    let reverted =
        resolve_effective_album_metadata(Some(&file), Some(&cloud), None, MetadataPolicy::File);
    assert_eq!(reverted.title.as_deref(), Some("Local Title"));
}

#[test]
fn test_resolve_effective_track_metadata_and_merge() {
    let mut file = TrackMetadataLayer {
        title: Some("File Track".to_string()),
        artist_name: Some("File Artist".to_string()),
        disc_number: Some(0), // invalid 0 -> falls through
        track_number: Some(3),
        ..Default::default()
    };
    let cloud = TrackMetadataLayer {
        title: Some("Cloud Track".to_string()),
        disc_number: Some(2),
        genre: Some("Jazz".to_string()),
        ..Default::default()
    };
    let user = TrackMetadataLayer {
        genre: Some("Bebop".to_string()),
        ..Default::default()
    };

    let resolved = resolve_effective_track_metadata(
        Some(&file),
        Some(&cloud),
        Some(&user),
        MetadataPolicy::File,
    );
    assert_eq!(resolved.title.as_deref(), Some("File Track"));
    assert_eq!(resolved.artist_name.as_deref(), Some("File Artist"));
    assert_eq!(resolved.disc_number, Some(2));
    assert_eq!(resolved.track_number, Some(3));
    assert_eq!(resolved.genre.as_deref(), Some("Bebop"));

    file.merge_from(&TrackMetadataLayer {
        composer: Some("Miles Davis".to_string()),
        ..Default::default()
    });
    assert_eq!(file.composer.as_deref(), Some("Miles Davis"));
    assert!(!file.is_empty());
    assert!(TrackMetadataLayer::default().is_empty());
}

#[test]
fn test_cleanup_and_rescan_dto_json_contracts() {
    let preview_val = serde_json::to_value(LibraryCleanupPreview::default()).unwrap();
    assert_eq!(
        preview_val,
        serde_json::json!({
            "missing_tracks_count": 0,
            "empty_album_versions_count": 0,
            "empty_albums_count": 0,
            "orphan_artists_count": 0,
            "orphan_artwork_files_count": 0,
            "orphan_artwork_bytes": 0,
            "offline_roots": [],
            "online_roots_checked": []
        })
    );

    let opts_val = serde_json::to_value(LibraryCleanupOptions::default()).unwrap();
    assert_eq!(
        opts_val,
        serde_json::json!({
            "remove_missing_tracks": true,
            "remove_empty_albums": true,
            "remove_orphan_artists": true,
            "remove_orphan_artwork_cache": true
        })
    );

    let res_val = serde_json::to_value(LibraryCleanupResult::default()).unwrap();
    assert_eq!(
        res_val,
        serde_json::json!({
            "removed_tracks": 0,
            "removed_album_versions": 0,
            "removed_albums": 0,
            "removed_artists": 0,
            "removed_artwork_files": 0,
            "freed_artwork_bytes": 0,
            "skipped_offline_roots": []
        })
    );

    let batch_val = serde_json::to_value(BatchRescanSkippedResult::default()).unwrap();
    assert_eq!(
        batch_val,
        serde_json::json!({
            "total": 0,
            "resolved": 0,
            "removed_missing": 0,
            "still_skipped": 0
        })
    );

    let album = CanonicalAlbum::new("Blue Train", "John Coltrane").unwrap();
    assert_eq!(album.meta_policy, MetadataPolicy::Inherit);
    assert!(!album.has_user_edits);
}
