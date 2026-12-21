use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};

use core_ffi::{
    lumina_init_headless, lumina_library_execute_cleanup, lumina_library_get_album_detail,
    lumina_library_get_albums, lumina_library_init, lumina_library_preview_cleanup,
    lumina_library_rescan_all_skipped_files, lumina_library_revert_entity_to_file_meta,
    lumina_library_scan_dir, lumina_library_set_entity_meta_policy,
    lumina_library_set_entity_user_edits, lumina_settings_get_default_metadata_policy,
    lumina_settings_set_default_metadata_policy, lumina_shutdown, lumina_string_free,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumina_ffi_test_{}", uuid::Uuid::new_v4()));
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

fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "expected non-null C string from FFI");
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    unsafe { lumina_string_free(ptr) };
    s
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
    let vendor = b"LuminaFfiTest";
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
    out.extend_from_slice(&[7u8; 512]);
    fs::write(path, out).unwrap();
}

#[test]
fn test_ffi_metadata_policy_batch_rescan_and_cleanup_flow() {
    assert_eq!(lumina_init_headless(), 0);
    let tmp = TestDir::new();
    let db_file = tmp.path().join("lib.db");
    let music_dir = tmp.path().join("music");
    let art_cache = tmp.path().join("artwork_cache");
    fs::create_dir_all(&music_dir).unwrap();
    fs::create_dir_all(&art_cache).unwrap();

    let db_c = CString::new(db_file.to_string_lossy().as_ref()).unwrap();
    assert_eq!(lumina_library_init(db_c.as_ptr()), 0);

    // 1. Global default_metadata_policy defaults to "file", rejects "inherit", accepts "cloud" -> "file"
    let pol_json = take_c_string(lumina_settings_get_default_metadata_policy());
    let pol_val: serde_json::Value = serde_json::from_str(&pol_json).unwrap();
    assert_eq!(pol_val["policy"], "file");

    let bad = CString::new("inherit").unwrap();
    assert_ne!(lumina_settings_set_default_metadata_policy(bad.as_ptr()), 0);

    let cloud = CString::new("cloud").unwrap();
    assert_eq!(
        lumina_settings_set_default_metadata_policy(cloud.as_ptr()),
        0
    );
    let pol_after: serde_json::Value =
        serde_json::from_str(&take_c_string(lumina_settings_get_default_metadata_policy()))
            .unwrap();
    assert_eq!(pol_after["policy"], "cloud");

    let file_c = CString::new("file").unwrap();
    assert_eq!(
        lumina_settings_set_default_metadata_policy(file_c.as_ptr()),
        0
    );

    // 2. Scan valid track + corrupt track
    let valid_flac = music_dir.join("Band/Debut/01 - Intro.flac");
    let corrupt_flac = music_dir.join("Band/Debut/02 - Broken.flac");
    write_minimal_flac(&valid_flac, "Intro", "Band", "Debut");
    fs::write(&corrupt_flac, b"NOT_FLAC").unwrap();

    let dir_c = CString::new(music_dir.to_string_lossy().as_ref()).unwrap();
    let _ = take_c_string(lumina_library_scan_dir(dir_c.as_ptr()));

    let albums_val: serde_json::Value =
        serde_json::from_str(&take_c_string(lumina_library_get_albums(10))).unwrap();
    let album_id = albums_val[0]["id"].as_str().unwrap().to_string();

    // 3. Per-entity policy, user edits, and revert
    let et = CString::new("album").unwrap();
    let aid = CString::new(album_id.as_str()).unwrap();
    let edits = CString::new(r#"{"title":"Custom Debut"}"#).unwrap();
    assert_eq!(
        lumina_library_set_entity_user_edits(et.as_ptr(), aid.as_ptr(), edits.as_ptr()),
        0
    );
    assert_eq!(
        lumina_library_set_entity_meta_policy(et.as_ptr(), aid.as_ptr(), cloud.as_ptr()),
        0
    );
    let detail: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_get_album_detail(aid.as_ptr()),
    ))
    .unwrap();
    assert_eq!(detail["album"]["title"], "Custom Debut");
    assert_eq!(detail["meta_policy"], "cloud");
    assert_eq!(detail["has_user_edits"], true);

    assert_eq!(
        lumina_library_revert_entity_to_file_meta(et.as_ptr(), aid.as_ptr()),
        0
    );
    let reverted: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_get_album_detail(aid.as_ptr()),
    ))
    .unwrap();
    assert_eq!(reverted["album"]["title"], "Debut");
    assert_eq!(reverted["has_user_edits"], false);

    // 4. Batch rescan skipped files after deleting corrupt_flac
    fs::remove_file(&corrupt_flac).unwrap();
    let rescan_val: serde_json::Value =
        serde_json::from_str(&take_c_string(lumina_library_rescan_all_skipped_files())).unwrap();
    assert_eq!(rescan_val["total"], 1);
    assert_eq!(rescan_val["removed_missing"], 1);

    // 5. Cleanup preview + execute (delete valid_flac + create orphan artwork cache file)
    fs::remove_file(&valid_flac).unwrap();
    let orphan_art = art_cache.join("orphan_ffi.jpg");
    fs::write(&orphan_art, b"1234567890").unwrap();

    let preview: serde_json::Value =
        serde_json::from_str(&take_c_string(lumina_library_preview_cleanup())).unwrap();
    assert_eq!(preview["missing_tracks_count"], 1);
    assert_eq!(preview["empty_albums_count"], 1);
    assert_eq!(preview["orphan_artwork_files_count"], 1);
    assert_eq!(preview["orphan_artwork_bytes"], 10);

    let opts = CString::new(
        r#"{"remove_missing_tracks":true,"remove_empty_albums":true,"remove_orphan_artists":true,"remove_orphan_artwork_cache":true}"#,
    )
    .unwrap();
    let exec_val: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_execute_cleanup(opts.as_ptr()),
    ))
    .unwrap();
    assert_eq!(exec_val["removed_tracks"], 1);
    assert_eq!(exec_val["removed_albums"], 1);
    assert_eq!(exec_val["removed_artwork_files"], 1);
    assert!(!orphan_art.exists());

    assert_eq!(lumina_shutdown(), 0);
}
