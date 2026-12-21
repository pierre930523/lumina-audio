use core_db::{L1StreamCacheRepository, L1StreamUrlRecord, open_database, open_test_database};

fn sample_record(
    provider_id: &str,
    track_id: &str,
    quality_key: &str,
    expire_at: i64,
) -> L1StreamUrlRecord {
    L1StreamUrlRecord {
        provider_id: provider_id.to_string(),
        track_id: track_id.to_string(),
        quality_key: quality_key.to_string(),
        stream_type: "direct_range".to_string(),
        url_or_manifest: format!("https://cdn.example.com/{provider_id}/{track_id}"),
        headers_json: r#"{"User-Agent":"Lumina/2.0"}"#.to_string(),
        mime_type: Some("audio/webm; codecs=\"opus\"".to_string()),
        bitrate_bps: Some(160_000),
        content_length: Some(5_200_000),
        init_range_end: Some(740),
        index_range_start: Some(741),
        index_range_end: Some(1105),
        expire_at,
        network_epoch: 1,
        updated_at: 1_700_000_000,
        extra_json: Some(r#"{"hint_extension":"webm"}"#.to_string()),
    }
}

#[tokio::test]
async fn test_l1_cache_sqlite_wal_normal_and_persistence() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("l1_cache_test.db");

    {
        let pool = open_database(&db_path).await.unwrap();

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let sync_mode: i64 = sqlx::query_scalar("PRAGMA synchronous;")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sync_mode, 1);

        let rec = sample_record("youtube_music", "dQw4w9WgXcQ", "default", 2_000_000_000);
        L1StreamCacheRepository::upsert(&pool, &rec).await.unwrap();
        pool.close().await;
    }

    let pool2 = open_database(&db_path).await.unwrap();
    let loaded = L1StreamCacheRepository::load_unexpired(&pool2, 1_900_000_000)
        .await
        .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].provider_id, "youtube_music");
    assert_eq!(loaded[0].track_id, "dQw4w9WgXcQ");
    assert_eq!(loaded[0].init_range_end, Some(740));
    assert_eq!(loaded[0].index_range_start, Some(741));
    assert_eq!(loaded[0].index_range_end, Some(1105));
    assert_eq!(loaded[0].network_epoch, 1);
    assert_eq!(
        loaded[0].extra_json.as_deref(),
        Some(r#"{"hint_extension":"webm"}"#)
    );
}

#[tokio::test]
async fn test_l1_cache_upsert_overwrite_expiry_prune_and_delete() {
    let pool = open_test_database().await.unwrap();

    let rec1 = sample_record("qobuz", "101", "27", 1_800_000_100);
    let rec_expired = sample_record("qobuz", "102", "27", 1_700_000_000);
    let rec_other_q = sample_record("qobuz", "101", "6", 1_800_000_200);
    let rec_tidal = sample_record("tidal", "202", "HI_RES_LOSSLESS", 1_800_000_300);

    L1StreamCacheRepository::upsert(&pool, &rec1).await.unwrap();
    L1StreamCacheRepository::upsert(&pool, &rec_expired)
        .await
        .unwrap();
    L1StreamCacheRepository::upsert(&pool, &rec_other_q)
        .await
        .unwrap();
    L1StreamCacheRepository::upsert(&pool, &rec_tidal)
        .await
        .unwrap();

    let mut updated = rec1.clone();
    updated.url_or_manifest = "https://cdn.example.com/qobuz/101-fresh".to_string();
    updated.bitrate_bps = Some(4_608_000);
    updated.expire_at = 1_800_000_999;
    L1StreamCacheRepository::upsert(&pool, &updated)
        .await
        .unwrap();

    let fetched = L1StreamCacheRepository::get(&pool, "qobuz", "101", "27")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fetched.url_or_manifest,
        "https://cdn.example.com/qobuz/101-fresh"
    );
    assert_eq!(fetched.bitrate_bps, Some(4_608_000));
    assert_eq!(fetched.expire_at, 1_800_000_999);

    let unexpired = L1StreamCacheRepository::load_unexpired(&pool, 1_750_000_000)
        .await
        .unwrap();
    assert_eq!(unexpired.len(), 3);
    assert!(unexpired.iter().all(|r| r.track_id != "102"));

    let pruned = L1StreamCacheRepository::prune_expired(&pool, 1_750_000_000)
        .await
        .unwrap();
    assert_eq!(pruned, 1);

    let del1 = L1StreamCacheRepository::delete(&pool, "qobuz", "101", Some("27"))
        .await
        .unwrap();
    assert_eq!(del1, 1);
    assert!(
        L1StreamCacheRepository::get(&pool, "qobuz", "101", "27")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        L1StreamCacheRepository::get(&pool, "qobuz", "101", "6")
            .await
            .unwrap()
            .is_some()
    );

    let del_all = L1StreamCacheRepository::delete(&pool, "qobuz", "101", None)
        .await
        .unwrap();
    assert_eq!(del_all, 1);

    let cleared = L1StreamCacheRepository::clear_provider(&pool, "tidal")
        .await
        .unwrap();
    assert_eq!(cleared, 1);
    assert!(
        L1StreamCacheRepository::load_unexpired(&pool, 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_l1_cache_prune_stale_network_epoch_and_wal_checkpoint_truncate() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("l1_epoch_wal_test.db");
    let pool = open_database(&db_path).await.unwrap();

    let mut ytm_stale = sample_record("youtube_music", "vid1", "default", 2_000_000_000);
    ytm_stale.network_epoch = 1;
    let mut ytm_fresh = sample_record("youtube_music", "vid2", "default", 2_000_000_000);
    ytm_fresh.network_epoch = 2;
    let mut qobuz_old_epoch = sample_record("qobuz", "q1", "27", 2_000_000_000);
    qobuz_old_epoch.network_epoch = 1;

    L1StreamCacheRepository::upsert(&pool, &ytm_stale)
        .await
        .unwrap();
    L1StreamCacheRepository::upsert(&pool, &ytm_fresh)
        .await
        .unwrap();
    L1StreamCacheRepository::upsert(&pool, &qobuz_old_epoch)
        .await
        .unwrap();

    let pruned = L1StreamCacheRepository::prune_stale_network_epoch(&pool, &["youtube_music"], 2)
        .await
        .unwrap();
    assert_eq!(pruned, 1, "only stale youtube_music row should be pruned");

    assert!(
        L1StreamCacheRepository::get(&pool, "youtube_music", "vid1", "default")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        L1StreamCacheRepository::get(&pool, "youtube_music", "vid2", "default")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        L1StreamCacheRepository::get(&pool, "qobuz", "q1", "27")
            .await
            .unwrap()
            .is_some(),
        "qobuz row must be preserved across network_epoch prune"
    );

    L1StreamCacheRepository::wal_checkpoint_truncate(&pool)
        .await
        .unwrap();
    pool.close().await;
}
