use core_db::{DbError, ScrobbleRepository, open_test_database};
use core_types::{ScrobbleServiceKind, ScrobbleTrackPayload};

fn sample_payload(track: &str, timestamp: i64) -> ScrobbleTrackPayload {
    ScrobbleTrackPayload {
        artist: "Nils Frahm".to_string(),
        track: track.to_string(),
        album: Some("All Melody".to_string()),
        album_artist: Some("Nils Frahm".to_string()),
        duration_secs: 245,
        track_number: Some(2),
        timestamp,
        mbid: Some("mbid-123".to_string()),
        isrc: Some("USXYZ2400001".to_string()),
        source_track_id: Some("trk-1".to_string()),
    }
}

#[tokio::test]
async fn test_scrobble_settings_and_service_config_defaults_and_constraints() {
    let pool = open_test_database().await.expect("open test db");

    let settings = ScrobbleRepository::get_settings(&pool)
        .await
        .expect("get default settings");
    assert_eq!(settings.threshold_percent, 50);
    assert_eq!(settings.min_duration_secs, 30);
    assert_eq!(settings.max_play_secs, 240);

    let err_low = ScrobbleRepository::set_threshold_percent(&pool, 49)
        .await
        .unwrap_err();
    assert!(matches!(err_low, DbError::ConstraintViolation(_)));

    let err_high = ScrobbleRepository::set_threshold_percent(&pool, 101)
        .await
        .unwrap_err();
    assert!(matches!(err_high, DbError::ConstraintViolation(_)));

    let updated = ScrobbleRepository::set_threshold_percent(&pool, 80)
        .await
        .expect("update threshold to 80%");
    assert_eq!(updated.threshold_percent, 80);

    let configs = ScrobbleRepository::list_service_configs(&pool)
        .await
        .expect("list service configs");
    assert_eq!(configs.len(), 4);
    assert!(configs.iter().all(|c| !c.enabled));

    let cfg = ScrobbleRepository::upsert_service_config(
        &pool,
        ScrobbleServiceKind::Maloja,
        Some(true),
        Some(Some("https://maloja.local")),
        Some(Some("audiophile")),
        true,
    )
    .await
    .expect("upsert service config");
    assert!(cfg.enabled);
    assert_eq!(cfg.base_url.as_deref(), Some("https://maloja.local"));
    assert_eq!(cfg.username.as_deref(), Some("audiophile"));
}

#[tokio::test]
async fn test_scrobble_backlog_rejects_short_tracks_and_deduplicates_and_updates_retry() {
    let pool = open_test_database().await.expect("open test db");

    let mut short = sample_payload("Too Short", 1_700_000_000);
    short.duration_secs = 29;
    let short_err =
        ScrobbleRepository::enqueue_backlog(&pool, ScrobbleServiceKind::LastFm, &short, None, 0)
            .await
            .unwrap_err();
    assert!(matches!(short_err, DbError::ConstraintViolation(_)));

    let p1 = sample_payload("Says", 1_700_000_100);
    let id1 = ScrobbleRepository::enqueue_backlog(
        &pool,
        ScrobbleServiceKind::LastFm,
        &p1,
        Some("timeout"),
        10,
    )
    .await
    .expect("enqueue first");
    // Same (service, artist, track, timestamp) should deduplicate to the same row id.
    let id1_dup = ScrobbleRepository::enqueue_backlog(
        &pool,
        ScrobbleServiceKind::LastFm,
        &p1,
        Some("503"),
        5,
    )
    .await
    .expect("dedup second");
    assert_eq!(id1, id1_dup);

    let p2 = sample_payload("All Melody", 1_700_000_200);
    let id2 =
        ScrobbleRepository::enqueue_backlog(&pool, ScrobbleServiceKind::LastFm, &p2, None, 500)
            .await
            .expect("enqueue second future retry");
    assert_ne!(id1, id2);

    // Due at t=100 only returns id1 because id2 has next_retry_at=500.
    let due_early =
        ScrobbleRepository::fetch_due_backlog(&pool, ScrobbleServiceKind::LastFm, 100, 50)
            .await
            .expect("fetch due early");
    assert_eq!(due_early.len(), 1);
    assert_eq!(due_early[0].id, id1);
    assert_eq!(due_early[0].last_error.as_deref(), Some("503"));

    // Mark id1 for backoff retry -> attempt_count becomes 1, next_retry_at moves to 600.
    ScrobbleRepository::mark_backlog_retry(&pool, &[id1], 600, "http 502")
        .await
        .expect("mark retry");
    let due_mid =
        ScrobbleRepository::fetch_due_backlog(&pool, ScrobbleServiceKind::LastFm, 550, 50)
            .await
            .expect("fetch due mid");
    assert_eq!(due_mid.len(), 1);
    assert_eq!(due_mid[0].id, id2);

    let counts = ScrobbleRepository::count_pending_by_service(&pool)
        .await
        .expect("count by service");
    assert_eq!(counts.get(&ScrobbleServiceKind::LastFm).copied(), Some(2));
    assert_eq!(
        ScrobbleRepository::count_total_pending(&pool)
            .await
            .expect("total pending"),
        2
    );

    ScrobbleRepository::delete_backlog_ids(&pool, &[id1, id2])
        .await
        .expect("delete rows");
    assert_eq!(
        ScrobbleRepository::count_total_pending(&pool)
            .await
            .expect("total pending after delete"),
        0
    );
}
