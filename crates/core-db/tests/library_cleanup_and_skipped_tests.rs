use core_db::{ArtworkCacheEntry, IngestionRepository, LibraryRepository, open_test_database};
use core_types::{
    AlbumVersion, AudioFormat, CanonicalAlbum, LibraryCleanupOptions, ProviderKind, SkipReason,
    TrackSource,
};

async fn seed_album_with_track(
    pool: &core_db::SqlitePool,
    artist_name: &str,
    album_title: &str,
    ext_album: &str,
    track_title: &str,
    ext_track: &str,
) -> (String, String, String, String) {
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, artist_name, None, None, None)
            .await
            .unwrap();
    let album = CanonicalAlbum::new(album_title, artist_name)
        .unwrap()
        .with_album_artist(artist_name)
        .with_release_year(1959)
        .unwrap();
    let saved_album = LibraryRepository::insert_canonical_album(pool, &album, Some(&artist.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &saved_album.id,
        ProviderKind::Local,
        ext_album,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let saved_ver = LibraryRepository::insert_album_version(pool, &ver)
        .await
        .unwrap();
    let track = TrackSource::new(
        &saved_ver.id,
        ProviderKind::Local,
        ext_track,
        track_title,
        1,
        1,
        240_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_artist_name(artist_name)
    .with_album_artist(artist_name);
    let saved_track = LibraryRepository::insert_track_source(pool, &track)
        .await
        .unwrap();
    (artist.id, saved_album.id, saved_ver.id, saved_track.id)
}

#[tokio::test]
async fn test_skipped_files_normalized_clear_and_batch_delete() {
    let pool = open_test_database().await.unwrap();
    let s1 = IngestionRepository::record_skipped_file(
        &pool,
        "local",
        r"C:\Music\Corrupt\01.flac",
        SkipReason::CorruptHeader,
        "bad magic",
        Some(128),
        Some(1000),
    )
    .await
    .unwrap();
    let s2 = IngestionRepository::record_skipped_file(
        &pool,
        "local",
        r"C:\Music\Corrupt\02.flac",
        SkipReason::PermissionDenied,
        "access denied",
        None,
        None,
    )
    .await
    .unwrap();

    // Clear s1 using normalized slash/lowercase variant
    let cleared =
        IngestionRepository::clear_skipped_for_path(&pool, "local", "c:/music/corrupt/01.flac")
            .await
            .unwrap();
    assert!(cleared);

    let remaining = IngestionRepository::list_skipped_files(&pool, true)
        .await
        .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, s2.id);
    assert_ne!(s1.id, s2.id);

    let deleted = IngestionRepository::delete_skipped_by_ids(&pool, &[s2.id])
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert!(
        IngestionRepository::list_skipped_files(&pool, true)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_preview_and_execute_library_cleanup_respects_offline_roots() {
    let pool = open_test_database().await.unwrap();

    // Online root album (1 missing track) -> album & artist should cascade-clean
    let (_online_art, online_alb, _online_ver, online_trk) = seed_album_with_track(
        &pool,
        "Online Orphan Artist",
        "Online Missing Album",
        "dir:/online/alb",
        "Missing Song",
        "/online/alb/01.flac",
    )
    .await;

    // Offline root album (track NOT in verified_missing_track_ids) -> MUST stay untouched!
    let (offline_art, offline_alb, _offline_ver, offline_trk) = seed_album_with_track(
        &pool,
        "Offline Safe Artist",
        "Offline Album",
        "dir:/offline/alb",
        "Safe Song",
        "/offline/alb/01.flac",
    )
    .await;

    // Add artwork_cache entries: one for online track, one for offline track, one dangling
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "k-online".to_string(),
            track_id: Some(online_trk.clone()),
            album_id: Some(online_alb.clone()),
            source_kind: "embedded".to_string(),
            mime_type: Some("image/jpeg".to_string()),
            width: Some(500),
            height: Some(500),
            max_dim: 512,
            cache_path: "/tmp/lumina_artwork_cache/online.jpg".to_string(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "k-offline".to_string(),
            track_id: Some(offline_trk.clone()),
            album_id: Some(offline_alb.clone()),
            source_kind: "embedded".to_string(),
            mime_type: Some("image/jpeg".to_string()),
            width: Some(500),
            height: Some(500),
            max_dim: 512,
            cache_path: "/tmp/lumina_artwork_cache/offline.jpg".to_string(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "k-dangling".to_string(),
            track_id: None,
            album_id: None,
            source_kind: "embedded".to_string(),
            mime_type: Some("image/jpeg".to_string()),
            width: Some(500),
            height: Some(500),
            max_dim: 512,
            cache_path: "/tmp/lumina_artwork_cache/dangling.jpg".to_string(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();

    // Preview is strictly read-only and predicts exact cascading counts
    let preview = LibraryRepository::preview_library_cleanup_db(
        &pool,
        std::slice::from_ref(&online_trk),
        2,
        4096,
        vec!["/offline".to_string()],
        vec!["/online".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(preview.missing_tracks_count, 1);
    assert_eq!(preview.empty_album_versions_count, 1);
    assert_eq!(preview.empty_albums_count, 1);
    assert_eq!(preview.orphan_artists_count, 1);
    assert_eq!(preview.orphan_artwork_files_count, 2);
    assert_eq!(preview.orphan_artwork_bytes, 4096);
    assert_eq!(preview.offline_roots, vec!["/offline".to_string()]);

    // Verify preview did not mutate DB
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &online_trk)
            .await
            .unwrap()
            .is_some()
    );

    // Execute cleanup in a single transaction
    let (res, surviving_art) = LibraryRepository::execute_library_cleanup(
        &pool,
        &LibraryCleanupOptions::default(),
        std::slice::from_ref(&online_trk),
        vec!["/offline".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(res.removed_tracks, 1);
    assert_eq!(res.removed_album_versions, 1);
    assert_eq!(res.removed_albums, 1);
    assert_eq!(res.removed_artists, 1);
    assert_eq!(res.skipped_offline_roots, vec!["/offline".to_string()]);

    // Online missing track & album are gone; offline track, album & artist remain intact
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &online_trk)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &offline_trk)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &offline_alb)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        LibraryRepository::find_artist_by_id(&pool, &offline_art)
            .await
            .unwrap()
            .is_some()
    );

    // Only offline artwork remains referenced; dangling row was deleted
    assert!(surviving_art.contains("/tmp/lumina_artwork_cache/offline.jpg"));
    assert!(!surviving_art.contains("/tmp/lumina_artwork_cache/online.jpg"));
    assert!(!surviving_art.contains("/tmp/lumina_artwork_cache/dangling.jpg"));
    assert!(
        LibraryRepository::get_artwork_cache(&pool, "k-dangling")
            .await
            .unwrap()
            .is_none()
    );
}
