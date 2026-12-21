use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use core_db::{PairedClient, PairingRepository, open_test_database};
use core_server::middleware::is_origin_allowed;
use core_server::routes::{build_router, build_router_with_allowed_origins};
use core_server::state::AppState;
use core_server::{AppServer, ServerConfig};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_invalid_tokens_do_not_trigger_repeated_db_queries() {
    let pool = open_test_database().await.expect("open test db");
    let valid_token = "lum_sec_seeded_valid_token";
    let valid_hash = hex::encode(Sha256::digest(valid_token.as_bytes()));
    let now = chrono::Utc::now().to_rfc3339();
    PairingRepository::insert_paired_client(
        &pool,
        &PairedClient {
            id: "seeded-client".into(),
            device_name: "Seeded Phone".into(),
            platform: "iOS".into(),
            token_hash: valid_hash,
            created_at: now.clone(),
            last_seen_at: now,
        },
    )
    .await
    .expect("seed paired client");

    let state = Arc::new(AppState::new(Some(pool)));
    state.bootstrap_from_db().await;
    assert_eq!(state.pairing_manager.db_load_count(), 1);

    let app = build_router(state.clone());

    // Valid token succeeds using in-memory cache without re-querying DB.
    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/state")
                .header(header::AUTHORIZATION, format!("Bearer {valid_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(state.pairing_manager.db_load_count(), 1);

    // 10 invalid REST requests must all fail 401 with zero extra DB loads.
    for i in 0..10 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/playback/state")
                    .header(header::AUTHORIZATION, format!("Bearer bad_token_{i}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // 5 invalid WS handshake requests over a real TCP listener must all fail 401 with zero extra DB loads.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_app = app.clone();
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, ws_app).await;
    });

    let client = reqwest::Client::new();
    for i in 0..5 {
        let resp = client
            .get(format!("http://{addr}/api/v1/ws?token=bad_ws_token_{i}"))
            .header("Connection", "upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
    server_task.abort();

    assert_eq!(
        state.pairing_manager.db_load_count(),
        1,
        "Invalid REST/WS tokens must not amplify SQLite queries"
    );
}

#[tokio::test]
async fn test_pairing_add_and_revoke_sync_memory_cache() {
    let pool = open_test_database().await.expect("open test db");
    let state = Arc::new(AppState::new(Some(pool.clone())));
    state.bootstrap_from_db().await;
    let initial_loads = state.pairing_manager.db_load_count();
    let app = build_router(state.clone());

    let pin = state.pairing_manager.generate_pin("Revoke-Test").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "client-rev", "Phone", "Android", &pin)
        .await
        .expect("pair client");

    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/state")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);

    // Revoke client -> immediately evicted from both DB and memory cache.
    let deleted = state
        .pairing_manager
        .revoke_client("client-rev")
        .await
        .expect("revoke client");
    assert!(deleted);

    let revoked_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/state")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(state.pairing_manager.db_load_count(), initial_loads);

    let persisted = PairingRepository::list_paired_token_hashes(&pool)
        .await
        .unwrap();
    assert!(persisted.is_empty());

    // Re-pairing the same client_id replaces the previous token hash in memory.
    let pin1 = state.pairing_manager.generate_pin("RePair").await;
    let tok1 = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "client-re", "Phone", "iOS", &pin1)
        .await
        .unwrap();
    let pin2 = state.pairing_manager.generate_pin("RePair").await;
    let tok2 = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "client-re", "Phone", "iOS", &pin2)
        .await
        .unwrap();
    assert!(!state.pairing_manager.is_token_valid(&tok1).await);
    assert!(state.pairing_manager.is_token_valid(&tok2).await);
}

#[tokio::test]
async fn test_cors_loopback_whitelist_and_rejects_untrusted_origins() {
    for ok_origin in [
        "http://localhost:3000",
        "http://127.0.0.1:9888",
        "http://[::1]:8080",
        "https://localhost:8443",
    ] {
        let hv = HeaderValue::from_str(ok_origin).unwrap();
        assert!(is_origin_allowed(&hv, &[]), "expected {ok_origin} allowed");
    }

    for bad_origin in [
        "https://evil.example.com",
        "http://localhost.evil.com",
        "http://127.0.0.1.attacker.com",
        "http://user@localhost:3000",
        "http://localhost:3000/path",
        "null",
    ] {
        let hv = HeaderValue::from_str(bad_origin).unwrap();
        assert!(
            !is_origin_allowed(&hv, &[]),
            "expected {bad_origin} rejected"
        );
    }

    let state = Arc::new(AppState::new(None));
    let app = build_router_with_allowed_origins(
        state.clone(),
        vec!["https://remote.myhome.lan".to_string()],
    );

    // Loopback origin echoed back exactly (never `*`).
    let loopback_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("OPTIONS")
                .header(header::ORIGIN, "http://127.0.0.1:5173")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        loopback_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .unwrap(),
        "http://127.0.0.1:5173"
    );

    // Explicitly whitelisted origin allowed.
    let wl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("OPTIONS")
                .header(header::ORIGIN, "https://remote.myhome.lan")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        wl_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .unwrap(),
        "https://remote.myhome.lan"
    );

    // Untrusted origin receives no Allow-Origin header.
    let evil_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("OPTIONS")
                .header(header::ORIGIN, "https://evil.example.com")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        evil_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none()
    );

    // Non-browser client without Origin header continues to work normally.
    let no_origin_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .method("GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(no_origin_resp.status(), StatusCode::OK);
}

#[test]
fn test_app_server_mdns_requires_explicit_remote_control() {
    let default_srv = AppServer::new(ServerConfig {
        enable_mdns: true,
        allow_remote_control: false,
        ..Default::default()
    });
    assert!(default_srv.mdns.is_none());

    let remote_srv = AppServer::new(ServerConfig::with_remote_control(9888));
    assert!(remote_srv.mdns.is_some());
}
