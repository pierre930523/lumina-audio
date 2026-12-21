pub use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::path::Path;
use std::time::Duration;

pub mod credential;
pub mod error;
pub mod repository;
pub mod search;
pub mod write_coordinator;

#[cfg(feature = "os-keyring")]
pub use credential::KeyringStore;
pub use credential::{
    CredentialError, CredentialStore, DEFAULT_SERVICE_NAME, FallbackCredentialStore,
    MemoryCredentialStore, validate_service_and_key,
};

pub use error::{DbError, ProfileError, Result};
pub use repository::folders::FolderRepository;
pub use repository::{
    AlbumAssetRepository, AlbumCredit, AlbumGroupingBindingsSnapshot, AlbumUserBindingsSnapshot,
    Artist, ArtworkCacheEntry, ArtworkOverride, BackupExportRepository, BookmarkRepository,
    BulkEditRepository, CatalogAlbumSummaryRow, CatalogQueryRepository, CatalogTrackRow,
    DEFAULT_METADATA_POLICY_PREF_KEY, ForceRebuildFinalizeReport, ForceRebuildPrepareReport,
    ImmediateTx, IngestionRepository, L1StreamCacheRepository, L1StreamUrlRecord, L2AccessUpdate,
    L2CacheStoreError, L2HeadCacheRepository, L2HeadCacheStore, L2HeadChunkRecord,
    LibraryRepository, ListenLaterRepository, PairedClient, PairingRepository, PlayHistoryEntry,
    PlaylistImproverRepository, PreferenceRepository, ProfileFavorite, ProfileRepository,
    PruneLocalTracksReport, PruneOrphansReport, PurgeMissingReport, RelinkCandidate,
    ScrobbleRepository, SidecarPlaylist, SidecarPlaylistEntry, SmartPlaylistRepository,
    SqliteL2HeadCacheStore, TrackFileCacheInfo, ZonesRepository, deterministic_artist_id,
    normalize_match_key,
};
pub use search::{
    SearchResult, delete_fts_entry, delete_fts_entry_conn, rebuild_search_index,
    rebuild_search_index_conn, sanitize_fts5_query, search_library, search_library_with_limit,
    sync_album_fts, sync_album_fts_conn, sync_artist_fts, sync_artist_fts_conn,
    sync_single_album_fts_visibility_conn, sync_track_fts, sync_track_fts_conn,
};
pub use write_coordinator::DbWriteCoordinator;

/// Initializes SQLite database with WAL mode, foreign keys, 5s busy timeout,
/// normal synchronous mode, tuned cache/mmap (64 MiB)/checkpoint pragmas, and 1..=8 pooled connections
/// (60s idle timeout to release burst connection page caches), applying embedded migrations.
pub async fn open_database(db_path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = db_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true)
        .pragma("cache_size", "-8000")
        .pragma("mmap_size", "67108864")
        .pragma("temp_store", "MEMORY")
        .pragma("wal_autocheckpoint", "2000");

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .min_connections(1)
        .idle_timeout(Duration::from_secs(60))
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    FolderRepository::backfill_library_folders_if_needed(&pool).await?;
    Ok(pool)
}

/// Helper for tests to open an isolated in-memory database with migrations applied.
pub async fn open_test_database() -> Result<SqlitePool> {
    let options = SqliteConnectOptions::new()
        .filename(":memory:")
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true);

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;
    FolderRepository::backfill_library_folders_if_needed(&pool).await?;
    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::folders::FOLDER_BACKFILL_DONE_PREF_KEY;

    #[tokio::test]
    async fn open_database_sets_mmap_size_pragma() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lumina_db_mmap_test_{}_{}",
            std::process::id(),
            nanos
        ));
        let db_path = dir.join("test.db");
        let pool = open_database(&db_path).await.expect("open_database");
        let (mmap_size,): (i64,) = sqlx::query_as("PRAGMA mmap_size")
            .fetch_one(&pool)
            .await
            .expect("query PRAGMA mmap_size");
        assert_eq!(mmap_size, 67_108_864);
        pool.close().await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn folder_backfill_sets_flag_and_fast_skips_subsequent_calls() {
        let pool = open_test_database().await.expect("open_test_database");

        // Empty database leaves the backfill flag unset until tracks exist.
        let initial_flag = LibraryRepository::get_preference(&pool, FOLDER_BACKFILL_DONE_PREF_KEY)
            .await
            .expect("read initial flag");
        assert!(initial_flag.is_none());

        sqlx::query(
            "INSERT INTO canonical_albums (id, title, sort_title, created_at) \
             VALUES ('alb-bf', 'Album', 'album', '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("insert album");
        sqlx::query(
            "INSERT INTO album_versions \
             (id, canonical_album_id, provider_id, external_album_id, codec, sample_rate_hz, bit_depth) \
             VALUES ('ver-bf', 'alb-bf', 'local', 'ext-alb-bf', 'flac', 44100, 16)",
        )
        .execute(&pool)
        .await
        .expect("insert version");
        sqlx::query(
            "INSERT INTO track_sources \
             (id, version_id, provider_id, external_track_id, title, track_number, duration_ms, \
              sample_rate_hz, bit_depth, codec, file_status) \
             VALUES ('legacy-t1', 'ver-bf', 'local', 'C:\\\\Music\\\\Album\\\\01.flac', 'Track 1', \
                     1, 1000, 44100, 16, 'flac', 'present')",
        )
        .execute(&pool)
        .await
        .expect("insert legacy track");

        let updated = FolderRepository::backfill_library_folders_if_needed(&pool)
            .await
            .expect("run backfill");
        assert_eq!(updated, 1);

        let (folder_id,): (Option<String>,) =
            sqlx::query_as("SELECT folder_id FROM track_sources WHERE id = 'legacy-t1'")
                .fetch_one(&pool)
                .await
                .expect("query folder_id");
        assert!(folder_id.is_some());

        let flag_after = LibraryRepository::get_preference(&pool, FOLDER_BACKFILL_DONE_PREF_KEY)
            .await
            .expect("read flag after");
        assert_eq!(flag_after.as_deref(), Some("1"));

        // With flag set, a second unindexed legacy row is skipped in O(1) without scanning track_sources.
        sqlx::query(
            "INSERT INTO track_sources \
             (id, version_id, provider_id, external_track_id, title, track_number, duration_ms, \
              sample_rate_hz, bit_depth, codec, file_status) \
             VALUES ('legacy-t2', 'ver-bf', 'local', 'C:\\\\Music\\\\Album\\\\02.flac', 'Track 2', \
                     2, 1000, 44100, 16, 'flac', 'present')",
        )
        .execute(&pool)
        .await
        .expect("insert second legacy track");
        let skipped = FolderRepository::backfill_library_folders_if_needed(&pool)
            .await
            .expect("fast skip backfill");
        assert_eq!(skipped, 0);

        // Clearing the flag on an already-clean populated DB sets the flag again and returns 0.
        sqlx::query(
            "UPDATE track_sources SET folder_id = (SELECT folder_id FROM track_sources WHERE id = 'legacy-t1') \
             WHERE id = 'legacy-t2'",
        )
        .execute(&pool)
        .await
        .expect("backfill legacy-t2 manually");
        LibraryRepository::delete_preference(&pool, FOLDER_BACKFILL_DONE_PREF_KEY)
            .await
            .expect("clear flag");
        let clean_res = FolderRepository::backfill_library_folders_if_needed(&pool)
            .await
            .expect("clean populated backfill");
        assert_eq!(clean_res, 0);
        let flag_clean = LibraryRepository::get_preference(&pool, FOLDER_BACKFILL_DONE_PREF_KEY)
            .await
            .expect("read flag clean");
        assert_eq!(flag_clean.as_deref(), Some("1"));
    }
}
