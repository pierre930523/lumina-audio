use core_db::{LibraryRepository, open_test_database};
use core_types::{AudioFormat, CanonicalAlbum, ProviderKind, TrackSource};
use std::collections::HashSet;

#[tokio::test]
async fn test_prune_missing_local_tracks_extended_unc_scope_normalization() {
    let pool = open_test_database().await.unwrap();
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "UNC Artist", None, None, None)
            .await
            .unwrap();
    let album = CanonicalAlbum::new("UNC Album", &artist.name).unwrap();
    LibraryRepository::insert_canonical_album(&pool, &album, Some(&artist.id))
        .await
        .unwrap();
    let ver = core_types::AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "unc-ver",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &ver)
        .await
        .unwrap();

    let track = TrackSource::new(
        &ver.id,
        ProviderKind::Local,
        r"\\?\UNC\nas\music\01.flac",
        "UNC Track",
        1,
        1,
        180_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &track)
        .await
        .unwrap();

    // Existing set uses standard UNC path; should match \\?\UNC\nas\music\01.flac without pruning.
    let mut existing = HashSet::new();
    existing.insert(r"\\nas\music\01.flac".to_string());
    let keep_report =
        LibraryRepository::prune_missing_local_tracks(&pool, Some(r"\\nas\music"), &existing)
            .await
            .unwrap();
    assert_eq!(keep_report.tracks_pruned, 0);

    // Empty existing set under standard UNC scope should match and prune the extended UNC track.
    let empty = HashSet::new();
    let prune_report =
        LibraryRepository::prune_missing_local_tracks(&pool, Some(r"\\nas\music"), &empty)
            .await
            .unwrap();
    assert_eq!(prune_report.tracks_pruned, 1);
}
