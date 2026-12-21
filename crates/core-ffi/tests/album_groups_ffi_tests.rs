use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::c_char;
use std::path::{Path, PathBuf};

use core_ffi::{
    lumina_init_headless, lumina_library_get_album_detail, lumina_library_get_albums_with_options,
    lumina_library_group_alternate_versions, lumina_library_init,
    lumina_library_merge_album_versions, lumina_library_reset_album_grouping,
    lumina_library_reset_primary_version, lumina_library_scan_dir,
    lumina_library_set_primary_version, lumina_library_set_version_hidden,
    lumina_library_split_album_version, lumina_library_ungroup_version, lumina_shutdown,
    lumina_string_free,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("lumina_step2_ffi_{}", uuid::Uuid::new_v4()));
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
    let vendor = b"LuminaStep2FfiTest";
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

#[test]
fn test_step2_album_groups_ffi_exports_roundtrip() {
    let dir = TestDir::new();
    let music_dir = dir.path().join("music");
    let db_path = dir.path().join("step2_ffi.db");

    write_flac(
        &music_dir.join("CD/01.flac"),
        44_100,
        16,
        "Song One",
        "Test Band",
        "Dual Edition",
        "1",
        b"ffi-cd-1",
    );
    write_flac(
        &music_dir.join("HiRes/01.flac"),
        96_000,
        24,
        "Song One",
        "Test Band",
        "Dual Edition",
        "1",
        b"ffi-hr-1",
    );

    assert_eq!(lumina_init_headless(), 0);
    let db_c = CString::new(db_path.to_string_lossy().as_ref()).unwrap();
    assert_eq!(lumina_library_init(db_c.as_ptr()), 0);
    let scan_c = CString::new(music_dir.to_string_lossy().as_ref()).unwrap();
    let _ = take_c_string(lumina_library_scan_dir(scan_c.as_ptr()));

    // Query with include_hidden=true -> 2 versions
    let opts_all = CString::new(r#"{"limit":50,"offset":0,"include_hidden":true}"#).unwrap();
    let all_json: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_get_albums_with_options(opts_all.as_ptr()),
    ))
    .unwrap();
    let all_arr = all_json.as_array().unwrap();
    assert_eq!(all_arr.len(), 2);
    let group_id = all_arr[0]["group_id"].as_str().unwrap().to_string();
    let cd_vid = all_arr
        .iter()
        .find(|v| v["sample_rate_hz"] == 44_100)
        .unwrap()["version_id"]
        .as_str()
        .unwrap()
        .to_string();
    let hr_vid = all_arr
        .iter()
        .find(|v| v["sample_rate_hz"] == 96_000)
        .unwrap()["version_id"]
        .as_str()
        .unwrap()
        .to_string();

    let gid_c = CString::new(group_id.as_str()).unwrap();
    let cd_c = CString::new(cd_vid.as_str()).unwrap();
    let hr_c = CString::new(hr_vid.as_str()).unwrap();

    // Set & reset primary
    let set_p: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_set_primary_version(gid_c.as_ptr(), cd_c.as_ptr()),
    ))
    .unwrap();
    assert_eq!(set_p["primary_version_id"], cd_vid);

    let rst_p: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_reset_primary_version(gid_c.as_ptr()),
    ))
    .unwrap();
    assert_eq!(rst_p["primary_version_id"], hr_vid);

    // Hide & unhide
    let hidden_res: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_set_version_hidden(hr_c.as_ptr(), 1),
    ))
    .unwrap();
    assert_eq!(hidden_res["primary_version_id"], cd_vid);
    let _ = take_c_string(lumina_library_set_version_hidden(hr_c.as_ptr(), 0));

    // Ungroup, group, reset-grouping
    let _ = take_c_string(lumina_library_ungroup_version(cd_c.as_ptr()));
    let grp_payload = CString::new(
        serde_json::json!({
            "version_ids": [hr_vid, cd_vid],
            "target_group_id": group_id
        })
        .to_string(),
    )
    .unwrap();
    let _ = take_c_string(lumina_library_group_alternate_versions(
        grp_payload.as_ptr(),
    ));
    let _ = take_c_string(lumina_library_reset_album_grouping(cd_c.as_ptr()));

    // Merge & split
    let merge_payload = CString::new(
        serde_json::json!({
            "target_version_id": hr_vid,
            "source_version_ids": [cd_vid],
            "disc_mapping": [
                { "version_id": hr_vid, "disc_start": 1 },
                { "version_id": cd_vid, "disc_start": 2 }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let merge_res: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_merge_album_versions(merge_payload.as_ptr()),
    ))
    .unwrap();
    assert_eq!(merge_res["pruned_versions"], 1);

    let detail: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_get_album_detail(gid_c.as_ptr()),
    ))
    .unwrap();
    let trk_id = detail["versions"][0]["tracks"][1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let split_payload = CString::new(
        serde_json::json!({
            "version_id": hr_vid,
            "track_groups": [{ "track_ids": [trk_id], "edition_label": "Split Cut" }],
            "target_mode": "same_group"
        })
        .to_string(),
    )
    .unwrap();
    let split_res: serde_json::Value = serde_json::from_str(&take_c_string(
        lumina_library_split_album_version(split_payload.as_ptr()),
    ))
    .unwrap();
    assert_eq!(split_res["moved_tracks"], 1);

    assert_eq!(lumina_shutdown(), 0);
}
