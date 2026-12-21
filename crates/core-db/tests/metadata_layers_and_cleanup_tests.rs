use core_db::{
    ImmediateTx, IngestionRepository, LibraryRepository, open_test_database, search_library,
};
use core_types::{
    AlbumMetadataLayer, AlbumVersion, AudioFormat, CanonicalAlbum, MetadataLayer, MetadataPolicy,
    ProviderKind, TrackMetadataLayer, TrackSource,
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
async fn test_three_layer_write_isolation_policy_and_revert() {
    let pool = open_test_database().await.unwrap();

    // Default global policy seeded by migration 0008 is 'file'
    assert_eq!(
        LibraryRepository::get_default_metadata_policy(&pool)
            .await
            .unwrap(),
        MetadataPolicy::File
    );

    let (_art_id, alb_id, _ver_id, trk_id) = seed_album_with_track(
        &pool,
        "Local Artist",
        "Local Album",
        "dir:/music/a",
        "Local Track",
        "/music/a/01.flac",
    )
    .await;

    // 1. Scanner writes file_meta_json ONLY
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::write_album_file_meta_tx(
        tx.conn(),
        &alb_id,
        &AlbumMetadataLayer {
            title: Some("File Album".to_string()),
            album_artist: Some("File Artist".to_string()),
            release_year: Some(1970),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    LibraryRepository::write_track_file_meta_tx(
        tx.conn(),
        &trk_id,
        &TrackMetadataLayer {
            title: Some("File Track".to_string()),
            artist_name: Some("File Artist".to_string()),
            album_title: Some("File Album".to_string()),
            genre: Some("Jazz".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // 2. Cloud enrichment writes cloud_meta_json ONLY (must not clobber file_meta_json)
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::write_album_cloud_meta_tx(
        tx.conn(),
        &alb_id,
        &AlbumMetadataLayer {
            title: Some("Cloud Album".to_string()),
            album_artist: Some("Cloud Artist".to_string()),
            release_year: Some(1971),
            editorial_bio: Some("Acclaimed classic".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Under default policy 'file', file tags win for title/artist/year, cloud fills editorial_bio
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "File Album");
    assert_eq!(detail.album.artist_name, "File Artist");
    assert_eq!(detail.album.release_year, Some(1970));
    assert_eq!(detail.meta_policy, MetadataPolicy::Inherit);
    assert!(!detail.has_user_edits);

    // 3. Switch per-album policy to 'cloud' -> effective columns + primary_artist_id + FTS update
    LibraryRepository::set_entity_meta_policy(&pool, "album", &alb_id, MetadataPolicy::Cloud)
        .await
        .unwrap();
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "Cloud Album");
    assert_eq!(detail.album.artist_name, "Cloud Artist");
    assert_eq!(detail.album.release_year, Some(1971));
    assert_eq!(detail.meta_policy, MetadataPolicy::Cloud);

    let hits = search_library(&pool, "Cloud Album").await.unwrap();
    assert!(hits.iter().any(|h| h.entity_id == alb_id));

    // 4. User edit wins even under 'cloud' policy, and sets has_user_edits = true
    LibraryRepository::set_entity_user_edits(
        &pool,
        "album",
        &alb_id,
        r#"{"title":"User Custom Title"}"#,
    )
    .await
    .unwrap();
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "User Custom Title");
    assert_eq!(detail.album.artist_name, "Cloud Artist");
    assert!(detail.has_user_edits);

    // 5. Switch back to 'inherit' and change global policy to 'cloud' vs 'file'
    LibraryRepository::set_entity_meta_policy(&pool, "album", &alb_id, MetadataPolicy::Inherit)
        .await
        .unwrap();
    LibraryRepository::set_default_metadata_policy(&pool, MetadataPolicy::Cloud)
        .await
        .unwrap();
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "User Custom Title"); // user edit still wins
    assert_eq!(detail.album.artist_name, "Cloud Artist");

    // 6. Revert user edits -> clears user_edits_json, restores policy-resolved title
    LibraryRepository::set_default_metadata_policy(&pool, MetadataPolicy::File)
        .await
        .unwrap();
    LibraryRepository::revert_entity_to_file_meta(&pool, "album", &alb_id)
        .await
        .unwrap();
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "File Album");
    assert_eq!(detail.album.artist_name, "File Artist");
    assert!(!detail.has_user_edits);

    // 7. Reject setting global policy to 'inherit'
    assert!(
        LibraryRepository::set_default_metadata_policy(&pool, MetadataPolicy::Inherit)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn test_legacy_overrides_bridge_and_track_album_reassignment() {
    let pool = open_test_database().await.unwrap();
    let (_art_id, alb_id, _ver_id, trk_id) = seed_album_with_track(
        &pool,
        "Original Artist",
        "Original Album",
        "dir:/music/orig",
        "Track One",
        "/music/orig/01.flac",
    )
    .await;

    // Legacy set_metadata_override updates user_edits_json & recomputes materialized columns
    IngestionRepository::set_metadata_override(
        &pool,
        "album",
        &alb_id,
        "title",
        r#""Legacy Edited Album""#,
        MetadataLayer::UserEdit,
    )
    .await
    .unwrap();
    let detail = LibraryRepository::get_album_detail(&pool, &alb_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "Legacy Edited Album");
    assert!(detail.has_user_edits);

    // Reassign track album_title via user_edits -> creates/links target album & version safely
    LibraryRepository::set_entity_user_edits(
        &pool,
        "track",
        &trk_id,
        r#"{"album_title":"Reassigned Album","artist_name":"New Track Artist"}"#,
    )
    .await
    .unwrap();
    let updated_track = LibraryRepository::find_track_source_by_id(&pool, &trk_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        updated_track.artist_name.as_deref(),
        Some("New Track Artist")
    );

    let target_albums = LibraryRepository::find_canonical_albums_by_normalized_key(
        &pool,
        "Reassigned Album",
        "Original Artist",
    )
    .await
    .unwrap();
    assert_eq!(target_albums.len(), 1);
}

#[tokio::test]
async fn test_migration_0008_backfills_file_meta_and_folds_legacy_overrides() {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let options = SqliteConnectOptions::new()
        .filename(":memory:")
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();

    for sql in [
        include_str!("../migrations/0001_init.sql"),
        include_str!("../migrations/0002_replaygain_and_zones.sql"),
        include_str!("../migrations/0003_metadata_artwork_cache.sql"),
        include_str!("../migrations/0004_l1_stream_cache.sql"),
        include_str!("../migrations/0005_l2_head_cache.sql"),
        include_str!("../migrations/0006_ingestion_layer.sql"),
        include_str!("../migrations/0007_library_indexes_and_integrity.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO artists (id, name, sort_name) VALUES ('art-1', 'Miles Davis', 'Miles Davis')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO canonical_albums (id, title, sort_title, primary_artist_id, album_artist, release_year, created_at) \
         VALUES ('alb-1', 'Kind of Blue', 'Kind of Blue', 'art-1', 'Miles Davis', 1959, '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO album_versions (id, canonical_album_id, provider_id, external_album_id, codec, sample_rate_hz, bit_depth) \
         VALUES ('ver-1', 'alb-1', 'local', 'dir:/kob', 'flac', 96000, 24)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track_sources (id, version_id, provider_id, external_track_id, title, disc_number, track_number, duration_ms, sample_rate_hz, bit_depth, codec, artist_name) \
         VALUES ('trk-1', 'ver-1', 'local', '/kob/01.flac', 'So What', 1, 1, 562000, 96000, 24, 'flac', 'Miles Davis')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Legacy overrides including both artist_name and album_artist on album (must NOT produce duplicate JSON keys)
    sqlx::query(
        "INSERT INTO metadata_overrides (entity_type, entity_id, field_name, value_json, source_layer, updated_at) VALUES \
         ('album', 'alb-1', 'title', '\"Kind of Blue (User)\"', 'user_edit', '2026-01-01T00:00:00Z'), \
         ('album', 'alb-1', 'artist_name', '\"Old Artist\"', 'user_edit', '2026-01-01T00:00:00Z'), \
         ('album', 'alb-1', 'album_artist', '\"Miles Davis Sextet\"', 'user_edit', '2026-01-01T00:00:00Z'), \
         ('album', 'alb-1', 'editorial_bio', '\"Masterpiece\"', 'cloud_enrichment', '2026-01-01T00:00:00Z'), \
         ('track', 'trk-1', 'genre', '\"Modal Jazz\"', 'user_edit', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Run migration 0008 on pre-populated DB
    sqlx::raw_sql(include_str!("../migrations/0008_three_layer_metadata.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let (file_raw, cloud_raw, user_raw, policy): (
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT file_meta_json, cloud_meta_json, user_edits_json, meta_policy \
             FROM canonical_albums WHERE id = 'alb-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(policy, "inherit");
    let file_layer = AlbumMetadataLayer::from_json_opt(file_raw.as_deref()).unwrap();
    assert_eq!(file_layer.title.as_deref(), Some("Kind of Blue"));
    assert_eq!(file_layer.release_year, Some(1959));
    let cloud_layer = AlbumMetadataLayer::from_json_opt(cloud_raw.as_deref()).unwrap();
    assert_eq!(cloud_layer.editorial_bio.as_deref(), Some("Masterpiece"));
    let user_layer = AlbumMetadataLayer::from_json_opt(user_raw.as_deref()).unwrap();
    assert_eq!(user_layer.title.as_deref(), Some("Kind of Blue (User)"));
    assert_eq!(
        user_layer.album_artist.as_deref(),
        Some("Miles Davis Sextet")
    );

    let (t_file, t_user): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT file_meta_json, user_edits_json FROM track_sources WHERE id = 'trk-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let t_file_layer = TrackMetadataLayer::from_json_opt(t_file.as_deref()).unwrap();
    assert_eq!(t_file_layer.title.as_deref(), Some("So What"));
    assert_eq!(t_file_layer.album_title.as_deref(), Some("Kind of Blue"));
    let t_user_layer = TrackMetadataLayer::from_json_opt(t_user.as_deref()).unwrap();
    assert_eq!(t_user_layer.genre.as_deref(), Some("Modal Jazz"));
}
