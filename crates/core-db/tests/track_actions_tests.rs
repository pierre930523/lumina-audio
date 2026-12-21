use core_db::{
    BulkEditRepository, CatalogQueryRepository, FolderRepository, ImmediateTx, LibraryRepository,
    open_test_database, search_library,
};
use core_types::{
    AlbumMetadataLayer, AlbumVersion, AudioFormat, BulkEditEntityType, BulkEditPatch,
    CanonicalAlbum, FieldPatchOp, FocusEntity, FocusQuery, FocusQueryRequest, MetadataPolicy,
    ProviderKind, TrackAnalysisResult, TrackCorruptionStatus, TrackDeleteMode, TrackMetadataLayer,
    TrackSource,
};
use serde_json::json;

async fn seed_single_track_album(
    pool: &core_db::SqlitePool,
    artist: &str,
    album_title: &str,
    track_title: &str,
    lyrics: Option<&str>,
) -> (String, String, String) {
    let art = LibraryRepository::upsert_artist_by_mbid_or_name(pool, artist, None, None, None)
        .await
        .unwrap();
    let alb = CanonicalAlbum::new(album_title, artist)
        .unwrap()
        .with_album_artist(artist)
        .with_release_year(1999)
        .unwrap();
    let saved_alb = LibraryRepository::insert_canonical_album(pool, &alb, Some(&art.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &saved_alb.id,
        ProviderKind::Local,
        format!("local:{album_title}"),
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let saved_ver = LibraryRepository::insert_album_version(pool, &ver)
        .await
        .unwrap();

    let mut tx = ImmediateTx::begin(pool).await.unwrap();
    let a_meta = AlbumMetadataLayer {
        title: Some(album_title.to_string()),
        sort_title: Some(CanonicalAlbum::derive_sort_title(album_title)),
        album_artist: Some(artist.to_string()),
        release_year: Some(1999),
        ..Default::default()
    };
    LibraryRepository::write_album_file_meta_tx(tx.conn(), &saved_alb.id, &a_meta)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut trk = TrackSource::new(
        &saved_ver.id,
        ProviderKind::Local,
        format!(r"D:\Music\{album_title}\01.flac"),
        track_title,
        1,
        1,
        245_000,
        AudioFormat::cd_quality(),
    )
    .unwrap()
    .with_artist_name(artist)
    .with_album_artist(artist)
    .with_genre("Electronic");
    trk.release_year = Some(1999);
    trk.bitrate_kbps = Some(1411);

    let mut tx = ImmediateTx::begin(pool).await.unwrap();
    let saved_tid = LibraryRepository::upsert_track_source_with_cache_tx(
        tx.conn(),
        &trk,
        lyrics,
        Some(1_700_000_000),
        Some(43_210_000),
        Some("hash-01"),
        None,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    LibraryRepository::resolve_primary_version(pool, &saved_alb.id)
        .await
        .unwrap();
    core_db::rebuild_search_index(pool).await.unwrap();
    (saved_alb.id, saved_ver.id, saved_tid)
}

#[tokio::test]
async fn test_migration_0013_schema_columns_and_track_file_info() {
    let pool = open_test_database().await.unwrap();
    let (alb_id, ver_id, tid) = seed_single_track_album(
        &pool,
        "Daft Punk",
        "Homework",
        "Around the World",
        Some("[00:10.00] Around the world"),
    )
    .await;

    let (cols,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM pragma_table_info('track_sources') \
         WHERE name IN ('is_hidden','release_year','bitrate_kbps','corruption_status',\
                        'analysis_error','integrated_lufs','true_peak_db',\
                        'waveform_peaks_json','analyzed_at')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(cols, 9);

    let info = LibraryRepository::get_track_file_info(&pool, &tid)
        .await
        .unwrap()
        .expect("file info exists");
    assert_eq!(info.track_id, tid);
    assert_eq!(info.version_id, ver_id);
    assert_eq!(info.album_group_id, alb_id);
    assert_eq!(info.container_format, "FLAC");
    assert_eq!(info.bitrate_kbps, Some(1411));
    assert_eq!(info.file_size_bytes, Some(43_210_000));
    assert!(!info.is_hidden);
    assert_eq!(
        info.file_layer.as_ref().and_then(|l| l.lyrics.as_deref()),
        Some("[00:10.00] Around the world")
    );
    assert_eq!(info.resolved_lyrics_source.as_deref(), Some("embedded"));
}

#[tokio::test]
async fn test_track_is_hidden_filters_all_catalog_queries_and_fts() {
    let pool = open_test_database().await.unwrap();
    let (alb_id, _, tid) =
        seed_single_track_album(&pool, "Portishead", "Dummy", "Glory Box", None).await;

    let visible_before = CatalogQueryRepository::list_present_tracks_with_options(&pool, 50, false)
        .await
        .unwrap();
    assert_eq!(visible_before.len(), 1);
    assert!(!search_library(&pool, "Glory").await.unwrap().is_empty());

    let vis = LibraryRepository::set_track_hidden(&pool, &tid, true)
        .await
        .unwrap();
    assert!(vis.is_hidden);

    assert!(
        CatalogQueryRepository::list_present_tracks_with_options(&pool, 50, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        CatalogQueryRepository::list_present_tracks_with_options(&pool, 50, true)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        LibraryRepository::get_album_detail_with_options(&pool, &alb_id, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_album_detail_with_options(&pool, &alb_id, true)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        core_db::repository::focus::FocusRepository::query_focus_entities(
            &pool,
            &FocusQueryRequest {
                query: FocusQuery {
                    entity: FocusEntity::Tracks,
                    include_hidden: false,
                    ..Default::default()
                },
                limit: 50,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .tracks
        .is_empty()
    );
    assert_eq!(
        core_db::repository::focus::FocusRepository::query_focus_entities(
            &pool,
            &FocusQueryRequest {
                query: FocusQuery {
                    entity: FocusEntity::Tracks,
                    include_hidden: true,
                    ..Default::default()
                },
                limit: 50,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .total_count,
        1
    );
    let hits = search_library(&pool, "Glory").await.unwrap();
    assert!(hits.iter().all(|h| h.entity_id != tid));

    let unhid = LibraryRepository::set_track_hidden(&pool, &tid, false)
        .await
        .unwrap();
    assert!(!unhid.is_hidden);
    assert_eq!(
        CatalogQueryRepository::list_present_tracks_with_options(&pool, 50, false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(!search_library(&pool, "Glory").await.unwrap().is_empty());
}

#[tokio::test]
async fn test_track_user_edits_year_lyrics_meta_policy_and_restore() {
    let pool = open_test_database().await.unwrap();
    let (_, _, tid) = seed_single_track_album(
        &pool,
        "Massive Attack",
        "Mezzanine",
        "Teardrop",
        Some("Original file lyrics"),
    )
    .await;

    // Seed cloud layer with alternative title / year / lyrics.
    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    let cloud = TrackMetadataLayer {
        title: Some("Teardrop (Cloud Remaster)".to_string()),
        release_year: Some(2019),
        lyrics: Some("Cloud DB lyrics".to_string()),
        ..Default::default()
    };
    LibraryRepository::write_track_cloud_meta_tx(tx.conn(), &tid, &cloud)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Switch meta_policy to 'cloud' and verify immediate effective display update.
    let policy_patch = BulkEditPatch {
        meta_policy: FieldPatchOp::Set {
            value: MetadataPolicy::Cloud.as_str().to_string(),
        },
        ..Default::default()
    };
    BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        std::slice::from_ref(&tid),
        &policy_patch,
    )
    .await
    .unwrap();

    let cloud_info = LibraryRepository::get_track_file_info(&pool, &tid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cloud_info.meta_policy, MetadataPolicy::Cloud);
    assert_eq!(
        cloud_info.effective_layer.title.as_deref(),
        Some("Teardrop (Cloud Remaster)")
    );
    assert_eq!(cloud_info.effective_layer.release_year, Some(2019));
    assert_eq!(
        LibraryRepository::get_track_lyrics_override(&pool, &tid)
            .await
            .unwrap()
            .as_deref(),
        Some("Cloud DB lyrics")
    );

    // Apply user edits for year & lyrics + title -> beats both file and cloud layers,
    // while keeping original file_meta_json intact.
    let edit_patch = BulkEditPatch {
        fields: [
            (
                "title".to_string(),
                FieldPatchOp::Set {
                    value: json!("Teardrop (User Mix)"),
                },
            ),
            (
                "release_year".to_string(),
                FieldPatchOp::Set { value: json!(2024) },
            ),
            (
                "lyrics".to_string(),
                FieldPatchOp::Set {
                    value: json!("User edited lyrics"),
                },
            ),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        std::slice::from_ref(&tid),
        &edit_patch,
    )
    .await
    .unwrap();

    let edited_info = LibraryRepository::get_track_file_info(&pool, &tid)
        .await
        .unwrap()
        .unwrap();
    assert!(edited_info.has_user_edits);
    assert_eq!(
        edited_info.effective_layer.title.as_deref(),
        Some("Teardrop (User Mix)")
    );
    assert_eq!(edited_info.effective_layer.release_year, Some(2024));
    assert_eq!(
        edited_info
            .file_layer
            .as_ref()
            .and_then(|l| l.lyrics.as_deref()),
        Some("Original file lyrics")
    );
    assert_eq!(
        LibraryRepository::get_track_lyrics_override(&pool, &tid)
            .await
            .unwrap()
            .as_deref(),
        Some("User edited lyrics")
    );

    // Restore original file tags (set policy=file + revert_to_file_meta=true).
    let revert_patch = BulkEditPatch {
        meta_policy: FieldPatchOp::Set {
            value: MetadataPolicy::File.as_str().to_string(),
        },
        revert_to_file_meta: true,
        ..Default::default()
    };
    let res = BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        std::slice::from_ref(&tid),
        &revert_patch,
    )
    .await
    .unwrap();
    assert_eq!(res.reverted_count, 1);

    let restored = LibraryRepository::get_track_file_info(&pool, &tid)
        .await
        .unwrap()
        .unwrap();
    assert!(!restored.has_user_edits);
    assert_eq!(restored.meta_policy, MetadataPolicy::File);
    assert_eq!(restored.effective_layer.title.as_deref(), Some("Teardrop"));
    assert_eq!(restored.effective_layer.release_year, Some(1999));
    assert_eq!(
        restored.effective_layer.lyrics.as_deref(),
        Some("Original file lyrics")
    );
    assert!(
        LibraryRepository::get_track_lyrics_override(&pool, &tid)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn test_track_analysis_persistence_and_delete_prunes_orphans() {
    let pool = open_test_database().await.unwrap();
    let (alb_id, ver_id, tid) =
        seed_single_track_album(&pool, "Burial", "Untrue", "Archangel", None).await;

    let analysis = TrackAnalysisResult {
        track_id: tid.clone(),
        corruption_status: TrackCorruptionStatus::Ok,
        analysis_error: None,
        integrated_lufs: Some(-11.4),
        true_peak_db: Some(-0.8),
        replay_gain_track_db: Some(-6.6),
        replay_gain_track_peak: Some(0.91),
        waveform_peaks: vec![0.1, 0.5, 0.9, 0.3],
        bitrate_kbps: Some(1024),
        analyzed_at: Some("2026-11-27T00:00:00Z".to_string()),
    };
    LibraryRepository::save_track_analysis_result(&pool, &analysis)
        .await
        .unwrap();

    let info = LibraryRepository::get_track_file_info(&pool, &tid)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.corruption_status, TrackCorruptionStatus::Ok);
    assert_eq!(info.waveform_peaks, vec![0.1, 0.5, 0.9, 0.3]);

    let (del_res, _, _, _) =
        LibraryRepository::delete_track_from_library(&pool, &tid, TrackDeleteMode::LibraryOnly)
            .await
            .unwrap();
    assert!(del_res.deleted_from_library);
    assert!(!del_res.moved_to_trash);
    assert!(del_res.orphans_pruned >= 2);
    assert!(
        LibraryRepository::find_track_source_by_id(&pool, &tid)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_album_detail_with_options(&pool, &alb_id, true)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        FolderRepository::get_folder_roots(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    let ver_rem: Option<(String,)> = sqlx::query_as("SELECT id FROM album_versions WHERE id = ?")
        .bind(&ver_id)
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(ver_rem.is_none());
}
