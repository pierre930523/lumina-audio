use std::fs;
use std::path::Path;

use core_db::{CatalogQueryRepository, IngestionRepository, LibraryRepository, open_database};
use core_providers::local::split_artists;
use core_providers::{
    IngestionConfig, IngestionPipeline, LibrarySyncService, StorageWatcherManager,
};
use core_types::{ScanLifecycleState, WatchMode};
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
async fn test_force_rebuild_updates_matched_album_artist_track_canonical_and_clears_tags() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("rebuild_tags.db"))
        .await
        .unwrap();
    let root = dir.path().join("music");
    let track_path = root.join("AlbumDir").join("01 - Track.flac");

    // Shared ISRC ensures the album matches existing canonical_albums row on rebuild!
    write_flac(
        &track_path,
        &[
            "TITLE=Old Track Title",
            "ARTIST=old artist",
            "ALBUMARTIST=old album artist",
            "ALBUM=Old Album Title",
            "GENRE=Soundtrack",
            "DATE=1998",
            "TRACKNUMBER=1",
            "ISRC=USLUM2600001",
            "LYRICS=[00:01.00] Old lyrics line",
        ],
        41,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    let watcher = StorageWatcherManager::new(pipeline.clone(), 100);
    watcher
        .add_root("local", &root, WatchMode::Manual, 60)
        .await
        .unwrap();

    let initial = pipeline.scan_root(&root, "local").await.unwrap();
    assert_eq!(initial.added, 1);

    let orig_album_id = CatalogQueryRepository::list_album_summaries(&pool, 50, 0)
        .await
        .unwrap()[0]
        .id
        .clone();
    let orig_track_id = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap()[0]
        .id
        .clone();

    // Edit EVERY tag including removing GENRE and LYRICS, changing artist, album, year, track_number
    write_flac(
        &track_path,
        &[
            "TITLE=Updated Track Title",
            "ARTIST=Fresh Artist",
            "ALBUMARTIST=Fresh Album Artist",
            "ALBUM=Updated Album Title",
            "DATE=2025",
            "TRACKNUMBER=3",
            "ISRC=USLUM2600001",
        ],
        41,
    );

    let ev = pipeline
        .force_rebuild_library(None, Some("rebuild-tag-update".to_string()))
        .await
        .unwrap();
    assert_eq!(ev.state, ScanLifecycleState::Completed);

    // 1. list_album_summaries reflects updated canonical_albums
    let summaries = CatalogQueryRepository::list_album_summaries(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, orig_album_id);
    assert_eq!(summaries[0].title, "Updated Album Title");
    assert_eq!(summaries[0].artist, "Fresh Album Artist");
    assert_eq!(
        summaries[0].album_artist.as_deref(),
        Some("Fresh Album Artist")
    );
    assert_eq!(summaries[0].release_year, Some(2025));

    // 2. get_album_detail reflects updated canonical_albums + track_sources
    let detail = LibraryRepository::get_album_detail(&pool, &orig_album_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.album.title, "Updated Album Title");
    assert_eq!(detail.album.artist_name, "Fresh Album Artist");
    assert_eq!(detail.album.release_year, Some(2025));
    let detail_track = &detail.versions[0].tracks[0];
    assert_eq!(detail_track.id, orig_track_id);
    assert_eq!(detail_track.title, "Updated Track Title");
    assert_eq!(detail_track.artist_name.as_deref(), Some("Fresh Artist"));
    assert_eq!(
        detail_track.album_artist.as_deref(),
        Some("Fresh Album Artist")
    );
    assert_eq!(detail_track.genre, None);
    assert_eq!(detail_track.track_number, 3);
    assert!(!detail_track.has_lyrics);

    // 3. list_present_tracks reflects updated values + cleared genre/lyrics
    let present = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(present.len(), 1);
    assert_eq!(present[0].title, "Updated Track Title");
    assert_eq!(present[0].artist, "Fresh Artist");
    assert_eq!(present[0].album, "Updated Album Title");
    assert_eq!(present[0].release_year, Some(2025));
    assert_eq!(present[0].genre, None);
    assert_eq!(present[0].track_number, 3);
    assert_eq!(present[0].embedded_lyrics, None);

    // 4. canonical_tracks + track_artists updated with NO stale artists left behind
    let ct_id = IngestionRepository::get_canonical_track_id_for_source(&pool, &orig_track_id)
        .await
        .unwrap();
    let ct =
        IngestionRepository::get_canonical_track_with_sources(&pool, ct_id.as_deref().unwrap())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(ct.canonical_album_id, orig_album_id);
    assert_eq!(ct.title, "Updated Track Title");
    assert_eq!(ct.artist_name, "Fresh Artist");
    assert_eq!(ct.album_artist.as_deref(), Some("Fresh Album Artist"));
    assert_eq!(ct.genre, None);
    assert_eq!(ct.track_number, 3);
    assert_eq!(ct.artist_names, vec!["Fresh Artist"]);

    let all_artists = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    let artist_names: Vec<&str> = all_artists.iter().map(|a| a.name.as_str()).collect();
    assert!(!artist_names.contains(&"old artist"));
    assert!(!artist_names.contains(&"old album artist"));
    assert!(artist_names.contains(&"Fresh Artist"));
    assert!(artist_names.contains(&"Fresh Album Artist"));

    watcher.shutdown().await;
}

#[tokio::test]
async fn test_rescan_tags_updates_existing_album_artist_track_canonical_and_lyrics() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("rescan_tags.db"))
        .await
        .unwrap();
    let root = dir.path().join("music");
    let track_path = root.join("RescanAlbum").join("01 - Song.flac");

    write_flac(
        &track_path,
        &[
            "TITLE=Initial Song",
            "ARTIST=Initial Performer",
            "ALBUMARTIST=initial album artist",
            "ALBUM=Initial Album",
            "GENRE=Jazz",
            "DATE=2001",
            "TRACKNUMBER=1",
            "ISRC=USLUM2600002",
            "LYRICS=[00:02.00] Initial lyrics",
        ],
        52,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    let initial = pipeline.scan_root(&root, "local").await.unwrap();
    assert_eq!(initial.added, 1);

    let orig_album_id = CatalogQueryRepository::list_album_summaries(&pool, 50, 0)
        .await
        .unwrap()[0]
        .id
        .clone();
    let orig_track_id = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap()[0]
        .id
        .clone();

    // Update tags in place (including casing update on album artist + removing genre & lyrics)
    write_flac(
        &track_path,
        &[
            "TITLE=Rescanned Song",
            "ARTIST=Rescanned Performer",
            "ALBUMARTIST=Initial Album Artist",
            "ALBUM=Rescanned Album",
            "DATE=2023",
            "TRACKNUMBER=4",
            "ISRC=USLUM2600002",
        ],
        52,
    );

    let rescan_rep = LibrarySyncService::rescan_tags_with_progress(&pool, None, true, None, None)
        .await
        .unwrap();
    assert_eq!(rescan_rep.updated, 1);

    // Verify canonical_albums updated in place
    let summaries = CatalogQueryRepository::list_album_summaries(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].id, orig_album_id);
    assert_eq!(summaries[0].title, "Rescanned Album");
    assert_eq!(summaries[0].artist, "Initial Album Artist");
    assert_eq!(summaries[0].release_year, Some(2023));

    // Verify track_sources + lyrics cleared
    let present = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(present.len(), 1);
    assert_eq!(present[0].id, orig_track_id);
    assert_eq!(present[0].title, "Rescanned Song");
    assert_eq!(present[0].artist, "Rescanned Performer");
    assert_eq!(present[0].album, "Rescanned Album");
    assert_eq!(present[0].genre, None);
    assert_eq!(present[0].track_number, 4);
    assert_eq!(present[0].embedded_lyrics, None);

    // Verify canonical_tracks + track_artists updated and old performer detached & pruned
    let ct_id = IngestionRepository::get_canonical_track_id_for_source(&pool, &orig_track_id)
        .await
        .unwrap();
    let ct =
        IngestionRepository::get_canonical_track_with_sources(&pool, ct_id.as_deref().unwrap())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(ct.title, "Rescanned Song");
    assert_eq!(ct.artist_name, "Rescanned Performer");
    assert_eq!(ct.album_artist.as_deref(), Some("Initial Album Artist"));
    assert_eq!(ct.genre, None);
    assert_eq!(ct.track_number, 4);
    assert_eq!(ct.artist_names, vec!["Rescanned Performer"]);

    let artists = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    let names: Vec<&str> = artists.iter().map(|a| a.name.as_str()).collect();
    assert!(!names.contains(&"Initial Performer"));
    assert!(names.contains(&"Rescanned Performer"));
    assert!(names.contains(&"Initial Album Artist"));
}

#[tokio::test]
async fn test_force_rebuild_rescans_local_tracks_outside_watched_roots() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("union_roots.db"))
        .await
        .unwrap();
    let watched_root = dir.path().join("watched");
    let extra_root = dir.path().join("unwatched_extra");

    let watched_track = watched_root.join("AlbumA").join("01.flac");
    let extra_track = extra_root.join("AlbumB").join("01.flac");

    write_flac(
        &watched_track,
        &[
            "TITLE=Watched Old",
            "ARTIST=Artist A",
            "ALBUM=Album A",
            "TRACKNUMBER=1",
        ],
        61,
    );
    write_flac(
        &extra_track,
        &[
            "TITLE=Extra Old",
            "ARTIST=Artist B",
            "ALBUM=Album B",
            "TRACKNUMBER=1",
        ],
        62,
    );

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    let watcher = StorageWatcherManager::new(pipeline.clone(), 100);
    // Register ONLY watched_root in watched_roots; scan extra_root directly without watching it.
    watcher
        .add_root("local", &watched_root, WatchMode::Manual, 60)
        .await
        .unwrap();
    pipeline.scan_root(&watched_root, "local").await.unwrap();
    pipeline.scan_root(&extra_root, "local").await.unwrap();

    // Modify tags in BOTH folders
    write_flac(
        &watched_track,
        &[
            "TITLE=Watched Fresh",
            "ARTIST=Artist A",
            "ALBUM=Album A",
            "TRACKNUMBER=1",
        ],
        61,
    );
    write_flac(
        &extra_track,
        &[
            "TITLE=Extra Fresh",
            "ARTIST=Artist B New",
            "ALBUM=Album B New",
            "TRACKNUMBER=1",
        ],
        62,
    );

    let ev = pipeline
        .force_rebuild_library(None, Some("rebuild-union-roots".to_string()))
        .await
        .unwrap();
    assert_eq!(ev.state, ScanLifecycleState::Completed);
    assert_eq!(ev.scanned, 2);

    let tracks = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(tracks.len(), 2);
    assert!(tracks.iter().any(|t| t.title == "Watched Fresh"));
    let extra_row = tracks.iter().find(|t| t.title == "Extra Fresh").unwrap();
    assert_eq!(extra_row.artist, "Artist B New");
    assert_eq!(extra_row.album, "Album B New");

    // Verify neither track was left stranded with file_mtime = NULL
    let cache_rows = LibraryRepository::list_track_file_cache_info(&pool, "local")
        .await
        .unwrap();
    assert_eq!(cache_rows.len(), 2);
    assert!(cache_rows.iter().all(|r| r.file_mtime.is_some()));

    watcher.shutdown().await;
}

#[test]
fn test_split_artists_preserves_balanced_parens_and_strips_enclosing() {
    assert_eq!(split_artists("原声BOX(原聲帶)"), vec!["原声BOX(原聲帶)"]);
    assert_eq!(
        split_artists("吉卜力工作室 宫崎骏&久石让 原声BOX(原聲帶)"),
        vec!["吉卜力工作室 宫崎骏&久石让 原声BOX(原聲帶)"]
    );
    assert_eq!(
        split_artists("(Pharrell Williams)"),
        vec!["Pharrell Williams"]
    );
    assert_eq!(split_artists("[Nile Rodgers]"), vec!["Nile Rodgers"]);
    assert_eq!(
        split_artists("Daft Punk (feat. Pharrell Williams)"),
        vec!["Daft Punk", "Pharrell Williams"]
    );
    assert_eq!(split_artists("(A) & (B)"), vec!["(A) & (B)"]);
}
