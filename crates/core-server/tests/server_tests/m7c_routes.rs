use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_m7c_profiles_dsp_devices_dedup_enrich_and_http_stream() {
    let pool = core_db::open_test_database().await.unwrap();
    let player = core_audio::AudioPlayer::new_headless();
    let state = Arc::new(AppState::with_player(
        Some(pool.clone()),
        Some(player.clone()),
    ));
    state.bootstrap_from_db().await;
    let app = build_router(state.clone());

    // 1. Public health and info routes
    let health = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let info = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info.status(), StatusCode::OK);

    // Register a Bearer token for API testing
    let token = "lum_sec_test_m7c_token";
    state.pairing_manager.register_token(token).await;

    // 2. Profiles CRUD + switching
    let create_prof = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/profiles")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r##"{"name":"Studio","avatar_color":"#AA22CC","is_default":false}"##,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_prof.status(), StatusCode::OK);
    let prof_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(create_prof.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    let prof_id = prof_val["id"].as_str().unwrap().to_string();

    let act_prof = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/profiles/{prof_id}/activate"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(act_prof.status(), StatusCode::OK);

    // 3. AutoEQ import & DSP config + Audio devices
    let autoeq_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/dsp/autoeq")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "text": "Preamp: -3.0 dB\nFilter 1: ON PK Fc 105 Hz Gain 3.2 dB Q 0.71\n",
                        "apply": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(autoeq_resp.status(), StatusCode::OK);
    let autoeq_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(autoeq_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert!(!autoeq_val["peq_bands"].as_array().unwrap().is_empty());

    let devs_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/audio/devices")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(devs_resp.status(), StatusCode::OK);
    let devs: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(devs_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    assert!(!devs.is_empty());

    // 4. Local mock HTTP WAV server -> HTTP stream playback
    let mut wav_bytes = Vec::new();
    let sample_rate = 44_100u32;
    let channels = 2u16;
    let frames = 44_100u32;
    let data_len = frames * 4;
    wav_bytes.extend_from_slice(b"RIFF");
    wav_bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav_bytes.extend_from_slice(b"WAVEfmt ");
    wav_bytes.extend_from_slice(&16u32.to_le_bytes());
    wav_bytes.extend_from_slice(&1u16.to_le_bytes());
    wav_bytes.extend_from_slice(&channels.to_le_bytes());
    wav_bytes.extend_from_slice(&sample_rate.to_le_bytes());
    wav_bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    wav_bytes.extend_from_slice(&4u16.to_le_bytes());
    wav_bytes.extend_from_slice(&16u16.to_le_bytes());
    wav_bytes.extend_from_slice(b"data");
    wav_bytes.extend_from_slice(&data_len.to_le_bytes());
    wav_bytes.resize(wav_bytes.len() + data_len as usize, 0x10);
    let wav_arc = Arc::new(wav_bytes);

    let mock_http = axum::Router::new().route(
        "/stream.wav",
        axum::routing::get({
            let data = wav_arc.clone();
            move |headers: axum::http::HeaderMap| {
                let d = data.clone();
                async move {
                    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(spec) = range.strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                    {
                        let start: usize = s.parse().unwrap_or(0);
                        let end: usize = e
                            .parse()
                            .unwrap_or(d.len().saturating_sub(1))
                            .min(d.len() - 1);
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
    tokio::spawn(async move {
        let _ = axum::serve(http_listener, mock_http).await;
    });

    let stream_play = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/playback/play")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "stream_url": format!("http://127.0.0.1:{http_port}/stream.wav"),
                        "hint_extension": "wav",
                        "source": "Qobuz Stream"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream_play.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert!(player.position_ms() > 0);

    // 5. Deduplicate + Enrich against local mock MusicBrainz HTTP server
    let a1 = core_types::CanonicalAlbum::new("Animals", "Pink Floyd").unwrap();
    let v1 = core_types::AlbumVersion::new(
        &a1.id,
        core_types::ProviderKind::Local,
        "loc-animals",
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    let mut a1_full = a1.clone();
    a1_full.versions.push(v1.clone());
    let a2 = core_types::CanonicalAlbum::new("Animals", "Pink Floyd").unwrap();
    let v2 = core_types::AlbumVersion::new(
        &a2.id,
        core_types::ProviderKind::Qobuz,
        "qob-animals",
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    let t1 = core_types::TrackSource::new(
        &v1.id,
        core_types::ProviderKind::Local,
        "/music/animals/01_dogs.flac",
        "Dogs",
        1,
        1,
        1_024_000,
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    let t2 = core_types::TrackSource::new(
        &v2.id,
        core_types::ProviderKind::Qobuz,
        "qob-animals-1",
        "Dogs",
        1,
        1,
        1_024_000,
        core_types::AudioFormat::cd_quality(),
    )
    .unwrap();
    let mut a2_full = a2.clone();
    a2_full.versions.push(v2);

    core_db::LibraryRepository::insert_artist(
        &pool,
        &core_db::Artist {
            id: "art-pf".to_string(),
            name: "Pink Floyd".to_string(),
            sort_name: "Pink Floyd".to_string(),
            musicbrainz_id: None,
            biography: None,
            image_path: None,
            preference: 0,
        },
    )
    .await
    .unwrap();
    core_db::LibraryRepository::insert_canonical_album(&pool, &a1_full, Some("art-pf"))
        .await
        .unwrap();
    core_db::LibraryRepository::insert_canonical_album(&pool, &a2_full, Some("art-pf"))
        .await
        .unwrap();
    core_db::LibraryRepository::insert_track_source(&pool, &t1)
        .await
        .unwrap();
    core_db::LibraryRepository::insert_track_source(&pool, &t2)
        .await
        .unwrap();

    let dedup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/deduplicate")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dedup_resp.status(), StatusCode::OK);
    let dedup_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(dedup_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(dedup_val["merged_albums"], 1);

    let mb_mock = axum::Router::new()
        .route(
            "/ws/2/release-group",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "release-groups": [{
                        "id": "rg-animals-001",
                        "title": "Animals",
                        "primary-type": "Album",
                        "first-release-date": "1977-01-23"
                    }]
                }))
            }),
        )
        .route(
            "/ws/2/release-group/rg-animals-001",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "id": "rg-animals-001",
                    "title": "Animals",
                    "releases": [{ "id": "rel-animals-001", "title": "Animals" }]
                }))
            }),
        )
        .route(
            "/ws/2/release/rel-animals-001",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "id": "rel-animals-001",
                    "title": "Animals",
                    "relations": [{
                        "type": "producer",
                        "target-type": "artist",
                        "artist": {
                            "id": "art-mb-rg",
                            "name": "Roger Waters",
                            "sort-name": "Waters, Roger"
                        }
                    }]
                }))
            }),
        );
    let mb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mb_port = mb_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(mb_listener, mb_mock).await;
    });

    let enrich_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/library/enrich")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "musicbrainz_base_url": format!("http://127.0.0.1:{mb_port}/ws/2")
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enrich_resp.status(), StatusCode::OK);
    let enrich_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(enrich_resp.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(enrich_val["albums_enriched"], 1);
    assert!(enrich_val["credits_added"].as_u64().unwrap() >= 1);

    let album_detail_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/library/albums/{}", a1.id))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(album_detail_resp.status(), StatusCode::OK);
    let detail_val: serde_json::Value = serde_json::from_slice(
        &to_bytes(album_detail_resp.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail_val["versions"].as_array().unwrap().len(), 2);
    assert!(!detail_val["credits"].as_array().unwrap().is_empty());

    player.shutdown();
}
