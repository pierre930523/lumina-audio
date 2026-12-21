use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};

use core_db::{AlbumAssetRepository, LibraryRepository, repository::album_assets::NewAlbumAsset};
use core_ffi::{
    engine::get_engine, lumina_init_headless, lumina_library_analyze_playlist_improvements,
    lumina_library_apply_bulk_edit, lumina_library_create_backup,
    lumina_library_create_static_playlist, lumina_library_delete_static_playlist,
    lumina_library_get_album_assets, lumina_library_get_bulk_edit_summary, lumina_library_init,
    lumina_library_list_backup_history, lumina_library_list_static_playlists,
    lumina_library_read_album_asset_content, lumina_library_restore_backup, lumina_shutdown,
    lumina_string_free, server::lumina_server_start,
};
use core_types::{
    AlbumAssetKind, AlbumAssetRole, AlbumAssetSourceKind, AlbumVersion, AudioCodec, AudioFormat,
    CanonicalAlbum, ProviderKind, TrackSource,
};
use serde_json::{Value, json};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumina_step5_ffi_{}", uuid::Uuid::new_v4()));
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

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn take_json(ptr: *mut c_char) -> Value {
    assert!(!ptr.is_null(), "expected non-null JSON pointer from FFI");
    let raw = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { lumina_string_free(ptr) };
    serde_json::from_str(&raw).expect("valid JSON from FFI")
}

#[test]
fn test_step5_ffi_backup_restore_and_smoke_exports() {
    let dir = TestDir::new();
    let db_path = dir.path().join("library.db");
    let pdf_path = dir.path().join("booklet.pdf");
    fs::write(&pdf_path, b"%PDF-1.4\nstep5 booklet").unwrap();

    assert_eq!(lumina_init_headless(), 0);
    let db_c = cstr(db_path.to_str().unwrap());
    assert_eq!(lumina_library_init(db_c.as_ptr()), 0);
    assert_eq!(lumina_server_start(0, 0), 0);

    // Seed library entities directly into the active SQLite pool.
    let engine = get_engine();
    let (alb_id, ver_id, trk1_id, trk2_id) = engine.runtime.block_on(async {
        let pool = engine.db_pool.read().unwrap().clone().unwrap();
        let art =
            LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Bill Evans", None, None, None)
                .await
                .unwrap();
        let alb = CanonicalAlbum::with_id("alb-step5", "Waltz for Debby", &art.name).unwrap();
        LibraryRepository::insert_canonical_album(&pool, &alb, Some(&art.id))
            .await
            .unwrap();
        let ver = AlbumVersion::new(
            &alb.id,
            ProviderKind::Local,
            "local:alb-step5",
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
                r"D:\Jazz\Debby\01.flac",
                "My Foolish Heart",
                1,
                1,
                296_000,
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
                r"D:\Jazz\Debby\02.flac",
                "Waltz for Debby",
                1,
                2,
                414_000,
                AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
            )
            .unwrap(),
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
                file_size: Some(23),
                display_name: "Digital Booklet".into(),
                sort_order: 0,
            }],
        )
        .await
        .unwrap();
        (alb.id, ver.id, t1.id, t2.id)
    });

    // 1. Smoke-test Static Playlist creation & Playlist Improver analysis (duplicate track).
    let pl_req = cstr(
        &json!({ "name": "Evans Live", "track_ids": [&trk1_id, &trk1_id, &trk2_id] }).to_string(),
    );
    let pl_detail = take_json(lumina_library_create_static_playlist(pl_req.as_ptr()));
    let pl_id = pl_detail["playlist"]["id"].as_str().unwrap().to_string();
    let pl_id_c = cstr(&pl_id);
    let report = take_json(lumina_library_analyze_playlist_improvements(
        pl_id_c.as_ptr(),
    ));
    assert_eq!(report["duplicate_count"], 1);

    // 2. Smoke-test Bulk Edit summary & apply via C-ABI.
    let bulk_sum_req =
        cstr(&json!({ "entity_type": "track", "entity_ids": [&trk1_id, &trk2_id] }).to_string());
    let bulk_sum = take_json(lumina_library_get_bulk_edit_summary(bulk_sum_req.as_ptr()));
    assert_eq!(bulk_sum["selected_count"], 2);
    assert_eq!(bulk_sum["fields"]["title"]["state"], "mixed");

    let bulk_apply_req = cstr(
        &json!({
            "entity_type": "track",
            "entity_ids": [&trk1_id, &trk2_id],
            "patch": { "fields": { "genre": { "op": "set", "value": "Jazz Trio" } } }
        })
        .to_string(),
    );
    let bulk_res = take_json(lumina_library_apply_bulk_edit(bulk_apply_req.as_ptr()));
    assert_eq!(bulk_res["updated_count"], 2);

    // 3. Smoke-test Album Assets list & verified PDF content response (omits huge data_base64).
    let alb_id_c = cstr(&alb_id);
    let assets = take_json(lumina_library_get_album_assets(alb_id_c.as_ptr()));
    assert_eq!(assets["album_version_id"], ver_id);
    assert_eq!(assets["pdfs"].as_array().unwrap().len(), 1);
    let pdf_asset_id = assets["pdfs"][0]["id"].as_str().unwrap();
    let pdf_asset_c = cstr(pdf_asset_id);
    let asset_content = take_json(lumina_library_read_album_asset_content(
        pdf_asset_c.as_ptr(),
    ));
    assert_eq!(asset_content["mime_type"], "application/pdf");
    assert!(asset_content["data_base64"].is_null());
    assert!(
        asset_content["file_path"]
            .as_str()
            .unwrap()
            .ends_with("booklet.pdf")
    );

    // 4. Create hot WAL backup via FFI, verify manifest + SHA-256 on disk.
    let backup_req = cstr(r#"{"trigger_mode":"manual"}"#);
    let backup_rec = take_json(lumina_library_create_backup(backup_req.as_ptr()));
    let backup_path = backup_rec["backup_path"].as_str().unwrap().to_string();
    let manifest_path = backup_rec["manifest_path"].as_str().unwrap().to_string();
    assert!(Path::new(&backup_path).is_file());
    assert!(Path::new(&manifest_path).is_file());
    assert!(!backup_rec["sha256"].as_str().unwrap().is_empty());

    // 5. Mutate live DB (delete playlist + create another one).
    assert_eq!(lumina_library_delete_static_playlist(pl_id_c.as_ptr()), 0);
    let pl2_req = cstr(&json!({ "name": "Post-Backup Temp", "track_ids": [&trk2_id] }).to_string());
    let _ = take_json(lumina_library_create_static_playlist(pl2_req.as_ptr()));
    let after_mutate = take_json(lumina_library_list_static_playlists());
    assert_eq!(after_mutate.as_array().unwrap().len(), 1);
    assert_eq!(after_mutate[0]["name"], "Post-Backup Temp");

    // 6. Restore live DB from backup via FFI (tests Windows-safe pool close, WAL/SHM cleanup,
    //    embedded HTTP server restart, pre_restore snapshot, and clean reopen).
    let restore_req = cstr(&json!({ "backup_path": backup_path }).to_string());
    let restore_res = take_json(lumina_library_restore_backup(restore_req.as_ptr()));
    assert_eq!(restore_res["reload_required"], true);
    assert!(restore_res["pre_restore_backup_id"].as_str().is_some());

    // Verify restored data is immediately readable via FFI!
    let restored_playlists = take_json(lumina_library_list_static_playlists());
    assert_eq!(restored_playlists.as_array().unwrap().len(), 1);
    assert_eq!(restored_playlists[0]["name"], "Evans Live");
    let history = take_json(lumina_library_list_backup_history(10));
    assert!(history.is_array());

    assert_eq!(lumina_shutdown(), 0);
}
