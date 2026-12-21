use super::common::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_server::ws::messages::WsMessage;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_rest_and_ws_ingestion_layer_endpoints() {
    let pool = core_db::open_test_database().await.unwrap();
    let state = Arc::new(AppState::with_player(Some(pool), None));
    state.bootstrap_from_db().await;
    let token = "lum_sec_ingestion_test_token";
    state.pairing_manager.register_token(token).await;
    let mut ws_rx = state.broadcast_tx.subscribe();
    let app = build_router(state.clone());

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_srv_ingest_{ts}"));
    let album_dir = tmp_dir.join("Miles Davis").join("Kind of Blue");
    std::fs::create_dir_all(&album_dir).unwrap();
    write_test_wav(&album_dir.join("01 - So What.wav"), 48_000, 2, 48_000);
    let corrupt_path = album_dir.join("02 - Corrupt.wav");
    std::fs::write(&corrupt_path, b"BAD_RIFF_DATA_0000").unwrap();

    // 1. POST /api/v1/library/watch & GET /api/v1/library/watch
    let add_watch = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/watch")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "root_path": tmp_dir.to_string_lossy(),
                        "watch_mode": "manual",
                        "poll_interval_sec": 90
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(add_watch.status(), StatusCode::OK);
    let added_root: serde_json::Value =
        serde_json::from_slice(&to_bytes(add_watch.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(added_root["watch_mode"], "manual");
    assert_eq!(added_root["poll_interval_sec"], 90);

    let list_watch = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/watch")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list_watch.status(), StatusCode::OK);
    let roots: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(list_watch.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(roots.len(), 1);

    // 2. POST /api/v1/library/scan/start -> WS library.scan_progress completed event
    let scan_start = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/scan/start")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "dir_path": tmp_dir.to_string_lossy(),
                        "force": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scan_start.status(), StatusCode::OK);
    let start_body: serde_json::Value =
        serde_json::from_slice(&to_bytes(scan_start.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert!(
        start_body["scan_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let mut saw_completed_ws = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(WsMessage::Event { event, payload })) =
            tokio::time::timeout(std::time::Duration::from_millis(200), ws_rx.recv()).await
            && event == "library.scan_progress"
            && payload["state"] == "completed"
        {
            saw_completed_ws = true;
            break;
        }
    }
    assert!(
        saw_completed_ws,
        "Expected WS broadcast to receive library.scan_progress with state='completed'"
    );

    // 3. GET /api/v1/library/skipped, retry (still_skipped -> fix -> imported), dismiss
    let skip_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/skipped")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(skip_resp.status(), StatusCode::OK);
    let skipped: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(skip_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(skipped.len(), 1);
    let skip_id = skipped[0]["id"].as_str().unwrap().to_string();

    // Retry while still corrupt -> still_skipped
    let retry1 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/skipped/{skip_id}/retry"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry1.status(), StatusCode::OK);
    let retry1_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(retry1.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(retry1_val["status"], "still_skipped");

    // Replace corrupt file with valid WAV and retry -> imported
    write_test_wav(&corrupt_path, 48_000, 2, 48_000);
    let retry2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/skipped/{skip_id}/retry"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry2.status(), StatusCode::OK);
    let retry2_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(retry2.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(retry2_val["status"], "imported");

    // Dismiss endpoint works cleanly
    let dismiss_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/skipped/{skip_id}/dismiss"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dismiss_resp.status(), StatusCode::OK);

    // 4. PUT / GET / DELETE /api/v1/library/overrides/{entity_type}/{entity_id}
    let put_ov = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/overrides/track/trk-ov-1")
                .method("PUT")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "field_name": "title",
                        "value_json": "\"Edited Track Title\""
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_ov.status(), StatusCode::OK);

    let get_ov = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/overrides/track/trk-ov-1")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_ov.status(), StatusCode::OK);
    let ovs: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(get_ov.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(ovs.len(), 1);
    assert_eq!(ovs[0]["field_name"], "title");

    let del_ov = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/overrides/track/trk-ov-1/title")
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_ov.status(), StatusCode::OK);

    // 5. POST /api/v1/library/ingest
    let ingest_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/ingest")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "provider": "youtube_music",
                        "albums": [{
                            "external_album_id": "ytm-alb-1",
                            "title": "Digital Horizons",
                            "artist_name": "Nujabes",
                            "tracks": [{
                                "external_track_id": "ytm-trk-1",
                                "title": "Aruarian Dance",
                                "artist_name": "Nujabes",
                                "album_title": "Digital Horizons",
                                "disc_number": 1,
                                "track_number": 1,
                                "duration_ms": 250000,
                                "codec": "opus",
                                "sample_rate_hz": 48000,
                                "bit_depth": 16,
                                "channels": 2,
                                "is_dsd": false
                            }]
                        }]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ingest_resp.status(), StatusCode::OK);
    let ing_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(ingest_resp.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(ing_val["albums_ingested"], 1);
    assert_eq!(ing_val["tracks_ingested"], 1);

    // 6. DELETE /api/v1/library/watch?id=...
    let root_id = added_root["id"].as_str().unwrap();
    let del_watch = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/watch?id={root_id}"))
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_watch.status(), StatusCode::OK);
    let del_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(del_watch.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(del_val["ok"], true);

    if let Some(watcher) = state.watcher_manager.write().await.take() {
        watcher.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
