use core_db::repository::ingestion::IngestionRepository;
use core_db::repository::library::{Artist, LibraryRepository};
use core_db::{CatalogQueryRepository, ImmediateTx, open_test_database};
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource};

#[tokio::test]
async fn test_update_canonical_album_core_tx_updates_all_core_fields_and_preserves_optionals() {
    let pool = open_test_database().await.unwrap();

    let art_old =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Old Artist", None, None, None)
            .await
            .unwrap();
    let art_new =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "New Artist", None, None, None)
            .await
            .unwrap();

    let mut album = CanonicalAlbum::new("Old Title", "Old Artist")
        .unwrap()
        .with_release_year(1999)
        .unwrap();
    album.album_artist = Some("Old Album Artist".to_string());
    album.cover_url = Some("/covers/old.jpg".to_string());
    let ver = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "local::album-core-test",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    album.add_version(ver.clone());
    LibraryRepository::insert_canonical_album(&pool, &album, Some(&art_old.id))
        .await
        .unwrap();

    let trk = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "F:/CD/Album/01.flac",
        "Track 1",
        1,
        1,
        180_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk)
        .await
        .unwrap();

    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::update_canonical_album_core_tx(
        tx.conn(),
        &album.id,
        "The New Title",
        &CanonicalAlbum::derive_sort_title("The New Title"),
        Some(&art_new.id),
        Some("New Album Artist"),
        Some(2024),
        Some("012345678901"),
        Some("mb-rg-123"),
        Some("/covers/new.jpg"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let detail = LibraryRepository::get_album_detail(&pool, &album.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "The New Title");
    assert_eq!(detail.album.sort_title, "New Title");
    assert_eq!(detail.album.artist_name, "New Artist");
    assert_eq!(
        detail.album.album_artist.as_deref(),
        Some("New Album Artist")
    );
    assert_eq!(detail.album.release_year, Some(2024));
    assert_eq!(
        detail.album.musicbrainz_release_group_id.as_deref(),
        Some("mb-rg-123")
    );
    assert_eq!(detail.album.cover_url.as_deref(), Some("/covers/new.jpg"));

    let (norm_t, norm_a, upc, merged_cover): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT normalized_title, normalized_artist, upc, merged_cover_path \
         FROM canonical_albums WHERE id = ?",
    )
    .bind(&album.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(norm_t.as_deref(), Some("the new title"));
    assert_eq!(norm_a.as_deref(), Some("new artist"));
    assert_eq!(upc.as_deref(), Some("012345678901"));
    assert_eq!(merged_cover.as_deref(), Some("/covers/new.jpg"));

    // Passing empty/None for cover/upc/mbid preserves existing cover/upc/mbid while clearing year & album_artist
    let mut tx2 = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::update_canonical_album_core_tx(
        tx2.conn(),
        &album.id,
        "Final Title",
        "Final Title",
        Some(&art_new.id),
        None,
        None,
        None,
        None,
        Some("   "),
    )
    .await
    .unwrap();
    tx2.commit().await.unwrap();

    let detail2 = LibraryRepository::get_album_detail(&pool, &album.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail2.album.title, "Final Title");
    assert_eq!(detail2.album.album_artist, None);
    assert_eq!(detail2.album.release_year, None);
    assert_eq!(detail2.album.cover_url.as_deref(), Some("/covers/new.jpg"));
    assert_eq!(
        detail2.album.musicbrainz_release_group_id.as_deref(),
        Some("mb-rg-123")
    );
}

#[tokio::test]
async fn test_artist_upsert_updates_casing_and_nfc_normalization() {
    let pool = open_test_database().await.unwrap();

    // 1. Deterministic ID match (casing + NFD -> NFC)
    let a1 = LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "cafe\u{0301} tacvba",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(a1.name, "caf\u{00e9} tacvba");

    let a2 = LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "Caf\u{00e9} Tacvba",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(a2.id, a1.id);
    assert_eq!(a2.name, "Caf\u{00e9} Tacvba");

    // 2. Legacy non-deterministic ID match via LOWER(name) = LOWER(?)
    let legacy = Artist {
        id: "legacy-artist-uuid-1".to_string(),
        name: "the beatles".to_string(),
        sort_name: "beatles".to_string(),
        musicbrainz_id: None,
        biography: None,
        image_path: None,
        preference: 0,
    };
    LibraryRepository::insert_artist(&pool, &legacy)
        .await
        .unwrap();

    let updated =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "The Beatles", None, None, None)
            .await
            .unwrap();
    assert_eq!(updated.id, "legacy-artist-uuid-1");
    assert_eq!(updated.name, "The Beatles");
    assert_eq!(updated.sort_name, "Beatles");
}

#[tokio::test]
async fn test_canonical_track_overwrites_tags_and_replaces_track_artists() {
    let pool = open_test_database().await.unwrap();

    let alb1 = CanonicalAlbum::new("Album One", "Artist Old").unwrap();
    let alb2 = CanonicalAlbum::new("Album Two", "Artist New").unwrap();
    LibraryRepository::insert_canonical_album(&pool, &alb1, None)
        .await
        .unwrap();
    LibraryRepository::insert_canonical_album(&pool, &alb2, None)
        .await
        .unwrap();

    let ver = AlbumVersion::new(
        &alb1.id,
        ProviderKind::Local,
        "local::ct-test",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();

    let track_v1 = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "F:/CD/01.flac",
        "Old Track",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_artist_name("Old Performer")
    .with_album_artist("Old Album Artist")
    .with_genre("Soundtrack")
    .with_composer("Old Composer")
    .with_isrc("USOLD0000001")
    .unwrap();
    let saved = LibraryRepository::insert_track_source(&pool, &track_v1)
        .await
        .unwrap();

    let ct_before = IngestionRepository::upsert_canonical_track_for_source(
        &pool,
        &saved.id,
        &alb1.id,
        &saved,
        &["Old Performer".to_string(), "Stale Guest".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(ct_before.title, "Old Track");
    assert_eq!(ct_before.genre.as_deref(), Some("Soundtrack"));
    assert_eq!(ct_before.artist_names, vec!["Old Performer", "Stale Guest"]);

    // Update all fields, move canonical_album_id to alb2, clear genre & composer, replace artists
    let mut track_v2 = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "F:/CD/01.flac",
        "The New Track",
        2,
        5,
        245_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_artist_name("Fresh Performer")
    .with_album_artist("Fresh Album Artist")
    .with_isrc("USNEW0000002")
    .unwrap();
    track_v2.genre = None;
    track_v2.composer = None;

    let ct_after = IngestionRepository::upsert_canonical_track_for_source(
        &pool,
        &saved.id,
        &alb2.id,
        &track_v2,
        &["Fresh Performer".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(ct_after.id, ct_before.id);
    assert_eq!(ct_after.canonical_album_id, alb2.id);
    assert_eq!(ct_after.title, "The New Track");
    assert_eq!(ct_after.sort_title, "New Track");
    assert_eq!(ct_after.artist_name, "Fresh Performer");
    assert_eq!(ct_after.album_artist.as_deref(), Some("Fresh Album Artist"));
    assert_eq!(ct_after.disc_number, 2);
    assert_eq!(ct_after.track_number, 5);
    assert_eq!(ct_after.duration_ms, 245_000);
    assert_eq!(ct_after.isrc.as_deref(), Some("USNEW0000002"));
    assert_eq!(ct_after.genre, None);
    assert_eq!(ct_after.composer, None);
    assert_eq!(ct_after.artist_names, vec!["Fresh Performer"]);
}

#[tokio::test]
async fn test_update_track_source_cache_and_lyrics_clears_removed_lyrics_and_dir_invalidation() {
    let pool = open_test_database().await.unwrap();

    let album = CanonicalAlbum::new("Lyrics Album", "Artist").unwrap();
    let ver = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "local::lyrics-test",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, None)
        .await
        .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();

    let t_in = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "f:/cd/Album/01.flac",
        "Inside CD",
        1,
        1,
        180_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let t_out = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "d:/other/01.flac",
        "Outside CD",
        1,
        2,
        180_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let saved_in = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &t_in,
        Some("[00:01.00] Old lyrics"),
        Some(1700),
        Some(1000),
        Some("h1"),
    )
    .await
    .unwrap();
    let _saved_out = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &t_out,
        None,
        Some(1700),
        Some(2000),
        Some("h2"),
    )
    .await
    .unwrap();

    // Clearing lyrics via update_track_source_cache_and_lyrics_tx sets embedded_lyrics = NULL
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::update_track_source_cache_and_lyrics_tx(
        tx.conn(),
        "local",
        "f:/cd/Album/01.flac",
        1800,
        1100,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let (lyrics_after,): (Option<String>,) =
        sqlx::query_as("SELECT embedded_lyrics FROM track_sources WHERE id = ?")
            .bind(&saved_in.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(lyrics_after, None);

    // Windows drive-casing mismatch: invalidate "F:\CD\" must match "f:/cd/Album/01.flac"
    CatalogQueryRepository::invalidate_local_dir_mtime_cache(&pool, r"F:\CD\")
        .await
        .unwrap();

    let in_cache =
        LibraryRepository::get_track_file_cache_info(&pool, "local", "f:/cd/Album/01.flac")
            .await
            .unwrap()
            .unwrap();
    let out_cache =
        LibraryRepository::get_track_file_cache_info(&pool, "local", "d:/other/01.flac")
            .await
            .unwrap()
            .unwrap();
    assert!(in_cache.file_mtime.is_none());
    assert!(in_cache.file_size.is_none());
    assert_eq!(out_cache.file_mtime, Some(1700));
    assert_eq!(out_cache.file_size, Some(2000));
}
