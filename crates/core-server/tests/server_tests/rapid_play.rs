use super::common::*;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_server::ws::messages::WsMessage;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_rapid_30_play_requests_latest_wins_and_no_state_lock_stall() {
    use core_types::{DeckTrackMetadata, StreamKey, StreamSourceSpec};
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("lumina_srv_rapid30_{ts}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let wav_44 = tmp_dir.join("s44.wav");
    let wav_48 = tmp_dir.join("s48.wav");
    let wav_96 = tmp_dir.join("s96.wav");
    write_test_wav(&wav_44, 44_100, 2, 44_100 * 2);
    write_test_wav(&wav_48, 48_000, 2, 48_000 * 2);
    write_test_wav(&wav_96, 96_000, 2, 96_000 * 2);
    let wav_96_bytes = Arc::new(std::fs::read(&wav_96).unwrap());

    // Mock HTTP server with a stalled endpoint and a fast 96kHz WAV endpoint
    let mock_http = axum::Router::new()
        .route(
            "/stalled.wav",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_secs(15)).await;
                (StatusCode::OK, Vec::<u8>::new())
            }),
        )
        .route(
            "/ok96.wav",
            axum::routing::get({
                let data = wav_96_bytes.clone();
                move |headers: axum::http::HeaderMap| {
                    let d = data.clone();
                    async move {
                        if let Some(range) =
                            headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                            && let Some(spec) = range.strip_prefix("bytes=")
                            && let Some((s, e)) = spec.split_once('-')
                        {
                            let start: usize = s.parse().unwrap_or(0).min(d.len() - 1);
                            let end: usize = if e.is_empty() {
                                d.len() - 1
                            } else {
                                e.parse().unwrap_or(d.len() - 1).min(d.len() - 1)
                            };
                            return (
                                StatusCode::PARTIAL_CONTENT,
                                [
                                    (header::ACCEPT_RANGES, "bytes".to_string()),
                                    (
                                        header::CONTENT_RANGE,
                                        format!("bytes {start}-{end}/{}", d.len()),
                                    ),
                                    (header::CONTENT_TYPE, "audio/wav".to_string()),
                                ],
                                d[start..=end].to_vec(),
                            );
                        }
                        (
                            StatusCode::OK,
                            [
                                (header::ACCEPT_RANGES, "bytes".to_string()),
                                (
                                    header::CONTENT_RANGE,
                                    format!("bytes 0-{}/{}", d.len() - 1, d.len()),
                                ),
                                (header::CONTENT_TYPE, "audio/wav".to_string()),
                            ],
                            (*d).clone(),
                        )
                    }
                }
            }),
        );
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    let http_srv = tokio::spawn(async move {
        let _ = axum::serve(http_listener, mock_http).await;
    });

    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(None, Some(player.clone())));
    let watcher = core_server::spawn_playback_transition_watcher(state.clone())
        .expect("watcher handle when player Some");
    let token = "lum_sec_rapid30_test_token";
    state.pairing_manager.register_token(token).await;
    let app = build_router(state.clone());
    let mut ws_rx = state.broadcast_tx.subscribe();

    let mut max_post_ms: u128 = 0;
    let mut max_get_ms: u128 = 0;
    let mut last_epoch: u64 = 0;

    for i in 1u64..=30 {
        let body = if i == 30 {
            serde_json::json!({
                "track_id": "srv-rapid-30",
                "playback_epoch": i,
                "source": "Tidal HI_RES",
                "track": DeckTrackMetadata {
                    track_id: "srv-rapid-30".to_string(),
                    provider_id: "tidal".to_string(),
                    title: "Settled Server Track 30".to_string(),
                    artist: "Artist 30".to_string(),
                    album: "Album 30".to_string(),
                    cover_url: None,
                    duration_ms: 2000,
                },
                "source_spec": StreamSourceSpec::DirectRange {
                    key: StreamKey::new("tidal", "srv-rapid-30", "HI_RES"),
                    url: format!("http://127.0.0.1:{http_port}/ok96.wav"),
                    headers: BTreeMap::new(),
                    bitrate_bps: Some(4_608_000),
                    mime_type: Some("audio/wav".to_string()),
                    hint_extension: Some("wav".to_string()),
                    content_length: Some(wav_96_bytes.len() as u64),
                    expire_at: None,
                    init_range_end: None,
                    index_range_start: None,
                    index_range_end: None,
                    loudness: None,
                    album_loudness: None,
                }
            })
        } else if i % 2 == 1 {
            serde_json::json!({
                "track_id": format!("srv-rapid-{i}"),
                "playback_epoch": i,
                "stream_url": format!("http://127.0.0.1:{http_port}/stalled.wav"),
                "hint_extension": "wav",
            })
        } else {
            let p = if i % 4 == 0 { &wav_48 } else { &wav_44 };
            serde_json::json!({
                "track_id": format!("srv-rapid-{i}"),
                "playback_epoch": i,
                "file_path": p.to_string_lossy(),
            })
        };

        let t0 = Instant::now();
        let play_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/playback/play")
                    .method("POST")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        max_post_ms = max_post_ms.max(t0.elapsed().as_millis());
        assert_eq!(play_resp.status(), StatusCode::OK);
        let play_val: serde_json::Value =
            serde_json::from_slice(&to_bytes(play_resp.into_body(), 1024 * 64).await.unwrap())
                .unwrap();
        let ep = play_val["playback_epoch"].as_u64().unwrap_or(0);
        assert!(
            ep >= last_epoch,
            "monotonic epoch prev={last_epoch} cur={ep}"
        );
        last_epoch = ep;

        // Verify GET /api/v1/playback/state never stalls behind playback_state write lock
        let t1 = Instant::now();
        let st_resp = app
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
        max_get_ms = max_get_ms.max(t1.elapsed().as_millis());
        assert_eq!(st_resp.status(), StatusCode::OK);
    }

    assert!(
        max_post_ms < 100,
        "POST /api/v1/playback/play stalled for {max_post_ms}ms"
    );
    assert!(
        max_get_ms < 100,
        "GET /api/v1/playback/state stalled for {max_get_ms}ms"
    );

    // Wait for track 30 to settle into playing
    let mut settled = None;
    for _ in 0..120 {
        let st_resp = app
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
        let val: serde_json::Value =
            serde_json::from_slice(&to_bytes(st_resp.into_body(), 1024 * 64).await.unwrap())
                .unwrap();
        if val["status"] == "playing" && val["current_track_id"] == "srv-rapid-30" {
            settled = Some(val);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let settled = settled.expect("final track 30 must settle into playing");
    assert!(settled["playback_epoch"].as_u64().unwrap_or(0) >= 30);

    // Stale epoch (5 < 30) must be ignored
    let stale_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/play")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "track_id": "srv-stale-5",
                        "playback_epoch": 5,
                        "file_path": wav_44.to_string_lossy(),
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_resp.status(), StatusCode::OK);
    let stale_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(stale_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(stale_val["status"], "ignored");

    // Epoch-less stalled play right after epoched track 30:
    // 1. Must advance playback_epoch > 30
    // 2. Even after transition watcher ticks (80ms), GET /api/v1/playback/state and WS broadcasts
    //    must stay in "loading" for Track 31 and NEVER flash back to Old Track 30 ("playing").
    let ep30 = settled["playback_epoch"].as_u64().unwrap();
    // Drain prior WS messages first
    while ws_rx.try_recv().is_ok() {}
    let ep31_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/play")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "track_id": "srv-epochless-31",
                        "stream_url": format!("http://127.0.0.1:{http_port}/stalled.wav"),
                        "hint_extension": "wav",
                        "track": DeckTrackMetadata {
                            track_id: "srv-epochless-31".to_string(),
                            provider_id: "youtube_music".to_string(),
                            title: "Loading Server Track 31".to_string(),
                            artist: "Artist 31".to_string(),
                            album: "Album 31".to_string(),
                            cover_url: None,
                            duration_ms: 180_000,
                        },
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ep31_resp.status(), StatusCode::OK);
    let ep31_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(ep31_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    let ep31 = ep31_val["playback_epoch"].as_u64().unwrap_or(0);
    assert!(
        ep31 > ep30,
        "epoch-less server play must advance epoch past {ep30}, got {ep31}"
    );

    // Wait > 50ms so spawn_playback_transition_watcher ticks at least once while Track 31 is Loading
    tokio::time::sleep(Duration::from_millis(80)).await;
    let st31_resp = app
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
    let st31_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(st31_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert_eq!(st31_val["status"], "loading");
    assert_eq!(st31_val["state_code"], 5);
    assert_eq!(st31_val["current_track_id"], "srv-epochless-31");
    assert_eq!(st31_val["current_track"]["track_id"], "srv-epochless-31");
    while let Ok(msg) = ws_rx.try_recv() {
        if let WsMessage::PlaybackStateChanged { payload } = msg {
            assert_ne!(
                payload.track_id.as_deref(),
                Some("srv-rapid-30"),
                "transition watcher must never flash back to old track srv-rapid-30 while loading"
            );
        }
    }

    // Epoch-less fast play right after epoched play must NOT be dropped (must settle into playing)
    let ep32_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/play")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "track_id": "srv-epochless-32",
                        "file_path": wav_48.to_string_lossy(),
                        "track": DeckTrackMetadata {
                            track_id: "srv-epochless-32".to_string(),
                            provider_id: "local".to_string(),
                            title: "Settled Server Track 32".to_string(),
                            artist: "Artist 32".to_string(),
                            album: "Album 32".to_string(),
                            cover_url: None,
                            duration_ms: 2000,
                        },
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ep32_resp.status(), StatusCode::OK);
    let mut settled_32 = None;
    for _ in 0..100 {
        let st_resp = app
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
        let val: serde_json::Value =
            serde_json::from_slice(&to_bytes(st_resp.into_body(), 1024 * 64).await.unwrap())
                .unwrap();
        if val["status"] == "playing" && val["current_track_id"] == "srv-epochless-32" {
            settled_32 = Some(val);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let settled_32 =
        settled_32.expect("epoch-less play 32 after epoched play must settle to playing");
    let ep32 = settled_32["playback_epoch"].as_u64().unwrap_or(0);
    assert!(ep32 > ep31);

    // Stop must succeed cleanly and advance playback_epoch
    let stop_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/stop")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stop_resp.status(), StatusCode::OK);
    let stop_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(stop_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert!(stop_val["playback_epoch"].as_u64().unwrap_or(0) > ep32);

    // Confirm WS broadcast received PlaybackStateChanged with playback_epoch >= 32
    let mut saw_epoch_ws = false;
    while let Ok(msg) = ws_rx.try_recv() {
        if let WsMessage::PlaybackStateChanged { payload } = msg
            && payload.playback_epoch >= ep32
        {
            saw_epoch_ws = true;
            break;
        }
    }
    assert!(
        saw_epoch_ws,
        "WS broadcast should carry playback_epoch >= {ep32}"
    );

    watcher.abort();
    http_srv.abort();
    player.shutdown();
    let _ = std::fs::remove_dir_all(tmp_dir);
}
