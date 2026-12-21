use core_db::{CatalogQueryRepository, IngestionRepository, LibraryRepository, open_test_database};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, GroupAlternateVersionsRequest,
    ProviderKind, TrackSource,
};
use sqlx::SqlitePool;

async fn seed_album_version(
    pool: &SqlitePool,
    title: &str,
    artist: &str,
    provider: ProviderKind,
    ext_album_id: &str,
    format: AudioFormat,
    disc_tracks: &[(u16, u16)],
) -> (CanonicalAlbum, AlbumVersion, Vec<TrackSource>) {
    let art = LibraryRepository::upsert_artist_by_mbid_or_name(pool, artist, None, None, None)
        .await
        .unwrap();
    let album = CanonicalAlbum::new(title, artist).unwrap();
    LibraryRepository::insert_canonical_album(pool, &album, Some(&art.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(&album.id, provider, ext_album_id, format.clone()).unwrap();
    LibraryRepository::insert_album_version(pool, &ver)
        .await
        .unwrap();
    let mut tracks = Vec::new();
    for &(disc, num) in disc_tracks {
        let trk = TrackSource::new(
            &ver.id,
            provider,
            format!("{ext_album_id}/d{disc}_t{num:02}.flac"),
            format!("Track D{disc}-{num}"),
            disc,
            num,
            210_000,
            format.clone(),
        )
        .unwrap()
        .with_artist_name(artist);
        let saved = LibraryRepository::upsert_track_source_with_cache(
            pool,
            &trk,
            None,
            Some(100),
            Some(1000),
            None,
        )
        .await
        .unwrap();
        let _ = IngestionRepository::upsert_canonical_track_for_source(
            pool,
            &saved.id,
            &album.id,
            &saved,
            &[artist.to_string()],
        )
        .await
        .unwrap();
        tracks.push(saved);
    }
    let _ = LibraryRepository::resolve_primary_version(pool, &album.id)
        .await
        .unwrap();
    (album, ver, tracks)
}

async fn count_empty_versions_and_albums(pool: &SqlitePool) -> (i64, i64) {
    let (empty_vers,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM album_versions av \
         WHERE NOT EXISTS (SELECT 1 FROM track_sources ts WHERE ts.version_id = av.id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let (empty_albs,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM canonical_albums ca \
         WHERE NOT EXISTS (SELECT 1 FROM album_versions av WHERE av.canonical_album_id = ca.id)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (empty_vers, empty_albs)
}

#[tokio::test]
async fn test_group_ungroup_reset_dedup_skip_and_upsert_protection() {
    let pool = open_test_database().await.unwrap();
    let cd = AudioFormat::cd_quality();
    let hi = AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap();

    let (alb_a, ver_a, tracks_a) = seed_album_version(
        &pool,
        "Dark Side",
        "Pink Floyd",
        ProviderKind::Local,
        "/music/ds_cd",
        cd.clone(),
        &[(1, 1), (1, 2)],
    )
    .await;
    let (alb_b, ver_b, _) = seed_album_version(
        &pool,
        "Dark Side",
        "Pink Floyd",
        ProviderKind::Local,
        "/music/ds_hi",
        hi.clone(),
        &[(1, 1), (1, 2)],
    )
    .await;

    let grp_res = LibraryRepository::group_as_alternate_versions(
        &pool,
        &GroupAlternateVersionsRequest {
            version_ids: vec![ver_a.id.clone(), ver_b.id.clone()],
            target_group_id: Some(alb_a.id.clone()),
            primary_version_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(grp_res.pruned_albums, 1);
    assert_eq!(count_empty_versions_and_albums(&pool).await, (0, 0));
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_b.id)
            .await
            .unwrap()
            .is_none()
    );

    // Ungroup ver_b into its own standalone group (stamps manual_group_id)
    let ungrp_res = LibraryRepository::ungroup_version(&pool, &ver_b.id)
        .await
        .unwrap();
    assert_eq!(ungrp_res.affected_group_ids.len(), 2);
    let new_group_b = ungrp_res
        .affected_group_ids
        .iter()
        .find(|id| *id != &alb_a.id)
        .unwrap()
        .clone();

    // Auto-dedup must SKIP manually locked albums!
    assert_eq!(
        LibraryRepository::deduplicate_canonical_albums(&pool)
            .await
            .unwrap(),
        0
    );

    // Version upsert protection: conflicting insert must preserve manual_group_id
    let mut conflicting_ver =
        AlbumVersion::new(&alb_a.id, ProviderKind::Local, "/music/ds_hi", hi).unwrap();
    conflicting_ver.id = "new-id".to_string();
    LibraryRepository::insert_album_version(&pool, &conflicting_ver)
        .await
        .unwrap();
    let (actual_gid,): (String,) =
        sqlx::query_as("SELECT canonical_album_id FROM album_versions WHERE id = ?")
            .bind(&ver_b.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(actual_gid, new_group_b);

    // Track upsert protection: manual_version_id & manual_disc_number survive re-upsert
    sqlx::query(
        "UPDATE track_sources \
         SET manual_version_id = ?, manual_disc_number = 4, disc_number = 4 \
         WHERE id = ?",
    )
    .bind(&ver_a.id)
    .bind(&tracks_a[0].id)
    .execute(&pool)
    .await
    .unwrap();

    let incoming = TrackSource::new(
        &ver_b.id,
        ProviderKind::Local,
        tracks_a[0].external_track_id.clone(),
        "Updated Title",
        1,
        1,
        210_000,
        cd,
    )
    .unwrap();
    LibraryRepository::upsert_track_source_with_cache(&pool, &incoming, None, None, None, None)
        .await
        .unwrap();

    let after = LibraryRepository::find_track_source_by_id(&pool, &tracks_a[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.version_id, ver_a.id);
    assert_eq!(after.disc_number, 4);
    assert_eq!(after.title, "Updated Title");

    // Batch manual lock lookup helper for scanner
    let lock_map = LibraryRepository::get_manual_track_locks_batch(
        &pool,
        "local",
        std::slice::from_ref(&tracks_a[0].external_track_id),
    )
    .await
    .unwrap();
    assert_eq!(
        lock_map.get(&tracks_a[0].external_track_id),
        Some(&(Some(ver_a.id.clone()), Some(4)))
    );

    // Reset album grouping clears locks & restores disc_number from file_meta_json (disc 1)
    LibraryRepository::reset_album_grouping(&pool, &ver_a.id)
        .await
        .unwrap();
    let reset_trk = LibraryRepository::find_track_source_by_id(&pool, &tracks_a[0].id)
        .await
        .unwrap()
        .unwrap();
    assert!(reset_trk.manual_version_id.is_none());
    assert!(reset_trk.manual_disc_number.is_none());
    assert_eq!(reset_trk.disc_number, 1);
    assert!(
        !LibraryRepository::album_has_manual_group_lock(&pool, &alb_a.id)
            .await
            .unwrap()
    );

    // include_hidden=false summary returns 2 groups (alb_a + new_group_b)
    let summaries = CatalogQueryRepository::list_album_group_summaries(&pool, 50, 0, false)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 2);
}

#[tokio::test]
async fn test_dedup_merge_migrates_canonical_tracks_and_recompute_respects_locks() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::cd_quality();

    let (alb1, _v1, t1) = seed_album_version(
        &pool,
        "Abbey Road",
        "The Beatles",
        ProviderKind::Local,
        "/music/ar1",
        fmt.clone(),
        &[(1, 1)],
    )
    .await;
    let (alb2, v2, t2) = seed_album_version(
        &pool,
        "Abbey Road",
        "The Beatles",
        ProviderKind::Local,
        "/music/ar2",
        fmt,
        &[(1, 2)],
    )
    .await;

    // merge_canonical_albums must migrate canonical_tracks instead of CASCADE-deleting them
    assert!(
        LibraryRepository::merge_canonical_albums(&pool, &alb1.id, &alb2.id)
            .await
            .unwrap()
    );
    let (ct_count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM canonical_tracks WHERE canonical_album_id = ?")
            .bind(&alb1.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ct_count, 2);

    // Stamp manual_version_id & manual_disc_number on t2[0]
    sqlx::query(
        "UPDATE track_sources \
         SET manual_version_id = ?, manual_disc_number = 3, disc_number = 3 \
         WHERE id = ?",
    )
    .bind(&v2.id)
    .bind(&t2[0].id)
    .execute(&pool)
    .await
    .unwrap();

    // Editing album_title must NOT move a manual_version_id-locked track; user_edits.disc_number wins
    LibraryRepository::set_entity_user_edits(
        &pool,
        "track",
        &t2[0].id,
        r#"{"album_title":"Moved Elsewhere","disc_number":5}"#,
    )
    .await
    .unwrap();
    let edited = LibraryRepository::find_track_source_by_id(&pool, &t2[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edited.version_id, v2.id);
    assert_eq!(edited.disc_number, 5);

    // Clearing user_edits falls back to manual_disc_number (3), NOT file disc_number (1)
    LibraryRepository::revert_entity_to_file_meta(&pool, "track", &t2[0].id)
        .await
        .unwrap();
    let reverted = LibraryRepository::find_track_source_by_id(&pool, &t2[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reverted.disc_number, 3);

    // Force-rebuild snapshot & finalize preserves primary lock, hidden flag, and manual locks
    LibraryRepository::set_primary_version(&pool, &alb1.id, &v2.id)
        .await
        .unwrap();
    let (v1_id,): (String,) = sqlx::query_as("SELECT version_id FROM track_sources WHERE id = ?")
        .bind(&t1[0].id)
        .fetch_one(&pool)
        .await
        .unwrap();
    LibraryRepository::set_version_hidden(&pool, &v1_id, true)
        .await
        .unwrap();

    let snap = LibraryRepository::snapshot_album_user_bindings(&pool)
        .await
        .unwrap();
    assert!(!snap.grouping.is_empty());
    let _ = LibraryRepository::prepare_force_rebuild(&pool)
        .await
        .unwrap();
    let _ = LibraryRepository::finalize_force_rebuild(&pool, &snap)
        .await
        .unwrap();

    let detail = LibraryRepository::get_album_detail(&pool, &alb1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.primary_version_id.as_deref(), Some(v2.id.as_str()));
    assert!(detail.is_primary_locked);
    assert_eq!(detail.hidden_version_count, 1);
}
