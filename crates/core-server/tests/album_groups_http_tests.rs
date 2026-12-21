use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use core_db::open_test_database;
use core_providers::IngestionPipeline;
use core_server::routes::build_router;
use core_server::state::AppState;
use tower::ServiceExt;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumina_step2_http_{}", uuid::Uuid::new_v4()));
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

#[allow(clippy::too_many_arguments)]
fn write_flac(
    path: &Path,
    sample_rate: u32,
    bit_depth: u8,
    title: &str,
    artist: &str,
    album: &str,
    track_no: &str,
    payload: &[u8],
) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    let mut streaminfo = [0u8; 34];
    streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes());
    streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let bps_minus_1 = u64::from(bit_depth.saturating_sub(1)) & 0x1F;
    let packed: u64 = (u64::from(sample_rate) << 44)
        | (1u64 << 41)
        | (bps_minus_1 << 36)
        | (u64::from(sample_rate) * 120);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.push(0x00);
    out.extend_from_slice(&(34u32.to_be_bytes())[1..4]);
    out.extend_from_slice(&streaminfo);

    let comments = [
        ("TITLE", title),
        ("ARTIST", artist),
        ("ALBUM", album),
        ("ALBUMARTIST", artist),
        ("TRACKNUMBER", track_no),
    ];
    let mut vc = Vec::new();
    let vendor = b"LuminaStep2HttpTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for (k, v) in comments {
        let entry = format!("{k}={v}");
        let bytes = entry.as_bytes();
        vc.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        vc.extend_from_slice(bytes);
    }
    out.push(0x80 | 0x04);
    out.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..4]);
    out.extend_from_slice(&vc);
    out.extend_from_slice(payload);
    fs::write(path, out).unwrap();
}

async fn send_json(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut req_builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body_stream = if let Some(b) = body {
        req_builder = req_builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(b.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(req_builder.body(body_stream).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, val)
}

#[tokio::test]
async fn test_step2_album_groups_http_endpoints_roundtrip() {
    let dir = TestDir::new();
    write_flac(
        &dir.path().join("CD/01.flac"),
        44_100,
        16,
        "Track A",
        "Miles Davis",
        "Kind of Blue",
        "1",
        b"cd-a-1",
    );
    write_flac(
        &dir.path().join("CD/02.flac"),
        44_100,
        16,
        "Track B",
        "Miles Davis",
        "Kind of Blue",
        "2",
        b"cd-b-2",
    );
    write_flac(
        &dir.path().join("HiRes/01.flac"),
        192_000,
        24,
        "Track A",
        "Miles Davis",
        "Kind of Blue",
        "1",
        b"hr-a-1",
    );
    write_flac(
        &dir.path().join("HiRes/02.flac"),
        192_000,
        24,
        "Track B",
        "Miles Davis",
        "Kind of Blue",
        "2",
        b"hr-b-2",
    );

    let pool = open_test_database().await.unwrap();
    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(dir.path(), "local").await.unwrap();

    let state = Arc::new(AppState::new(Some(pool)));
    let pin = state.pairing_manager.generate_pin("test-client").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c1", "test-client", "win", &pin)
        .await
        .unwrap();
    let app = build_router(state);

    // 1. GET /api/v1/library/albums (default include_hidden=false -> 1 primary group row)
    let (st, list_default) = send_json(
        &app,
        &token,
        Method::GET,
        "/api/v1/library/albums?limit=50",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let arr = list_default.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["version_count"], 2);
    assert_eq!(arr[0]["total_version_count"], 2);
    let group_id = arr[0]["group_id"].as_str().unwrap().to_string();

    // 2. GET /api/v1/library/albums?include_hidden=true -> 2 version rows
    let (st, list_all) = send_json(
        &app,
        &token,
        Method::GET,
        "/api/v1/library/albums?limit=50&include_hidden=true",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let all_arr = list_all.as_array().unwrap();
    assert_eq!(all_arr.len(), 2);
    let cd_ver_id = all_arr
        .iter()
        .find(|v| v["sample_rate_hz"] == 44_100)
        .unwrap()["version_id"]
        .as_str()
        .unwrap()
        .to_string();
    let hr_ver_id = all_arr
        .iter()
        .find(|v| v["sample_rate_hz"] == 192_000)
        .unwrap()["version_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3. PUT & DELETE primary-version
    let (st, put_primary) = send_json(
        &app,
        &token,
        Method::PUT,
        &format!("/api/v1/library/albums/{group_id}/primary-version"),
        Some(serde_json::json!({ "version_id": cd_ver_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(put_primary["primary_version_id"], cd_ver_id);

    let (st, del_primary) = send_json(
        &app,
        &token,
        Method::DELETE,
        &format!("/api/v1/library/albums/{group_id}/primary-version"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_primary["primary_version_id"], hr_ver_id);

    // 4. PUT hidden & unhide
    let (st, hide_res) = send_json(
        &app,
        &token,
        Method::PUT,
        &format!("/api/v1/library/versions/{hr_ver_id}/hidden"),
        Some(serde_json::json!({ "is_hidden": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hide_res["primary_version_id"], cd_ver_id);

    let (st, _) = send_json(
        &app,
        &token,
        Method::PUT,
        &format!("/api/v1/library/versions/{hr_ver_id}/hidden"),
        Some(serde_json::json!({ "is_hidden": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. POST ungroup -> 2 groups, then POST group -> back to 1 group, then POST reset-grouping
    let (st, _) = send_json(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/versions/{cd_ver_id}/ungroup"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/versions/group",
        Some(serde_json::json!({
            "version_ids": [hr_ver_id, cd_ver_id],
            "target_group_id": group_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/versions/{cd_ver_id}/reset-grouping"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 6. POST merge -> 1 version, then POST split -> 2 versions
    let (st, merge_res) = send_json(
        &app,
        &token,
        Method::POST,
        "/api/v1/library/versions/merge",
        Some(serde_json::json!({
            "target_version_id": hr_ver_id,
            "source_version_ids": [cd_ver_id],
            "disc_mapping": [
                { "version_id": hr_ver_id, "disc_start": 1 },
                { "version_id": cd_ver_id, "disc_start": 2 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(merge_res["pruned_versions"], 1);

    let (st, detail) = send_json(
        &app,
        &token,
        Method::GET,
        &format!("/api/v1/library/albums/{group_id}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let track_id = detail["versions"][0]["tracks"][3]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (st, split_res) = send_json(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/versions/{hr_ver_id}/split"),
        Some(serde_json::json!({
            "track_groups": [{ "track_ids": [track_id], "edition_label": "Split Disc" }],
            "target_mode": "same_group"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(split_res["moved_tracks"], 1);
}
