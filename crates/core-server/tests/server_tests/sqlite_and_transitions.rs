use super::common::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_server::ws::messages::WsMessage;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_sqlite_scan_search_tracks_and_headless_playback() {
    let pool = core_db::open_test_database()
        .await
        .expect("open in-memory test DB");
    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(Some(pool), Some(player.clone())));
    let app = build_router(state);

    // Pair client
    let init_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let init_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(init_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    let pin = init_val["pin"].as_str().unwrap();

    let verify_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/verify")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"pin":"{pin}"}}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    let verify_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(verify_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    let token = verify_val["token"].as_str().unwrap().to_string();

    // Create temp music folder Artist/Album/01 - Dawn.wav
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root_dir = std::env::temp_dir().join(format!("lumina_srv_scan_{ts}"));
    let album_dir = root_dir.join("Pink Floyd").join("Meddle");
    std::fs::create_dir_all(&album_dir).unwrap();
    write_test_wav(&album_dir.join("01 - Dawn.wav"), 48_000, 2, 96_000);

    // POST /api/v1/library/scan
    let scan_req = Request::builder()
        .uri("/api/v1/library/scan")
        .method("POST")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"path": root_dir.to_string_lossy()}).to_string(),
        ))
        .unwrap();
    let scan_resp = app.clone().oneshot(scan_req).await.unwrap();
    assert_eq!(scan_resp.status(), StatusCode::OK);
    let scan_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(scan_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert_eq!(scan_val["tracks_count"], 1);
    assert_eq!(scan_val["albums_count"], 1);

    // GET /api/v1/library/albums
    let albums_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/albums")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(albums_resp.status(), StatusCode::OK);
    let albums: serde_json::Value =
        serde_json::from_slice(&to_bytes(albums_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(albums.as_array().unwrap().len(), 1);
    assert_eq!(albums[0]["title"], "Meddle");
    assert_eq!(albums[0]["artist"], "Pink Floyd");

    // GET /api/v1/library/tracks
    let tracks_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/tracks")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tracks_resp.status(), StatusCode::OK);
    let tracks: serde_json::Value =
        serde_json::from_slice(&to_bytes(tracks_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    let track_id = tracks[0]["id"].as_str().unwrap().to_string();
    assert_eq!(tracks[0]["sample_rate_hz"], 48_000);

    // GET /api/v1/library/search?q=Dawn
    let search_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/search?q=Dawn")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(search_resp.status(), StatusCode::OK);
    let search_hits: serde_json::Value =
        serde_json::from_slice(&to_bytes(search_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert!(!search_hits.as_array().unwrap().is_empty());

    // POST /api/v1/playback/play
    let play_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/play")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"track_id":"{track_id}"}}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(play_resp.status(), StatusCode::OK);

    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // GET /api/v1/playback/state -> real position_ms > 0
    let state_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/state")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let pb_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(state_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(pb_val["status"], "playing");
    assert!(pb_val["position_ms"].as_u64().unwrap_or(0) > 0);

    player.shutdown();
    let _ = std::fs::remove_dir_all(root_dir);
}

#[tokio::test]
async fn test_server_transition_watcher_emits_track_changed_and_queue_updated() {
    use core_audio::stream::StreamSource;
    use core_server::spawn_playback_transition_watcher;
    use core_types::{DeckState, DeckTrackMetadata};

    // Without player, watcher returns None.
    let no_player_state = Arc::new(AppState::new(None));
    assert!(spawn_playback_transition_watcher(no_player_state).is_none());

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_srv_watcher_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav1 = tmp_dir.join("w1.wav");
    let wav2 = tmp_dir.join("w2.wav");
    write_test_wav(&wav1, 48_000, 2, 48_000 / 2); // 500ms
    write_test_wav(&wav2, 48_000, 2, 48_000 * 3); // 3000ms

    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(None, Some(player.clone())));
    let app = build_router(state.clone());

    // Pair client for REST verification
    let init_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let init_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(init_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    let pin = init_val["pin"].as_str().unwrap();
    let verify_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/verify")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(format!(r#"{{"pin":"{pin}"}}"#)))
                .unwrap(),
        )
        .await
        .unwrap();
    let verify_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(verify_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    let token = verify_val["token"].as_str().unwrap().to_string();

    let mut rx = state.broadcast_tx.subscribe();
    let watcher =
        spawn_playback_transition_watcher(state.clone()).expect("watcher handle when player Some");

    let meta1 = DeckTrackMetadata {
        track_id: "srv-trk-1".to_string(),
        provider_id: "local".to_string(),
        title: "Server Track 1".to_string(),
        artist: "Artist 1".to_string(),
        album: "Album 1".to_string(),
        cover_url: Some("https://cdn.example.com/srv-1.jpg".to_string()),
        duration_ms: 500,
    };
    let meta2 = DeckTrackMetadata {
        track_id: "srv-trk-2".to_string(),
        provider_id: "qobuz".to_string(),
        title: "Server Track 2".to_string(),
        artist: "Artist 2".to_string(),
        album: "Album 2".to_string(),
        cover_url: Some("https://cdn.example.com/srv-2.jpg".to_string()),
        duration_ms: 3_000,
    };

    player
        .play_stream_with_metadata(StreamSource::local_file(&wav1), "Local 1", Some(meta1))
        .expect("play wav1");
    player
        .prepare_standby_with_metadata(StreamSource::local_file(&wav2), "Qobuz 2", Some(meta2))
        .expect("prepare standby wav2");

    // Wait for standby to become ready before track 1 finishes if needed
    let mut ready = false;
    for _ in 0..80 {
        if player.dual_deck_status().deck_b_state == DeckState::StandbyReady
            || player.swap_generation() >= 1
        {
            ready = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert!(ready);

    let mut saw_track_changed = None;
    let mut saw_queue_updated = None;
    let mut saw_pb_changed = None;
    let mut saw_sp_updated = false;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline
        && (saw_track_changed.is_none()
            || saw_queue_updated.is_none()
            || saw_pb_changed.is_none()
            || !saw_sp_updated)
    {
        match tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(WsMessage::Event { event, payload })) if event == "track_changed" => {
                saw_track_changed = Some(payload);
            }
            Ok(Ok(WsMessage::Event { event, payload })) if event == "queue_updated" => {
                saw_queue_updated = Some(payload);
            }
            Ok(Ok(WsMessage::PlaybackStateChanged { payload })) if payload.swap_generation >= 1 => {
                saw_pb_changed = Some(payload);
            }
            Ok(Ok(WsMessage::SignalPathUpdated { payload })) if !payload.nodes.is_empty() => {
                saw_sp_updated = true;
            }
            _ => {}
        }
    }

    let tc = saw_track_changed.expect("watcher must emit track_changed");
    assert_eq!(tc["swap_generation"], 1);
    assert_eq!(tc["position_ms"], 0);
    assert!(tc["duration_ms"].as_u64().unwrap_or(0) >= 2_500);
    assert_eq!(tc["track"]["track_id"], "srv-trk-2");
    assert_eq!(tc["track_id"], "srv-trk-2");
    assert_eq!(tc["provider_id"], "qobuz");
    assert_eq!(tc["title"], "Server Track 2");
    assert_eq!(tc["artist"], "Artist 2");
    assert_eq!(tc["album"], "Album 2");
    assert_eq!(tc["cover_url"], "https://cdn.example.com/srv-2.jpg");

    let qu = saw_queue_updated.expect("watcher must emit queue_updated");
    assert_eq!(qu["swap_generation"], 1);
    assert_eq!(qu["track_id"], "srv-trk-2");

    let pb = saw_pb_changed.expect("watcher must emit PlaybackStateChanged");
    assert_eq!(pb.swap_generation, 1);
    assert_eq!(pb.track_id.as_deref(), Some("srv-trk-2"));
    assert_eq!(
        pb.track.as_ref().map(|t| t.title.as_str()),
        Some("Server Track 2")
    );
    assert!(saw_sp_updated, "watcher must emit SignalPathUpdated");

    // REST /api/v1/playback/state reflects current_track & swap_generation
    let state_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/state")
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(state_resp.status(), StatusCode::OK);
    let state_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(state_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(state_val["swap_generation"], 1);
    assert_eq!(state_val["current_track_id"], "srv-trk-2");
    assert_eq!(state_val["track_id"], "srv-trk-2");
    assert_eq!(state_val["current_track"]["track_id"], "srv-trk-2");
    assert_eq!(state_val["current_track"]["title"], "Server Track 2");

    watcher.abort();
    player.shutdown();
    let _ = std::fs::remove_dir_all(tmp_dir);
}
