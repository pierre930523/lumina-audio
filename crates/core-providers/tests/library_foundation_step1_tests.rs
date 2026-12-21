use std::fs;
use std::path::Path;

use core_db::{DbWriteCoordinator, LibraryRepository, open_test_database};
use core_providers::{
    CreditEnrichmentService, DiscogsClient, DiscogsConfig, EnrichmentConfig, IngestionPipeline,
    MusicBrainzClient, MusicBrainzConfig,
};
use core_types::{AlbumMetadataLayer, MetadataPolicy};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn write_synthetic_flac(path: &Path, comments: &[(&str, &str)], audio_payload: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // STREAMINFO block (not last)
    let mut streaminfo = [0u8; 34];
    streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes());
    streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let sample_rate: u32 = 44100;
    let total_samples: u64 = 44100 * 180;
    let packed: u64 = ((sample_rate as u64) << 44)
        | (1u64 << 41)
        | (15u64 << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.push(0x00);
    out.extend_from_slice(&(34u32.to_be_bytes())[1..4]);
    out.extend_from_slice(&streaminfo);

    // VORBIS_COMMENT block (last)
    let mut vc = Vec::new();
    let vendor = b"LuminaTest";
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

    out.extend_from_slice(audio_payload);
    fs::write(path, out).unwrap();
}

async fn spawn_mock_enrichment_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");

                let body = match path {
                    p if p.starts_with("/release-group?") => {
                        r#"{"release-groups":[{"id":"rg-kob-1959","title":"Kind of Blue (Legacy Edition)","score":99,"first-release-date":"1959-08-17","artist-credit":[{"name":"Miles Davis","artist":{"id":"art-md-1","name":"Miles Davis"}}]}]}"#
                    }
                    p if p.starts_with("/release-group/rg-kob-1959") => {
                        r#"{"id":"rg-kob-1959","title":"Kind of Blue (Legacy Edition)","artist-credit":[{"name":"Miles Davis","artist":{"id":"art-md-1","name":"Miles Davis"}}],"releases":[{"id":"rel-kob-1959","title":"Kind of Blue (Legacy Edition)","date":"1959-08-17","track-count":1,"artist-credit":[{"name":"Miles Davis","artist":{"id":"art-md-1","name":"Miles Davis"}}]}]}"#
                    }
                    p if p.starts_with("/release/rel-kob-1959") => {
                        r#"{"id":"rel-kob-1959","title":"Kind of Blue (Legacy Edition)","date":"1959-08-17","barcode":"074646493526","release-group":{"id":"rg-kob-1959","title":"Kind of Blue (Legacy Edition)","first-release-date":"1959-08-17"},"artist-credit":[{"name":"Miles Davis","artist":{"id":"art-md-1","name":"Miles Davis"}}],"relations":[{"type":"producer","target-type":"artist","attributes":[],"artist":{"id":"art-tm-1","name":"Teo Macero"}}],"media":[{"track-count":1,"tracks":[{"id":"t1","title":"So What (Cloud)","length":180000}]}]}"#
                    }
                    p if p.starts_with("/database/search") => {
                        r#"{"results":[{"id":777,"title":"Miles Davis - Kind of Blue","year":"1959"}]}"#
                    }
                    p if p.starts_with("/releases/777") => {
                        r#"{"id":777,"title":"Kind of Blue (Legacy Edition)","year":1959,"notes":"Landmark modal jazz album recorded in 1959.","images":[{"uri":"https://img.example/kob.jpg","type":"primary"}],"artists":[{"id":101,"name":"Miles Davis","role":""}],"extraartists":[],"tracklist":[{"title":"So What (Cloud)","extraartists":[]}],"identifiers":[{"type":"Barcode","value":"074646493526"}]}"#
                    }
                    _ => "{}",
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    (base, handle)
}

#[tokio::test]
async fn test_scanner_write_isolation_preserves_cloud_and_user_edits() {
    let dir = tempdir().unwrap();
    let pool = open_test_database().await.unwrap();
    let track_path = dir.path().join("ArtistA/AlbumA/01 - Track One.flac");
    write_synthetic_flac(
        &track_path,
        &[
            ("TITLE", "Original Track"),
            ("ARTIST", "Original Artist"),
            ("ALBUM", "Original Album"),
            ("ALBUMARTIST", "Original Artist"),
            ("DATE", "2020"),
            ("TRACKNUMBER", "1"),
        ],
        &[1u8; 512],
    );

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    let s1 = pipeline.scan_root(dir.path(), "local").await.unwrap();
    assert_eq!(s1.added, 1);

    let albums = LibraryRepository::list_canonical_albums(&pool, 10, 0)
        .await
        .unwrap();
    assert_eq!(albums.len(), 1);
    let album_id = albums[0].id.clone();

    // Seed cloud_meta_json and user_edits_json
    {
        let coord = DbWriteCoordinator::for_pool(&pool);
        let (_wg, mut tx) = coord.begin_immediate(&pool).await.unwrap();
        LibraryRepository::write_album_cloud_meta_tx(
            tx.conn(),
            &album_id,
            &AlbumMetadataLayer {
                title: Some("Cloud Album".to_string()),
                cover_url: Some("https://img.example/cloud_cover.jpg".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        LibraryRepository::set_entity_user_edits_tx(
            tx.conn(),
            "album",
            &album_id,
            r#"{"title":"User Custom Title"}"#,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    // Rewrite file tags on disk (different size so mtime+size triggers re-probe) and rescan
    write_synthetic_flac(
        &track_path,
        &[
            ("TITLE", "Updated File Track"),
            ("ARTIST", "Original Artist"),
            ("ALBUM", "Original Album"),
            ("ALBUMARTIST", "Original Artist"),
            ("DATE", "2024"),
            ("TRACKNUMBER", "1"),
        ],
        &[2u8; 1024],
    );
    let _ = pipeline.scan_root(dir.path(), "local").await.unwrap();

    // User edit must still win AND cloud bio must still be intact!
    let detail = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "User Custom Title");
    assert_eq!(detail.album.release_year, Some(2024));
    assert_eq!(
        detail.album.cover_url.as_deref(),
        Some("https://img.example/cloud_cover.jpg")
    );
    assert!(detail.has_user_edits);

    // Reverting clears user edit and exposes updated file tag under default 'file' policy
    LibraryRepository::revert_entity_to_file_meta(&pool, "album", &album_id)
        .await
        .unwrap();
    let after_revert = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_revert.album.title, "Original Album");
    assert!(!after_revert.has_user_edits);

    // Switching policy to 'cloud' immediately reveals preserved cloud_meta_json
    LibraryRepository::set_entity_meta_policy(&pool, "album", &album_id, MetadataPolicy::Cloud)
        .await
        .unwrap();
    let after_cloud = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_cloud.album.title, "Cloud Album");
}

#[tokio::test]
async fn test_enrichment_write_isolation_and_policy_precedence() {
    let dir = tempdir().unwrap();
    let pool = open_test_database().await.unwrap();
    let track_path = dir
        .path()
        .join("Miles Davis/Kind of Blue/01 - So What.flac");
    write_synthetic_flac(
        &track_path,
        &[
            ("TITLE", "So What (Local)"),
            ("ARTIST", "Miles Davis"),
            ("ALBUM", "Kind of Blue"),
            ("ALBUMARTIST", "Miles Davis"),
            ("DATE", "1997"),
            ("TRACKNUMBER", "1"),
        ],
        &[9u8; 512],
    );

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(dir.path(), "local").await.unwrap();
    let albums = LibraryRepository::list_canonical_albums(&pool, 10, 0)
        .await
        .unwrap();
    let album_id = albums[0].id.clone();

    let (base_url, server_handle) = spawn_mock_enrichment_server().await;
    let mb = MusicBrainzClient::new(MusicBrainzConfig {
        base_url: base_url.clone(),
        min_interval_ms: 0,
        ..Default::default()
    })
    .unwrap();
    let dg = DiscogsClient::new(DiscogsConfig {
        base_url,
        min_interval_ms: 0,
        ..Default::default()
    })
    .unwrap();
    let svc = CreditEnrichmentService::new(
        Some(mb),
        Some(dg),
        EnrichmentConfig {
            fetch_artist_bios: false,
            ..Default::default()
        },
    );

    let res = svc.enrich_album(&pool, &album_id).await.unwrap();
    assert!(!res.skipped);
    assert_eq!(res.mb_release_group_id.as_deref(), Some("rg-kob-1959"));

    // Under default 'file' policy: local title/year stay authoritative, while missing cover/MBID fill in
    let file_detail = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(file_detail.album.title, "Kind of Blue");
    assert_eq!(file_detail.album.release_year, Some(1997));
    assert_eq!(
        file_detail.album.musicbrainz_release_group_id.as_deref(),
        Some("rg-kob-1959")
    );
    assert_eq!(
        file_detail.album.cover_url.as_deref(),
        Some("https://img.example/kob.jpg")
    );
    assert_eq!(file_detail.versions[0].tracks[0].title, "So What (Local)");

    // Switch to 'cloud' policy -> cloud album & track metadata take effect without losing file tags!
    LibraryRepository::set_default_metadata_policy(&pool, MetadataPolicy::Cloud)
        .await
        .unwrap();
    let cloud_detail = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cloud_detail.album.title, "Kind of Blue (Legacy Edition)");
    assert_eq!(cloud_detail.album.release_year, Some(1959));
    assert_eq!(cloud_detail.versions[0].tracks[0].title, "So What (Cloud)");

    // User edit wins over 'cloud' policy
    LibraryRepository::set_entity_user_edits(
        &pool,
        "album",
        &album_id,
        r#"{"title":"My Favorite Miles"}"#,
    )
    .await
    .unwrap();
    let edited = LibraryRepository::get_album_detail(&pool, &album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edited.album.title, "My Favorite Miles");

    server_handle.abort();
}
