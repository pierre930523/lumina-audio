use std::fs;
use std::path::Path;

use core_db::{CatalogQueryRepository, LibraryRepository, open_database, open_test_database};
use core_providers::{
    AlbumMapper, ExtractedMetadata, IngestionPipeline, LibrarySyncService, StorageWatcherManager,
    SyncResult,
};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, ProviderKind, ScanLifecycleState,
    TrackSource, WatchMode,
};
use tempfile::tempdir;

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

#[tokio::test]
async fn test_rescan_move_delete_and_remove_root_leave_zero_orphans() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("lib.db")).await.unwrap();
    let root = dir.path().join("music");

    let trk_a = root
        .join("Artist A")
        .join("Album A")
        .join("01 - Song A.flac");
    let trk_b = root
        .join("Artist B")
        .join("Album B")
        .join("01 - Song B.flac");
    write_flac(
        &trk_a,
        &[
            "TITLE=Song A",
            "ARTIST=Artist A",
            "ALBUM=Album A",
            "TRACKNUMBER=1",
        ],
        11,
    );
    write_flac(
        &trk_b,
        &[
            "TITLE=Song B",
            "ARTIST=Artist B",
            "ALBUM=Album B",
            "TRACKNUMBER=1",
        ],
        22,
    );

    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    let watcher = StorageWatcherManager::new(pipeline.clone(), 100);
    let watched = watcher
        .add_root("local", &root, WatchMode::Manual, 60)
        .await
        .unwrap();

    let ev = pipeline.scan_root(&root, "local").await.unwrap();
    assert_eq!(ev.state, ScanLifecycleState::Completed);
    assert_eq!(ev.added, 2);

    let moved_a = root
        .join("Artist A")
        .join("Album A Moved")
        .join("01 - Song A.flac");
    fs::create_dir_all(moved_a.parent().unwrap()).unwrap();
    fs::rename(&trk_a, &moved_a).unwrap();
    fs::remove_file(&trk_b).unwrap();

    let rescan_rep = LibrarySyncService::rescan_tags(&pool, Some(root.to_str().unwrap()), true)
        .await
        .unwrap();
    assert!(rescan_rep.pruned >= 1);

    let albums_after = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(albums_after.len(), 1);
    assert_eq!(albums_after[0].title, "Album A");
    assert_eq!(albums_after[0].versions.len(), 1);

    let artists_after = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    assert_eq!(artists_after.len(), 1);
    assert_eq!(artists_after[0].name, "Artist A");

    assert!(watcher.remove_root(&watched.id).await.unwrap());
    watcher.shutdown().await;

    assert!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        LibraryRepository::list_artists(&pool, 50, 0)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        CatalogQueryRepository::list_present_tracks(&pool, 50)
            .await
            .unwrap()
            .is_empty()
    );
}

#[test]
fn test_compilation_folder_without_albumartist_groups_without_shattering_and_primary_artist_clean()
{
    let dir = tempdir().unwrap();
    let comp_dir = dir.path().join("OST Collection");
    let fmt = AudioFormat::cd_quality();

    let comp_items: Vec<_> = [
        "Artist Alpha",
        "Artist Beta",
        "Artist Gamma",
        "Artist Delta",
    ]
    .iter()
    .enumerate()
    .map(|(idx, artist)| {
        (
            comp_dir.join(format!("{:02} - Track.flac", idx + 1)),
            ExtractedMetadata {
                title: format!("Track {}", idx + 1),
                artist: (*artist).to_string(),
                artists: vec![(*artist).to_string()],
                album: "Neon Nights Soundtrack".to_string(),
                track_number: (idx + 1) as u16,
                disc_number: 1,
                duration_ms: 210_000,
                format: fmt.clone(),
                ..Default::default()
            },
        )
    })
    .collect();

    let (albums, tracks) = AlbumMapper::map_scanned_items(comp_items, ProviderKind::Local).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(tracks.len(), 4);
    assert_eq!(albums[0].title, "Neon Nights Soundtrack");
    assert_eq!(albums[0].artist_name, "Various Artists");
    assert_eq!(albums[0].album_artist.as_deref(), Some("Various Artists"));

    let feat_dir = dir.path().join("Jay Chou Album");
    let feat_items = vec![
        (
            feat_dir.join("01.flac"),
            ExtractedMetadata {
                title: "Coral Sea".to_string(),
                artist: "Jay Chou feat. Lara".to_string(),
                artists: vec!["Jay Chou".to_string(), "Lara".to_string()],
                album: "November's Chopin".to_string(),
                track_number: 1,
                disc_number: 1,
                duration_ms: 250_000,
                format: fmt.clone(),
                ..Default::default()
            },
        ),
        (
            feat_dir.join("02.flac"),
            ExtractedMetadata {
                title: "Nocturne".to_string(),
                artist: "Jay Chou".to_string(),
                artists: vec!["Jay Chou".to_string()],
                album: "November's Chopin".to_string(),
                track_number: 2,
                disc_number: 1,
                duration_ms: 230_000,
                format: fmt,
                ..Default::default()
            },
        ),
    ];

    let (feat_albums, feat_tracks) =
        AlbumMapper::map_scanned_items(feat_items, ProviderKind::Local).unwrap();
    assert_eq!(feat_albums.len(), 1);
    assert_eq!(feat_tracks.len(), 2);
    assert_eq!(feat_albums[0].artist_name, "Jay Chou");
}

#[tokio::test]
async fn test_single_isrc_compilation_does_not_merge_with_studio_album() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::pcm(AudioCodec::Flac, 44100, 16, 2).unwrap();

    let mut studio = CanonicalAlbum::new("Rumours", "Fleetwood Mac").unwrap();
    let v_studio = AlbumVersion::new(
        &studio.id,
        ProviderKind::Local,
        "/music/rumours",
        fmt.clone(),
    )
    .unwrap();
    let studio_tracks = vec![
        TrackSource::new(
            &v_studio.id,
            ProviderKind::Local,
            "/music/rumours/01.flac",
            "Second Hand News",
            1,
            1,
            176_000,
            fmt.clone(),
        )
        .unwrap()
        .with_isrc("USRC17607838")
        .unwrap(),
        TrackSource::new(
            &v_studio.id,
            ProviderKind::Local,
            "/music/rumours/02.flac",
            "Dreams",
            1,
            2,
            257_000,
            fmt.clone(),
        )
        .unwrap()
        .with_isrc("USRC17607839")
        .unwrap(),
        TrackSource::new(
            &v_studio.id,
            ProviderKind::Local,
            "/music/rumours/03.flac",
            "Never Going Back Again",
            1,
            3,
            134_000,
            fmt.clone(),
        )
        .unwrap()
        .with_isrc("USRC17607840")
        .unwrap(),
    ];
    studio.add_version(v_studio);

    let mut comp = CanonicalAlbum::new("70s Classic Rock Hits", "Various Artists")
        .unwrap()
        .with_album_artist("Various Artists");
    let v_comp = AlbumVersion::new(
        &comp.id,
        ProviderKind::Local,
        "/music/70s_hits",
        fmt.clone(),
    )
    .unwrap();
    let comp_tracks = vec![
        TrackSource::new(
            &v_comp.id,
            ProviderKind::Local,
            "/music/70s_hits/01.flac",
            "Dreams",
            1,
            1,
            257_000,
            fmt.clone(),
        )
        .unwrap()
        .with_isrc("USRC17607839")
        .unwrap(),
        TrackSource::new(
            &v_comp.id,
            ProviderKind::Local,
            "/music/70s_hits/02.flac",
            "Hotel California",
            1,
            2,
            391_000,
            fmt.clone(),
        )
        .unwrap()
        .with_isrc("USEE10001991")
        .unwrap(),
        TrackSource::new(
            &v_comp.id,
            ProviderKind::Local,
            "/music/70s_hits/03.flac",
            "Bohemian Rhapsody",
            1,
            3,
            355_000,
            fmt,
        )
        .unwrap()
        .with_isrc("GBUM71029604")
        .unwrap(),
    ];
    comp.add_version(v_comp);

    let mut all_tracks = studio_tracks;
    all_tracks.extend(comp_tracks);

    LibrarySyncService::persist_sync_result(
        &pool,
        &SyncResult {
            albums: vec![studio, comp],
            tracks: all_tracks,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        LibrarySyncService::deduplicate_library(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .len(),
        2
    );
}
