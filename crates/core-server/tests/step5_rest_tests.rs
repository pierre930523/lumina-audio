use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use core_db::{
    AlbumAssetRepository, LibraryRepository, open_database, repository::album_assets::NewAlbumAsset,
};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_types::{
    AlbumAssetKind, AlbumAssetRole, AlbumAssetSourceKind, AlbumVersion, AudioCodec, AudioFormat,
    CanonicalAlbum, ProviderKind, TrackSource,
};
use serde_json::{Value, json};
use tower::ServiceExt;

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("lumina_step5_rest_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&p).unwrap();
        Self(p)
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

struct Client {
    app: axum::Router,
    token: String,
}

impl Client {
    async fn req(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token));
        let stream = if let Some(v) = body {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        } else {
            Body::empty()
        };
        let resp = self
            .app
            .clone()
            .oneshot(b.body(stream).unwrap())
            .await
            .unwrap();
        let st = resp.status();
        let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.req(Method::GET, uri, None).await
    }
    async fn post(&self, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.req(Method::POST, uri, body).await
    }
    async fn put(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.req(Method::PUT, uri, Some(body)).await
    }
}

#[tokio::test]
async fn test_step5_rest_endpoints_smoke() {
    let dir = TestDir::new();
    let db_path = dir.path().join("server_step5.db");
    let pdf_path = dir.path().join("liner_notes.pdf");
    let pdf_bytes = b"%PDF-1.7\nLumina Liner Notes";
    fs::write(&pdf_path, pdf_bytes).unwrap();

    let pool = open_database(&db_path).await.unwrap();
    let art =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "John Coltrane", None, None, None)
            .await
            .unwrap();
    let alb = CanonicalAlbum::with_id("alb-s5", "Blue Train", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(&pool, &alb, Some(&art.id))
        .await
        .unwrap();
    let fmt = AudioFormat::pcm(AudioCodec::Flac, 192_000, 24, 2).unwrap();
    let ver = AlbumVersion::new(&alb.id, ProviderKind::Local, "local:alb-s5", fmt.clone()).unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();
    let mk_track = |p: &str, title: &str, num: u16, dur: u64| {
        TrackSource::new(
            &ver.id,
            ProviderKind::Local,
            p,
            title,
            1,
            num,
            dur,
            fmt.clone(),
        )
        .unwrap()
    };
    let t1 = LibraryRepository::insert_track_source(
        &pool,
        &mk_track(r"D:\Jazz\BlueTrain\01.flac", "Blue Train", 1, 640_000),
    )
    .await
    .unwrap();
    let t2 = LibraryRepository::insert_track_source(
        &pool,
        &mk_track(r"D:\Jazz\BlueTrain\02.flac", "Moment's Notice", 2, 550_000),
    )
    .await
    .unwrap();

    AlbumAssetRepository::replace_album_version_assets(
        &pool,
        &ver.id,
        &[NewAlbumAsset {
            asset_kind: AlbumAssetKind::Pdf,
            source_kind: AlbumAssetSourceKind::File,
            role: AlbumAssetRole::Booklet,
            file_path: Some(pdf_path.to_string_lossy().to_string()),
            embedded_track_id: None,
            embedded_pic_index: None,
            mime_type: "application/pdf".into(),
            width: None,
            height: None,
            file_size: Some(pdf_bytes.len() as u64),
            display_name: "Liner Notes".into(),
            sort_order: 0,
        }],
    )
    .await
    .unwrap();

    let state = Arc::new(AppState::new(Some(pool.clone())));
    let pin = state.pairing_manager.generate_pin("step5-client").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c-step5", "step5-client", "win", &pin)
        .await
        .unwrap();
    let c = Client {
        app: build_router(state),
        token,
    };

    // 1. Static Playlists & Improver (create with dup -> analyze -> apply -> snapshots -> revert)
    let (st, created) = c
        .post(
            "/api/v1/library/playlists",
            Some(json!({ "name": "Hard Bop", "track_ids": [t1.id, t1.id, t2.id] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let pid = created["playlist"]["id"].as_str().unwrap();

    let (st, report) = c
        .get(&format!("/api/v1/library/playlists/{pid}/improvements"))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(report["duplicate_count"], 1);
    let sugg_id = report["suggestions"][0]["suggestion_id"].as_str().unwrap();

    let (st, applied) = c
        .post(
            &format!("/api/v1/library/playlists/{pid}/improvements/apply"),
            Some(json!({ "suggestion_ids": [sugg_id] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(applied["duplicates_removed"], 1);
    let snap_id = applied["snapshot_id"].as_str().unwrap();

    let (st, snaps) = c
        .get(&format!("/api/v1/library/playlists/{pid}/snapshots"))
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snaps.as_array().unwrap().len(), 1);

    let (st, reverted) = c
        .post(
            &format!("/api/v1/library/playlists/snapshots/{snap_id}/revert"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reverted["restored_track_count"], 3);

    // 2. Bulk Edit summary & apply (<Mixed> title untouched while setting genre)
    let (st, summary) = c
        .post(
            "/api/v1/library/bulk-edit/summary",
            Some(json!({ "entity_type": "track", "entity_ids": [t1.id, t2.id] })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["fields"]["title"]["state"], "mixed");

    let (st, bulk_res) = c
        .post(
            "/api/v1/library/bulk-edit/apply",
            Some(json!({
                "entity_type": "track",
                "entity_ids": [t1.id, t2.id],
                "patch": { "fields": { "genre": { "op": "set", "value": "Hard Bop" } } }
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bulk_res["updated_count"], 2);

    // 3. Album Assets metadata + binary /content stream
    let (st, assets) = c
        .get(&format!("/api/v1/library/albums/{}/assets", alb.id))
        .await;
    assert_eq!(st, StatusCode::OK);
    let asset_id = assets["pdfs"][0]["id"].as_str().unwrap();

    let bin_resp = c
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/library/assets/{asset_id}/content"))
                .header(header::AUTHORIZATION, format!("Bearer {}", c.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bin_resp.status(), StatusCode::OK);
    assert_eq!(
        bin_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/pdf"
    );
    assert_eq!(
        &to_bytes(bin_resp.into_body(), 1024 * 1024).await.unwrap()[..],
        pdf_bytes
    );

    // 4. Backup settings & create backup
    let (st, settings) = c
        .put(
            "/api/v1/library/backups/settings",
            json!({
                "backup_dir": dir.path().join("bks").to_string_lossy(),
                "schedule_mode": "weekly",
                "max_keep": 5
            }),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(settings["max_keep"], 5);

    let (st, bk) = c
        .post(
            "/api/v1/library/backups",
            Some(json!({ "trigger_mode": "manual" })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bk["status"], "completed");

    // 5. Catalog Export CSV & JSON (inline)
    let (st, csv_res) = c
        .post(
            "/api/v1/library/export/catalog",
            Some(json!({
                "source": { "kind": "tracks", "track_ids": [t1.id, t2.id] },
                "format": "csv",
                "include_headers": true,
                "utf8_bom": true
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(csv_res["row_count"], 2);
    assert!(csv_res["content"].as_str().unwrap().contains("Hard Bop"));

    let (st, json_res) = c
        .post(
            "/api/v1/library/export/catalog",
            Some(json!({
                "source": { "kind": "albums", "album_ids": [alb.id] },
                "format": "json"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(json_res["row_count"], 2);
    assert!(json_res["content"].as_str().unwrap().contains("Blue Train"));

    pool.close().await;
}
