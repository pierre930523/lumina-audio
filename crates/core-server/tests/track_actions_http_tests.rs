use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use core_db::{ImmediateTx, LibraryRepository, open_database};
use core_server::routes::build_router;
use core_server::state::AppState;
use core_types::{
    AlbumMetadataLayer, AlbumVersion, AudioFormat, CanonicalAlbum, ProviderKind,
    TrackMetadataLayer, TrackSource,
};
use serde_json::{Value, json};
use tower::ServiceExt;

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("lumina_trk_http_{}", uuid::Uuid::new_v4()));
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

fn write_test_wav(path: &Path, sample_rate: u32, seconds: f32) {
    let num_samples = (sample_rate as f32 * seconds) as usize;
    let data_bytes = (num_samples * 2 * 2) as u32;
    let mut f = File::create(path).unwrap();
    f.write_all(b"RIFF").unwrap();
    f.write_all(&(36 + data_bytes).to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&sample_rate.to_le_bytes()).unwrap();
    f.write_all(&(sample_rate * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_bytes.to_le_bytes()).unwrap();
    for i in 0..num_samples {
        let t = i as f32 / sample_rate as f32;
        let val = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4 * 32767.0) as i16;
        f.write_all(&val.to_le_bytes()).unwrap();
        f.write_all(&val.to_le_bytes()).unwrap();
    }
}

async fn send(
    app: &axum::Router,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let stream = if let Some(v) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(b.body(stream).unwrap()).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn test_track_actions_rest_endpoints_end_to_end() {
    let dir = TestDir::new();
    let db_path = dir.path().join("track_actions.db");
    let wav_path = dir.path().join("01_sine.wav");
    write_test_wav(&wav_path, 44_100, 0.6);

    let pool = open_database(&db_path).await.unwrap();
    let art =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Sine Artist", None, None, None)
            .await
            .unwrap();
    let alb = CanonicalAlbum::with_id("alb-http-trk", "Sine Wave LP", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(&pool, &alb, Some(&art.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &alb.id,
        ProviderKind::Local,
        "local:alb-http-trk",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();
    let trk = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        wav_path.to_string_lossy().as_ref(),
        "01 Sine",
        1,
        1,
        600,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    LibraryRepository::write_album_file_meta_tx(
        tx.conn(),
        &alb.id,
        &AlbumMetadataLayer {
            title: Some("Sine Wave LP".into()),
            album_artist: Some("Sine Artist".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let tid = LibraryRepository::upsert_track_source_with_cache_tx(
        tx.conn(),
        &trk,
        None,
        None,
        Some(fs::metadata(&wav_path).unwrap().len() as i64),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    LibraryRepository::write_track_file_meta_tx(
        tx.conn(),
        &tid,
        &TrackMetadataLayer {
            title: Some("01 Sine".into()),
            artist_name: Some("Sine Artist".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let state = Arc::new(AppState::new(Some(pool)));
    let pin = state.pairing_manager.generate_pin("trk-http").await;
    let token = state
        .pairing_manager
        .attempt_pairing("127.0.0.1", "c-trk", "trk-http", "win", &pin)
        .await
        .unwrap();
    let app = build_router(state);

    let (st, info) = send(
        &app,
        &token,
        Method::GET,
        &format!("/api/v1/library/tracks/{tid}/file-info"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(info["container_format"], "WAV");
    assert_eq!(info["is_local_file"], true);

    let (st, analysis) = send(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/tracks/{tid}/reanalyze"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(analysis["corruption_status"], "ok");
    assert_eq!(analysis["waveform_peaks"].as_array().unwrap().len(), 64);

    let (st, hidden_res) = send(
        &app,
        &token,
        Method::PUT,
        &format!("/api/v1/library/tracks/{tid}/hidden"),
        Some(json!({"is_hidden": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hidden_res["is_hidden"], true);

    let (st, list_excl) = send(&app, &token, Method::GET, "/api/v1/library/tracks", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(list_excl.as_array().unwrap().is_empty());

    let (st, list_incl) = send(
        &app,
        &token,
        Method::GET,
        "/api/v1/library/tracks?include_hidden=true",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_incl.as_array().unwrap().len(), 1);

    let (st, rescan) = send(
        &app,
        &token,
        Method::POST,
        &format!("/api/v1/library/tracks/{tid}/rescan"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rescan["track_id"], tid);

    let (st, del_res) = send(
        &app,
        &token,
        Method::DELETE,
        &format!("/api/v1/library/tracks/{tid}?mode=library_only"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_res["deleted_from_library"], true);
    assert!(wav_path.is_file());
}
