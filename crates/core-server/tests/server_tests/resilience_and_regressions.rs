use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::state::AppState;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_bug1_albums_hide_zero_track_bug2_rescan_start_and_ws_lagged_resilience() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let pool = core_db::open_test_database().await.unwrap();
    let state = Arc::new(AppState::new(Some(pool.clone())));
    let token = "lum_sec_bug12_server_test_tok";
    state.pairing_manager.register_token(token).await;

    // Seed 1 album WITH tracks and 1 empty 0-track album directly into SQLite
    let mut real_alb = core_types::CanonicalAlbum::new("Populated Album", "Valid Artist").unwrap();
    let real_ver = core_types::AlbumVersion::new(
        &real_alb.id,
        core_types::ProviderKind::Local,
        "/music/valid",
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    let real_trk = core_types::TrackSource::new(
        &real_ver.id,
        core_types::ProviderKind::Local,
        "/music/valid/01.flac",
        "Track 1",
        1,
        1,
        180_000,
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    real_alb.add_version(real_ver);

    let mut empty_alb =
        core_types::CanonicalAlbum::new("Empty Orphan Album", "Ghost Artist").unwrap();
    let empty_ver = core_types::AlbumVersion::new(
        &empty_alb.id,
        core_types::ProviderKind::Local,
        "/music/ghost",
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    empty_alb.add_version(empty_ver);

    let artist_ok = core_db::LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "Valid Artist",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let artist_ghost = core_db::LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "Ghost Artist",
        None,
        None,
        None,
    )
    .await
    .unwrap();
    core_db::LibraryRepository::insert_canonical_album(&pool, &real_alb, Some(&artist_ok.id))
        .await
        .unwrap();
    core_db::LibraryRepository::insert_track_source(&pool, &real_trk)
        .await
        .unwrap();
    core_db::LibraryRepository::insert_canonical_album(&pool, &empty_alb, Some(&artist_ghost.id))
        .await
        .unwrap();

    let app = core_server::routes::build_router(state.clone());

    // 1. GET /api/v1/library/albums must hide 0-track album and report track_count == 1
    let albums_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/albums?limit=50")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(albums_resp.status(), StatusCode::OK);
    let albums_val: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(albums_resp.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(albums_val.len(), 1);
    assert_eq!(albums_val[0]["title"], "Populated Album");
    assert_eq!(albums_val[0]["track_count"], 1);

    // 2. POST /api/v1/library/rescan/start accepts `directory` alias & emits correlated scan_id
    let tmp_dir = std::env::temp_dir().join(format!("lumina_srv_rescan_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let mut progress_rx = state
        .ingestion_pipeline
        .as_ref()
        .unwrap()
        .subscribe_progress();

    let rescan_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/rescan/start")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "directory": tmp_dir.to_string_lossy().to_string(),
                        "force": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rescan_resp.status(), StatusCode::OK);
    let rescan_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(rescan_resp.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    let expected_scan_id = rescan_val["scan_id"].as_str().unwrap().to_string();
    assert!(!expected_scan_id.is_empty());

    let mut saw_completed = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) =
            tokio::time::timeout(std::time::Duration::from_millis(200), progress_rx.recv()).await
            && ev.scan_id == expected_scan_id
            && ev.state == core_types::ScanLifecycleState::Completed
        {
            saw_completed = true;
            break;
        }
    }
    assert!(
        saw_completed,
        "POST /api/v1/library/rescan/start must emit correlated Completed ScanProgressEvent"
    );

    // 3. WebSocket Lagged resilience: flooding > 128 broadcast messages must NOT drop WS connection
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let handshake = format!(
        "GET /api/v1/ws?token={token} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    tcp.write_all(handshake.as_bytes()).await.unwrap();

    // Read HTTP 101 Switching Protocols response header
    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        tcp.read_exact(&mut byte).await.unwrap();
        header_buf.push(byte[0]);
    }
    let header_str = String::from_utf8_lossy(&header_buf);
    assert!(
        header_str.starts_with("HTTP/1.1 101"),
        "Expected 101 Switching Protocols, got: {header_str}"
    );

    // Give the server socket task a moment to subscribe to broadcast_tx
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    // Flood 200 messages past the 128-slot broadcast channel capacity to force RecvError::Lagged
    for i in 0..200u32 {
        let _ = state
            .broadcast_tx
            .send(core_server::ws::messages::WsMessage::StateChanged {
                extra: serde_json::json!({ "seq": i }),
            });
    }
    // Send a sentinel message after the flood
    let _ = state
        .broadcast_tx
        .send(core_server::ws::messages::WsMessage::StateChanged {
            extra: serde_json::json!({ "sentinel": "still_alive" }),
        });

    let mut saw_sentinel = false;
    let mut raw_stream_bytes = Vec::new();
    let mut tmp_buf = [0u8; 4096];
    let ws_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < ws_deadline {
        match tokio::time::timeout(
            std::time::Duration::from_millis(300),
            tcp.read(&mut tmp_buf),
        )
        .await
        {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                raw_stream_bytes.extend_from_slice(&tmp_buf[..n]);
                if String::from_utf8_lossy(&raw_stream_bytes).contains("still_alive") {
                    saw_sentinel = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(
        saw_sentinel,
        "WebSocket client must stay connected and deliver subsequent messages after RecvError::Lagged"
    );
    srv_handle.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
