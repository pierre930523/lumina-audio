use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use core_db::{IngestionRepository, LibraryRepository, open_test_database};
use core_providers::IngestionPipeline;
use core_server::routes::build_router;
use core_server::state::AppState;
use tower::ServiceExt;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumina_http_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_minimal_flac(path: &Path, title: &str, artist: &str, album: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    let mut streaminfo = [0u8; 34];
    streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes());
    streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | (44100u64 * 120);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.push(0x00);
    out.extend_from_slice(&(34u32.to_be_bytes())[1..4]);
    out.extend_from_slice(&streaminfo);

    let comments = [
        ("TITLE", title),
        ("ARTIST", artist),
        ("ALBUM", album),
        ("ALBUMARTIST", artist),
        ("TRACKNUMBER", "1"),
    ];
    let mut vc = Vec::new();
    let vendor = b"LuminaHttpTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let entry = format!("{k}={v}");
        vc.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        vc.extend_from_slice(entry.as_bytes());
    }
    out.push(0x80 | 0x04);
    out.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..4]);
    out.extend_from_slice(&vc);
    out.extend_from_slice(&[3u8; 512]);
    fs::write(path, out).unwrap();
}

async fn make_auth_header(state: &AppState) -> String {
    let pin = state.pairing_manager.generate_pin("test-client").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c1", "test-client", "win", &pin)
        .await
        .unwrap();
    format!("Bearer {token}")
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    auth: &str,
    body: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, auth);
    let req = if let Some(b) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        builder.body(Body::from(b.to_string())).unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, val)
}

#[tokio::test]
async fn test_http_metadata_policy_skipped_rescan_and_cleanup_routes() {
    let tmp = TestDir::new();
    let music_dir = tmp.path().join("music");
    let artwork_dir = tmp.path().join("artwork_cache");
    fs::create_dir_all(&music_dir).unwrap();
    fs::create_dir_all(&artwork_dir).unwrap();

    let pool = open_test_database().await.unwrap();
    let valid_flac = music_dir.join("Miles/Kind/01 - Blue.flac");
    let broken_flac = music_dir.join("Miles/Kind/02 - Broken.flac");
    write_minimal_flac(&valid_flac, "Blue", "Miles", "Kind");
    fs::write(&broken_flac, b"GARBAGE").unwrap();

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(&music_dir, "local").await.unwrap();

    let mut raw_state =
        AppState::with_shared_ingestion(Some(pool.clone()), None, Some(pipeline), None);
    raw_state.artwork_cache_dir = artwork_dir.clone();
    let state = Arc::new(raw_state);
    let auth = make_auth_header(&state).await;
    let app = build_router(state);

    // 1. Global metadata-policy GET/PUT
    let (st, val) = send_json(
        &app,
        Method::GET,
        "/api/v1/library/settings/metadata-policy",
        &auth,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val["policy"], "file");

    let (st_bad, _) = send_json(
        &app,
        Method::PUT,
        "/api/v1/library/settings/metadata-policy",
        &auth,
        Some(r#"{"policy":"inherit"}"#),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);

    let (st_put, val_put) = send_json(
        &app,
        Method::PUT,
        "/api/v1/library/settings/metadata-policy",
        &auth,
        Some(r#"{"policy":"cloud"}"#),
    )
    .await;
    assert_eq!(st_put, StatusCode::OK);
    assert_eq!(val_put["policy"], "cloud");

    let _ = send_json(
        &app,
        Method::PUT,
        "/api/v1/library/settings/metadata-policy",
        &auth,
        Some(r#"{"policy":"file"}"#),
    )
    .await;

    // 2. Per-entity metadata policy, user-edits, and revert
    let albums = LibraryRepository::list_canonical_albums(&pool, 10, 0)
        .await
        .unwrap();
    let album_id = albums[0].id.clone();

    let (st_edit, _) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v1/library/metadata/album/{album_id}/user-edits"),
        &auth,
        Some(r#"{"title":"Kind (Edited)"}"#),
    )
    .await;
    assert_eq!(st_edit, StatusCode::OK);

    let (st_pol, val_pol) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v1/library/metadata/album/{album_id}/policy"),
        &auth,
        Some(r#"{"policy":"cloud"}"#),
    )
    .await;
    assert_eq!(st_pol, StatusCode::OK);
    assert_eq!(val_pol["policy"], "cloud");

    let (_, detail) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/library/albums/{album_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(detail["album"]["title"], "Kind (Edited)");
    assert_eq!(detail["meta_policy"], "cloud");
    assert_eq!(detail["has_user_edits"], true);

    let (st_rev, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/library/metadata/album/{album_id}/revert"),
        &auth,
        None,
    )
    .await;
    assert_eq!(st_rev, StatusCode::OK);

    let (_, after_rev) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/library/albums/{album_id}"),
        &auth,
        None,
    )
    .await;
    assert_eq!(after_rev["album"]["title"], "Kind");
    assert_eq!(after_rev["has_user_edits"], false);

    // 3. Skipped files retry on missing file -> removed_missing, and rescan-all
    let skipped = IngestionRepository::list_skipped_files(&pool, false)
        .await
        .unwrap();
    assert_eq!(skipped.len(), 1);
    let skipped_id = skipped[0].id.clone();
    fs::remove_file(&broken_flac).unwrap();

    let (st_retry, val_retry) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/library/skipped/{skipped_id}/retry"),
        &auth,
        None,
    )
    .await;
    assert_eq!(st_retry, StatusCode::OK);
    assert_eq!(val_retry["status"], "removed_missing");

    // Re-add broken file, scan, then delete and run batch rescan-all
    fs::write(&broken_flac, b"GARBAGE").unwrap();
    let _ = send_json(
        &app,
        Method::POST,
        "/api/v1/library/scan",
        &auth,
        Some(&serde_json::json!({ "path": music_dir.to_string_lossy() }).to_string()),
    )
    .await;
    fs::remove_file(&broken_flac).unwrap();

    let (st_batch, val_batch) = send_json(
        &app,
        Method::POST,
        "/api/v1/library/skipped/rescan-all",
        &auth,
        None,
    )
    .await;
    assert_eq!(st_batch, StatusCode::OK);
    assert_eq!(val_batch["total"], 1);
    assert_eq!(val_batch["removed_missing"], 1);

    // 4. Cleanup preview & execute
    fs::remove_file(&valid_flac).unwrap();
    let orphan = artwork_dir.join("orphan_http.jpg");
    fs::write(&orphan, b"ABCD1234").unwrap();

    let (st_prev, val_prev) = send_json(
        &app,
        Method::GET,
        "/api/v1/library/cleanup/preview",
        &auth,
        None,
    )
    .await;
    assert_eq!(st_prev, StatusCode::OK);
    assert_eq!(val_prev["missing_tracks_count"], 1);
    assert_eq!(val_prev["empty_albums_count"], 1);
    assert_eq!(val_prev["orphan_artwork_files_count"], 1);
    assert_eq!(val_prev["orphan_artwork_bytes"], 8);

    let (st_exec, val_exec) = send_json(
        &app,
        Method::POST,
        "/api/v1/library/cleanup/execute",
        &auth,
        Some(r#"{"remove_missing_tracks":true,"remove_empty_albums":true,"remove_orphan_artists":true,"remove_orphan_artwork_cache":true}"#),
    )
    .await;
    assert_eq!(st_exec, StatusCode::OK);
    assert_eq!(val_exec["removed_tracks"], 1);
    assert_eq!(val_exec["removed_albums"], 1);
    assert_eq!(val_exec["removed_artwork_files"], 1);
    assert!(!orphan.exists());
}
