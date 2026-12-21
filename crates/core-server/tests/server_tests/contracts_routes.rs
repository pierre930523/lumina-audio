use super::common::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_contract1_2_3_routes() {
    let pool = core_db::open_test_database().await.unwrap();
    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(
        Some(pool.clone()),
        Some(player.clone()),
    ));
    let app = build_router(state);

    // Pair client
    let init_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/pair/initiate")
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"device_name":"ContractTester"}"#))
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

    // 1. Contract #1: Playback state, resume, reconnect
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
    assert_eq!(state_resp.status(), StatusCode::OK);
    let pb_state: serde_json::Value =
        serde_json::from_slice(&to_bytes(state_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(pb_state["state_code"], 1);
    assert_eq!(pb_state["state_name"], "Stopped");
    assert_eq!(pb_state["clock_source"], "stream_frames");
    assert_eq!(pb_state["device_lost"], false);

    // Pause then Resume
    let pause_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/pause")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pause_resp.status(), StatusCode::OK);

    let resume_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/resume")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resume_resp.status(), StatusCode::OK);
    let res_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(resume_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(res_val["status"], "playing");

    // Reconnect
    let rec_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/reconnect")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rec_resp.status(), StatusCode::OK);

    // 2. Setup audio files for Contract #2 & #3
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root_dir = std::env::temp_dir().join(format!("lumina_srv_contracts_{ts}"));
    let album_dir = root_dir.join("Artist C").join("Album C");
    std::fs::create_dir_all(&album_dir).unwrap();
    let track_path = album_dir.join("01 - Song.wav");
    write_test_wav(&track_path, 44_100, 2, 44_100);

    let lrc_path = album_dir.join("01 - Song.lrc");
    std::fs::write(
        &lrc_path,
        "[00:01.00]Sidecar line 1\n[00:04.00]Sidecar line 2\n",
    )
    .unwrap();

    let cover_path = album_dir.join("cover.png");
    let dummy_png = [
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(&cover_path, dummy_png).unwrap();

    // Scan
    let scan_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/scan")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"path": root_dir.to_string_lossy()}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(scan_resp.status(), StatusCode::OK);

    // Get tracks and verify enriched fields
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
    let trk = &tracks[0];
    let tid = trk["id"].as_str().unwrap().to_string();
    assert!(trk.get("sample_rate_hz").is_some());
    assert!(trk.get("bit_depth").is_some());
    assert!(trk.get("channels").is_some());
    assert!(trk.get("codec").is_some());
    assert!(trk.get("has_lyrics").is_some());
    assert!(trk.get("cover_url").is_some());

    // 2. Contract #2: Artwork endpoints
    let art_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/artwork/{tid}"))
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(art_resp.status(), StatusCode::OK);
    assert!(
        art_resp
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("image/")
    );
    let art_bytes = to_bytes(art_resp.into_body(), 1024 * 64).await.unwrap();
    assert!(!art_bytes.is_empty());

    // Artwork override
    let dummy_user_img = root_dir.join("user_cover.png");
    std::fs::write(&dummy_user_img, dummy_png).unwrap();
    let art_ovr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/artwork/{tid}/override"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"image_path": dummy_user_img.to_string_lossy()}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(art_ovr_resp.status().is_success());

    // Clear artwork override
    let del_art_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/artwork/{tid}/override"))
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(del_art_resp.status().is_success());

    // Rescan library
    let rescan_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/rescan")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"force":false}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rescan_resp.status(), StatusCode::OK);

    // 3. Contract #3: Lyrics endpoints
    let lyr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/lyrics/{tid}"))
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lyr_resp.status(), StatusCode::OK);
    let lyr_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(lyr_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert_eq!(lyr_val["found"], true);
    assert_eq!(lyr_val["source"], "sidecar_lrc");

    // Lyrics override
    let manual_lrc = root_dir.join("manual.lrc");
    std::fs::write(&manual_lrc, "[00:00.50]Manual REST lyric\n").unwrap();
    let lyr_ovr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/lyrics/{tid}/override"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"file_path": manual_lrc.to_string_lossy()}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(lyr_ovr_resp.status().is_success());

    // Query lyrics after override -> user_file
    let lyr_resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/lyrics/{tid}"))
                .method("GET")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(lyr_resp2.status(), StatusCode::OK);
    let lyr_val2: serde_json::Value =
        serde_json::from_slice(&to_bytes(lyr_resp2.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert_eq!(lyr_val2["source"], "user_file");

    // Delete lyrics override
    let del_lyr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/lyrics/{tid}/override"))
                .method("DELETE")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(del_lyr_resp.status().is_success());

    player.shutdown();
    let _ = std::fs::remove_dir_all(root_dir);
}
