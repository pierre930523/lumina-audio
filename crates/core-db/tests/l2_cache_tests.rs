use core_db::{
    DbError, L2AccessUpdate, L2CacheStoreError, L2HeadCacheRepository, L2HeadCacheStore,
    L2HeadChunkRecord, SqliteL2HeadCacheStore, open_test_database,
};
use core_types::{L2_TAIL_FINGERPRINT_LEN, StreamKey};

fn sample_record(
    provider_id: &str,
    track_id: &str,
    quality_key: &str,
    cached_bytes: i64,
    pin_level: i64,
    last_accessed_at: i64,
    created_at: i64,
) -> L2HeadChunkRecord {
    L2HeadChunkRecord {
        provider_id: provider_id.to_string(),
        track_id: track_id.to_string(),
        quality_key: quality_key.to_string(),
        cache_kind: "direct_head".to_string(),
        file_rel_path: format!("{provider_id}/{track_id}_{quality_key}.l2"),
        cached_bytes,
        total_content_length: Some(30_000_000),
        tail_fingerprint: vec![0xAB; L2_TAIL_FINGERPRINT_LEN],
        pin_level,
        last_accessed_at,
        access_count: 1,
        created_at,
    }
}

#[tokio::test]
async fn test_migration_0005_schema_and_upsert_get_delete() {
    let pool = open_test_database().await.unwrap();

    let table_exists: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'l2_head_chunks'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(table_exists.as_deref(), Some("l2_head_chunks"));

    let index_exists: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_l2_head_chunks_eviction'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(index_exists.as_deref(), Some("idx_l2_head_chunks_eviction"));

    let rec = sample_record(
        "qobuz",
        "101",
        "27",
        1_411_200,
        0,
        1_700_000_100,
        1_700_000_000,
    );
    L2HeadCacheRepository::upsert(&pool, &rec).await.unwrap();

    let key = rec.stream_key();
    let loaded = L2HeadCacheRepository::get(&pool, &key)
        .await
        .unwrap()
        .expect("record should exist");
    assert_eq!(loaded, rec);
    assert_eq!(
        L2HeadCacheRepository::total_cached_bytes(&pool)
            .await
            .unwrap(),
        1_411_200
    );

    let mut updated = rec.clone();
    updated.cache_kind = "dash_init_segs".to_string();
    updated.cached_bytes = 2_097_152;
    updated.tail_fingerprint = vec![0xCD; 32];
    L2HeadCacheRepository::upsert(&pool, &updated)
        .await
        .unwrap();

    let reloaded = L2HeadCacheRepository::get(&pool, &key)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.cache_kind, "dash_init_segs");
    assert_eq!(reloaded.cached_bytes, 2_097_152);
    assert_eq!(reloaded.tail_fingerprint, vec![0xCD; 32]);
    assert_eq!(
        L2HeadCacheRepository::total_cached_bytes(&pool)
            .await
            .unwrap(),
        2_097_152
    );

    assert!(L2HeadCacheRepository::delete(&pool, &key).await.unwrap());
    assert!(!L2HeadCacheRepository::delete(&pool, &key).await.unwrap());
    assert!(
        L2HeadCacheRepository::get(&pool, &key)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        L2HeadCacheRepository::total_cached_bytes(&pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn test_l2_cache_rejects_apple_music_local_and_invalid_fields() {
    let pool = open_test_database().await.unwrap();

    for disallowed in ["apple_music", "local", "unknown_provider"] {
        let rec = sample_record(disallowed, "t1", "default", 524_288, 0, 100, 100);
        let err = L2HeadCacheRepository::upsert(&pool, &rec)
            .await
            .unwrap_err();
        assert!(
            matches!(err, DbError::ConstraintViolation(_)),
            "expected ConstraintViolation for {disallowed}, got {err:?}"
        );
    }

    let mut bad_kind = sample_record("qobuz", "t2", "27", 524_288, 0, 100, 100);
    bad_kind.cache_kind = "raw_blob".to_string();
    assert!(matches!(
        L2HeadCacheRepository::upsert(&pool, &bad_kind)
            .await
            .unwrap_err(),
        DbError::ConstraintViolation(_)
    ));

    let mut empty_fp = sample_record("tidal", "t3", "LOSSLESS", 524_288, 0, 100, 100);
    empty_fp.tail_fingerprint.clear();
    assert!(matches!(
        L2HeadCacheRepository::upsert(&pool, &empty_fp)
            .await
            .unwrap_err(),
        DbError::ConstraintViolation(_)
    ));

    let mut long_fp = sample_record("deezer", "t4", "FLAC", 528_384, 0, 100, 100);
    long_fp.tail_fingerprint = vec![0x11; L2_TAIL_FINGERPRINT_LEN + 1];
    assert!(matches!(
        L2HeadCacheRepository::upsert(&pool, &long_fp)
            .await
            .unwrap_err(),
        DbError::ConstraintViolation(_)
    ));

    assert!(
        L2HeadCacheRepository::list_all_records(&pool)
            .await
            .unwrap()
            .is_empty(),
        "rejected records must not persist"
    );
}

#[tokio::test]
async fn test_l2_cache_eviction_order_rel_path_clear_and_batch_update() {
    let pool = open_test_database().await.unwrap();

    let r_pinned_old = sample_record("qobuz", "pinned", "27", 1_000_000, 1, 10, 10);
    let r_unpinned_oldest = sample_record("ytm", "old", "default", 524_288, 0, 50, 20);
    let r_unpinned_tie_earlier = sample_record("tidal", "tie1", "HI_RES", 2_000_000, 0, 100, 15);
    let r_unpinned_tie_later = sample_record("deezer", "tie2", "FLAC", 1_413_120, 0, 100, 25);
    let r_unpinned_recent = sample_record("qobuz", "new", "27", 4_194_304, 0, 300, 30);

    for rec in [
        &r_pinned_old,
        &r_unpinned_oldest,
        &r_unpinned_tie_later,
        &r_unpinned_tie_earlier,
        &r_unpinned_recent,
    ] {
        L2HeadCacheRepository::upsert(&pool, rec).await.unwrap();
    }

    let candidates = L2HeadCacheRepository::list_eviction_candidates(&pool, 10)
        .await
        .unwrap();
    let ordered_ids: Vec<&str> = candidates.iter().map(|r| r.track_id.as_str()).collect();
    assert_eq!(
        ordered_ids,
        vec!["old", "tie1", "tie2", "new", "pinned"],
        "eviction order must sort by pin_level ASC, last_accessed_at ASC, created_at ASC"
    );
    assert_eq!(
        L2HeadCacheRepository::list_eviction_candidates(&pool, 2)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        L2HeadCacheRepository::list_eviction_candidates(&pool, 0)
            .await
            .unwrap()
            .is_empty()
    );

    let updates = vec![
        L2AccessUpdate {
            key: r_unpinned_oldest.stream_key(),
            last_accessed_at: 500,
            access_delta: 3,
        },
        L2AccessUpdate {
            key: r_unpinned_recent.stream_key(),
            last_accessed_at: 150,
            access_delta: 2,
        },
        L2AccessUpdate {
            key: StreamKey::new("qobuz", "nonexistent", "27"),
            last_accessed_at: 999,
            access_delta: 1,
        },
    ];
    let affected = L2HeadCacheRepository::batch_update_access(&pool, &updates)
        .await
        .unwrap();
    assert_eq!(affected, 2);

    let updated_old = L2HeadCacheRepository::get(&pool, &r_unpinned_oldest.stream_key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_old.last_accessed_at, 500);
    assert_eq!(updated_old.access_count, 4);

    let updated_recent = L2HeadCacheRepository::get(&pool, &r_unpinned_recent.stream_key())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_recent.last_accessed_at, 300);
    assert_eq!(updated_recent.access_count, 3);

    assert_eq!(
        L2HeadCacheRepository::delete_by_rel_path(&pool, &r_unpinned_tie_earlier.file_rel_path)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        L2HeadCacheRepository::clear_provider(&pool, "qobuz")
            .await
            .unwrap(),
        2
    );

    let remaining = L2HeadCacheRepository::list_all_records(&pool)
        .await
        .unwrap();
    let rem_ids: Vec<&str> = remaining.iter().map(|r| r.track_id.as_str()).collect();
    assert_eq!(rem_ids, vec!["tie2", "old"]);
    assert_eq!(
        L2HeadCacheRepository::total_cached_bytes(&pool)
            .await
            .unwrap(),
        (1_413_120 + 524_288) as u64
    );
}

#[tokio::test]
async fn test_sqlite_l2_head_cache_store_trait_delegation() {
    let pool = open_test_database().await.unwrap();
    let store: Box<dyn L2HeadCacheStore> = Box::new(SqliteL2HeadCacheStore::new(pool));

    let r1 = sample_record("qobuz", "s1", "27", 1_000_000, 0, 100, 10);
    let r2 = sample_record("tidal", "s2", "HI_RES", 2_000_000, 1, 50, 20);
    store.upsert(&r1).await.unwrap();
    store.upsert(&r2).await.unwrap();

    assert_eq!(store.get(&r1.stream_key()).await.unwrap(), Some(r1.clone()));
    assert_eq!(store.total_cached_bytes().await.unwrap(), 3_000_000);

    let candidates = store.list_eviction_candidates(10).await.unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].track_id, "s1");

    let affected = store
        .batch_update_access(&[L2AccessUpdate {
            key: r1.stream_key(),
            last_accessed_at: 250,
            access_delta: 2,
        }])
        .await
        .unwrap();
    assert_eq!(affected, 1);
    let updated = store.get(&r1.stream_key()).await.unwrap().unwrap();
    assert_eq!(updated.last_accessed_at, 250);
    assert_eq!(updated.access_count, 3);

    assert_eq!(
        store.delete_by_rel_path(&r1.file_rel_path).await.unwrap(),
        1
    );
    assert_eq!(store.clear_provider("tidal").await.unwrap(), 1);
    assert!(store.list_all_records().await.unwrap().is_empty());
    assert!(!store.delete(&r1.stream_key()).await.unwrap());

    let invalid = sample_record("apple_music", "am1", "lossless", 512, 0, 10, 10);
    assert!(matches!(
        store.upsert(&invalid).await.unwrap_err(),
        L2CacheStoreError::ConstraintViolation(_)
    ));
}
