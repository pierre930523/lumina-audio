use core_db::repository::ingestion::IngestionRepository;
use core_db::repository::library::{ArtworkCacheEntry, LibraryRepository};
use core_db::repository::profile::ProfileRepository;
use core_db::{SidecarPlaylistEntry, open_test_database};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, MetadataLayer, Profile, ProviderKind,
    SkipReason, TrackSource,
};

#[tokio::test]
async fn test_force_rebuild_primitives_preserve_user_data_and_remap_album_bindings() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap();

    let prof = ProfileRepository::create_profile(
        &pool,
        &Profile::new("Audiophile", "#007AFF", true).unwrap(),
    )
    .await
    .unwrap();
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Pink Floyd", None, None, None)
            .await
            .unwrap();

    // Old album (local-only) with stale enrichment + 2 tracks (t1 present, t2 will go missing with play_history)
    let mut old_alb = CanonicalAlbum::new("The Wall", "Pink Floyd").unwrap();
    old_alb.id = "alb-old-wall".into();
    old_alb.musicbrainz_release_group_id = Some("mb-stale-bad-link".into());
    let old_ver = AlbumVersion::new(
        &old_alb.id,
        ProviderKind::Local,
        "D:/Wall::old",
        fmt.clone(),
    )
    .unwrap();
    old_alb.add_version(old_ver.clone());
    LibraryRepository::insert_canonical_album(&pool, &old_alb, Some(&artist.id))
        .await
        .unwrap();

    let t1 = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &TrackSource::new(
            &old_ver.id,
            ProviderKind::Local,
            "D:/Wall/01.flac",
            "In the Flesh?",
            1,
            1,
            199_000,
            fmt.clone(),
        )
        .unwrap(),
        None,
        Some(1700),
        Some(50_000),
        Some("hash1"),
    )
    .await
    .unwrap();

    let t2_missing = LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &TrackSource::new(
            &old_ver.id,
            ProviderKind::Local,
            "D:/Wall/02_deleted.flac",
            "Deleted Played Track",
            1,
            2,
            180_000,
            fmt.clone(),
        )
        .unwrap(),
        None,
        Some(1700),
        Some(40_000),
        Some("hash2"),
    )
    .await
    .unwrap();

    // User data: play_history on both t1 and t2_missing, favorites on track + album,
    // user_edit + cloud_enrichment metadata overrides, artwork override, artwork cache,
    // skipped file (non-dismissed + dismissed), and sidecar playlist.
    LibraryRepository::record_play(&pool, &prof.id, &t1.id, 199_000)
        .await
        .unwrap();
    LibraryRepository::record_play(&pool, &prof.id, &t2_missing.id, 180_000)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "track", &t1.id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &old_alb.id)
        .await
        .unwrap();
    IngestionRepository::set_metadata_override(
        &pool,
        "album",
        &old_alb.id,
        "title",
        "\"The Wall (My Vinyl Rip)\"",
        MetadataLayer::UserEdit,
    )
    .await
    .unwrap();
    IngestionRepository::set_metadata_override(
        &pool,
        "track",
        &t1.id,
        "genre",
        "\"Progressive Rock\"",
        MetadataLayer::CloudEnrichment,
    )
    .await
    .unwrap();
    LibraryRepository::set_artwork_override(&pool, "album", &old_alb.id, "D:/custom_wall.jpg")
        .await
        .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "wall:512".into(),
            track_id: Some(t1.id.clone()),
            album_id: Some(old_alb.id.clone()),
            source_kind: "embedded".into(),
            mime_type: Some("image/jpeg".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/wall_512.jpg".into(),
            source_mtime: Some(1700),
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    IngestionRepository::record_skipped_file(
        &pool,
        "local",
        "D:/Wall/corrupt.flac",
        SkipReason::CorruptHeader,
        "bad header",
        Some(12),
        Some(1700),
    )
    .await
    .unwrap();
    let dismissed_skip = IngestionRepository::record_skipped_file(
        &pool,
        "local",
        "D:/Wall/ignored.cue",
        SkipReason::UnsplitCueOrIso,
        "cue",
        Some(12),
        Some(1700),
    )
    .await
    .unwrap();
    IngestionRepository::dismiss_skipped_file(&pool, &dismissed_skip.id)
        .await
        .unwrap();
    IngestionRepository::upsert_sidecar_playlist(
        &pool,
        "local",
        "D:/Wall/favs.m3u8",
        "Wall Favs",
        &[SidecarPlaylistEntry {
            raw_entry: "01.flac".into(),
            resolved_track_source_id: None,
        }],
    )
    .await
    .unwrap();

    // 1. Snapshot user album bindings before rebuild
    let snapshot = LibraryRepository::snapshot_album_user_bindings(&pool)
        .await
        .unwrap();
    assert!(!snapshot.is_empty());
    assert_eq!(snapshot.album_tracks[&old_alb.id].len(), 2);

    // 2. Prepare force rebuild
    let prep = LibraryRepository::prepare_force_rebuild(&pool)
        .await
        .unwrap();
    assert_eq!(prep.tracks_cache_reset, 2);
    assert_eq!(prep.cloud_overrides_cleared, 1);
    assert_eq!(prep.artwork_cache_cleared, 1);
    assert_eq!(prep.skipped_files_cleared, 1); // dismissed cue kept, active corrupt cleared
    assert_eq!(prep.albums_enrichment_cleared, 1);
    assert_eq!(
        prep.invalidated_artwork_paths,
        vec!["C:/cache/wall_512.jpg"]
    );

    let t1_cache = LibraryRepository::get_track_file_cache_info(&pool, "local", "D:/Wall/01.flac")
        .await
        .unwrap()
        .unwrap();
    assert!(t1_cache.file_mtime.is_none());
    assert!(t1_cache.file_size.is_none());
    assert!(
        IngestionRepository::get_overrides_for_entity(&pool, "track", &t1.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        IngestionRepository::get_overrides_for_entity(&pool, "album", &old_alb.id)
            .await
            .unwrap()
            .len(),
        1
    );
    let old_mb: (Option<String>,) =
        sqlx::query_as("SELECT musicbrainz_release_group_id FROM canonical_albums WHERE id = ?")
            .bind(&old_alb.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(old_mb.0.is_none());

    // 3. Simulate re-scan moving t1 into a newly grouped canonical album and marking t2_missing as missing
    let mut new_alb = CanonicalAlbum::new("The Wall", "Pink Floyd").unwrap();
    new_alb.id = "alb-new-wall".into();
    let new_ver = AlbumVersion::new(
        &new_alb.id,
        ProviderKind::Local,
        "D:/Wall::new",
        fmt.clone(),
    )
    .unwrap();
    new_alb.add_version(new_ver.clone());
    LibraryRepository::insert_canonical_album(&pool, &new_alb, Some(&artist.id))
        .await
        .unwrap();

    let mut t1_re = t1.clone();
    t1_re.version_id = new_ver.id.clone();
    LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &t1_re,
        None,
        Some(1700),
        Some(50_000),
        Some("hash1-new"),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE track_sources SET file_status = 'missing' WHERE id = ?")
        .bind(&t2_missing.id)
        .execute(&pool)
        .await
        .unwrap();

    // 4. Finalize force rebuild
    let fin = LibraryRepository::finalize_force_rebuild(&pool, &snapshot)
        .await
        .unwrap();
    assert_eq!(fin.favorites_remapped, 1);
    assert_eq!(fin.metadata_overrides_remapped, 1);
    assert_eq!(fin.artwork_overrides_remapped, 1);
    assert_eq!(fin.playlist_items_resolved, 1);
    assert_eq!(fin.play_history_tombstones_kept, 1);

    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "album", &new_alb.id)
            .await
            .unwrap()
    );
    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "track", &t1.id)
            .await
            .unwrap()
    );
    let new_album_detail = LibraryRepository::get_album_detail(&pool, &new_alb.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new_album_detail.album.title, "The Wall (My Vinyl Rip)");
    let art_ov = LibraryRepository::get_artwork_override(&pool, "album", &new_alb.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(art_ov.image_path, "D:/custom_wall.jpg");
    let history = LibraryRepository::get_recent_history(&pool, &prof.id, 10)
        .await
        .unwrap();
    assert_eq!(history.len(), 2);

    assert!(
        LibraryRepository::get_album_detail(&pool, &old_alb.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        LibraryRepository::list_canonical_albums(&pool, 50, 0)
            .await
            .unwrap()
            .len(),
        1
    );
    let resolved_pi: (Option<String>,) =
        sqlx::query_as("SELECT resolved_track_source_id FROM playlist_items LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(resolved_pi.0.as_deref(), Some(t1.id.as_str()));
}
