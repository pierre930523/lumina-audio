use std::fs;
use std::path::Path;

use core_db::{
    ArtworkCacheEntry, DbWriteCoordinator, IngestionRepository, LibraryRepository,
    open_test_database,
};
use core_providers::{
    IngestionPipeline, execute_library_cleanup, is_root_accessible, normalize_path,
    preview_library_cleanup,
};
use core_types::{LibraryCleanupOptions, SkipReason, WatchMode};
use tempfile::tempdir;

fn write_synthetic_flac(path: &Path, comments: &[(&str, &str)], audio_payload: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    let mut streaminfo = [0u8; 34];
    streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes());
    streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let sample_rate: u32 = 44100;
    let total_samples: u64 = 44100 * 180;
    let packed: u64 = ((sample_rate as u64) << 44)
        | (1u64 << 41)
        | (15u64 << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.push(0x00);
    out.extend_from_slice(&(34u32.to_be_bytes())[1..4]);
    out.extend_from_slice(&streaminfo);

    let mut vc = Vec::new();
    let vendor = b"LuminaTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let entry = format!("{k}={v}");
        let bytes = entry.as_bytes();
        vc.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        vc.extend_from_slice(bytes);
    }
    out.push(0x80 | 0x04);
    out.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..4]);
    out.extend_from_slice(&vc);

    out.extend_from_slice(audio_payload);
    fs::write(path, out).unwrap();
}

#[tokio::test]
async fn test_skipped_files_auto_clear_and_batch_rescan() {
    let dir = tempdir().unwrap();
    let pool = open_test_database().await.unwrap();

    let corrupt_path = dir.path().join("Artist/Alb/01 - broken.flac");
    let ape_path = dir.path().join("Artist/Alb/02 - legacy.ape");
    fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
    fs::write(&corrupt_path, b"CORRUPT_DATA").unwrap();
    fs::write(&ape_path, b"MAC ").unwrap();

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(dir.path(), "local").await.unwrap();
    let skipped = IngestionRepository::list_skipped_files(&pool, false)
        .await
        .unwrap();
    assert_eq!(skipped.len(), 2);
    assert!(
        skipped
            .iter()
            .any(|s| s.reason == SkipReason::CorruptHeader)
    );
    assert!(
        skipped
            .iter()
            .any(|s| s.reason == SkipReason::UnsupportedFormat)
    );

    // Repair broken.flac into a valid FLAC and delete legacy.ape
    write_synthetic_flac(
        &corrupt_path,
        &[
            ("TITLE", "Repaired Song"),
            ("ARTIST", "Fixed Artist"),
            ("ALBUM", "Fixed Album"),
            ("TRACKNUMBER", "1"),
        ],
        &[5u8; 512],
    );
    fs::remove_file(&ape_path).unwrap();

    let batch_res = pipeline.rescan_all_skipped_files().await.unwrap();
    assert_eq!(batch_res.total, 2);
    assert_eq!(batch_res.resolved, 1);
    assert_eq!(batch_res.removed_missing, 1);
    assert_eq!(batch_res.still_skipped, 0);

    let remaining = IngestionRepository::list_skipped_files(&pool, false)
        .await
        .unwrap();
    assert!(remaining.is_empty());

    // Also test scan_root auto-clearing a deleted skipped file
    let deleted_later = dir.path().join("Artist/Alb/03 - doomed.ape");
    fs::write(&deleted_later, b"MAC ").unwrap();
    pipeline.scan_root(dir.path(), "local").await.unwrap();
    assert_eq!(
        IngestionRepository::list_skipped_files(&pool, false)
            .await
            .unwrap()
            .len(),
        1
    );
    fs::remove_file(&deleted_later).unwrap();
    pipeline.scan_root(dir.path(), "local").await.unwrap();
    assert!(
        IngestionRepository::list_skipped_files(&pool, false)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_library_cleanup_offline_root_guard_and_orphan_artwork() {
    let base = tempdir().unwrap();
    let online_root = base.path().join("online_drive");
    let offline_root = base.path().join("external_usb");
    let artwork_dir = base.path().join("artwork_cache");
    fs::create_dir_all(&online_root).unwrap();
    fs::create_dir_all(&offline_root).unwrap();
    fs::create_dir_all(&artwork_dir).unwrap();

    let pool = open_test_database().await.unwrap();
    IngestionRepository::upsert_watched_root(
        &pool,
        "local",
        &normalize_path(&online_root),
        WatchMode::Manual,
        300,
    )
    .await
    .unwrap();
    IngestionRepository::upsert_watched_root(
        &pool,
        "local",
        &normalize_path(&offline_root),
        WatchMode::Manual,
        300,
    )
    .await
    .unwrap();

    let online_track = online_root.join("ArtistOnline/AlbOnline/01 - Gone.flac");
    let offline_track = offline_root.join("ArtistOffline/AlbOffline/01 - Safe.flac");
    write_synthetic_flac(
        &online_track,
        &[
            ("TITLE", "Gone Track"),
            ("ARTIST", "Artist Online"),
            ("ALBUM", "Album Online"),
            ("TRACKNUMBER", "1"),
        ],
        &[1u8; 512],
    );
    write_synthetic_flac(
        &offline_track,
        &[
            ("TITLE", "Safe Track"),
            ("ARTIST", "Artist Offline"),
            ("ALBUM", "Album Offline"),
            ("TRACKNUMBER", "1"),
        ],
        &[2u8; 512],
    );

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(&online_root, "local").await.unwrap();
    pipeline.scan_root(&offline_root, "local").await.unwrap();

    // Create 1 referenced artwork file and 1 unreferenced orphan artwork file
    let albums = LibraryRepository::list_canonical_albums(&pool, 10, 0)
        .await
        .unwrap();
    let offline_alb = albums
        .iter()
        .find(|a| a.title == "Album Offline")
        .unwrap()
        .clone();
    let keep_art = artwork_dir.join("keep_cover.jpg");
    let orphan_art = artwork_dir.join("stale_orphan.jpg");
    fs::write(&keep_art, b"JPEG_KEEP_DATA").unwrap();
    fs::write(&orphan_art, b"JPEG_ORPHAN_BYTES_12345").unwrap();

    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "art:keep:512".to_string(),
            track_id: None,
            album_id: Some(offline_alb.id.clone()),
            source_kind: "embedded".to_string(),
            mime_type: Some("image/jpeg".to_string()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: normalize_path(&keep_art),
            source_mtime: None,
            updated_at: chrono::Utc::now().to_rfc3339(),
        },
    )
    .await
    .unwrap();

    // Delete file on online root, and disconnect offline root completely
    fs::remove_file(&online_track).unwrap();
    fs::remove_dir_all(&offline_root).unwrap();
    assert!(is_root_accessible(&online_root));
    assert!(!is_root_accessible(&offline_root));

    // Preview is strictly read-only and protects offline_root
    let preview = preview_library_cleanup(&pool, &artwork_dir).await.unwrap();
    assert_eq!(preview.missing_tracks_count, 1);
    assert_eq!(preview.empty_album_versions_count, 1);
    assert_eq!(preview.empty_albums_count, 1);
    assert_eq!(preview.orphan_artists_count, 1);
    assert_eq!(preview.orphan_artwork_files_count, 1);
    assert_eq!(preview.orphan_artwork_bytes, 23);
    assert_eq!(preview.offline_roots.len(), 1);
    assert_eq!(preview.online_roots_checked.len(), 1);
    assert!(orphan_art.exists(), "preview must not delete disk files");

    // Execute atomically
    let coord = DbWriteCoordinator::for_pool(&pool);
    let result = execute_library_cleanup(
        &pool,
        &coord,
        &artwork_dir,
        &LibraryCleanupOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(result.removed_tracks, 1);
    assert_eq!(result.removed_album_versions, 1);
    assert_eq!(result.removed_albums, 1);
    assert_eq!(result.removed_artists, 1);
    assert_eq!(result.removed_artwork_files, 1);
    assert_eq!(result.freed_artwork_bytes, 23);
    assert_eq!(result.skipped_offline_roots.len(), 1);

    // Offline album & its referenced artwork survived untouched; orphan artwork deleted!
    let surviving_albums = LibraryRepository::list_canonical_albums(&pool, 10, 0)
        .await
        .unwrap();
    assert_eq!(surviving_albums.len(), 1);
    assert_eq!(surviving_albums[0].title, "Album Offline");
    assert!(keep_art.exists());
    assert!(!orphan_art.exists());
}
