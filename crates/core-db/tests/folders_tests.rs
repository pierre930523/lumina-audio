use core_db::repository::folders::{
    FolderRepository, folder_id_for_norm_path, normalize_folder_path,
};
use core_db::{
    CatalogTrackRow, DbError, ImmediateTx, IngestionRepository, LibraryRepository, SqlitePool,
    open_test_database,
};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, FolderContentsResponse,
    LibraryCleanupOptions, ProviderKind, TrackSource, WatchMode,
};
use std::collections::HashSet;

fn flac_format() -> AudioFormat {
    AudioFormat::new(AudioCodec::Flac, 44100, 16, 2).unwrap()
}

async fn add_root(pool: &SqlitePool, path: &str) -> String {
    IngestionRepository::upsert_watched_root(pool, "local", path, WatchMode::NativeOs, 300)
        .await
        .unwrap()
        .id
}

async fn seed_album(
    pool: &SqlitePool,
    id: &str,
    title: &str,
    artist: &str,
    ext: &str,
) -> (String, String) {
    let album = CanonicalAlbum::with_id(id, title, artist).unwrap();
    let mut tx = ImmediateTx::begin(pool).await.unwrap();
    let alb = LibraryRepository::insert_canonical_album_tx(tx.conn(), &album, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ver_spec = AlbumVersion::new(&alb.id, ProviderKind::Local, ext, flac_format()).unwrap();
    let ver = LibraryRepository::insert_album_version(pool, &ver_spec)
        .await
        .unwrap();
    (alb.id, ver.id)
}

async fn add_track(
    pool: &SqlitePool,
    ver_id: &str,
    path: &str,
    title: &str,
    disc: u16,
    no: u16,
) -> TrackSource {
    let trk = TrackSource::new(
        ver_id,
        ProviderKind::Local,
        path,
        title,
        disc,
        no,
        240_000,
        flac_format(),
    )
    .unwrap();
    LibraryRepository::upsert_track_source_with_cache(pool, &trk, None, None, None, None)
        .await
        .unwrap()
}

async fn contents_by_norm(
    pool: &SqlitePool,
    norm_path: &str,
) -> FolderContentsResponse<CatalogTrackRow> {
    let id = folder_id_for_norm_path(norm_path);
    FolderRepository::get_folder_contents(pool, &id)
        .await
        .unwrap()
}

#[tokio::test]
async fn test_nested_folder_tree_counts_contents_and_recursive_ids() {
    let pool = open_test_database().await.unwrap();
    let root_id = add_root(&pool, r"D:\Music").await;

    let (alb1_id, v1) = seed_album(&pool, "alb-kob", "Kind of Blue", "Miles", "local:kob").await;
    let (alb2_id, v2) = seed_album(&pool, "alb-bb", "Bitches Brew", "Miles", "local:bb").await;
    let (_, v3) = seed_album(&pool, "alb-dir", "Root Singles", "Various", "local:root").await;

    let t_root = add_track(&pool, &v3, r"D:\Music\00 Intro.flac", "Intro", 1, 1).await;
    let t_kob_2 = add_track(
        &pool,
        &v1,
        r"D:\Music\Miles Davis\Kind of Blue\02 Freddie Freeloader.flac",
        "Freddie Freeloader",
        1,
        2,
    )
    .await;
    let t_kob_1 = add_track(
        &pool,
        &v1,
        r"D:\Music\Miles Davis\Kind of Blue\01 So What.flac",
        "So What",
        1,
        1,
    )
    .await;
    let t_bb_1 = add_track(
        &pool,
        &v2,
        r"D:\Music\Miles Davis\Bitches Brew\01 Pharaoh's Dance.flac",
        "Pharaoh's Dance",
        1,
        1,
    )
    .await;

    // Verify added_at and record_label helpers
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::update_track_record_label_tx(tx.conn(), &t_kob_1.id, Some("Columbia"))
        .await
        .unwrap();
    LibraryRepository::update_album_record_label_tx(tx.conn(), &alb1_id, Some("Columbia"))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let (added_at, label): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT added_at, record_label FROM track_sources WHERE id = ?")
            .bind(&t_kob_1.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(added_at.is_some());
    assert_eq!(label.as_deref(), Some("Columbia"));

    // 1. Roots + watched_roots.is_online
    let roots = FolderRepository::get_folder_roots(&pool).await.unwrap();
    assert_eq!(roots.len(), 1);
    let root_node = &roots[0];
    assert_eq!(root_node.root_id.as_deref(), Some(root_id.as_str()));
    assert_eq!(root_node.name, "Music");
    assert_eq!(root_node.norm_path, normalize_folder_path(r"D:\Music"));
    assert_eq!(root_node.display_path, r"D:\Music");
    assert_eq!(root_node.depth, 0);
    assert_eq!(root_node.direct_track_count, 1);
    assert_eq!(root_node.recursive_track_count, 4);
    assert!(root_node.is_online);

    IngestionRepository::set_root_online_status(&pool, &root_id, false)
        .await
        .unwrap();
    assert!(!FolderRepository::get_folder_roots(&pool).await.unwrap()[0].is_online);
    IngestionRepository::set_root_online_status(&pool, &root_id, true)
        .await
        .unwrap();

    // 2. Root contents
    let rc = FolderRepository::get_folder_contents(&pool, &root_node.id)
        .await
        .unwrap();
    assert_eq!(rc.breadcrumbs.len(), 1);
    assert_eq!(rc.subfolders.len(), 1);
    let artist = &rc.subfolders[0];
    assert_eq!(artist.name, "Miles Davis");
    assert_eq!(artist.depth, 1);
    assert_eq!(artist.direct_track_count, 0);
    assert_eq!(artist.recursive_track_count, 3);
    assert_eq!(rc.tracks.len(), 1);
    assert_eq!(rc.tracks[0].id, t_root.id);

    // 3. Artist contents -> sorted subfolders
    let ac = FolderRepository::get_folder_contents(&pool, &artist.id)
        .await
        .unwrap();
    let crumbs: Vec<&str> = ac.breadcrumbs.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(crumbs, vec!["Music", "Miles Davis"]);
    assert_eq!(ac.subfolders.len(), 2);
    assert_eq!(ac.subfolders[0].name, "Bitches Brew");
    assert_eq!(ac.subfolders[0].direct_track_count, 1);
    assert_eq!(ac.subfolders[1].name, "Kind of Blue");
    assert_eq!(ac.subfolders[1].direct_track_count, 2);
    assert!(ac.tracks.is_empty());

    // 4. Album contents -> 3 breadcrumbs + ordered direct tracks with alb_id
    let kc = FolderRepository::get_folder_contents(&pool, &ac.subfolders[1].id)
        .await
        .unwrap();
    let kcrumbs: Vec<&str> = kc.breadcrumbs.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(kcrumbs, vec!["Music", "Miles Davis", "Kind of Blue"]);
    assert_eq!(kc.tracks.len(), 2);
    assert_eq!(kc.tracks[0].id, t_kob_1.id);
    assert_eq!(kc.tracks[0].alb_id, alb1_id);
    assert_eq!(kc.tracks[1].id, t_kob_2.id);
    assert_eq!(kc.tracks[1].alb_id, alb1_id);

    let bc = FolderRepository::get_folder_contents(&pool, &ac.subfolders[0].id)
        .await
        .unwrap();
    assert_eq!(bc.tracks[0].alb_id, alb2_id);

    // 5. Recursive track IDs in deterministic norm_path + disc + track + title order
    let rec = FolderRepository::get_folder_recursive_track_ids(&pool, &root_node.id, true)
        .await
        .unwrap();
    assert_eq!(rec, vec![t_root.id, t_bb_1.id, t_kob_1.id, t_kob_2.id]);
    let rec_art = FolderRepository::get_folder_recursive_track_ids(&pool, &artist.id, true)
        .await
        .unwrap();
    assert_eq!(rec_art.len(), 3);

    // 6. Missing folder -> NotFound
    assert!(matches!(
        FolderRepository::get_folder_contents(&pool, "fld_missing").await,
        Err(DbError::NotFound(_))
    ));
}

#[tokio::test]
async fn test_relink_moved_track_shifts_folder_counts() {
    let pool = open_test_database().await.unwrap();
    let _ = add_root(&pool, r"D:\Music").await;
    let (_, ver_id) = seed_album(&pool, "alb-m", "Move", "Artist A", "local:move").await;

    let t1 = add_track(&pool, &ver_id, r"D:\Music\Artist A\Old\01.flac", "T1", 1, 1).await;
    let _ = add_track(&pool, &ver_id, r"D:\Music\Artist A\Old\02.flac", "T2", 1, 2).await;

    let moved = IngestionRepository::relink_moved_track_source(
        &pool,
        &t1.id,
        r"D:\Music\Artist B\New\01.flac",
        &ver_id,
        Some(1000),
        Some(2048),
    )
    .await
    .unwrap();
    assert!(moved);

    let old_alb = contents_by_norm(&pool, "d:/music/artist a/old").await;
    let old_art = contents_by_norm(&pool, "d:/music/artist a").await;
    let new_alb = contents_by_norm(&pool, "d:/music/artist b/new").await;
    let new_art = contents_by_norm(&pool, "d:/music/artist b").await;
    let root = contents_by_norm(&pool, "d:/music").await;

    assert_eq!(old_alb.folder.direct_track_count, 1);
    assert_eq!(old_art.folder.recursive_track_count, 1);
    assert_eq!(new_alb.folder.direct_track_count, 1);
    assert_eq!(new_alb.folder.display_path, r"D:\Music\Artist B\New");
    assert_eq!(new_alb.tracks[0].id, t1.id);
    assert_eq!(new_art.folder.recursive_track_count, 1);
    assert_eq!(root.folder.recursive_track_count, 2);
}

#[tokio::test]
async fn test_soft_missing_and_library_cleanup_prunes_empty_folders() {
    let pool = open_test_database().await.unwrap();
    let _ = add_root(&pool, r"D:\Music").await;
    let (_, v1) = seed_album(&pool, "alb-k", "Keep", "Keep Artist", "local:keep").await;
    let (_, v2) = seed_album(&pool, "alb-g", "Gone", "Gone Artist", "local:gone").await;

    let keep = r"D:\Music\Keep Artist\Keep Album\01.flac";
    let gone = r"D:\Music\Gone Artist\Gone Album\01.flac";
    let _ = add_track(&pool, &v1, keep, "Keep", 1, 1).await;
    let t_gone = add_track(&pool, &v2, gone, "Gone", 1, 1).await;

    let seen = HashSet::from([keep.to_string()]);
    let marked = IngestionRepository::mark_missing_local_tracks_under_root(
        &pool,
        "local",
        r"D:\Music",
        &seen,
    )
    .await
    .unwrap();
    assert_eq!(marked, 1);

    let root_before = contents_by_norm(&pool, "d:/music").await;
    assert_eq!(root_before.folder.recursive_track_count, 1);
    assert_eq!(root_before.subfolders.len(), 1);
    assert_eq!(root_before.subfolders[0].name, "Keep Artist");

    let (res, _) = LibraryRepository::execute_library_cleanup(
        &pool,
        &LibraryCleanupOptions::default(),
        std::slice::from_ref(&t_gone.id),
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(res.removed_tracks, 1);

    for empty in ["d:/music/gone artist/gone album", "d:/music/gone artist"] {
        let id = folder_id_for_norm_path(empty);
        assert!(matches!(
            FolderRepository::get_folder_contents(&pool, &id).await,
            Err(DbError::NotFound(_))
        ));
    }

    let kept = contents_by_norm(&pool, "d:/music/keep artist/keep album").await;
    assert_eq!(kept.folder.direct_track_count, 1);
    assert_eq!(kept.folder.recursive_track_count, 1);
    assert_eq!(kept.tracks.len(), 1);
}

#[tokio::test]
async fn test_backfill_library_folders_populates_legacy_tracks_and_is_idempotent() {
    let pool = open_test_database().await.unwrap();
    let root_id = add_root(&pool, "/Volumes/HiRes").await;
    let (_, ver_id) = seed_album(&pool, "alb-leg", "Legacy", "Artist", "local:leg").await;

    for (id, path, no) in [
        ("leg-1", "/Volumes/HiRes/Bill Evans/Waltz/01.flac", 1i64),
        ("leg-2", "/Volumes/HiRes/Bill Evans/Waltz/02.flac", 2i64),
        ("leg-3", "/Volumes/External/Unwatched/01.flac", 3i64),
    ] {
        sqlx::query(
            "INSERT INTO track_sources \
             (id, version_id, provider_id, external_track_id, title, disc_number, track_number, \
              duration_ms, sample_rate_hz, bit_depth, codec, channels, is_dsd, file_status, folder_id) \
             VALUES (?, ?, 'local', ?, ?, 1, ?, 200000, 96000, 24, 'flac', 2, 0, 'present', NULL)",
        )
        .bind(id)
        .bind(&ver_id)
        .bind(path)
        .bind(format!("Track {no}"))
        .bind(no)
        .execute(&pool)
        .await
        .unwrap();
    }

    let backfilled = FolderRepository::backfill_library_folders_if_needed(&pool)
        .await
        .unwrap();
    assert_eq!(backfilled, 3);

    let (null_count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM track_sources WHERE provider_id = 'local' AND folder_id IS NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(null_count, 0);

    let roots = FolderRepository::get_folder_roots(&pool).await.unwrap();
    assert_eq!(roots.len(), 2);

    let watched = roots
        .iter()
        .find(|r| r.root_id.as_deref() == Some(root_id.as_str()))
        .unwrap();
    assert_eq!(watched.name, "HiRes");
    assert_eq!(watched.recursive_track_count, 2);
    assert!(watched.is_online);

    let fallback = roots.iter().find(|r| r.root_id.is_none()).unwrap();
    assert_eq!(fallback.name, "/");
    assert_eq!(fallback.recursive_track_count, 1);
    assert!(fallback.is_online);

    // Idempotent second run returns 0
    let second = FolderRepository::backfill_library_folders_if_needed(&pool)
        .await
        .unwrap();
    assert_eq!(second, 0);
}
