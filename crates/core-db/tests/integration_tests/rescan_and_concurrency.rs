use core_db::repository::library::{
    LibraryRepository, deterministic_artist_id, normalize_match_key,
};
use core_db::repository::profile::ProfileRepository;
use core_db::{open_database, open_test_database};
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, Profile, ProviderKind, TrackSource};
use std::collections::HashSet;
use std::sync::Arc;
use tempfile::tempdir;

#[tokio::test]
async fn test_rescan_clears_removed_tags_and_preserves_id_and_play_history() {
    let pool = open_test_database().await.unwrap();
    let prof = ProfileRepository::create_profile(
        &pool,
        &Profile::new("Rescan Tester", "#112233", true).unwrap(),
    )
    .await
    .unwrap();

    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Test Artist", None, None, None)
            .await
            .unwrap();
    let album = CanonicalAlbum::new("Rescan Album", "Test Artist").unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, Some(&artist.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "v-rescan",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();

    let initial = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Original Title",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_isrc("USRC17607839")
    .unwrap()
    .with_replay_gain(Some(-5.5), Some(-6.0), Some(0.95), Some(0.98))
    .with_artist_name("Track Artist")
    .with_album_artist("Album Artist")
    .with_genre("Jazz")
    .with_composer("Composer X");

    let persisted_1 = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &initial,
        Some("Old Lyrics"),
        Some(1000),
        Some(2000),
        Some("h1"),
    )
    .await
    .unwrap();
    assert!(persisted_1.has_lyrics);

    // Record play history against initial.id
    LibraryRepository::record_play(&pool, &prof.id, &persisted_1.id, 90_000)
        .await
        .unwrap();

    // Rescan with a brand new TrackSource struct (different in-memory UUID) and cleared tags
    let rescanned = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Updated Title",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();

    let persisted_2 = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &rescanned,
        None,
        Some(1001),
        Some(2001),
        Some("h2"),
    )
    .await
    .unwrap();

    // Must preserve original DB row ID so play_history FK remains intact
    assert_eq!(persisted_2.id, persisted_1.id);
    assert!(!persisted_2.has_lyrics);

    let reloaded = LibraryRepository::find_track_source_by_id(&pool, &persisted_1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.title, "Updated Title");
    assert_eq!(reloaded.isrc, None);
    assert_eq!(reloaded.replay_gain_track_db, None);
    assert_eq!(reloaded.replay_gain_album_db, None);
    assert_eq!(reloaded.replay_gain_track_peak, None);
    assert_eq!(reloaded.replay_gain_album_peak, None);
    assert_eq!(reloaded.artist_name, None);
    assert_eq!(reloaded.album_artist, None);
    assert_eq!(reloaded.genre, None);
    assert_eq!(reloaded.composer, None);
    assert!(!reloaded.has_lyrics);
    assert_eq!(
        LibraryRepository::get_track_embedded_lyrics(&pool, &persisted_1.id)
            .await
            .unwrap(),
        None
    );

    // Also verify insert_track_source clears nullable tags without COALESCE
    let with_isrc = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Updated Title 2",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_isrc("GBAYE7300001")
    .unwrap()
    .with_genre("Rock");
    LibraryRepository::insert_track_source(&pool, &with_isrc)
        .await
        .unwrap();
    let after_set = LibraryRepository::find_track_source_by_id(&pool, &persisted_1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_set.isrc.as_deref(), Some("GBAYE7300001"));
    assert_eq!(after_set.genre.as_deref(), Some("Rock"));

    let cleared = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Updated Title 3",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let cleared_ret = LibraryRepository::insert_track_source(&pool, &cleared)
        .await
        .unwrap();
    assert_eq!(cleared_ret.id, persisted_1.id);
    let after_clear = LibraryRepository::find_track_source_by_id(&pool, &persisted_1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_clear.isrc, None);
    assert_eq!(after_clear.genre, None);

    // Play history survived every rescan upsert
    let hist = LibraryRepository::get_recent_history(&pool, &prof.id, 10)
        .await
        .unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].track_source_id, persisted_1.id);

    // Whitespace-only (\n, \t, \r, space) embedded_lyrics must report has_lyrics == false
    // both on upsert return and across all DB SELECT paths.
    let ws_track = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Whitespace Lyrics Track",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_isrc("USRC17607840")
    .unwrap();
    let persisted_ws = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &ws_track,
        Some("  \n\t\r  "),
        Some(1002),
        Some(2002),
        Some("h3"),
    )
    .await
    .unwrap();
    assert!(!persisted_ws.has_lyrics);
    let by_id_ws = LibraryRepository::find_track_source_by_id(&pool, &persisted_1.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!by_id_ws.has_lyrics);
    let by_ver_ws = LibraryRepository::find_track_sources_by_version(&pool, &ver.id)
        .await
        .unwrap();
    assert!(!by_ver_ws[0].has_lyrics);
    let by_isrc_ws = LibraryRepository::find_track_sources_by_isrc(&pool, "USRC17607840")
        .await
        .unwrap();
    assert!(!by_isrc_ws[0].has_lyrics);

    // insert_track_source preserves DB embedded_lyrics and reflects true DB has_lyrics on return
    let with_real_lyrics = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &ws_track,
        Some("[00:01.00] Real lyrics line"),
        Some(1003),
        Some(2003),
        Some("h4"),
    )
    .await
    .unwrap();
    assert!(with_real_lyrics.has_lyrics);

    let update_without_lyrics_flag = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        "D:/Music/rescan.flac",
        "Updated Title Keeping Lyrics",
        1,
        1,
        200_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    assert!(!update_without_lyrics_flag.has_lyrics);
    let persisted_kept_lyrics =
        LibraryRepository::insert_track_source(&pool, &update_without_lyrics_flag)
            .await
            .unwrap();
    assert!(persisted_kept_lyrics.has_lyrics);
}

#[tokio::test]
async fn test_concurrent_upsert_artist_by_mbid_or_name_no_toctou_race() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("concurrent_artists.db");
    let pool = open_database(&db_path).await.unwrap();

    // 16 concurrent tasks racing on the exact same unseen Unicode artist
    let barrier_name = Arc::new(tokio::sync::Barrier::new(16));
    let mut handles = Vec::with_capacity(16);
    for _ in 0..16 {
        let pool_cloned = pool.clone();
        let barrier = Arc::clone(&barrier_name);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            LibraryRepository::upsert_artist_by_mbid_or_name(
                &pool_cloned,
                "Concurrent 坂本龍一",
                None,
                None,
                None,
            )
            .await
        }));
    }

    let expected_id = deterministic_artist_id("Concurrent 坂本龍一");
    for handle in handles {
        let artist = handle
            .await
            .unwrap()
            .expect("concurrent upsert should succeed");
        assert_eq!(artist.id, expected_id);
    }

    let count_name: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM artists WHERE id = ?")
        .bind(&expected_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count_name.0, 1);

    // 16 concurrent tasks racing on the same unseen MusicBrainz ID across varying name spellings
    let barrier_mbid = Arc::new(tokio::sync::Barrier::new(16));
    let mut mbid_handles = Vec::with_capacity(16);
    for idx in 0..16 {
        let pool_cloned = pool.clone();
        let barrier = Arc::clone(&barrier_mbid);
        let artist_name = if idx % 2 == 0 {
            "Concurrent MBID 坂本龍一"
        } else {
            "Ryuichi Sakamoto"
        };
        mbid_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            LibraryRepository::upsert_artist_by_mbid_or_name(
                &pool_cloned,
                artist_name,
                Some("mb-concurrent-sakamoto"),
                None,
                None,
            )
            .await
        }));
    }

    let mut mbid_ids = HashSet::new();
    for handle in mbid_handles {
        let artist = handle
            .await
            .unwrap()
            .expect("concurrent MBID upsert should succeed");
        mbid_ids.insert(artist.id);
    }
    assert_eq!(mbid_ids.len(), 1);

    let count_mbid: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM artists WHERE musicbrainz_id = ?")
            .bind("mb-concurrent-sakamoto")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count_mbid.0, 1);
}

#[tokio::test]
async fn test_normalize_match_key_nfkc_and_db_pragmas() {
    assert_eq!(
        normalize_match_key("  The Dark Side of the Moon! "),
        "the dark side of the moon"
    );
    // NFD vs NFC equivalence
    assert_eq!(
        normalize_match_key("Cafe\u{0301}"),
        normalize_match_key("Café")
    );
    assert_eq!(normalize_match_key("Cafe\u{0301}"), "café");
    // NFKC full-width compatibility and Japanese NFD vs NFC dakuten
    assert_eq!(normalize_match_key("Ａｌｂｕｍ　１"), "album 1");
    assert_eq!(
        normalize_match_key("カ\u{3099}ラ"),
        normalize_match_key("ガラ")
    );

    // Verify tuned SQLite pragmas on open_database
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("pragma_test.db");
    let pool = open_database(&db_path).await.unwrap();

    let busy: (i64,) = sqlx::query_as("PRAGMA busy_timeout")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(busy.0, 5_000);

    let cache_size: (i64,) = sqlx::query_as("PRAGMA cache_size")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(cache_size.0, -8_000);

    assert_eq!(pool.options().get_max_connections(), 8);
    assert_eq!(pool.options().get_min_connections(), 1);
    assert_eq!(
        pool.options().get_idle_timeout(),
        Some(std::time::Duration::from_secs(60))
    );

    let temp_store: (i64,) = sqlx::query_as("PRAGMA temp_store")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(temp_store.0, 2); // MEMORY

    let wal_ckpt: (i64,) = sqlx::query_as("PRAGMA wal_autocheckpoint")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(wal_ckpt.0, 2000);
}
