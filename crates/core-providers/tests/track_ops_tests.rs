use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use core_db::{BulkEditRepository, CatalogQueryRepository, LibraryRepository, open_database};
use core_providers::{
    IngestionConfig, IngestionPipeline, delete_single_track, reidentify_single_track,
    rescan_single_track,
};
use core_types::{
    BulkEditEntityType, BulkEditPatch, FieldPatchOp, MetadataPolicy, TrackDeleteMode,
};
use serde_json::json;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn build_flac(comments: &[&str], seed: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    out.extend_from_slice(&[0x00, 0x00, 0x00, 0x22]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&4096u16.to_be_bytes());
    si[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 88200u64;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&si);

    let mut vc = Vec::new();
    vc.extend_from_slice(&(10u32).to_le_bytes());
    vc.extend_from_slice(b"LuminaTest");
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    let vc_len = vc.len() as u32;
    out.extend_from_slice(&[
        0x84,
        ((vc_len >> 16) & 0xFF) as u8,
        ((vc_len >> 8) & 0xFF) as u8,
        (vc_len & 0xFF) as u8,
    ]);
    out.extend_from_slice(&vc);

    let hdr = [0xFFu8, 0xF8, 0xC9, 0x18, 0x00];
    let mut crc = 0u8;
    for b in hdr {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    out.extend_from_slice(&hdr);
    out.push(crc);
    out.extend_from_slice(&[seed; 128]);
    out
}

fn write_flac(path: &Path, comments: &[&str], seed: u8) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, build_flac(comments, seed)).unwrap();
}

async fn spawn_mock_mb_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                let header_end = loop {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                    let Ok(n) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                };
                let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let req_line = header_str.lines().next().unwrap_or("");
                let target = req_line.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) = h(target);
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), handle)
}

#[tokio::test]
async fn test_rescan_single_track_updates_file_meta_and_preserves_user_edits() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("rescan.db")).await.unwrap();
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let file_path = music_dir.join("Album").join("01 - Track.flac");

    write_flac(
        &file_path,
        &[
            "TITLE=Initial File Title",
            "ARTIST=File Artist",
            "ALBUM=Rescan Album",
            "ALBUMARTIST=File Artist",
            "DATE=2020",
            "LYRICS=Initial lyrics line",
        ],
        1,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    pipeline.scan_root(&music_dir, "local").await.unwrap();

    let tracks = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    let track_id = tracks[0].id.clone();

    // User manually edits ONLY the title; year/lyrics remain non-edited.
    let mut patch = BulkEditPatch::default();
    patch.fields.insert(
        "title".to_string(),
        FieldPatchOp::Set {
            value: json!("Manual Title Override"),
        },
    );
    BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        std::slice::from_ref(&track_id),
        &patch,
    )
    .await
    .unwrap();

    // Update audio tags on disk and bump mtime/size cleanly.
    write_flac(
        &file_path,
        &[
            "TITLE=New Disk Tag Title",
            "ARTIST=Updated File Artist",
            "ALBUM=Rescan Album",
            "ALBUMARTIST=Updated File Artist",
            "DATE=2024",
            "GENRE=Jazz",
            "LYRICS=Updated embedded lyrics",
        ],
        2,
    );

    let info = rescan_single_track(&pool, &cache_dir, &track_id)
        .await
        .unwrap();
    assert_eq!(info.track_id, track_id);
    assert_eq!(info.container_format, "FLAC");
    assert_eq!(info.format.sample_rate_hz, 44100);
    assert_eq!(info.format.bit_depth, 16);
    assert!(info.file_size_bytes.unwrap_or(0) > 0);

    // File layer gets the new disk tags, while effective layer keeps manual title edit.
    assert_eq!(
        info.file_layer.as_ref().and_then(|l| l.title.as_deref()),
        Some("New Disk Tag Title")
    );
    assert_eq!(
        info.file_layer.as_ref().and_then(|l| l.release_year),
        Some(2024)
    );
    assert_eq!(
        info.file_layer.as_ref().and_then(|l| l.lyrics.as_deref()),
        Some("Updated embedded lyrics")
    );
    assert_eq!(
        info.effective_layer.title.as_deref(),
        Some("Manual Title Override")
    );
    assert_eq!(
        info.effective_layer.artist_name.as_deref(),
        Some("Updated File Artist")
    );
    assert_eq!(info.effective_layer.release_year, Some(2024));
    assert_eq!(
        info.effective_layer.lyrics.as_deref(),
        Some("Updated embedded lyrics")
    );
}

#[tokio::test]
async fn test_reidentify_single_track_preserves_manual_edits() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("reidentify.db"))
        .await
        .unwrap();
    let music_dir = dir.path().join("music");
    let file_path = music_dir.join("Album").join("01 - Orig.flac");

    write_flac(
        &file_path,
        &[
            "TITLE=Orig Track",
            "ARTIST=Orig Artist",
            "ALBUM=Orig Album",
            "ALBUMARTIST=Orig Artist",
            "ISRC=USLUM2400001",
            "DATE=2019",
        ],
        5,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    pipeline.scan_root(&music_dir, "local").await.unwrap();

    let tracks = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    let track_id = tracks[0].id.clone();

    // User manually sets a custom title and switches track policy to Cloud.
    let mut patch = BulkEditPatch {
        meta_policy: FieldPatchOp::Set {
            value: MetadataPolicy::Cloud.as_str().to_string(),
        },
        ..Default::default()
    };
    patch.fields.insert(
        "title".to_string(),
        FieldPatchOp::Set {
            value: json!("Custom User Track Title"),
        },
    );
    BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        std::slice::from_ref(&track_id),
        &patch,
    )
    .await
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let (mb_base, server_handle) = spawn_mock_mb_server(move |target| {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        if target.starts_with("/isrc/") || target.starts_with("/recording") {
            let body = r#"{
                "isrc": "USLUM2400001",
                "recordings": [{
                    "id": "mb-rec-001",
                    "title": "Cloud Canonical Title",
                    "score": 98,
                    "artist-credit": [{"name": "Cloud Artist Name"}],
                    "releases": [{
                        "id": "mb-rel-001",
                        "title": "Cloud Canonical Album",
                        "date": "2021-05-01"
                    }]
                }]
            }"#;
            (200, body.to_string())
        } else {
            (404, r#"{"error":"not found"}"#.to_string())
        }
    })
    .await;

    let res = reidentify_single_track(&pool, &track_id, Some(&mb_base), None, None)
        .await
        .unwrap();
    server_handle.abort();

    assert!(calls.load(Ordering::SeqCst) >= 1);
    assert!(res.matched);
    assert_eq!(res.source.as_deref(), Some("MusicBrainz (ISRC)"));
    assert_eq!(res.musicbrainz_recording_id.as_deref(), Some("mb-rec-001"));

    let info = LibraryRepository::get_track_file_info(&pool, &track_id)
        .await
        .unwrap()
        .unwrap();
    // Cloud layer was populated, while manual title edit stayed intact.
    assert_eq!(
        info.cloud_layer.as_ref().and_then(|c| c.title.as_deref()),
        Some("Cloud Canonical Title")
    );
    assert_eq!(
        info.effective_layer.title.as_deref(),
        Some("Custom User Track Title")
    );
    assert_eq!(
        info.effective_layer.artist_name.as_deref(),
        Some("Cloud Artist Name")
    );
    assert_eq!(info.effective_layer.release_year, Some(2021));
}

#[tokio::test]
async fn test_delete_single_track_library_only_keeps_file_on_disk() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("delete_ops.db"))
        .await
        .unwrap();
    let cache_dir = dir.path().join("cache");
    let music_dir = dir.path().join("music");
    let file_path = music_dir.join("Album").join("01 - KeepFile.flac");

    write_flac(
        &file_path,
        &[
            "TITLE=Keep Disk File",
            "ARTIST=Delete Artist",
            "ALBUM=Delete Album",
            "ALBUMARTIST=Delete Artist",
        ],
        3,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    pipeline.scan_root(&music_dir, "local").await.unwrap();

    let tracks = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 1);
    let track_id = tracks[0].id.clone();

    let del = delete_single_track(&pool, &cache_dir, &track_id, TrackDeleteMode::LibraryOnly)
        .await
        .unwrap();
    assert!(del.deleted_from_library);
    assert!(!del.moved_to_trash);
    assert!(file_path.exists());
    assert!(
        CatalogQueryRepository::list_present_tracks(&pool, 50)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        CatalogQueryRepository::list_album_summaries(&pool, 50, 0)
            .await
            .unwrap()
            .is_empty()
    );
}
