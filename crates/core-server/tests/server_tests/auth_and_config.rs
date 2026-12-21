use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::ServerConfig;
use core_server::discovery::MdnsConfig;
use core_server::error::ServerError;
use core_server::pairing::qr::{generate_qr_pairing_uri, validate_qr_pairing_uri};
use core_server::pairing::{PinPairingManager, validate_pin_format};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_server::ws::messages::{PlaybackStatePayload, WsMessage};
use std::sync::Arc;
use tower::ServiceExt;

#[test]
fn test_server_config_defaults() {
    let cfg = ServerConfig::default();
    assert_eq!(cfg.bind_addr.to_string(), "127.0.0.1:9888");
    assert!(!cfg.allow_remote_control);
    assert!(!cfg.enable_mdns);
    assert_eq!(cfg.effective_bind_addr().to_string(), "127.0.0.1:9888");

    let clamped = ServerConfig {
        bind_addr: "0.0.0.0:9888".parse().unwrap(),
        ..Default::default()
    };
    assert_eq!(clamped.effective_bind_addr().to_string(), "127.0.0.1:9888");

    let remote = ServerConfig::with_remote_control(9888);
    assert_eq!(remote.bind_addr.to_string(), "0.0.0.0:9888");
    assert!(remote.allow_remote_control);
    assert!(remote.enable_mdns);
    assert_eq!(remote.effective_bind_addr().to_string(), "0.0.0.0:9888");
}

#[tokio::test]
async fn test_pin_pairing_flow_and_replay_prevention() {
    let manager = PinPairingManager::new(60.0, 5, None);
    let pin = manager.generate_pin("iPhone").await;

    assert_eq!(pin.len(), 6);
    assert!(validate_pin_format(&pin));

    // Valid pairing
    let token = manager
        .attempt_pairing("192.168.1.10", "client-1", "iPhone", "iOS", &pin)
        .await
        .expect("Valid PIN pairing should succeed");

    assert!(token.starts_with("lum_sec_"));
    assert!(manager.is_token_valid(&token).await);

    // Replay with consumed PIN must fail
    let replay = manager
        .attempt_pairing("192.168.1.10", "client-1", "iPhone", "iOS", &pin)
        .await;
    assert!(matches!(replay, Err(ServerError::PinNotFoundOrExpired)));
}

#[tokio::test]
async fn test_pin_rate_limiter_lockout() {
    let manager = PinPairingManager::new(60.0, 5, None);
    let malicious_ip = "192.168.1.200";

    // 5 consecutive wrong PINs
    for _ in 0..5 {
        let res = manager
            .attempt_pairing(malicious_ip, "attacker", "device", "linux", "000000")
            .await;
        assert!(res.is_err());
    }

    // 6th attempt should be locked out
    let locked_res = manager
        .attempt_pairing(malicious_ip, "attacker", "device", "linux", "123456")
        .await;
    assert!(matches!(locked_res, Err(ServerError::IpLockedOut)));
}

#[test]
fn test_qr_pairing_uri_contracts() {
    let uri = generate_qr_pairing_uri("849201", "192.168.1.100", 9888, None);
    assert_eq!(uri, "lumina://pair?pin=849201&host=192.168.1.100&port=9888");
    assert!(validate_qr_pairing_uri(&uri));

    let uri_nonce = generate_qr_pairing_uri("849201", "192.168.1.100", 9888, Some("abc123nonce"));
    assert!(validate_qr_pairing_uri(&uri_nonce));
}

#[test]
fn test_mdns_config_attributes() {
    let mdns = MdnsConfig::default();
    assert_eq!(mdns.service_type, "_lumina._tcp.local.");
    assert_eq!(mdns.port, 9888);
    assert_eq!(
        mdns.txt_records.get("server_name").unwrap(),
        "Lumina-Desktop"
    );
    assert_eq!(mdns.txt_records.get("version").unwrap(), "0.1.0");
    assert_eq!(mdns.txt_records.get("api_version").unwrap(), "1");
    assert_eq!(mdns.txt_records.get("pairing_required").unwrap(), "true");
}

#[tokio::test]
async fn test_axum_router_pairing_and_auth_middleware() {
    let state = Arc::new(AppState::new(None));
    let app = build_router(state.clone());

    // 1. Unauthenticated request to /api/v1/playback/state must return 401 Unauthorized
    let unauth_req = Request::builder()
        .uri("/api/v1/playback/state")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(unauth_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // 2. Initiate pairing via POST /api/v1/pair/initiate
    let init_req = Request::builder()
        .uri("/api/v1/pair/initiate")
        .method("POST")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"device_name": "Test-Client"}"#))
        .unwrap();

    let init_resp = app.clone().oneshot(init_req).await.unwrap();
    assert_eq!(init_resp.status(), StatusCode::OK);
    let init_bytes = to_bytes(init_resp.into_body(), 1024 * 1024).await.unwrap();
    let init_val: serde_json::Value = serde_json::from_slice(&init_bytes).unwrap();
    let pin = init_val["pin"].as_str().expect("valid pin returned");

    // 3. Verify pairing via POST /api/v1/pair/verify
    let verify_body = format!(
        r#"{{"pin": "{}", "client_id": "c1", "device_name": "Test-Client", "platform": "desktop"}}"#,
        pin
    );
    let verify_req = Request::builder()
        .uri("/api/v1/pair/verify")
        .method("POST")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(verify_body))
        .unwrap();

    let verify_resp = app.clone().oneshot(verify_req).await.unwrap();
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let verify_bytes = to_bytes(verify_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let verify_val: serde_json::Value = serde_json::from_slice(&verify_bytes).unwrap();
    let token = verify_val["token"].as_str().expect("valid token returned");

    // 4. Authenticated request to /api/v1/playback/state with Bearer token must succeed (200 OK)
    let auth_req = Request::builder()
        .uri("/api/v1/playback/state")
        .method("GET")
        .header(header::AUTHORIZATION, format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let auth_resp = app.clone().oneshot(auth_req).await.unwrap();
    assert_eq!(auth_resp.status(), StatusCode::OK);

    // 5. Authenticated request to /api/v1/playback/play must succeed
    let play_req = Request::builder()
        .uri("/api/v1/playback/play")
        .method("POST")
        .header(header::AUTHORIZATION, format!("Bearer {}", token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"track_id": "trk-001"}"#))
        .unwrap();

    let play_resp = app.clone().oneshot(play_req).await.unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);

    // 6. Check updated state
    let state_req = Request::builder()
        .uri("/api/v1/playback/state")
        .method("GET")
        .header(header::AUTHORIZATION, format!("Bearer {}", token))
        .body(Body::empty())
        .unwrap();

    let state_resp = app.clone().oneshot(state_req).await.unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_bytes = to_bytes(state_resp.into_body(), 1024 * 1024).await.unwrap();
    let state_val: serde_json::Value = serde_json::from_slice(&state_bytes).unwrap();
    assert_eq!(state_val["status"], "playing");
    assert_eq!(state_val["track_id"], "trk-001");
}

#[tokio::test]
async fn test_cors_headers_present() {
    let state = Arc::new(AppState::new(None));
    let app = build_router(state);

    let req = Request::builder()
        .uri("/api/v1/pair/initiate")
        .method("OPTIONS")
        .header(header::ORIGIN, "http://localhost:3000")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .unwrap(),
        "http://localhost:3000"
    );
}

#[test]
fn test_ws_message_serialization() {
    let ws_msg = WsMessage::PlaybackStateChanged {
        payload: PlaybackStatePayload {
            status: "playing".to_string(),
            track_id: Some("trk-001".to_string()),
            position_ms: 12500,
            duration_ms: 163000,
            ..Default::default()
        },
    };

    let serialized = serde_json::to_string(&ws_msg).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
    assert_eq!(parsed["type"], "PlaybackStateChanged");
    assert_eq!(parsed["payload"]["status"], "playing");
    assert_eq!(parsed["payload"]["track_id"], "trk-001");
    assert_eq!(parsed["payload"]["position_ms"], 12500);
    assert_eq!(parsed["payload"]["duration_ms"], 163000);
}
