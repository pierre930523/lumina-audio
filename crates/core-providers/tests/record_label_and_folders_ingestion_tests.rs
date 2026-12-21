use std::fs;
use std::io::Write;
use std::path::Path;

use core_db::repository::focus::FocusRepository;
use core_db::{DbWriteCoordinator, FolderRepository, IngestionRepository, open_test_database};
use core_providers::{IngestionPipeline, execute_library_cleanup};
use core_types::{
    FocusEntity, FocusFacet, FocusPredicate, FocusPredicateMode, FocusQuery, FocusQueryRequest,
    FocusValue, LibraryCleanupOptions, ScanLifecycleState, WatchMode,
};
use tempfile::tempdir;

fn write_synthetic_flac(path: &Path, comments: &[(&str, &str)], audio_payload: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut f = fs::File::create(path).unwrap();
    f.write_all(b"fLaC").unwrap();
    f.write_all(&[0x00, 0x00, 0x00, 34]).unwrap();
    let mut si = [0u8; 34];
    let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 441_000u64;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    f.write_all(&si).unwrap();

    let mut vc = Vec::new();
    let vendor = b"LuminaTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let entry = format!("{k}={v}");
        vc.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        vc.extend_from_slice(entry.as_bytes());
    }
    let vc_len = vc.len();
    f.write_all(&[
        0x84,
        ((vc_len >> 16) & 0xFF) as u8,
        ((vc_len >> 8) & 0xFF) as u8,
        (vc_len & 0xFF) as u8,
    ])
    .unwrap();
    f.write_all(&vc).unwrap();
    f.write_all(audio_payload).unwrap();
    f.flush().unwrap();
}

#[tokio::test]
async fn test_ingestion_persists_record_label_and_case_preserving_folders_through_cleanup() {
    let dir = tempdir().unwrap();
    let art_cache = tempdir().unwrap();
    let pool = open_test_database().await.unwrap();

    let root_str = dir.path().to_string_lossy().to_string();
    IngestionRepository::upsert_watched_root(&pool, "local", &root_str, WatchMode::NativeOs, 60)
        .await
        .unwrap();

    let track_path = dir
        .path()
        .join("Pink Floyd")
        .join("Dark Side of the Moon")
        .join("01 - Time.flac");
    write_synthetic_flac(
        &track_path,
        &[
            ("TITLE", "Time"),
            ("ARTIST", "Pink Floyd"),
            ("ALBUM", "The Dark Side of the Moon"),
            ("TRACKNUMBER", "1"),
            ("LABEL", "Harvest Records"),
        ],
        &[9u8; 512],
    );

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    let summary = pipeline.scan_root(dir.path(), "local").await.unwrap();
    assert_eq!(summary.state, ScanLifecycleState::Completed);
    assert_eq!(summary.added, 1);

    // 1. Verify track_sources.record_label & canonical_albums.record_label via Focus queries & facets
    let label_pred = FocusPredicate {
        facet: FocusFacet::Label,
        value: FocusValue::String {
            value: "Harvest Records".to_string(),
        },
        mode: FocusPredicateMode::Include,
    };

    let album_res = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: FocusQuery {
                entity: FocusEntity::Albums,
                predicates: vec![label_pred.clone()],
                sort: None,
                include_hidden: true,
                profile_id: None,
            },
            limit: 20,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(album_res.total_count, 1);
    assert_eq!(album_res.albums[0].title, "The Dark Side of the Moon");

    let track_res = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: FocusQuery {
                entity: FocusEntity::Tracks,
                predicates: vec![label_pred],
                sort: None,
                include_hidden: true,
                profile_id: None,
            },
            limit: 20,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(track_res.total_count, 1);
    assert_eq!(track_res.tracks[0].title, "Time");

    let facets = FocusRepository::get_focus_facets(
        &pool,
        &FocusQuery {
            entity: FocusEntity::Albums,
            predicates: Vec::new(),
            sort: None,
            include_hidden: true,
            profile_id: None,
        },
    )
    .await
    .unwrap();
    let label_buckets = facets.facets.get("label").expect("label facet buckets");
    assert!(
        label_buckets
            .iter()
            .any(|b| b.value == "harvest records" && b.label == "Harvest Records" && b.count == 1)
    );

    // 2. Verify library_folders preserved original mixed casing & linked track_sources.folder_id
    let roots = FolderRepository::get_folder_roots(&pool).await.unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].recursive_track_count, 1);

    let root_contents = FolderRepository::get_folder_contents(&pool, &roots[0].id)
        .await
        .unwrap();
    assert_eq!(root_contents.subfolders.len(), 1);
    let artist_folder = &root_contents.subfolders[0];
    assert_eq!(artist_folder.name, "Pink Floyd");
    assert_eq!(artist_folder.recursive_track_count, 1);
    assert_eq!(artist_folder.direct_track_count, 0);

    let artist_contents = FolderRepository::get_folder_contents(&pool, &artist_folder.id)
        .await
        .unwrap();
    assert_eq!(artist_contents.subfolders.len(), 1);
    let album_folder = &artist_contents.subfolders[0];
    assert_eq!(album_folder.name, "Dark Side of the Moon");
    assert_eq!(album_folder.direct_track_count, 1);
    assert_eq!(album_folder.recursive_track_count, 1);

    let album_contents = FolderRepository::get_folder_contents(&pool, &album_folder.id)
        .await
        .unwrap();
    assert_eq!(album_contents.tracks.len(), 1);
    assert_eq!(album_contents.tracks[0].title, "Time");

    let rec_ids = FolderRepository::get_folder_recursive_track_ids(&pool, &roots[0].id, true)
        .await
        .unwrap();
    assert_eq!(rec_ids.len(), 1);

    // 3. Delete file & run watcher incremental path -> counts drop to 0 immediately
    fs::remove_file(&track_path).unwrap();
    pipeline
        .process_changed_paths(dir.path(), "local", std::slice::from_ref(&track_path))
        .await
        .unwrap();
    let after_delete = FolderRepository::get_folder_contents(&pool, &album_folder.id)
        .await
        .unwrap();
    assert_eq!(after_delete.folder.direct_track_count, 0);
    assert_eq!(after_delete.folder.recursive_track_count, 0);
    assert!(after_delete.tracks.is_empty());

    // 4. Run Clean Up Library -> empty folders are pruned cleanly
    let coord = DbWriteCoordinator::for_pool(&pool);
    let cleanup_res = execute_library_cleanup(
        &pool,
        &coord,
        art_cache.path(),
        &LibraryCleanupOptions {
            remove_missing_tracks: true,
            remove_empty_albums: true,
            remove_orphan_artists: true,
            remove_orphan_artwork_cache: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(cleanup_res.removed_tracks, 1);
    assert!(
        FolderRepository::get_folder_contents(&pool, &album_folder.id)
            .await
            .is_err()
    );
    assert!(
        FolderRepository::get_folder_contents(&pool, &artist_folder.id)
            .await
            .is_err()
    );
}
