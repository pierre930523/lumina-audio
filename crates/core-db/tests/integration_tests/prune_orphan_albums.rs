use core_db::open_test_database;
use core_db::repository::ingestion::IngestionRepository;
use core_db::repository::library::{ArtworkCacheEntry, LibraryRepository};
use core_db::repository::profile::ProfileRepository;
use core_db::search::{rebuild_search_index, search_library};
use core_types::{
    AlbumVersion, AudioFormat, CanonicalAlbum, MetadataLayer, Profile, ProviderKind, TrackSource,
};

#[tokio::test]
async fn test_prune_orphan_albums_and_versions_detail_filtering_and_isrc_fast_path() {
    let pool = open_test_database().await.unwrap();
    let prof = ProfileRepository::create_profile(
        &pool,
        &Profile::new("Orphan User", "#112233", true).unwrap(),
    )
    .await
    .unwrap();
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Orphan Artist", None, None, None)
            .await
            .unwrap();

    // 1. Live album with 1 live version (1 present track) + 1 0-track orphan local version
    let mut alb_live = CanonicalAlbum::new("Live Album", "Orphan Artist").unwrap();
    alb_live.id = "alb-live".into();
    let ver_live = AlbumVersion::new(
        &alb_live.id,
        ProviderKind::Local,
        "D:/Music/Live::new",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let ver_orphan = AlbumVersion::new(
        &alb_live.id,
        ProviderKind::Local,
        "D:/Music/Live::old",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_live.add_version(ver_live.clone());
    alb_live.add_version(ver_orphan.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb_live, Some(&artist.id))
        .await
        .unwrap();

    let trk_live = TrackSource::new(
        &ver_live.id,
        ProviderKind::Local,
        "D:/Music/Live/01.flac",
        "Present Song",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_isrc("GBAYE7300001")
    .unwrap();
    let saved_live = LibraryRepository::insert_track_source(&pool, &trk_live)
        .await
        .unwrap();

    // 2. Soft-missing-only album (1 track marked 'missing')
    let mut alb_missing = CanonicalAlbum::new("Missing Track Album", "Orphan Artist").unwrap();
    alb_missing.id = "alb-missing".into();
    let ver_missing = AlbumVersion::new(
        &alb_missing.id,
        ProviderKind::Local,
        "D:/Music/Missing::v1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_missing.add_version(ver_missing.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb_missing, Some(&artist.id))
        .await
        .unwrap();
    let trk_missing = TrackSource::new(
        &ver_missing.id,
        ProviderKind::Local,
        "D:/Music/Missing/01.flac",
        "Ghost Song",
        1,
        1,
        180_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let saved_missing = LibraryRepository::insert_track_source(&pool, &trk_missing)
        .await
        .unwrap();
    // Insert a legacy lowercase-hyphenated ISRC directly to test fallback matching
    sqlx::query(
        "UPDATE track_sources SET isrc = 'us-leg-99-00001', file_status = 'missing' WHERE id = ?",
    )
    .bind(&saved_missing.id)
    .execute(&pool)
    .await
    .unwrap();

    // 3. Completely empty local album with artwork/metadata/favorites/FTS records
    let mut alb_empty_local = CanonicalAlbum::new("Empty Local Album", "Orphan Artist").unwrap();
    alb_empty_local.id = "alb-empty-local".into();
    let ver_empty_local = AlbumVersion::new(
        &alb_empty_local.id,
        ProviderKind::Local,
        "D:/Music/Empty::v1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_empty_local.add_version(ver_empty_local);
    LibraryRepository::insert_canonical_album(&pool, &alb_empty_local, Some(&artist.id))
        .await
        .unwrap();
    LibraryRepository::set_artwork_override(&pool, "album", &alb_empty_local.id, "D:/old.jpg")
        .await
        .unwrap();
    IngestionRepository::set_metadata_override(
        &pool,
        "album",
        &alb_empty_local.id,
        "title",
        "\"Custom Empty\"",
        MetadataLayer::UserEdit,
    )
    .await
    .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &alb_empty_local.id)
        .await
        .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "alb:empty:512".into(),
            track_id: None,
            album_id: Some(alb_empty_local.id.clone()),
            source_kind: "cover".into(),
            mime_type: Some("image/jpeg".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/alb_empty_512.jpg".into(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    // Also insert an orphaned canonical_track with no referencing track_sources
    let ct_live = IngestionRepository::upsert_canonical_track_for_source(
        &pool,
        &saved_live.id,
        &alb_live.id,
        &saved_live,
        &["Orphan Artist".to_string()],
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO canonical_tracks (id, canonical_album_id, title, sort_title, artist_name, disc_number, track_number, duration_ms, created_at, updated_at) \
         VALUES ('ct-orphan', 'alb-live', 'Orphan CT', 'Orphan CT', 'Orphan Artist', 1, 9, 1000, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // 4. Empty Qobuz album (must NOT be pruned when provider_id_filter = Some("local"))
    let mut alb_empty_qobuz = CanonicalAlbum::new("Empty Qobuz Album", "Orphan Artist").unwrap();
    alb_empty_qobuz.id = "alb-empty-qobuz".into();
    let ver_empty_qobuz = AlbumVersion::new(
        &alb_empty_qobuz.id,
        ProviderKind::Qobuz,
        "qob-empty-1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_empty_qobuz.add_version(ver_empty_qobuz);
    LibraryRepository::insert_canonical_album(&pool, &alb_empty_qobuz, Some(&artist.id))
        .await
        .unwrap();

    // Verify get_album_detail filters out 0-track & missing-only versions BEFORE pruning
    let live_detail = LibraryRepository::get_album_detail(&pool, &alb_live.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live_detail.versions.len(), 1);
    assert_eq!(live_detail.versions[0].version.id, ver_live.id);
    assert_eq!(live_detail.album.versions.len(), 1);
    assert_eq!(live_detail.album.versions[0].id, ver_live.id);

    // Missing-only album has 0 present versions, so get_album_detail defensively returns None
    assert!(
        LibraryRepository::get_album_detail(&pool, &alb_missing.id)
            .await
            .unwrap()
            .is_none()
    );

    // Verify get_artist_detail returns only albums with >= 1 present track
    let art_detail = LibraryRepository::get_artist_detail(&pool, &artist.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(art_detail.albums.len(), 1);
    assert_eq!(art_detail.albums[0].id, alb_live.id);
    assert_eq!(art_detail.albums[0].versions.len(), 1);

    // Verify rebuild_search_index excludes empty & missing-only albums/tracks
    rebuild_search_index(&pool).await.unwrap();
    let fts_empty = search_library(&pool, "Empty Local Album").await.unwrap();
    assert!(fts_empty.is_empty());
    let fts_ghost = search_library(&pool, "Ghost Song").await.unwrap();
    assert!(fts_ghost.is_empty());
    let fts_live = search_library(&pool, "Present Song").await.unwrap();
    assert!(!fts_live.is_empty());

    // Verify ISRC fast path (indexed exact) and fallback (legacy lowercase hyphenated)
    let by_isrc_fast = LibraryRepository::find_canonical_album_ids_by_isrcs(
        &pool,
        &["GB-AYE-73-00001".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(by_isrc_fast, vec![alb_live.id.clone()]);

    let by_isrc_fallback =
        LibraryRepository::find_canonical_album_ids_by_isrcs(&pool, &["USLEG9900001".to_string()])
            .await
            .unwrap();
    assert_eq!(by_isrc_fallback, vec![alb_missing.id.clone()]);

    // Prune local orphans -> removes ver_orphan, ver_empty_local, alb_empty_local, ct-orphan; keeps Qobuz + live
    let rep_local = LibraryRepository::prune_orphan_albums_and_versions(&pool, Some("local"))
        .await
        .unwrap();
    assert_eq!(rep_local.versions_pruned, 2);
    assert_eq!(rep_local.albums_pruned, 1);
    assert_eq!(rep_local.canonical_tracks_pruned, 1);
    assert_eq!(
        rep_local.invalidated_artwork_paths,
        vec!["C:/cache/alb_empty_512.jpg".to_string()]
    );

    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_empty_local.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb_empty_local.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        IngestionRepository::get_overrides_for_entity(&pool, "album", &alb_empty_local.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !LibraryRepository::is_favorite(&pool, &prof.id, "album", &alb_empty_local.id)
            .await
            .unwrap()
    );
    // Live canonical track survives; orphan canonical track deleted
    assert!(
        IngestionRepository::get_canonical_track_with_sources(&pool, &ct_live.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        IngestionRepository::get_canonical_track_with_sources(&pool, "ct-orphan")
            .await
            .unwrap()
            .is_none()
    );
    // Qobuz empty album was untouched by local-scoped prune
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_empty_qobuz.id)
            .await
            .unwrap()
            .is_some()
    );

    // Unscoped prune cleans the remaining Qobuz orphan version + album
    let rep_all = LibraryRepository::prune_orphan_albums_and_versions(&pool, None)
        .await
        .unwrap();
    assert_eq!(rep_all.versions_pruned, 1);
    assert_eq!(rep_all.albums_pruned, 1);
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_empty_qobuz.id)
            .await
            .unwrap()
            .is_none()
    );
}
