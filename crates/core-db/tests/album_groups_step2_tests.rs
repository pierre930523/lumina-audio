use core_db::{
    CatalogQueryRepository, IngestionRepository, LibraryRepository, open_test_database,
    search_library,
};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, DiscMappingEntry,
    MergeAlbumVersionsRequest, ProviderKind, SplitAlbumVersionRequest, SplitTargetMode,
    SplitTrackGroup, TrackSource,
};
use sqlx::SqlitePool;

async fn seed_version_into_album(
    pool: &SqlitePool,
    album_id: &str,
    artist: &str,
    provider: ProviderKind,
    ext_album_id: &str,
    format: AudioFormat,
    disc_tracks: &[(u16, u16)],
) -> (AlbumVersion, Vec<TrackSource>) {
    let ver = AlbumVersion::new(album_id, provider, ext_album_id, format.clone()).unwrap();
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
            album_id,
            &saved,
            &[artist.to_string()],
        )
        .await
        .unwrap();
        tracks.push(saved);
    }
    let _ = LibraryRepository::resolve_primary_version(pool, album_id)
        .await
        .unwrap();
    (ver, tracks)
}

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
    let (ver, tracks) = seed_version_into_album(
        pool,
        &album.id,
        artist,
        provider,
        ext_album_id,
        format,
        disc_tracks,
    )
    .await;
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
async fn test_primary_scoring_locking_reset_and_hide_autoswitch() {
    let pool = open_test_database().await.unwrap();
    let cd_fmt = AudioFormat::cd_quality();
    let hires_fmt = AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap();
    let dsd_fmt = AudioFormat::dsd(AudioCodec::Dsf, 11_289_600, 2).unwrap();

    let (album, v_cd, _) = seed_album_version(
        &pool,
        "Kind of Blue",
        "Miles Davis",
        ProviderKind::Local,
        "/music/kob_cd",
        cd_fmt,
        &[(1, 1), (1, 2), (1, 3)],
    )
    .await;
    let (v_hires, _) = seed_version_into_album(
        &pool,
        &album.id,
        "Miles Davis",
        ProviderKind::Local,
        "/music/kob_2496",
        hires_fmt,
        &[(1, 1), (1, 2), (1, 3)],
    )
    .await;
    assert_eq!(
        LibraryRepository::resolve_primary_version(&pool, &album.id)
            .await
            .unwrap()
            .as_deref(),
        Some(v_hires.id.as_str())
    );

    // Lock CD as primary; adding DSD256 must NOT steal primary
    let lock_res = LibraryRepository::set_primary_version(&pool, &album.id, &v_cd.id)
        .await
        .unwrap();
    assert_eq!(
        lock_res.primary_version_id.as_deref(),
        Some(v_cd.id.as_str())
    );

    let (v_dsd, _) = seed_version_into_album(
        &pool,
        &album.id,
        "Miles Davis",
        ProviderKind::Local,
        "/music/kob_dsd",
        dsd_fmt,
        &[(1, 1), (1, 2), (1, 3)],
    )
    .await;
    assert_eq!(
        LibraryRepository::resolve_primary_version(&pool, &album.id)
            .await
            .unwrap()
            .as_deref(),
        Some(v_cd.id.as_str())
    );

    // Reset primary lock -> automatically switches to DSD256
    let reset_res = LibraryRepository::reset_primary_version(&pool, &album.id)
        .await
        .unwrap();
    assert_eq!(
        reset_res.primary_version_id.as_deref(),
        Some(v_dsd.id.as_str())
    );

    // Lock DSD256, then hide it -> clears lock & auto-switches to 24/96 Hi-Res
    LibraryRepository::set_primary_version(&pool, &album.id, &v_dsd.id)
        .await
        .unwrap();
    let hide_res = LibraryRepository::set_version_hidden(&pool, &v_dsd.id, true)
        .await
        .unwrap();
    assert_eq!(
        hide_res.primary_version_id.as_deref(),
        Some(v_hires.id.as_str())
    );

    let detail = LibraryRepository::get_album_detail(&pool, &album.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        detail.primary_version_id.as_deref(),
        Some(v_hires.id.as_str())
    );
    assert!(!detail.is_primary_locked);
    assert_eq!(detail.hidden_version_count, 1);
    assert_eq!(detail.versions[0].version.id, v_hires.id);

    // Hide remaining versions -> excluded from include_hidden=false & search_fts
    LibraryRepository::set_version_hidden(&pool, &v_hires.id, true)
        .await
        .unwrap();
    LibraryRepository::set_version_hidden(&pool, &v_cd.id, true)
        .await
        .unwrap();
    assert!(
        CatalogQueryRepository::list_album_group_summaries(&pool, 50, 0, false)
            .await
            .unwrap()
            .is_empty()
    );
    let all_list = CatalogQueryRepository::list_album_group_summaries(&pool, 50, 0, true)
        .await
        .unwrap();
    assert_eq!(all_list.len(), 3);
    assert!(all_list.iter().all(|r| r.is_hidden));
    assert!(
        search_library(&pool, "Kind of Blue")
            .await
            .unwrap()
            .iter()
            .all(|h| h.entity_type != "album")
    );
}

#[tokio::test]
async fn test_merge_versions_preserves_multidisc_and_prunes_empty() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::cd_quality();
    let (alb1, v1, _) = seed_album_version(
        &pool,
        "The Wall",
        "Pink Floyd",
        ProviderKind::Local,
        "/music/wall_d1",
        fmt.clone(),
        &[(1, 1), (1, 2)],
    )
    .await;
    let (alb2, v2, _) = seed_album_version(
        &pool,
        "The Wall Disc 2",
        "Pink Floyd",
        ProviderKind::Local,
        "/music/wall_d2",
        fmt,
        &[(1, 1), (2, 1)],
    )
    .await;

    let res = LibraryRepository::merge_album_versions(
        &pool,
        &MergeAlbumVersionsRequest {
            target_version_id: v1.id.clone(),
            source_version_ids: vec![v2.id.clone()],
            new_edition_label: Some("2CD Complete".to_string()),
            disc_mapping: vec![
                DiscMappingEntry {
                    version_id: v1.id.clone(),
                    disc_start: 1,
                },
                DiscMappingEntry {
                    version_id: v2.id.clone(),
                    disc_start: 2,
                },
            ],
        },
    )
    .await
    .unwrap();

    assert_eq!(
        (res.moved_tracks, res.pruned_versions, res.pruned_albums),
        (2, 1, 1)
    );
    assert_eq!(count_empty_versions_and_albums(&pool).await, (0, 0));
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb2.id)
            .await
            .unwrap()
            .is_none()
    );

    let detail = LibraryRepository::get_album_detail(&pool, &alb1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.versions.len(), 1);
    assert_eq!(detail.versions[0].version.disc_count, 3);
    assert_eq!(
        detail.versions[0].version.edition_label.as_deref(),
        Some("2CD Complete")
    );
    assert!(detail.versions[0].version.has_manual_tracks);
    let discs: Vec<u16> = detail.versions[0]
        .tracks
        .iter()
        .map(|t| t.disc_number)
        .collect();
    assert_eq!(discs, vec![1, 1, 2, 3]);
    assert!(
        detail.versions[0]
            .tracks
            .iter()
            .all(|t| t.manual_version_id.as_deref() == Some(&v1.id))
    );
}

#[tokio::test]
async fn test_split_same_group_and_new_group_partial_and_full_zero_empty() {
    let pool = open_test_database().await.unwrap();
    let fmt = AudioFormat::cd_quality();

    // 1. Partial split in SameGroup
    let (alb, ver, tracks) = seed_album_version(
        &pool,
        "Mixed Box",
        "Various",
        ProviderKind::Local,
        "/music/box",
        fmt.clone(),
        &[(1, 1), (1, 2), (2, 1), (2, 2)],
    )
    .await;
    let res = LibraryRepository::split_album_version(
        &pool,
        &SplitAlbumVersionRequest {
            version_id: ver.id.clone(),
            track_groups: vec![SplitTrackGroup {
                track_ids: vec![tracks[2].id.clone(), tracks[3].id.clone()],
                title: None,
                edition_label: Some("Bonus Disc".to_string()),
            }],
            target_mode: SplitTargetMode::SameGroup,
        },
    )
    .await
    .unwrap();
    assert_eq!(res.moved_tracks, 2);
    assert_eq!(count_empty_versions_and_albums(&pool).await, (0, 0));
    assert_eq!(
        LibraryRepository::get_album_detail(&pool, &alb.id)
            .await
            .unwrap()
            .unwrap()
            .versions
            .len(),
        2
    );

    // 2. Full split into NewGroup -> old version & old group MUST be pruned!
    let (alb_full, ver_full, full_tracks) = seed_album_version(
        &pool,
        "Full Split Src",
        "Artist Z",
        ProviderKind::Local,
        "/music/full_split",
        fmt,
        &[(1, 1), (1, 2)],
    )
    .await;
    let full_res = LibraryRepository::split_album_version(
        &pool,
        &SplitAlbumVersionRequest {
            version_id: ver_full.id.clone(),
            track_groups: vec![
                SplitTrackGroup {
                    track_ids: vec![full_tracks[0].id.clone()],
                    title: Some("Split A".into()),
                    edition_label: None,
                },
                SplitTrackGroup {
                    track_ids: vec![full_tracks[1].id.clone()],
                    title: Some("Split B".into()),
                    edition_label: None,
                },
            ],
            target_mode: SplitTargetMode::NewGroup,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (
            full_res.pruned_versions,
            full_res.pruned_albums,
            full_res.affected_group_ids.len()
        ),
        (1, 1, 2)
    );
    assert_eq!(count_empty_versions_and_albums(&pool).await, (0, 0));
    assert!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb_full.id)
            .await
            .unwrap()
            .is_none()
    );
}
