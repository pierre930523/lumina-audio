use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use core_db::repository::library::LibraryRepository;
use core_db::search::{rebuild_search_index, search_library};
use core_db::{CatalogQueryRepository, DbWriteCoordinator, open_database, open_test_database};
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource};
use tempfile::tempdir;

#[tokio::test]
async fn test_db_write_coordinator_concurrent_writes_no_cross_contamination() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("coordinator_concurrent.db");
    let pool = open_database(&db_path).await.unwrap();

    // Two coordinators resolved via for_pool / for_path must share the exact same writer lock
    let coord_a = DbWriteCoordinator::for_pool(&pool);
    let coord_b = DbWriteCoordinator::for_path(&db_path);

    let mut handles = Vec::new();
    for worker_idx in 0..8usize {
        let pool_c = pool.clone();
        let coord = if worker_idx % 2 == 0 {
            coord_a.clone()
        } else {
            coord_b.clone()
        };
        handles.push(tokio::spawn(async move {
            let fmt = AudioFormat::cd_quality();
            for step in 0..10usize {
                let artist_name = format!("Artist {}", (worker_idx + step) % 4);
                let album_title = format!("Album {worker_idx}-{step}");
                let (_guard, mut tx) = coord.begin_immediate(&pool_c).await.unwrap();

                let artist = LibraryRepository::upsert_artist_by_mbid_or_name_tx(
                    tx.conn(),
                    &artist_name,
                    Some(&format!("mb-shared-{}", (worker_idx + step) % 4)),
                    None,
                    None,
                )
                .await
                .unwrap();

                let mut album = CanonicalAlbum::new(&album_title, &artist_name).unwrap();
                album.id = format!("alb-{worker_idx}-{step}");
                let ver = AlbumVersion::new(
                    &album.id,
                    ProviderKind::Local,
                    format!("D:/Music/{worker_idx}/{step}"),
                    fmt.clone(),
                )
                .unwrap();
                let ver_id = ver.id.clone();
                album.add_version(ver);

                LibraryRepository::insert_canonical_album_tx(tx.conn(), &album, Some(&artist.id))
                    .await
                    .unwrap();

                let trk = TrackSource::new(
                    &ver_id,
                    ProviderKind::Local,
                    format!("D:/Music/{worker_idx}/{step}/01.flac"),
                    format!("Track {worker_idx}-{step}"),
                    1,
                    1,
                    200_000,
                    fmt.clone(),
                )
                .unwrap();
                LibraryRepository::upsert_track_source_with_cache_tx(
                    tx.conn(),
                    &trk,
                    None,
                    Some(1000),
                    Some(4096),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();

                tx.commit().await.unwrap();
            }
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    let artists = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    assert_eq!(artists.len(), 4);
    for a in &artists {
        assert_eq!(a.id, LibraryRepository::deterministic_artist_id(&a.name));
    }

    let albums = LibraryRepository::list_canonical_albums(&pool, 200, 0)
        .await
        .unwrap();
    assert_eq!(albums.len(), 80);

    // Every album's primary_artist_id matches its own artist_name deterministically (zero cross-contamination)
    for alb in &albums {
        let expected_id = LibraryRepository::deterministic_artist_id(&alb.artist_name);
        let row: (Option<String>,) =
            sqlx::query_as("SELECT primary_artist_id FROM canonical_albums WHERE id = ?")
                .bind(&alb.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.0.as_deref(), Some(expected_id.as_str()));
    }
}

#[tokio::test]
async fn test_orphan_cleanup_removes_orphan_artists_versions_albums_and_defensive_queries() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::cd_quality();

    let live_artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Active Artist", None, None, None)
            .await
            .unwrap();
    let ghost_artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Ghost Artist", None, None, None)
            .await
            .unwrap();

    let mut alb_live = CanonicalAlbum::new("Active Album", "Active Artist").unwrap();
    alb_live.id = "alb-active".into();
    let ver_live =
        AlbumVersion::new(&alb_live.id, ProviderKind::Local, "dir::live", fmt.clone()).unwrap();
    let ver_empty =
        AlbumVersion::new(&alb_live.id, ProviderKind::Local, "dir::empty", fmt.clone()).unwrap();
    alb_live.add_version(ver_live.clone());
    alb_live.add_version(ver_empty);
    LibraryRepository::insert_canonical_album(&pool, &alb_live, Some(&live_artist.id))
        .await
        .unwrap();

    let trk_live = TrackSource::new(
        &ver_live.id,
        ProviderKind::Local,
        "D:/Music/Active/01.flac",
        "Real Song",
        1,
        1,
        210_000,
        fmt.clone(),
    )
    .unwrap();
    let saved_live = LibraryRepository::insert_track_source(&pool, &trk_live)
        .await
        .unwrap();

    let mut alb_ghost = CanonicalAlbum::new("Empty Ghost Album", "Ghost Artist").unwrap();
    alb_ghost.id = "alb-ghost".into();
    let ver_ghost = AlbumVersion::new(
        &alb_ghost.id,
        ProviderKind::Local,
        "dir::ghost",
        fmt.clone(),
    )
    .unwrap();
    alb_ghost.add_version(ver_ghost);
    LibraryRepository::insert_canonical_album(&pool, &alb_ghost, Some(&ghost_artist.id))
        .await
        .unwrap();

    // Defensive read queries before prune: empty album & ghost artist must NEVER surface
    assert!(
        LibraryRepository::get_album_detail(&pool, &alb_ghost.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        LibraryRepository::find_canonical_albums_by_artist(&pool, &ghost_artist.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        LibraryRepository::list_versions_for_album(&pool, &alb_live.id)
            .await
            .unwrap()
            .len(),
        1
    );
    let listed_artists = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    assert_eq!(listed_artists.len(), 1);
    assert_eq!(listed_artists[0].id, live_artist.id);
    assert!(
        LibraryRepository::search_artists_by_name(&pool, "Ghost")
            .await
            .unwrap()
            .is_empty()
    );

    rebuild_search_index(&pool).await.unwrap();
    assert!(
        search_library(&pool, "Ghost Artist")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !search_library(&pool, "Active Artist")
            .await
            .unwrap()
            .is_empty()
    );

    let rep = LibraryRepository::prune_orphan_albums_and_versions(&pool, None)
        .await
        .unwrap();
    assert_eq!(rep.versions_pruned, 2);
    assert_eq!(rep.albums_pruned, 1);
    assert_eq!(rep.artists_pruned, 1);
    assert!(
        LibraryRepository::find_artist_by_id(&pool, &ghost_artist.id)
            .await
            .unwrap()
            .is_none()
    );

    let by_ids = CatalogQueryRepository::list_present_tracks_by_ids(
        &pool,
        std::slice::from_ref(&saved_live.id),
    )
    .await
    .unwrap();
    assert_eq!(by_ids.len(), 1);
    assert_eq!(by_ids[0].id, saved_live.id);
    let by_entities = CatalogQueryRepository::list_present_tracks_matching_entities(
        &pool,
        &[],
        &[alb_live.id.clone()],
        &[],
        20,
    )
    .await
    .unwrap();
    assert_eq!(by_entities.len(), 1);
}

#[tokio::test]
async fn test_10000_track_batched_writes_with_concurrent_wal_reads() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("wal_10k_tracks.db");
    let pool = open_database(&db_path).await.unwrap();
    let coord = DbWriteCoordinator::for_pool(&pool);
    let fmt = AudioFormat::cd_quality();

    let done = Arc::new(AtomicBool::new(false));
    let reads_completed = Arc::new(AtomicUsize::new(0));
    let read_errors = Arc::new(AtomicUsize::new(0));

    let read_pool = pool.clone();
    let done_r = Arc::clone(&done);
    let reads_r = Arc::clone(&reads_completed);
    let errs_r = Arc::clone(&read_errors);

    let reader_task = tokio::spawn(async move {
        while !done_r.load(Ordering::Relaxed) {
            match CatalogQueryRepository::list_album_summaries(&read_pool, 50, 0).await {
                Ok(_) => {
                    reads_r.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {
                    errs_r.fetch_add(1, Ordering::Relaxed);
                }
            }
            tokio::task::yield_now().await;
        }
    });

    for batch_idx in 0..50usize {
        let (_guard, mut tx) = coord.begin_immediate(&pool).await.unwrap();
        let artist_name = format!("Batch Artist {}", batch_idx % 10);
        let artist = LibraryRepository::upsert_artist_by_mbid_or_name_tx(
            tx.conn(),
            &artist_name,
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let mut album =
            CanonicalAlbum::new(format!("Batch Album {batch_idx}"), &artist_name).unwrap();
        album.id = format!("alb-10k-{batch_idx}");
        let ver = AlbumVersion::new(
            &album.id,
            ProviderKind::Local,
            format!("D:/10k/Album_{batch_idx}"),
            fmt.clone(),
        )
        .unwrap();
        let ver_id = ver.id.clone();
        album.add_version(ver);
        LibraryRepository::insert_canonical_album_tx(tx.conn(), &album, Some(&artist.id))
            .await
            .unwrap();

        for trk_idx in 0..200usize {
            let global_idx = batch_idx * 200 + trk_idx;
            let trk = TrackSource::new(
                &ver_id,
                ProviderKind::Local,
                format!("D:/10k/Album_{batch_idx}/track_{global_idx:05}.flac"),
                format!("Track {global_idx}"),
                1,
                (trk_idx + 1) as u16,
                200_000,
                fmt.clone(),
            )
            .unwrap();
            LibraryRepository::upsert_track_source_with_cache_tx(
                tx.conn(),
                &trk,
                None,
                Some(1_700_000_000),
                Some(20_000_000),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        }

        tx.commit().await.unwrap();
        tokio::task::yield_now().await;
    }

    done.store(true, Ordering::Relaxed);
    reader_task.await.unwrap();

    assert_eq!(read_errors.load(Ordering::Relaxed), 0);
    assert!(
        reads_completed.load(Ordering::Relaxed) > 0,
        "WAL concurrent reads must succeed during 10k-track batched writes"
    );

    let total: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track_sources")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(total.0, 10_000);
}
