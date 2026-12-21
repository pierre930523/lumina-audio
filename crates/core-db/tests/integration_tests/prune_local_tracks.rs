use core_db::open_test_database;
use core_db::repository::library::{ArtworkCacheEntry, LibraryRepository};
use core_db::repository::profile::ProfileRepository;
use core_db::search::rebuild_search_index;
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, Profile, ProviderKind, TrackSource};
use std::collections::HashSet;

#[tokio::test]
async fn test_prune_missing_local_tracks_scoped_boundary_and_cascade() {
    let pool = open_test_database().await.unwrap();
    let prof = ProfileRepository::create_profile(
        &pool,
        &Profile::new("Prune User", "#445566", true).unwrap(),
    )
    .await
    .unwrap();
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Prune Artist", None, None, None)
            .await
            .unwrap();

    // Album A under D:/Music/A (missing from disk)
    let mut alb_a = CanonicalAlbum::new("Album A", "Prune Artist").unwrap();
    alb_a.id = "alb-a".into();
    let ver_a = AlbumVersion::new(
        &alb_a.id,
        ProviderKind::Local,
        "D:/Music/A",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_a.add_version(ver_a.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb_a, Some(&artist.id))
        .await
        .unwrap();
    let trk_a = TrackSource::new(
        &ver_a.id,
        ProviderKind::Local,
        "D:/Music/A/01.flac",
        "Song A",
        1,
        1,
        150_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk_a)
        .await
        .unwrap();

    // Album A2 under D:/Music/A2 (prefix trap! must NOT be touched when scoping to D:/Music/A)
    let mut alb_a2 = CanonicalAlbum::new("Album A2", "Prune Artist").unwrap();
    alb_a2.id = "alb-a2".into();
    let ver_a2 = AlbumVersion::new(
        &alb_a2.id,
        ProviderKind::Local,
        "D:/Music/A2",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_a2.add_version(ver_a2.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb_a2, Some(&artist.id))
        .await
        .unwrap();
    let trk_a2 = TrackSource::new(
        &ver_a2.id,
        ProviderKind::Local,
        "D:/Music/A2/01.flac",
        "Song A2",
        1,
        1,
        160_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk_a2)
        .await
        .unwrap();

    // Unrelated pre-existing trackless version on Album A2 (must NOT be deleted)
    let trackless_ver = AlbumVersion::new(
        &alb_a2.id,
        ProviderKind::Qobuz,
        "q-trackless",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(&pool, &trackless_ver)
        .await
        .unwrap();

    // Album B under D:/Music/B (kept)
    let mut alb_b = CanonicalAlbum::new("Album B", "Prune Artist").unwrap();
    alb_b.id = "alb-b".into();
    let ver_b = AlbumVersion::new(
        &alb_b.id,
        ProviderKind::Local,
        "D:/Music/B",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb_b.add_version(ver_b.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb_b, Some(&artist.id))
        .await
        .unwrap();
    let trk_b = TrackSource::new(
        &ver_b.id,
        ProviderKind::Local,
        "D:/Music/B/02.flac",
        "Song B",
        1,
        1,
        170_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk_b)
        .await
        .unwrap();

    // Attach play_history, credits, favorites, artwork_cache, artwork_overrides, search_fts to Album A
    LibraryRepository::record_play(&pool, &prof.id, &trk_a.id, 60_000)
        .await
        .unwrap();
    LibraryRepository::insert_album_credit(&pool, &alb_a.id, &artist.id, "Performer")
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "track", &trk_a.id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &alb_a.id)
        .await
        .unwrap();
    LibraryRepository::set_artwork_override(&pool, "track", &trk_a.id, "D:/cover_t.jpg")
        .await
        .unwrap();
    LibraryRepository::set_artwork_override(&pool, "album", &alb_a.id, "D:/cover_a.jpg")
        .await
        .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "trk:a:512".into(),
            track_id: Some(trk_a.id.clone()),
            album_id: None,
            source_kind: "embedded".into(),
            mime_type: Some("image/jpeg".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/trk_a_512.jpg".into(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "alb:a:512".into(),
            track_id: None,
            album_id: Some(alb_a.id.clone()),
            source_kind: "cover".into(),
            mime_type: Some("image/png".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/alb_a_512.png".into(),
            source_mtime: Some(100),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    rebuild_search_index(&pool).await.unwrap();

    // Scoped prune on D:\Music\A (mixed slashes & case) with empty existing_paths
    let report =
        LibraryRepository::prune_missing_local_tracks(&pool, Some(r"d:\music\a\"), &HashSet::new())
            .await
            .unwrap();
    assert_eq!(report.tracks_pruned, 1);
    assert_eq!(report.versions_pruned, 1);
    assert_eq!(report.albums_pruned, 1);
    assert_eq!(report.invalidated_artwork_paths.len(), 2);
    assert!(
        report
            .invalidated_artwork_paths
            .contains(&"C:/cache/trk_a_512.jpg".to_string())
    );
    assert!(
        report
            .invalidated_artwork_paths
            .contains(&"C:/cache/alb_a_512.png".to_string())
    );

    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &trk_a.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_a.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_artwork_override(&pool, "track", &trk_a.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb_a.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !LibraryRepository::is_favorite(&pool, &prof.id, "album", &alb_a.id)
            .await
            .unwrap()
    );
    assert!(
        LibraryRepository::get_recent_history(&pool, &prof.id, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Album A2 (prefix boundary) + trackless Qobuz version + Album B remain intact in DB,
    // while list_versions_for_album defensively returns only versions with present tracks.
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &trk_a2.id)
            .await
            .unwrap()
            .is_some()
    );
    let raw_ver_count_before: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM album_versions WHERE canonical_album_id = ?")
            .bind(&alb_a2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(raw_ver_count_before.0, 2);
    assert_eq!(
        LibraryRepository::list_versions_for_album(&pool, &alb_a2.id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &trk_b.id)
            .await
            .unwrap()
            .is_some()
    );

    // Unscoped prune keeping only d:/music/b/02.flac (case-insensitive) prunes trk_a2, keeps trk_b and trackless_ver
    let mut keep = HashSet::new();
    keep.insert("d:\\music\\b\\02.flac".to_string());
    let report_2 = LibraryRepository::prune_missing_local_tracks(&pool, None, &keep)
        .await
        .unwrap();
    assert_eq!(report_2.tracks_pruned, 1);
    assert_eq!(report_2.versions_pruned, 1); // ver_a2 pruned; trackless_ver preserved!
    assert_eq!(report_2.albums_pruned, 0); // alb_a2 still has trackless_ver
    let raw_ver_count_after: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM album_versions WHERE canonical_album_id = ?")
            .bind(&alb_a2.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(raw_ver_count_after.0, 1);
    assert!(
        LibraryRepository::list_versions_for_album(&pool, &alb_a2.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &trk_b.id)
            .await
            .unwrap()
            .is_some()
    );
}
