use core_db::open_test_database;
use core_db::repository::library::{Artist, LibraryRepository, deterministic_artist_id};
use core_db::search::{rebuild_search_index, search_library, sync_artist_fts};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource,
};

#[tokio::test]
async fn test_library_repository_crud_cascade_and_batch() {
    let pool = open_test_database().await.unwrap();

    // 1. Artist CRUD
    let artist = Artist {
        id: "art-miles".into(),
        name: "Miles Davis".into(),
        sort_name: "Davis, Miles".into(),
        musicbrainz_id: Some("mb-miles-123".into()),
        biography: Some("Jazz trumpeter and composer".into()),
        image_path: None,
        preference: 0,
    };
    LibraryRepository::insert_artist(&pool, &artist)
        .await
        .unwrap();

    // Before any present tracks exist, find_artist_by_id resolves directly while
    // user-facing search_artists_by_name defensively filters out orphan artists.
    let fetched_artist = LibraryRepository::find_artist_by_id(&pool, "art-miles")
        .await
        .unwrap()
        .expect("artist should exist by id");
    assert_eq!(fetched_artist.name, "Miles Davis");
    assert!(
        LibraryRepository::search_artists_by_name(&pool, "Miles")
            .await
            .unwrap()
            .is_empty()
    );

    // 2. Canonical Album & Version
    let format = AudioFormat::pcm(AudioCodec::Flac, 96000, 24, 2).unwrap();
    let mut album = CanonicalAlbum::new("Kind of Blue", "Miles Davis")
        .unwrap()
        .with_release_year(1959)
        .unwrap();
    album.id = "alb-kob".into();

    let version = AlbumVersion::new(
        &album.id,
        ProviderKind::Qobuz,
        "qobuz-kob-hi-res",
        format.clone(),
    )
    .unwrap()
    .with_edition_label("Remastered 2013");
    album.add_version(version);

    LibraryRepository::insert_canonical_album(&pool, &album, Some("art-miles"))
        .await
        .unwrap();

    let fetched_album = LibraryRepository::find_canonical_album_by_id(&pool, "alb-kob")
        .await
        .unwrap()
        .expect("album should exist");
    assert_eq!(fetched_album.title, "Kind of Blue");
    assert_eq!(fetched_album.artist_name, "Miles Davis");
    assert_eq!(fetched_album.versions.len(), 1);
    assert_eq!(
        fetched_album.versions[0].edition_label.as_deref(),
        Some("Remastered 2013")
    );

    // 3. Batch insert 500 tracks into this version
    let version_id = &fetched_album.versions[0].id;
    let mut batch_tracks = Vec::with_capacity(500);
    for i in 1..=500 {
        batch_tracks.push(
            TrackSource::new(
                version_id,
                ProviderKind::Qobuz,
                format!("ext-track-{}", i),
                format!("Track Title {}", i),
                1,
                i,
                180_000,
                format.clone(),
            )
            .unwrap(),
        );
    }

    LibraryRepository::insert_track_sources_batch(&pool, &batch_tracks)
        .await
        .unwrap();

    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track_sources WHERE version_id = ?")
        .bind(version_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count.0, 500);

    // Once present tracks exist, search_artists_by_name surfaces Miles Davis.
    let search_res = LibraryRepository::search_artists_by_name(&pool, "Miles")
        .await
        .unwrap();
    assert_eq!(search_res.len(), 1);
    assert_eq!(search_res[0].id, "art-miles");

    // 4. Album Credits
    LibraryRepository::insert_album_credit(&pool, "alb-kob", "art-miles", "Trumpet, Bandleader")
        .await
        .unwrap();
    let credits = LibraryRepository::list_credits_for_album(&pool, "alb-kob")
        .await
        .unwrap();
    assert_eq!(credits.len(), 1);
    assert_eq!(credits[0].role, "Trumpet, Bandleader");
    assert_eq!(credits[0].artist_name.as_deref(), Some("Miles Davis"));

    // 5. Foreign Key Cascade: Deleting canonical album deletes versions and tracks
    LibraryRepository::delete_canonical_album(&pool, "alb-kob")
        .await
        .unwrap();

    let v_count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM album_versions WHERE canonical_album_id = 'alb-kob'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(v_count.0, 0);

    let t_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track_sources WHERE version_id = ?")
        .bind(version_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(t_count.0, 0);
}

#[tokio::test]
async fn test_fts5_search_ranking_and_sanitization() {
    let pool = open_test_database().await.unwrap();

    // 1. Insert directly into search_fts using sync helpers
    let mut tx = pool.begin().await.unwrap();
    sync_artist_fts(
        &mut tx,
        "art-floyd",
        "Pink Floyd",
        Some("Progressive rock band"),
    )
    .await
    .unwrap();
    sync_artist_fts(
        &mut tx,
        "art-daft",
        "Daft Punk",
        Some("Electronic music duo"),
    )
    .await
    .unwrap();
    sync_artist_fts(
        &mut tx,
        "art-sakamoto",
        "坂本龍一",
        Some("Japanese composer"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // 2. Search exact and prefix
    let res1 = search_library(&pool, "Pink Floyd").await.unwrap();
    assert!(!res1.is_empty());
    assert_eq!(res1[0].entity_id, "art-floyd");

    let res2 = search_library(&pool, "Daft").await.unwrap();
    assert!(!res2.is_empty());
    assert_eq!(res2[0].entity_id, "art-daft");

    let res3 = search_library(&pool, "坂本").await.unwrap();
    assert!(!res3.is_empty());
    assert_eq!(res3[0].entity_id, "art-sakamoto");

    // 3. Toxic query sanitization resilience:
    // User query with punctuation and reserved keywords executes safely without SQL errors
    let toxic = "Pink (Floyd) \"Dark*Side: AND OR NOT ^test";
    let toxic_res = search_library(&pool, toxic).await.unwrap();
    // Query execution is valid and does not error
    let _ = toxic_res;

    // Toxic query matching Pink Floyd executes safely and matches
    let toxic_match = "Pink (Floyd)* AND OR NOT";
    let match_res = search_library(&pool, toxic_match).await.unwrap();
    assert!(!match_res.is_empty());
    assert_eq!(match_res[0].entity_id, "art-floyd");

    // 4. Empty and whitespace queries return empty Vec
    assert!(search_library(&pool, "").await.unwrap().is_empty());
    assert!(search_library(&pool, "   ").await.unwrap().is_empty());
    assert!(
        search_library(&pool, "::: +++ --- ***")
            .await
            .unwrap()
            .is_empty()
    );

    // 5. Rebuild search index test
    let count = rebuild_search_index(&pool).await.unwrap();
    assert_eq!(count, 0); // No relational data inserted yet
}

#[tokio::test]
async fn test_unicode_deterministic_artist_ids_and_file_cache_info() {
    let pool = open_test_database().await.unwrap();

    let id_sakamoto = deterministic_artist_id("坂本龍");
    let id_eason = deterministic_artist_id("陳奕迅");
    assert_ne!(id_sakamoto, id_eason);
    assert!(id_sakamoto.starts_with("art:"));
    assert_eq!(id_sakamoto.len(), 36);
    assert_eq!(
        LibraryRepository::deterministic_artist_id("  Pink   Floyd "),
        deterministic_artist_id("PINK FLOYD")
    );
    assert_eq!(
        deterministic_artist_id("  Café  "),
        deterministic_artist_id("CAFÉ")
    );

    let a1 = LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "坂本龍", None, None, None)
        .await
        .unwrap();
    let a2 = LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "陳奕迅", None, None, None)
        .await
        .unwrap();
    assert_ne!(a1.id, a2.id);

    // Non-ASCII case variants collapse to the same row without PK collision
    let c1 = LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "  Café  ", None, None, None)
        .await
        .unwrap();
    let c2 = LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "CAFÉ",
        None,
        Some("French band"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(c1.id, c2.id);
    assert_eq!(c2.biography.as_deref(), Some("French band"));

    // File cache info lookup/list/update
    let album = CanonicalAlbum::new("Cache Album", "坂本龍").unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, Some(&a1.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "v-cache",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();
    let trk = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/c1.flac",
        "Cache Track",
        1,
        1,
        100_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &trk,
        None,
        Some(1_700_000_001),
        Some(4096),
        Some("sha-1"),
    )
    .await
    .unwrap();

    let info = LibraryRepository::get_track_file_cache_info(&pool, "local", "D:/Music/c1.flac")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.track_id, trk.id);
    assert_eq!(info.file_mtime, Some(1_700_000_001));
    assert_eq!(info.file_size, Some(4096));
    assert_eq!(info.metadata_hash.as_deref(), Some("sha-1"));

    assert!(
        LibraryRepository::update_track_file_cache_info(
            &pool,
            &trk.id,
            Some(1_700_000_999),
            Some(8192),
            Some("sha-2")
        )
        .await
        .unwrap()
    );
    let list = LibraryRepository::list_track_file_cache_info(&pool, "local")
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].file_mtime, Some(1_700_000_999));
    assert_eq!(list[0].file_size, Some(8192));
    assert_eq!(list[0].metadata_hash.as_deref(), Some("sha-2"));
}
