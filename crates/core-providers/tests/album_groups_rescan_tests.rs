use std::fs;
use std::path::Path;

use core_db::{CatalogQueryRepository, LibraryRepository, open_test_database};
use core_providers::{IngestionPipeline, LibrarySyncService};
use core_types::{
    DiscMappingEntry, MergeAlbumVersionsRequest, SplitAlbumVersionRequest, SplitTargetMode,
    SplitTrackGroup,
};
use tempfile::tempdir;

fn write_synthetic_flac(
    path: &Path,
    sample_rate: u32,
    bit_depth: u8,
    comments: &[(&str, &str)],
    audio_payload: &[u8],
) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // STREAMINFO block (not last)
    let mut streaminfo = [0u8; 34];
    streaminfo[0..2].copy_from_slice(&4096u16.to_be_bytes());
    streaminfo[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let total_samples: u64 = u64::from(sample_rate) * 180;
    let bps_minus_1 = u64::from(bit_depth.saturating_sub(1)) & 0x1F;
    let packed: u64 = (u64::from(sample_rate) << 44)
        | (1u64 << 41) // 2 channels (channels - 1 = 1)
        | (bps_minus_1 << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    out.push(0x00);
    out.extend_from_slice(&(34u32.to_be_bytes())[1..4]);
    out.extend_from_slice(&streaminfo);

    // VORBIS_COMMENT block (last)
    let mut vc = Vec::new();
    let vendor = b"LuminaStep2Test";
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

/// Scenario (a): Merge multi-disc folders (`Album_Disc1/`, `Album_Disc2/`) -> re-run full local
/// scan (and forced tag rescan) -> tracks remain in target version with Disc 1 & Disc 2 preserved,
/// and 0 empty versions / 0 empty albums exist.
#[tokio::test]
async fn test_step2_merge_multidisc_survives_rescan_with_zero_orphans() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    // Intentionally distinct album titles so initial scan creates 2 separate albums/versions
    write_synthetic_flac(
        &root.join("Album_Disc1/01.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Opening Overture"),
            ("ARTIST", "The Ensemble"),
            ("ALBUMARTIST", "The Ensemble"),
            ("ALBUM", "Symphony Box Vol 1"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"disc1-track1-audio-bytes-aaaa",
    );
    write_synthetic_flac(
        &root.join("Album_Disc1/02.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Second Movement"),
            ("ARTIST", "The Ensemble"),
            ("ALBUMARTIST", "The Ensemble"),
            ("ALBUM", "Symphony Box Vol 1"),
            ("TRACKNUMBER", "2"),
            ("DISCNUMBER", "1"),
        ],
        b"disc1-track2-audio-bytes-bbbb",
    );
    write_synthetic_flac(
        &root.join("Album_Disc2/01.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Encore Act"),
            ("ARTIST", "The Ensemble"),
            ("ALBUMARTIST", "The Ensemble"),
            ("ALBUM", "Symphony Box Vol 2"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"disc2-track1-audio-bytes-cccc",
    );

    let pool = open_test_database().await.unwrap();
    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(root, "local").await.unwrap();

    let albums_before = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(albums_before.len(), 2);

    let v1 = albums_before
        .iter()
        .find(|a| a.title.contains("Vol 1"))
        .unwrap()
        .versions[0]
        .id
        .clone();
    let v2 = albums_before
        .iter()
        .find(|a| a.title.contains("Vol 2"))
        .unwrap()
        .versions[0]
        .id
        .clone();

    let merge_res = LibraryRepository::merge_album_versions(
        &pool,
        &MergeAlbumVersionsRequest {
            target_version_id: v1.clone(),
            source_version_ids: vec![v2.clone()],
            new_edition_label: Some("2CD Complete".to_string()),
            disc_mapping: vec![
                DiscMappingEntry {
                    version_id: v1.clone(),
                    disc_start: 1,
                },
                DiscMappingEntry {
                    version_id: v2.clone(),
                    disc_start: 2,
                },
            ],
        },
    )
    .await
    .unwrap();
    assert_eq!(merge_res.moved_tracks, 1);
    assert_eq!(merge_res.pruned_versions, 1);
    assert_eq!(merge_res.pruned_albums, 1);

    // Force-invalidate mtime cache and re-run BOTH scan_root AND rescan_tags(force=true)
    CatalogQueryRepository::invalidate_local_dir_mtime_cache(&pool, &root.to_string_lossy())
        .await
        .unwrap();
    pipeline.scan_root(root, "local").await.unwrap();
    LibrarySyncService::rescan_tags(&pool, Some(&root.to_string_lossy()), true)
        .await
        .unwrap();

    let albums_after = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(
        albums_after.len(),
        1,
        "rescan must not recreate phantom album for merged Disc 2"
    );
    assert_eq!(
        albums_after[0].versions.len(),
        1,
        "rescan must not recreate phantom version for merged Disc 2"
    );
    assert_eq!(albums_after[0].versions[0].id, v1);

    let detail = LibraryRepository::get_album_detail(&pool, &albums_after[0].id)
        .await
        .unwrap()
        .unwrap();
    let tracks = &detail.versions[0].tracks;
    assert_eq!(tracks.len(), 3);
    let disc_numbers: Vec<u16> = tracks.iter().map(|t| t.disc_number).collect();
    assert_eq!(disc_numbers, vec![1, 1, 2]);

    let preview = LibraryRepository::preview_library_cleanup_db(&pool, &[], 0, 0, vec![], vec![])
        .await
        .unwrap();
    assert_eq!(preview.empty_album_versions_count, 0);
    assert_eq!(preview.empty_albums_count, 0);
}

/// Scenario (b): Lock 16-bit FLAC as primary -> scan new 24/192 FLAC folder for same album ->
/// both versions exist in group, primary remains locked 16-bit; `reset_primary_version` switches
/// primary to 24/192.
#[tokio::test]
async fn test_step2_locked_primary_preserved_on_new_hires_scan_then_reset() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    write_synthetic_flac(
        &root.join("CD_16_44/01.flac"),
        44_100,
        16,
        &[
            ("TITLE", "So What"),
            ("ARTIST", "Miles Davis"),
            ("ALBUMARTIST", "Miles Davis"),
            ("ALBUM", "Kind of Blue"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"cd-16-44-so-what-payload",
    );

    let pool = open_test_database().await.unwrap();
    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(root, "local").await.unwrap();

    let albums = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(albums.len(), 1);
    let group_id = albums[0].id.clone();
    let cd_version_id = albums[0].versions[0].id.clone();

    // Lock 16-bit CD version as primary
    let lock_res = LibraryRepository::set_primary_version(&pool, &group_id, &cd_version_id)
        .await
        .unwrap();
    assert_eq!(
        lock_res.primary_version_id.as_deref(),
        Some(cd_version_id.as_str())
    );

    // Add a new 24-bit/192kHz folder for the same album and rescan
    write_synthetic_flac(
        &root.join("HiRes_24_192/01.flac"),
        192_000,
        24,
        &[
            ("TITLE", "So What"),
            ("ARTIST", "Miles Davis"),
            ("ALBUMARTIST", "Miles Davis"),
            ("ALBUM", "Kind of Blue"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"hires-24-192-so-what-payload-different",
    );

    pipeline.scan_root(root, "local").await.unwrap();

    let detail = LibraryRepository::get_album_detail(&pool, &group_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.versions.len(),
        2,
        "both CD and Hi-Res versions should live in the same album group"
    );
    assert_eq!(
        detail.primary_version_id.as_deref(),
        Some(cd_version_id.as_str()),
        "locked 16-bit version must remain primary after scanning 24/192"
    );
    assert!(detail.is_primary_locked);

    let hires_version_id = detail
        .versions
        .iter()
        .find(|v| v.version.format.sample_rate_hz == 192_000)
        .expect("Hi-Res 192kHz version should exist")
        .version
        .id
        .clone();

    // Reset primary lock -> 24/192 should automatically become primary
    let reset_res = LibraryRepository::reset_primary_version(&pool, &group_id)
        .await
        .unwrap();
    assert_eq!(
        reset_res.primary_version_id.as_deref(),
        Some(hires_version_id.as_str()),
        "reset_primary_version should promote 24/192 FLAC to primary"
    );

    let detail_after = LibraryRepository::get_album_detail(&pool, &group_id)
        .await
        .unwrap()
        .unwrap();
    assert!(!detail_after.is_primary_locked);
    assert_eq!(
        detail_after.primary_version_id.as_deref(),
        Some(hires_version_id.as_str())
    );
}

/// Scenario (c): Ungroup or Split into `NewGroup` -> re-scan + `deduplicate_library` ->
/// albums do NOT re-merge, and 0 empty versions / 0 empty albums exist.
#[tokio::test]
async fn test_step2_ungroup_and_split_new_group_never_remerge_on_rescan_or_dedup() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    // Part 1: Two folders of the same album -> auto-grouped into 1 group with 2 versions -> ungroup
    write_synthetic_flac(
        &root.join("EditionA/01.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Track One"),
            ("ARTIST", "Artist Alpha"),
            ("ALBUMARTIST", "Artist Alpha"),
            ("ALBUM", "Shared Title"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"edition-a-track1-audio",
    );
    write_synthetic_flac(
        &root.join("EditionB/01.flac"),
        96_000,
        24,
        &[
            ("TITLE", "Track One"),
            ("ARTIST", "Artist Alpha"),
            ("ALBUMARTIST", "Artist Alpha"),
            ("ALBUM", "Shared Title"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"edition-b-track1-audio",
    );

    // Part 2: One folder with 2 tracks -> split Track 2 into NewGroup
    write_synthetic_flac(
        &root.join("SplitFolder/01.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Main Cut"),
            ("ARTIST", "Artist Beta"),
            ("ALBUMARTIST", "Artist Beta"),
            ("ALBUM", "Split Candidate"),
            ("TRACKNUMBER", "1"),
            ("DISCNUMBER", "1"),
        ],
        b"split-folder-track1-audio",
    );
    write_synthetic_flac(
        &root.join("SplitFolder/02.flac"),
        44_100,
        16,
        &[
            ("TITLE", "Bonus Cut"),
            ("ARTIST", "Artist Beta"),
            ("ALBUMARTIST", "Artist Beta"),
            ("ALBUM", "Split Candidate"),
            ("TRACKNUMBER", "2"),
            ("DISCNUMBER", "1"),
        ],
        b"split-folder-track2-audio",
    );

    let pool = open_test_database().await.unwrap();
    let pipeline = IngestionPipeline::with_defaults(pool.clone());
    pipeline.scan_root(root, "local").await.unwrap();

    let albums = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(albums.len(), 2);

    // Ungroup EditionB out of Shared Title
    let shared_alb = albums.iter().find(|a| a.title == "Shared Title").unwrap();
    assert_eq!(shared_alb.versions.len(), 2);
    let ver_to_ungroup = shared_alb.versions[1].id.clone();
    LibraryRepository::ungroup_version(&pool, &ver_to_ungroup)
        .await
        .unwrap();

    // Split Bonus Cut out of Split Candidate into NewGroup
    let split_alb = albums
        .iter()
        .find(|a| a.title == "Split Candidate")
        .unwrap();
    let split_detail = LibraryRepository::get_album_detail(&pool, &split_alb.id)
        .await
        .unwrap()
        .unwrap();
    let bonus_track_id = split_detail.versions[0]
        .tracks
        .iter()
        .find(|t| t.title == "Bonus Cut")
        .unwrap()
        .id
        .clone();
    LibraryRepository::split_album_version(
        &pool,
        &SplitAlbumVersionRequest {
            version_id: split_detail.versions[0].version.id.clone(),
            track_groups: vec![SplitTrackGroup {
                track_ids: vec![bonus_track_id],
                title: Some("Split Candidate (Bonus EP)".to_string()),
                edition_label: Some("Bonus".to_string()),
            }],
            target_mode: SplitTargetMode::NewGroup,
        },
    )
    .await
    .unwrap();

    // Should now have 4 distinct album groups (2 from Shared Title, 2 from Split Candidate)
    assert_eq!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .len(),
        4
    );

    // Invalidate mtime, run full scan_root, forced rescan_tags, AND deduplicate_library
    CatalogQueryRepository::invalidate_local_dir_mtime_cache(&pool, &root.to_string_lossy())
        .await
        .unwrap();
    pipeline.scan_root(root, "local").await.unwrap();
    LibrarySyncService::rescan_tags(&pool, Some(&root.to_string_lossy()), true)
        .await
        .unwrap();
    let merged = LibrarySyncService::deduplicate_library(&pool)
        .await
        .unwrap();
    assert_eq!(
        merged, 0,
        "deduplicate_library must not merge locked groups"
    );

    let albums_after = LibraryRepository::list_canonical_albums(&pool, 50, 0)
        .await
        .unwrap();
    assert_eq!(
        albums_after.len(),
        4,
        "ungrouped and split-new-group albums must remain 4 distinct groups after rescan + dedup"
    );

    let preview = LibraryRepository::preview_library_cleanup_db(&pool, &[], 0, 0, vec![], vec![])
        .await
        .unwrap();
    assert_eq!(preview.empty_album_versions_count, 0);
    assert_eq!(preview.empty_albums_count, 0);
}
