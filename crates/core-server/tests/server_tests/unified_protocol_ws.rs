use super::common::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_server::ws::messages::WsMessage;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_unified_protocol_snapshot_commands_queue_and_lumina_errors() {
    use core_types::{
        LuminaError, LuminaErrorCode, PlaybackCommand, PlaybackLifecycleState, PlaybackState,
        ProtocolSnapshot, QueueState, RepeatMode, TrackMetadata,
    };

    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(None, Some(player.clone())));
    let app = build_router(state.clone());
    let token = pair_test_token(&app).await;

    // 1. Unauthenticated request must return structured LuminaError + legacy keys
    let unauth_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/snapshot")
                .method("GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);
    let unauth_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(unauth_resp.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(unauth_val["status"], "error");
    assert!(unauth_val["error"].as_str().is_some());
    let unauth_err: LuminaError = serde_json::from_value(unauth_val).unwrap();
    assert_eq!(unauth_err.code, LuminaErrorCode::StreamAuthRequired);
    assert_eq!(unauth_err.http_status, Some(401));

    // 2. GET /api/v1/snapshot returns canonical ProtocolSnapshot with monotonic sequence
    let snap1_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/snapshot")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(snap1_resp.status(), StatusCode::OK);
    let snap1: ProtocolSnapshot =
        serde_json::from_slice(&to_bytes(snap1_resp.into_body(), 256 * 1024).await.unwrap())
            .unwrap();
    assert!(snap1.server_time_ms > 0);
    assert_eq!(snap1.sequence, 1);
    assert_eq!(snap1.playback.status, PlaybackLifecycleState::Stopped);
    assert!(snap1.signal_path.is_some());
    assert!(!snap1.devices.is_empty());
    assert!(!snap1.zones.is_empty());

    // 3. Queue REST endpoints: load, enqueue (append & play_next), reorder, delete, OOB error, clear
    let t1 = TrackMetadata {
        track_id: "q-trk-1".into(),
        provider_id: "local".into(),
        title: "Track One".into(),
        artist: "Artist A".into(),
        album: "Album X".into(),
        duration_ms: 180_000,
        ..Default::default()
    };
    let t2 = TrackMetadata {
        track_id: "q-trk-2".into(),
        provider_id: "local".into(),
        title: "Track Two".into(),
        artist: "Artist A".into(),
        album: "Album X".into(),
        duration_ms: 210_000,
        ..Default::default()
    };
    let t3 = TrackMetadata {
        track_id: "q-trk-3".into(),
        provider_id: "qobuz".into(),
        title: "Track Three".into(),
        artist: "Artist B".into(),
        album: "Album Y".into(),
        duration_ms: 240_000,
        ..Default::default()
    };

    let load_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/load")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "items": [t1, t2],
                        "start_index": 0,
                        "auto_play": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(load_resp.status(), StatusCode::OK);
    let q_loaded: QueueState =
        serde_json::from_slice(&to_bytes(load_resp.into_body(), 128 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(q_loaded.items.len(), 2);
    assert_eq!(q_loaded.current_index, Some(0));
    assert_eq!(q_loaded.items[0].track.track_id, "q-trk-1");
    assert!(q_loaded.queue_epoch >= 1);

    // Enqueue play_next inserts right after current_index (at index 1)
    let enq_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/enqueue")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "items": [t3], "play_next": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enq_resp.status(), StatusCode::OK);
    let q_enq: QueueState =
        serde_json::from_slice(&to_bytes(enq_resp.into_body(), 128 * 1024).await.unwrap()).unwrap();
    assert_eq!(q_enq.items.len(), 3);
    assert_eq!(q_enq.items[1].track.track_id, "q-trk-3");
    assert!(q_enq.items[1].is_user_queued);

    // Reorder: move index 2 -> 0 (current_index 0 shifts to 1)
    let reorder_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/reorder")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "from_index": 2, "to_index": 0 }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reorder_resp.status(), StatusCode::OK);
    let q_reordered: QueueState = serde_json::from_slice(
        &to_bytes(reorder_resp.into_body(), 128 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(q_reordered.items[0].track.track_id, "q-trk-2");
    assert_eq!(q_reordered.current_index, Some(1));

    // Delete out-of-bounds returns 400 + structured LuminaError
    let oob_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/99")
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oob_resp.status(), StatusCode::BAD_REQUEST);
    let oob_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(oob_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(oob_val["status"], "error");
    let oob_err: LuminaError = serde_json::from_value(oob_val).unwrap();
    assert_eq!(oob_err.code, LuminaErrorCode::InvalidCommand);

    // Delete valid index 0 -> current_index shifts 1 -> 0
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/0")
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let q_del: QueueState =
        serde_json::from_slice(&to_bytes(del_resp.into_body(), 128 * 1024).await.unwrap()).unwrap();
    assert_eq!(q_del.items.len(), 2);
    assert_eq!(q_del.current_index, Some(0));
    assert_eq!(q_del.items[0].track.track_id, "q-trk-1");

    // 4. POST /api/v1/playback/command: SetVolume, SetMute, SetRepeatMode, SetShuffle, Next, Previous
    for cmd in [
        PlaybackCommand::SetVolume { volume: 0.65 },
        PlaybackCommand::SetMute { muted: true },
        PlaybackCommand::SetRepeatMode {
            mode: RepeatMode::All,
        },
        PlaybackCommand::SetShuffle { enabled: true },
        PlaybackCommand::Next,
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/playback/command")
                    .method("POST")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_string(&cmd).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "command {cmd:?} failed");
    }

    // Verify GET /api/v1/playback/state deserializes as canonical PlaybackState + legacy fields
    let st_resp = app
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
    assert_eq!(st_resp.status(), StatusCode::OK);
    let st_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(st_resp.into_body(), 128 * 1024).await.unwrap()).unwrap();
    assert!(st_val.get("epoch").is_some());
    assert!(st_val["timestamp_ms"].as_u64().unwrap_or(0) > 0);
    let canonical_pb: PlaybackState = serde_json::from_value(st_val).unwrap();
    assert!(canonical_pb.is_muted);
    assert!((canonical_pb.volume - 0.65).abs() < 1e-4);
    assert_eq!(canonical_pb.repeat_mode, RepeatMode::All);
    assert!(canonical_pb.shuffle);
    assert_eq!(canonical_pb.track_id.as_deref(), Some("q-trk-3"));

    // Unknown zone in SetActiveZone returns 404 + DeviceNotFound LuminaError
    let bad_zone_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/command")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_string(&PlaybackCommand::SetActiveZone {
                        zone_id: "zone-does-not-exist".into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_zone_resp.status(), StatusCode::NOT_FOUND);
    let bad_zone_err: LuminaError = serde_json::from_slice(
        &to_bytes(bad_zone_resp.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bad_zone_err.code, LuminaErrorCode::DeviceNotFound);

    // Clear queue & verify snapshot sequence advances
    let clear_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/queue/clear")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(clear_resp.status(), StatusCode::OK);
    let q_cleared: QueueState =
        serde_json::from_slice(&to_bytes(clear_resp.into_body(), 64 * 1024).await.unwrap())
            .unwrap();
    assert!(q_cleared.items.is_empty());
    assert_eq!(q_cleared.current_index, None);

    let snap2_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/snapshot")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let snap2: ProtocolSnapshot =
        serde_json::from_slice(&to_bytes(snap2_resp.into_body(), 256 * 1024).await.unwrap())
            .unwrap();
    assert!(snap2.sequence > snap1.sequence);

    player.shutdown();
}

#[tokio::test]
async fn test_server_ws_snapshot_typed_command_invalid_json_unicast_and_lagged_resync() {
    use core_types::{LuminaErrorCode, PlaybackCommand, RepeatMode, WsServerEvent};
    use tokio::io::AsyncWriteExt;

    let state = Arc::new(AppState::new(None));
    let app = build_router(state.clone());
    let token = pair_test_token(&app).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Client A connects with ?snapshot=true -> must receive WsServerEvent::Snapshot
    let mut client_a =
        connect_raw_ws(port, &format!("/api/v1/ws?token={token}&snapshot=true")).await;
    let first_frame = read_ws_server_text_frame(&mut client_a, std::time::Duration::from_secs(2))
        .await
        .expect("snapshot=true must send Snapshot frame");
    let first_ev: WsServerEvent = serde_json::from_str(&first_frame).unwrap();
    match first_ev {
        WsServerEvent::Snapshot(snap) => {
            assert!(snap.server_time_ms > 0);
            assert!(snap.sequence >= 1);
            assert!(!snap.zones.is_empty());
        }
        other => panic!("Expected WsServerEvent::Snapshot first, got {other:?}"),
    }
    // Drain the 2 follow-up legacy compat frames (PlaybackStateChanged + SignalPathUpdated)
    let _ = read_ws_server_text_frame(&mut client_a, std::time::Duration::from_secs(2)).await;
    let _ = read_ws_server_text_frame(&mut client_a, std::time::Duration::from_secs(2)).await;

    // 2. Client B connects without snapshot
    let mut client_b = connect_raw_ws(port, &format!("/api/v1/ws?token={token}")).await;
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    // 3. Invalid JSON from Client A must unicast WsServerEvent::Error ONLY to Client A (NOT Client B)
    client_a
        .write_all(&encode_ws_client_text_frame("{{{not-valid-json"))
        .await
        .unwrap();
    let err_frame = read_ws_server_text_frame(&mut client_a, std::time::Duration::from_secs(2))
        .await
        .expect("sender must receive unicast Error frame on invalid JSON");
    let err_ev: WsServerEvent = serde_json::from_str(&err_frame).unwrap();
    match err_ev {
        WsServerEvent::Error(err) => {
            assert_eq!(err.code, LuminaErrorCode::InvalidCommand);
            assert!(err.message.contains("Invalid JSON"));
        }
        other => panic!("Expected WsServerEvent::Error, got {other:?}"),
    }
    let b_unexpected =
        read_ws_server_text_frame(&mut client_b, std::time::Duration::from_millis(150)).await;
    assert!(
        b_unexpected.is_none(),
        "Client B must NOT receive Client A's invalid-JSON error, got: {b_unexpected:?}"
    );

    // 4. Typed PlaybackCommand over WS from Client A updates state and broadcasts to Client B
    let cmd_json = serde_json::to_string(&PlaybackCommand::SetRepeatMode {
        mode: RepeatMode::One,
    })
    .unwrap();
    client_a
        .write_all(&encode_ws_client_text_frame(&cmd_json))
        .await
        .unwrap();

    let mut saw_repeat_one = false;
    for _ in 0..4 {
        if let Some(frame) =
            read_ws_server_text_frame(&mut client_b, std::time::Duration::from_secs(2)).await
            && let Ok(WsServerEvent::PlaybackStateChanged(pb)) = serde_json::from_str(&frame)
            && pb.repeat_mode == RepeatMode::One
        {
            saw_repeat_one = true;
            break;
        }
    }
    assert!(
        saw_repeat_one,
        "Typed PlaybackCommand::SetRepeatMode over WS must broadcast updated PlaybackStateChanged"
    );

    // 5. Flood >128 broadcast messages on idle Client B -> RecvError::Lagged must push fresh Snapshot
    // Drain any remaining frames on Client A/B first
    while read_ws_server_text_frame(&mut client_b, std::time::Duration::from_millis(30))
        .await
        .is_some()
    {}

    for i in 0..200u32 {
        let _ = state.broadcast_tx.send(WsMessage::StateChanged {
            extra: serde_json::json!({ "flood": i }),
        });
    }
    let mut saw_lagged_snapshot = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Some(frame) =
            read_ws_server_text_frame(&mut client_b, std::time::Duration::from_millis(250)).await
            && let Ok(WsServerEvent::Snapshot(snap)) = serde_json::from_str(&frame)
        {
            assert_eq!(snap.playback.repeat_mode, RepeatMode::One);
            saw_lagged_snapshot = true;
            break;
        }
    }
    assert!(
        saw_lagged_snapshot,
        "WebSocket RecvError::Lagged must push a fresh WsServerEvent::Snapshot for resync"
    );

    srv_handle.abort();
}
