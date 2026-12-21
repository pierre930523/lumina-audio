use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use core_db::{BackupExportRepository, open_database, open_test_database};
use core_types::{
    AudioExportRequest, AudioExportStatus, BackupScheduleMode, BackupTriggerMode,
    CatalogExportFormat, CatalogExportRequest, CatalogExportSource, FocusQuery,
};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use tempfile::TempDir;

async fn seed_sample_library(pool: &SqlitePool, audio_a: &str, audio_b: &str) {
    sqlx::query(
        "INSERT INTO artists (id, name, sort_name) VALUES ('art-1', 'Miles, \"King\" Davis', 'Davis, Miles')",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO canonical_albums (id, title, sort_title, primary_artist_id, release_year, created_at) \
         VALUES ('alb-1', 'Kind of Blue, Deluxe', 'Kind of Blue', 'art-1', 1959, '2026-01-01T00:00:00Z')",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO album_versions \
             (id, canonical_album_id, provider_id, external_album_id, codec, sample_rate_hz, bit_depth, channels, is_dsd, quality_score) \
         VALUES ('ver-1', 'alb-1', 'local', 'ext-alb-1', 'FLAC', 96000, 24, 2, 0, 790.0)",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO track_sources \
             (id, version_id, provider_id, external_track_id, title, artist_name, album_artist, genre, \
              disc_number, track_number, duration_ms, sample_rate_hz, bit_depth, channels, codec, is_dsd, file_status) \
         VALUES \
             ('trk-1', 'ver-1', 'local', ?, 'So What, \"Live\"', 'Miles, \"King\" Davis', 'Miles Davis', 'Jazz', 1, 1, 562000, 96000, 24, 2, 'FLAC', 0, 'present'), \
             ('trk-2', 'ver-1', 'local', ?, 'Blue in Green', 'Miles Davis', 'Miles Davis', 'Jazz', 1, 2, 337000, 96000, 24, 2, 'FLAC', 0, 'present'), \
             ('trk-3', 'ver-1', 'qobuz', 'qobuz://999', 'Freddie Freeloader', 'Miles Davis', 'Miles Davis', 'Jazz', 1, 3, 586000, 192000, 24, 2, 'FLAC', 0, 'present')",
    )
    .bind(audio_a)
    .bind(audio_b)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO tags (id, name, normalized_name, created_at, updated_at) \
         VALUES ('tag-1', 'Audiophile', 'audiophile', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO tag_items (tag_id, entity_type, entity_id, created_at) \
         VALUES ('tag-1', 'track', 'trk-1', '2026-01-01T00:00:00Z')",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO playlists (id, provider_id, source_path, name, track_count, updated_at) \
         VALUES ('pl-1', 'local', 'lumina://pl-1', 'Jazz Classics', 2, '2026-01-01T00:00:00Z')",
    )
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO playlist_items (playlist_id, position, raw_entry, resolved_track_source_id) \
         VALUES ('pl-1', 0, 'So What', 'trk-1'), ('pl-1', 1, 'Blue in Green', 'trk-2')",
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn test_wal_hot_backup_with_concurrent_reader_and_active_writes() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("library.db");
    let pool = open_database(&db_path).await.unwrap();

    seed_sample_library(&pool, "/music/a.flac", "/music/b.flac").await;

    // Force live WAL frames via active writes before snapshot.
    sqlx::query(
        "INSERT INTO bookmarks (id, name, target_route, sort_order, created_at, updated_at) \
         VALUES ('bm-1', 'Late Night', '/albums', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Run concurrent WAL reader task while VACUUM INTO executes.
    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = Arc::clone(&stop);
    let reader_pool = pool.clone();
    let reader_task = tokio::spawn(async move {
        let mut reads = 0usize;
        while !reader_stop.load(Ordering::Relaxed) {
            let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track_sources")
                .fetch_one(&reader_pool)
                .await
                .unwrap();
            assert_eq!(count, 3);
            reads += 1;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        reads
    });

    let rec = BackupExportRepository::create_library_backup(&pool, BackupTriggerMode::Manual, None)
        .await
        .unwrap();

    stop.store(true, Ordering::Relaxed);
    let total_reads = reader_task.await.unwrap();
    assert!(total_reads >= 1);

    assert_eq!(rec.status, "completed");
    assert_eq!(rec.trigger_mode, BackupTriggerMode::Manual);
    assert_eq!(rec.schema_version, 14);
    assert!(rec.exists_on_disk);
    assert!(Path::new(&rec.backup_path).is_file());
    assert!(Path::new(&rec.manifest_path).is_file());

    // Verify archive integrity + manifest SHA-256.
    let (manifest, _) = BackupExportRepository::verify_backup_archive(Path::new(&rec.backup_path))
        .await
        .unwrap();
    assert_eq!(manifest.backup_id, rec.id);
    assert_eq!(manifest.sha256, rec.sha256);
    assert_eq!(manifest.schema_version, 14);
    assert_eq!(manifest.table_counts.get("canonical_albums"), Some(&1));
    assert_eq!(manifest.table_counts.get("track_sources"), Some(&3));
    assert_eq!(manifest.table_counts.get("bookmarks"), Some(&1));
    assert_eq!(manifest.table_counts.get("tags"), Some(&1));

    // Independently open the snapshot and verify integrity + rows.
    let snap_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&rec.backup_path)
                .read_only(true),
        )
        .await
        .unwrap();
    let (integrity,): (String,) = sqlx::query_as("PRAGMA integrity_check")
        .fetch_one(&snap_pool)
        .await
        .unwrap();
    assert_eq!(integrity, "ok");
    let (bm_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM bookmarks")
        .fetch_one(&snap_pool)
        .await
        .unwrap();
    assert_eq!(bm_count, 1);
    snap_pool.close().await;

    let history = BackupExportRepository::list_backup_history(&pool, 10)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id, rec.id);
    assert!(history[0].exists_on_disk);

    pool.close().await;
}

#[tokio::test]
async fn test_tampered_backup_fails_sha256_verification() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("library.db");
    let pool = open_database(&db_path).await.unwrap();

    let rec = BackupExportRepository::create_library_backup(&pool, BackupTriggerMode::Manual, None)
        .await
        .unwrap();

    // Tamper with a single byte inside the backup file.
    let mut bytes = std::fs::read(&rec.backup_path).unwrap();
    let last_idx = bytes.len() - 1;
    bytes[last_idx] ^= 0xFF;
    std::fs::write(&rec.backup_path, &bytes).unwrap();

    let err = BackupExportRepository::verify_backup_archive(Path::new(&rec.backup_path))
        .await
        .expect_err("tampered backup must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch error, got: {msg}"
    );

    pool.close().await;
}

#[tokio::test]
async fn test_backup_retention_pruning_keeps_max_keep_newest() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("library.db");
    let custom_backup_dir = dir.path().join("my_backups");
    let pool = open_database(&db_path).await.unwrap();

    let updated = BackupExportRepository::update_backup_settings(
        &pool,
        Some(&db_path),
        custom_backup_dir.to_str().unwrap(),
        BackupScheduleMode::Daily,
        2,
    )
    .await
    .unwrap();
    assert_eq!(updated.max_keep, 2);
    assert_eq!(updated.schedule_mode, BackupScheduleMode::Daily);
    assert!(
        BackupExportRepository::is_scheduled_backup_due(&pool)
            .await
            .unwrap()
    );

    let mut records = Vec::new();
    for _ in 0..4 {
        let r =
            BackupExportRepository::create_library_backup(&pool, BackupTriggerMode::Manual, None)
                .await
                .unwrap();
        records.push(r);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Just created a backup, so daily schedule should not be due anymore.
    assert!(
        !BackupExportRepository::is_scheduled_backup_due(&pool)
            .await
            .unwrap()
    );

    // 2 oldest should be deleted on disk; 2 newest remain on disk.
    assert!(!Path::new(&records[0].backup_path).exists());
    assert!(!Path::new(&records[0].manifest_path).exists());
    assert!(!Path::new(&records[1].backup_path).exists());
    assert!(Path::new(&records[2].backup_path).is_file());
    assert!(Path::new(&records[3].backup_path).is_file());

    let history = BackupExportRepository::list_backup_history(&pool, 10)
        .await
        .unwrap();
    let completed = history.iter().filter(|h| h.status == "completed").count();
    let pruned = history.iter().filter(|h| h.status == "pruned").count();
    assert_eq!(completed, 2);
    assert_eq!(pruned, 2);

    // A PreRestore backup should NOT prune the 2 kept manual backups.
    let pre =
        BackupExportRepository::create_library_backup(&pool, BackupTriggerMode::PreRestore, None)
            .await
            .unwrap();
    assert!(Path::new(&pre.backup_path).is_file());
    assert!(Path::new(&records[2].backup_path).is_file());
    assert!(Path::new(&records[3].backup_path).is_file());

    pool.close().await;
}

#[tokio::test]
async fn test_catalog_export_csv_bom_escaping_and_json() {
    let dir = TempDir::new().unwrap();
    let pool = open_test_database().await.unwrap();
    seed_sample_library(&pool, "/music/so_what.flac", "/music/blue_in_green.flac").await;

    // 1. Inline CSV export with UTF-8 BOM + RFC 4180 escaping.
    let csv_req = CatalogExportRequest {
        source: CatalogExportSource::StaticPlaylist {
            playlist_id: "pl-1".into(),
        },
        format: CatalogExportFormat::Csv,
        output_path: String::new(),
        include_headers: true,
        utf8_bom: true,
    };
    let csv_res = BackupExportRepository::export_catalog(&pool, &csv_req)
        .await
        .unwrap();
    assert_eq!(csv_res.row_count, 2);
    let csv_body = csv_res.content.expect("inline CSV content");
    assert!(csv_body.starts_with('\u{FEFF}'));
    assert!(csv_body.contains("track_id,title,artist,album_artist,album"));
    assert!(csv_body.contains("\"So What, \"\"Live\"\"\""));
    assert!(csv_body.contains("\"Miles, \"\"King\"\" Davis\""));
    assert!(csv_body.contains("Audiophile"));

    // 2. JSON export to disk from FocusQuery.
    let json_path = dir.path().join("catalog.json");
    let json_req = CatalogExportRequest {
        source: CatalogExportSource::FocusQuery {
            query: FocusQuery::default(),
        },
        format: CatalogExportFormat::Json,
        output_path: json_path.to_string_lossy().to_string(),
        include_headers: true,
        utf8_bom: false,
    };
    let json_res = BackupExportRepository::export_catalog(&pool, &json_req)
        .await
        .unwrap();
    assert_eq!(json_res.row_count, 3);
    assert!(json_res.content.is_none());
    let raw_json = std::fs::read_to_string(&json_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 3);
    assert_eq!(parsed[0]["sample_rate_hz"], 96000);
}

#[tokio::test]
async fn test_audio_export_m3u8_and_duplicate_filename_disambiguation() {
    let dir = TempDir::new().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("export");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let file_a = src_dir.join("a.flac");
    let file_b = src_dir.join("b.flac");
    std::fs::write(&file_a, b"FLAC_BYTES_A").unwrap();
    std::fs::write(&file_b, b"FLAC_BYTES_B").unwrap();

    let pool = open_test_database().await.unwrap();
    seed_sample_library(&pool, &file_a.to_string_lossy(), &file_b.to_string_lossy()).await;

    // Pre-create a colliding filename in destination_dir to test ` (2)` disambiguation.
    let pre_existing = dst_dir.join("01 - Miles, _King_ Davis - So What, _Live_.flac");
    std::fs::write(&pre_existing, b"EXISTING_DO_NOT_OVERWRITE").unwrap();

    let req = AudioExportRequest {
        source: CatalogExportSource::Tracks {
            track_ids: vec!["trk-1".into(), "trk-2".into(), "trk-3".into()],
        },
        destination_dir: dst_dir.to_string_lossy().to_string(),
        preserve_structure: false,
        overwrite_existing: false,
        generate_m3u8: true,
        playlist_filename: Some("portable_mix".into()),
    };

    let started = BackupExportRepository::start_audio_export(&pool, req)
        .await
        .unwrap();
    assert_eq!(started.total_tracks, 3);

    // Poll until background task completes.
    let mut final_progress = started;
    for _ in 0..100 {
        if let Some(p) = BackupExportRepository::get_audio_export_progress(&final_progress.job_id) {
            final_progress = p;
            if final_progress.status != AudioExportStatus::Running {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(final_progress.status, AudioExportStatus::Completed);
    assert_eq!(final_progress.copied_tracks, 2);
    assert_eq!(final_progress.skipped_tracks, 1);
    assert_eq!(final_progress.failed_tracks, 0);
    assert_eq!(final_progress.bytes_copied, 24);

    // Verify original pre-existing file was NOT overwritten and `(2)` copy was written.
    assert_eq!(
        std::fs::read(&pre_existing).unwrap(),
        b"EXISTING_DO_NOT_OVERWRITE"
    );
    let disambiguated = dst_dir.join("01 - Miles, _King_ Davis - So What, _Live_ (2).flac");
    assert_eq!(std::fs::read(&disambiguated).unwrap(), b"FLAC_BYTES_A");

    // Verify relative UTF-8 .m3u8 playlist.
    let m3u8_path = final_progress.m3u8_path.expect("m3u8 path written");
    let m3u8 = std::fs::read_to_string(&m3u8_path).unwrap();
    assert!(m3u8.starts_with("#EXTM3U\n"));
    assert!(m3u8.contains("#EXTINF:562,Miles, \"King\" Davis - So What, \"Live\"\n"));
    assert!(m3u8.contains("01 - Miles, _King_ Davis - So What, _Live_ (2).flac\n"));
    assert!(m3u8.contains("02 - Miles Davis - Blue in Green.flac\n"));
    assert!(!m3u8.contains('\\'));
    assert!(!m3u8.contains(&dst_dir.to_string_lossy().to_string()));
}
