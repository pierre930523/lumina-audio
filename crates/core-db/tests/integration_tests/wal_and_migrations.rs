use core_db::repository::library::{Artist, LibraryRepository};
use core_db::repository::profile::ProfileRepository;
use core_db::{open_database, open_test_database};
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, Profile, ProviderKind, TrackSource};
use std::sync::Arc;
use tempfile::tempdir;

#[tokio::test]
async fn test_wal_pool_and_migration_idempotency() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("wal_test.db");

    // 1. First open: runs migrations, sets WAL mode
    let pool = open_database(&db_path).await.unwrap();

    let journal_mode: (String,) = sqlx::query_as("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(journal_mode.0.to_lowercase(), "wal");

    let busy_timeout: (i64,) = sqlx::query_as("PRAGMA busy_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(busy_timeout.0, 5000);

    let foreign_keys: (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys.0, 1);

    // 2. Migration idempotency: close and re-open on the same path
    drop(pool);
    let pool2 = open_database(&db_path).await.unwrap();

    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool2)
    .await
    .unwrap();

    let table_names: Vec<String> = tables.into_iter().map(|(t,)| t).collect();
    assert!(table_names.contains(&"profiles".to_string()));
    assert!(table_names.contains(&"artists".to_string()));
    assert!(table_names.contains(&"canonical_albums".to_string()));
    assert!(table_names.contains(&"album_versions".to_string()));
    assert!(table_names.contains(&"track_sources".to_string()));
    assert!(table_names.contains(&"album_credits".to_string()));
    assert!(table_names.contains(&"profile_favorites".to_string()));
    assert!(table_names.contains(&"play_history".to_string()));
    assert!(table_names.contains(&"paired_clients".to_string()));
    assert!(table_names.contains(&"search_fts".to_string()));
}

#[tokio::test]
async fn test_wal_concurrency_stress_16_tasks_8_conns() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("concurrency_stress.db");
    let pool = Arc::new(open_database(&db_path).await.unwrap());

    // Initialize one default profile
    ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "initial_profile".into(),
            name: "Initial".into(),
            avatar_color: "#007AFF".into(),
            is_default: true,
        },
    )
    .await
    .unwrap();

    let mut handles = Vec::new();

    // Spawn 16 concurrent tasks contending on the 8 pooled connections
    for i in 0..16 {
        let pool = Arc::clone(&pool);
        let handle = tokio::spawn(async move {
            let artist = Artist {
                id: format!("art-concurrent-{}", i),
                name: format!("Artist {}", i),
                sort_name: format!("Artist {}", i),
                musicbrainz_id: Some(format!("mb-id-{}", i)),
                biography: Some("Concurrent artist test bio".into()),
                image_path: None,
                preference: 0,
            };

            // Concurrent insert
            LibraryRepository::insert_artist(&pool, &artist)
                .await
                .unwrap();

            // Concurrent read
            let retrieved = LibraryRepository::find_artist_by_id(&pool, &artist.id)
                .await
                .unwrap()
                .expect("artist should be retrieved");
            assert_eq!(retrieved.name, artist.name);

            // Concurrent profile list
            let profiles = ProfileRepository::list_profiles(&pool).await.unwrap();
            assert!(!profiles.is_empty());
        });
        handles.push(handle);
    }

    for handle in handles {
        handle.await.expect("task should not panic or deadlock");
    }

    // Verify all 16 artists were persisted
    for i in 0..16 {
        let art_id = format!("art-concurrent-{}", i);
        let art = LibraryRepository::find_artist_by_id(&pool, &art_id)
            .await
            .unwrap();
        assert!(art.is_some());
    }
}

#[tokio::test]
async fn test_wal_concurrency_stress_64_tasks_8_conns() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("concurrency_stress_64.db");
    let pool = Arc::new(open_database(&db_path).await.unwrap());

    // Initialize two profiles
    ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "prof_stress_1".into(),
            name: "Initial Stress 1".into(),
            avatar_color: "#007AFF".into(),
            is_default: true,
        },
    )
    .await
    .unwrap();

    ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "prof_stress_2".into(),
            name: "Initial Stress 2".into(),
            avatar_color: "#34C759".into(),
            is_default: false,
        },
    )
    .await
    .unwrap();

    let mut handles = Vec::with_capacity(64);

    // Spawn 64 concurrent tasks executing update_profile and insert_artist
    // simultaneously across the 8 pooled connections.
    // Under BEGIN IMMEDIATE, all transactions acquire immediate writer locks,
    // guaranteeing ZERO SQLITE_BUSY_SNAPSHOT (code: 517) errors.
    for i in 0..64 {
        let pool = Arc::clone(&pool);
        let handle = tokio::spawn(async move {
            // Task executes insert_artist
            let artist = Artist {
                id: format!("art-concurrent-64-{}", i),
                name: format!("Artist 64-{}", i),
                sort_name: format!("Artist 64-{}", i),
                musicbrainz_id: Some(format!("mb-64-{}", i)),
                biography: Some("Concurrent 64-task WAL stress artist".into()),
                image_path: None,
                preference: 0,
            };
            LibraryRepository::insert_artist(&pool, &artist)
                .await
                .expect("insert_artist must succeed without SQLITE_BUSY_SNAPSHOT");

            // Task concurrently executes update_profile (multi-statement transaction)
            let target_id = if i % 2 == 0 {
                "prof_stress_1"
            } else {
                "prof_stress_2"
            };
            let update = Profile {
                id: target_id.to_string(),
                name: format!("Updated Profile Task {}", i),
                avatar_color: format!("#{:06X}", (i * 31337) % 0xFFFFFF),
                is_default: true,
            };

            ProfileRepository::update_profile(&pool, &update)
                .await
                .expect("update_profile must succeed without SQLITE_BUSY_SNAPSHOT");

            // Verify read consistency
            let fetched = LibraryRepository::find_artist_by_id(&pool, &artist.id)
                .await
                .expect("find_artist must succeed");
            assert!(fetched.is_some());
        });
        handles.push(handle);
    }

    // Await all 64 tasks; ensure 0 panics, 0 deadlocks, 0 SQLITE_BUSY_SNAPSHOT errors
    for handle in handles {
        handle.await.expect("task must not panic or abort");
    }

    // Verify all 64 artists exist in the database
    for i in 0..64 {
        let art_id = format!("art-concurrent-64-{}", i);
        let art = LibraryRepository::find_artist_by_id(&pool, &art_id)
            .await
            .unwrap();
        assert!(art.is_some(), "Artist {} must exist", art_id);
    }

    // Verify profiles table is consistent and has exactly one default profile
    let default_prof = ProfileRepository::get_default_profile(&pool)
        .await
        .expect("must have exactly one default profile");
    assert!(default_prof.is_default);
}

#[tokio::test]
async fn test_migration_0002_replaygain_and_preferences() {
    let pool = open_test_database().await.unwrap();

    // Verify migration 0002 tables exist
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let table_names: Vec<String> = tables.into_iter().map(|(t,)| t).collect();
    assert!(table_names.contains(&"zones".to_string()));
    assert!(table_names.contains(&"provider_configs".to_string()));
    assert!(table_names.contains(&"app_preferences".to_string()));

    // Setup album, version, track with ReplayGain tags
    let artist = Artist {
        id: "art-rg".into(),
        name: "Radiohead".into(),
        sort_name: "Radiohead".into(),
        musicbrainz_id: None,
        biography: None,
        image_path: None,
        preference: 0,
    };
    LibraryRepository::insert_artist(&pool, &artist)
        .await
        .unwrap();

    let album = CanonicalAlbum::new("OK Computer", "Radiohead").unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, Some(&artist.id))
        .await
        .unwrap();

    let version = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "loc-okc",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &version)
        .await
        .unwrap();

    let track1 = TrackSource::new(
        &version.id,
        ProviderKind::Local,
        "loc-trk-1",
        "Airbag",
        1,
        1,
        284_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_replay_gain(Some(-7.2), Some(-8.1), Some(0.95), Some(0.99));

    let track2 = TrackSource::new(
        &version.id,
        ProviderKind::Local,
        "loc-trk-2",
        "Paranoid Android",
        1,
        2,
        383_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_replay_gain(Some(-6.5), Some(-8.1), Some(0.97), Some(0.99));

    LibraryRepository::insert_track_source(&pool, &track1)
        .await
        .unwrap();
    LibraryRepository::insert_track_sources_batch(&pool, std::slice::from_ref(&track2))
        .await
        .unwrap();

    let fetched1 = LibraryRepository::find_track_source_by_id(&pool, &track1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched1.replay_gain_track_db, Some(-7.2));
    assert_eq!(fetched1.replay_gain_album_db, Some(-8.1));
    assert_eq!(fetched1.replay_gain_track_peak, Some(0.95));
    assert_eq!(fetched1.replay_gain_album_peak, Some(0.99));

    let updated = LibraryRepository::update_track_source_replay_gain(
        &pool,
        &track2.id,
        Some(-5.0),
        Some(-6.0),
        Some(0.88),
        Some(0.92),
    )
    .await
    .unwrap();
    assert!(updated);

    let fetched2 = LibraryRepository::find_track_source_by_id(&pool, &track2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched2.replay_gain_track_db, Some(-5.0));
    assert_eq!(fetched2.replay_gain_album_db, Some(-6.0));
    assert_eq!(fetched2.replay_gain_track_peak, Some(0.88));
    assert_eq!(fetched2.replay_gain_album_peak, Some(0.92));

    // App preferences roundtrip
    assert_eq!(
        LibraryRepository::get_preference(&pool, "active_zone")
            .await
            .unwrap(),
        None
    );
    LibraryRepository::set_preference(&pool, "active_zone", "zone-main")
        .await
        .unwrap();
    assert_eq!(
        LibraryRepository::get_preference(&pool, "active_zone")
            .await
            .unwrap()
            .as_deref(),
        Some("zone-main")
    );
    LibraryRepository::set_preference(&pool, "active_zone", "zone-desk")
        .await
        .unwrap();
    assert_eq!(
        LibraryRepository::get_preference(&pool, "active_zone")
            .await
            .unwrap()
            .as_deref(),
        Some("zone-desk")
    );
}

#[tokio::test]
async fn test_migration_0003_schema_and_pre0003_backfill() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("backfill_0003.db");

    // Simulate a pre-0003 database by running only migrations 0001 and 0002 first
    {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pre_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();

        let m1 = include_str!("../../migrations/0001_init.sql");
        let m2 = include_str!("../../migrations/0002_replaygain_and_zones.sql");
        sqlx::raw_sql(m1).execute(&pre_pool).await.unwrap();
        sqlx::raw_sql(m2).execute(&pre_pool).await.unwrap();

        // Seed _sqlx_migrations for 1 & 2? Actually let's test applying 0003 raw SQL directly
        // on the pre-0003 seeded rows, AND verify open_test_database creates all 0003 tables/columns.
        sqlx::query("INSERT INTO artists (id, name, sort_name) VALUES ('a1', 'Artist', 'Artist')")
            .execute(&pre_pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO canonical_albums (id, title, sort_title, primary_artist_id, created_at) \
             VALUES ('alb1', 'Surround DSD', 'Surround DSD', 'a1', '2026-01-01T00:00:00Z')",
        )
        .execute(&pre_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO album_versions (id, canonical_album_id, provider_id, external_album_id, \
             codec, sample_rate_hz, bit_depth, channels, is_dsd) \
             VALUES ('v1', 'alb1', 'local', 'ext-v1', 'dsf', 2822400, 1, 6, 1)",
        )
        .execute(&pre_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO track_sources (id, version_id, provider_id, external_track_id, title, \
             disc_number, track_number, duration_ms, sample_rate_hz, bit_depth, codec) \
             VALUES ('t1', 'v1', 'local', 'D:/dsd.dsf', 'DSD Track', 1, 1, 100000, 2822400, 1, 'dsf')",
        )
        .execute(&pre_pool)
        .await
        .unwrap();

        let m3 = include_str!("../../migrations/0003_metadata_artwork_cache.sql");
        sqlx::raw_sql(m3).execute(&pre_pool).await.unwrap();

        let row: (i64, i32) =
            sqlx::query_as("SELECT channels, is_dsd FROM track_sources WHERE id = 't1'")
                .fetch_one(&pre_pool)
                .await
                .unwrap();
        assert_eq!(row.0, 6);
        assert_eq!(row.1, 1);
    }

    // Also verify normal open_test_database creates 0003 tables cleanly
    let pool = open_test_database().await.unwrap();
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let names: Vec<String> = tables.into_iter().map(|(n,)| n).collect();
    assert!(names.contains(&"artwork_cache".to_string()));
    assert!(names.contains(&"artwork_overrides".to_string()));
}
