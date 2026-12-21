use std::fs;
use std::path::Path;

use core_db::{
    CatalogQueryRepository, IngestionRepository, LibraryRepository, ProfileRepository,
    SidecarPlaylistEntry, open_database,
};
use core_providers::{IngestionConfig, IngestionPipeline, StorageWatcherManager};
use core_types::{
    AlbumVersion, AudioFormat, CanonicalAlbum, MetadataLayer, Profile, ProviderKind,
    ScanLifecycleState, WatchMode,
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
async fn test_force_rebuild_library_fixes_tags_and_orphans_while_preserving_user_data() {
    let dir = tempdir().unwrap();
    let pool = open_database(&dir.path().join("rebuild.db")).await.unwrap();
    let root = dir.path().join("library");

    let track1_path = root.join("AlbumOne").join("01 - Dawn.flac");
    let track2_path = root.join("AlbumOne").join("02 - Dusk.flac");
    let corrupt_path = root.join("BrokenAlbum").join("01 - Corrupt.flac");
    write_flac(
        &track1_path,
        &[
            "TITLE=Old Dawn",
            "ARTIST=Old Artist",
            "ALBUM=Old Album",
            "TRACKNUMBER=1",
        ],
        31,
    );
    write_flac(
        &track2_path,
        &[
            "TITLE=Old Dusk",
            "ARTIST=Old Artist",
            "ALBUM=Old Album",
            "TRACKNUMBER=2",
        ],
        32,
    );
    fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
    fs::write(&corrupt_path, b"not a valid flac stream").unwrap();

    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    let watcher = StorageWatcherManager::new(pipeline.clone(), 100);
    watcher
        .add_root("local", &root, WatchMode::Manual, 60)
        .await
        .unwrap();

    let initial = pipeline.scan_root(&root, "local").await.unwrap();
    assert_eq!(initial.added, 2);
    assert_eq!(initial.skipped, 1);

    let old_album_id = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap()[0]
        .id
        .clone();
    let tracks_before = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    let orig_t1_id = tracks_before
        .iter()
        .find(|t| t.title == "Old Dawn")
        .unwrap()
        .id
        .clone();
    let orig_t2_id = tracks_before
        .iter()
        .find(|t| t.title == "Old Dusk")
        .unwrap()
        .id
        .clone();

    let prof = ProfileRepository::create_profile(&pool, &Profile::default_profile())
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "track", &orig_t1_id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &old_album_id)
        .await
        .unwrap();
    LibraryRepository::record_play(&pool, &prof.id, &orig_t1_id, 120_000)
        .await
        .unwrap();
    IngestionRepository::upsert_sidecar_playlist(
        &pool,
        "local",
        &root.join("favs.m3u").to_string_lossy(),
        "Favorites",
        &[SidecarPlaylistEntry {
            raw_entry: track1_path.to_string_lossy().to_string(),
            resolved_track_source_id: Some(orig_t1_id.clone()),
        }],
    )
    .await
    .unwrap();
    IngestionRepository::set_metadata_override(
        &pool,
        "album",
        &old_album_id,
        "title",
        "\"My Custom User Title\"",
        MetadataLayer::UserEdit,
    )
    .await
    .unwrap();
    IngestionRepository::set_metadata_override(
        &pool,
        "album",
        &old_album_id,
        "editorial_bio",
        "\"Wrong Cloud Bio\"",
        MetadataLayer::CloudEnrichment,
    )
    .await
    .unwrap();

    let mut ghost = CanonicalAlbum::new("Ghost Empty Album", "Ghost Artist").unwrap();
    ghost.add_version(
        AlbumVersion::new(
            &ghost.id,
            ProviderKind::Local,
            "/ghost/empty",
            AudioFormat::cd_quality(),
        )
        .unwrap(),
    );
    let ghost_art =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Ghost Artist", None, None, None)
            .await
            .unwrap();
    LibraryRepository::insert_canonical_album(&pool, &ghost, Some(&ghost_art.id))
        .await
        .unwrap();

    write_flac(
        &track1_path,
        &[
            "TITLE=Fixed Dawn",
            "ARTIST=Fixed Artist",
            "ALBUM=Fixed Album",
            "TRACKNUMBER=1",
        ],
        31,
    );
    write_flac(
        &track2_path,
        &[
            "TITLE=Fixed Dusk",
            "ARTIST=Fixed Artist",
            "ALBUM=Fixed Album",
            "TRACKNUMBER=2",
        ],
        32,
    );
    fs::remove_file(&corrupt_path).unwrap();

    let mut progress_rx = pipeline.subscribe_progress();
    let rebuild_ev = pipeline
        .force_rebuild_library(None, Some("rebuild-test-1".to_string()))
        .await
        .unwrap();
    assert_eq!(rebuild_ev.state, ScanLifecycleState::Completed);
    assert_eq!(rebuild_ev.scanned, 2);
    assert_eq!(rebuild_ev.unchanged, 0);
    assert_eq!(rebuild_ev.skipped, 0);

    let mut saw_completed = false;
    while let Ok(ev) = progress_rx.try_recv() {
        if ev.scan_id == "rebuild-test-1" && ev.state == ScanLifecycleState::Completed {
            saw_completed = true;
        }
    }
    assert!(saw_completed);

    let tracks_after = CatalogQueryRepository::list_present_tracks(&pool, 50)
        .await
        .unwrap();
    assert_eq!(tracks_after.len(), 2);
    assert_eq!(
        tracks_after
            .iter()
            .find(|t| t.id == orig_t1_id)
            .unwrap()
            .title,
        "Fixed Dawn"
    );
    assert_eq!(
        tracks_after
            .iter()
            .find(|t| t.id == orig_t2_id)
            .unwrap()
            .title,
        "Fixed Dusk"
    );

    let albums_after = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(albums_after.len(), 1);
    let new_album_id = albums_after[0].id.clone();
    assert_eq!(albums_after[0].artist_name, "Fixed Artist");
    assert_eq!(albums_after[0].title, "My Custom User Title");

    let artists_after = LibraryRepository::list_artists(&pool, 50, 0).await.unwrap();
    assert_eq!(artists_after.len(), 1);
    assert_eq!(artists_after[0].name, "Fixed Artist");

    let overrides = IngestionRepository::get_overrides_for_entity(&pool, "album", &new_album_id)
        .await
        .unwrap();
    assert!(
        overrides
            .iter()
            .any(|o| o.field_name == "title" && o.source_layer == MetadataLayer::UserEdit)
    );
    assert!(
        !overrides
            .iter()
            .any(|o| o.source_layer == MetadataLayer::CloudEnrichment)
    );

    let favs = LibraryRepository::list_favorites_for_profile(&pool, &prof.id, None)
        .await
        .unwrap();
    assert!(
        favs.iter()
            .any(|f| f.item_type == "track" && f.item_id == orig_t1_id)
    );
    assert!(
        favs.iter()
            .any(|f| f.item_type == "album" && f.item_id == new_album_id)
    );

    let history = LibraryRepository::get_recent_history(&pool, &prof.id, 10)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].track_source_id, orig_t1_id);

    let playlists = IngestionRepository::list_sidecar_playlists(&pool)
        .await
        .unwrap();
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].name, "Favorites");
    assert_eq!(playlists[0].track_count, 1);

    assert!(
        IngestionRepository::list_skipped_files(&pool, false)
            .await
            .unwrap()
            .is_empty()
    );
    watcher.shutdown().await;
}
