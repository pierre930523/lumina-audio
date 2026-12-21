use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use core_db::{FolderRepository, LibraryRepository, open_test_database};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource,
};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send_json(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body_stream = if let Some(b) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body_stream).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn test_step4_http_endpoints_end_to_end() {
    let pool = open_test_database().await.unwrap();

    let art =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Miles Davis", None, None, None)
            .await
            .unwrap();
    let alb = CanonicalAlbum::with_id("alb-1", "Kind of Blue", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(&pool, &alb, Some(&art.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &alb.id,
        ProviderKind::Local,
        "local:alb-1",
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();
    let t1 = LibraryRepository::insert_track_source(
        &pool,
        &TrackSource::new(
            &ver.id,
            ProviderKind::Local,
            r"D:\Music\Miles\KindOfBlue\01.flac",
            "So What",
            1,
            1,
            562_000,
            AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let t2 = LibraryRepository::insert_track_source(
        &pool,
        &TrackSource::new(
            &ver.id,
            ProviderKind::Local,
            r"D:\Music\Miles\KindOfBlue\02.flac",
            "Freddie Freeloader",
            1,
            2,
            586_000,
            AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
        )
        .unwrap(),
    )
    .await
    .unwrap();

    let root_id = FolderRepository::get_folder_roots(&pool).await.unwrap()[0]
        .id
        .clone();

    let state = Arc::new(AppState::new(Some(pool)));
    let pin = state.pairing_manager.generate_pin("step4-client").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c-step4", "step4-client", "win", &pin)
        .await
        .unwrap();
    let app = build_router(state);

    // 1. PUT /api/v1/library/preferences (favorite t1, ban t2)
    let (st, pref_res) = send_json(
        &app,
        &token,
        Method::PUT,
        "/api/v1/library/preferences",
        Some(json!({"entity_type": "track", "entity_id": t1.id, "preference": 1})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pref_res["preference"], 1);

    let (st, _) = send_json(
        &app,
        &token,
        Method::PUT,
        "/api/v1/library/preferences",
        Some(json!({"entity_type": "track", "entity_id": t2.id, "preference": -1})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 2. Folder recursive track IDs exclude banned by default, include when exclude_banned=false
    let (st, f_excl) = send_json(
        &app,
        &token,
        Method::GET,
        &format!("/api/v1/library/folders/{root_id}/track-ids"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(f_excl.as_array().unwrap().len(), 1);
    assert_eq!(f_excl[0], t1.id);

    let (st, f_all) = send_json(
        &app,
        &token,
        Method::GET,
        &format!("/api/v1/library/folders/{root_id}/track-ids?exclude_banned=false"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(f_all.as_array().unwrap().len(), 2);

    // 3. Smart Playlists: list seeded + evaluate sp-hires (excludes banned t2) + duplicate + delete
    let (st, sp_list) = send_json(
        &app,
        &token,
        Method::GET,
        "/api/v1/library/smart-playlists",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sp_list.as_array().unwrap().len(), 4);

    let (st, eval) = send_json(
        &app,
        &token,
        Method::GET,
        "/api/v1/library/smart-playlists/sp-hires/evaluate",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(eval["total_matched"], 1);
    assert_eq!(eval["tracks"][0]["id"], t1.id);
    assert_eq!(eval["tracks"][0]["preference"], 1);
    assert_eq!(eval["tracks"][0]["album_group_id"], alb.id);

    let (st, dup) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/smart-playlists/sp-hires/duplicate",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let dup_id = dup["id"].as_str().unwrap().to_string();

    let (st, del) = send_json(
        &app,
        &token,
        Method::DELETE,
        &format!("/api/v1/library/smart-playlists/{dup_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], true);

    // 4. Bookmarks CRUD + Reorder
    let (st, bm1) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/bookmarks",
        Some(json!({"name": "BM1", "target_route": "albums"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bm1_id = bm1["id"].as_str().unwrap().to_string();

    let (st, bm2) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/bookmarks",
        Some(json!({"name": "BM2", "target_route": "library"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bm2_id = bm2["id"].as_str().unwrap().to_string();

    let (st, reordered) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/bookmarks/reorder",
        Some(json!({"ordered_ids": [bm2_id, bm1_id]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reordered[0]["name"], "BM2");

    // 5. Listen Later external snapshot + promote into local library
    let (st, ll) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/listen-later",
        Some(json!({
            "source_kind": "external",
            "entity_type": "album",
            "provider_id": "qobuz",
            "external_id": "qobuz:q-alb-77",
            "title": "A Love Supreme",
            "artist_name": "John Coltrane",
            "album_title": "A Love Supreme",
            "track_count": 1,
            "note": "Check later"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ll_id = ll["id"].as_str().unwrap().to_string();

    // Still only 1 album in library before promote
    let (st, albs_before) =
        send_json(&app, &token, Method::GET, "/api/v1/library/albums", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(albs_before.as_array().unwrap().len(), 1);

    let (st, promoted) = send_json(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/listen-later/{ll_id}/promote"),
        Some(json!({
            "ingest_batch": {
                "provider": "qobuz",
                "albums": [{
                    "external_album_id": "q-alb-77",
                    "title": "A Love Supreme",
                    "artist_name": "John Coltrane",
                    "tracks": [{
                        "external_track_id": "q-trk-77-1",
                        "title": "Acknowledgement",
                        "disc_number": 1,
                        "track_number": 1,
                        "duration_ms": 462000,
                        "codec": "flac",
                        "sample_rate_hz": 96000,
                        "bit_depth": 24
                    }]
                }]
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(promoted["item"]["status"], "listened");
    assert!(!promoted["promoted_entity_id"].as_str().unwrap().is_empty());

    // Now library has 2 albums!
    let (st, albs_after) =
        send_json(&app, &token, Method::GET, "/api/v1/library/albums", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(albs_after.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn test_post_clear_upcoming_queue_preserves_history_and_current_track() {
    let pool = open_test_database().await.unwrap();
    let state = Arc::new(AppState::new(Some(pool)));
    let pin = state.pairing_manager.generate_pin("queue-client").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c-queue", "queue-client", "win", &pin)
        .await
        .unwrap();
    let app = build_router(state);

    let mk_track = |id: &str, title: &str| {
        json!({
            "track_id": id,
            "provider_id": "local",
            "title": title,
            "artist": "Miles Davis",
            "album": "Kind of Blue",
            "duration_ms": 300_000
        })
    };

    // Load 3 tracks starting at index 1 (track 0 = history, track 1 = current, track 2 = upcoming)
    let (st, loaded) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/queue/load",
        Some(json!({
            "items": [
                mk_track("trk-1", "So What"),
                mk_track("trk-2", "Freddie Freeloader"),
                mk_track("trk-3", "Blue in Green")
            ],
            "start_index": 1,
            "auto_play": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(loaded["current_index"], 1);
    assert_eq!(loaded["items"].as_array().unwrap().len(), 3);

    // Enqueue with play_next: true -> inserted immediately after current_index (at index 2)
    let (st, enqueued) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/queue/enqueue",
        Some(json!({
            "items": [mk_track("trk-next", "All Blues")],
            "play_next": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let enq_items = enqueued["items"].as_array().unwrap();
    assert_eq!(enq_items.len(), 4);
    assert_eq!(enq_items[2]["track"]["track_id"], "trk-next");

    // Clear upcoming queue -> keeps [trk-1, trk-2], removes [trk-next, trk-3]
    let (st, cleared) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/queue/clear-upcoming",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cleared["current_index"], 1);
    let kept = cleared["items"].as_array().unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0]["track"]["track_id"], "trk-1");
    assert_eq!(kept[1]["track"]["track_id"], "trk-2");

    // Idempotent second call when upcoming == 0
    let (st, cleared_again) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/queue/clear-upcoming",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cleared_again["current_index"], 1);
    assert_eq!(cleared_again["items"].as_array().unwrap().len(), 2);
}
