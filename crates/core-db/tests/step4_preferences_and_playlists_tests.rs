use core_db::repository::focus::FocusRepository;
use core_db::{
    CatalogQueryRepository, DbError, FolderRepository, LibraryRepository, PreferenceRepository,
    ProfileRepository, SmartPlaylistRepository, SqlitePool, open_test_database,
};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, CreateSmartPlaylistRequest, FocusEntity,
    FocusFacet, FocusPredicate, FocusPredicateMode, FocusQuery, FocusQueryRequest, FocusValue,
    Profile, ProviderKind, TrackSource, UpdateSmartPlaylistRequest,
};

async fn seed_catalog(pool: &SqlitePool) -> (String, String, String, String, String, String) {
    let art =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, "Miles Davis", None, None, None)
            .await
            .unwrap();

    let alb1 = CanonicalAlbum::with_id("alb-hires", "Kind of Blue", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(pool, &alb1, Some(&art.id))
        .await
        .unwrap();
    let v1 = AlbumVersion::new(
        &alb1.id,
        ProviderKind::Local,
        "local:alb-hires",
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(pool, &v1)
        .await
        .unwrap();

    let t1 = LibraryRepository::insert_track_source(
        pool,
        &TrackSource::new(
            &v1.id,
            ProviderKind::Local,
            r"D:\Music\Miles\KindOfBlue\01.flac",
            "So What",
            1,
            1,
            562_000,
            AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
        )
        .unwrap(),
    )
    .await
    .unwrap();

    let t2 = LibraryRepository::insert_track_source(
        pool,
        &TrackSource::new(
            &v1.id,
            ProviderKind::Local,
            r"D:\Music\Miles\KindOfBlue\02.flac",
            "Freddie Freeloader",
            1,
            2,
            586_000,
            AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
        )
        .unwrap(),
    )
    .await
    .unwrap();

    let alb2 = CanonicalAlbum::with_id("alb-dsd", "Sketches of Spain", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(pool, &alb2, Some(&art.id))
        .await
        .unwrap();
    let v2 = AlbumVersion::new(
        &alb2.id,
        ProviderKind::Local,
        "local:alb-dsd",
        AudioFormat::dsd(AudioCodec::Dsf, 2_822_400, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(pool, &v2)
        .await
        .unwrap();
    let t3 = LibraryRepository::insert_track_source(
        pool,
        &TrackSource::new(
            &v2.id,
            ProviderKind::Local,
            r"D:\Music\Miles\Sketches\01.dsf",
            "Concierto de Aranjuez",
            1,
            1,
            979_000,
            AudioFormat::dsd(AudioCodec::Dsf, 2_822_400, 2).unwrap(),
        )
        .unwrap(),
    )
    .await
    .unwrap();

    (art.id, alb1.id, alb2.id, t1.id, t2.id, t3.id)
}

#[tokio::test]
async fn test_migration_0011_seeds_and_profile_favorites_backfill() {
    let pool = open_test_database().await.unwrap();
    let seeded = SmartPlaylistRepository::list_smart_playlists(&pool)
        .await
        .unwrap();
    let ids: Vec<&str> = seeded.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["sp-hires", "sp-lossless", "sp-dsd", "sp-all"]);
    assert!(
        seeded
            .iter()
            .all(|s| s.is_pinned && s.exclude_banned && s.is_system_seed)
    );

    let (art_id, alb1_id, _, t1_id, _, _) = seed_catalog(&pool).await;
    let prof = ProfileRepository::create_profile(&pool, &Profile::default_profile())
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "track", &t1_id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &alb1_id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "artist", &art_id)
        .await
        .unwrap();

    for (table, item_type) in [
        ("track_sources", "track"),
        ("canonical_albums", "album"),
        ("artists", "artist"),
    ] {
        let sql = format!(
            "UPDATE {table} SET preference = 1 WHERE preference = 0 AND EXISTS \
             (SELECT 1 FROM profile_favorites pf WHERE pf.item_type = '{item_type}' AND pf.item_id = {table}.id)"
        );
        sqlx::query(&sql).execute(&pool).await.unwrap();
    }

    assert_eq!(
        LibraryRepository::find_track_source_by_id(&pool, &t1_id)
            .await
            .unwrap()
            .unwrap()
            .preference,
        1
    );
    assert_eq!(
        LibraryRepository::find_canonical_album_by_id(&pool, &alb1_id)
            .await
            .unwrap()
            .unwrap()
            .preference,
        1
    );
    assert_eq!(
        LibraryRepository::find_artist_by_id(&pool, &art_id)
            .await
            .unwrap()
            .unwrap()
            .preference,
        1
    );
}

#[tokio::test]
async fn test_tri_state_preferences_and_focus_filtering() {
    let pool = open_test_database().await.unwrap();
    let prof = ProfileRepository::create_profile(&pool, &Profile::default_profile())
        .await
        .unwrap();
    let (art_id, alb1_id, alb2_id, t1_id, t2_id, t3_id) = seed_catalog(&pool).await;

    PreferenceRepository::set_entity_preference(&pool, "track", &t1_id, 1)
        .await
        .unwrap();
    PreferenceRepository::set_entity_preference(&pool, "track", &t2_id, -1)
        .await
        .unwrap();
    PreferenceRepository::set_entity_preference(&pool, "album_group", &alb1_id, 1)
        .await
        .unwrap();
    PreferenceRepository::set_entity_preference(&pool, "album_group", &alb2_id, -1)
        .await
        .unwrap();
    PreferenceRepository::set_entity_preference(&pool, "artist", &art_id, 1)
        .await
        .unwrap();

    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "track", &t1_id)
            .await
            .unwrap()
    );
    assert!(
        !LibraryRepository::is_favorite(&pool, &prof.id, "track", &t2_id)
            .await
            .unwrap()
    );
    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "album", &alb1_id)
            .await
            .unwrap()
    );
    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "artist", &art_id)
            .await
            .unwrap()
    );

    PreferenceRepository::set_entity_preference(&pool, "artist", &art_id, 0)
        .await
        .unwrap();
    assert!(
        !LibraryRepository::is_favorite(&pool, &prof.id, "artist", &art_id)
            .await
            .unwrap()
    );

    assert!(matches!(
        PreferenceRepository::set_entity_preference(&pool, "track", &t1_id, 2).await,
        Err(DbError::ConstraintViolation(_))
    ));
    assert!(matches!(
        PreferenceRepository::set_entity_preference(&pool, "invalid", &t1_id, 1).await,
        Err(DbError::ConstraintViolation(_))
    ));
    assert!(matches!(
        PreferenceRepository::set_entity_preference(&pool, "track", "missing-id", 1).await,
        Err(DbError::NotFound(_))
    ));

    let q_fav = FocusQuery {
        entity: FocusEntity::Tracks,
        predicates: vec![FocusPredicate {
            facet: FocusFacet::Preference,
            value: FocusValue::String {
                value: "favorite".into(),
            },
            mode: FocusPredicateMode::Include,
        }],
        ..Default::default()
    };
    let res_fav = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: q_fav.clone(),
            limit: 50,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(res_fav.tracks.len(), 1);
    assert_eq!(res_fav.tracks[0].id, t1_id);
    assert_eq!(res_fav.tracks[0].preference, 1);

    let q_no_ban = FocusQuery {
        entity: FocusEntity::Tracks,
        predicates: vec![FocusPredicate {
            facet: FocusFacet::Preference,
            value: FocusValue::Int { value: -1 },
            mode: FocusPredicateMode::Exclude,
        }],
        ..Default::default()
    };
    let res_no_ban = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: q_no_ban,
            limit: 50,
            offset: 0,
        },
    )
    .await
    .unwrap();
    let ids: Vec<String> = res_no_ban.tracks.iter().map(|t| t.id.clone()).collect();
    assert!(ids.contains(&t1_id) && ids.contains(&t3_id) && !ids.contains(&t2_id));

    let q_alb_ban = FocusQuery {
        entity: FocusEntity::Albums,
        predicates: vec![FocusPredicate {
            facet: FocusFacet::Preference,
            value: FocusValue::String {
                value: "banned".into(),
            },
            mode: FocusPredicateMode::Include,
        }],
        ..Default::default()
    };
    let res_alb = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: q_alb_ban,
            limit: 50,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(res_alb.albums.len(), 1);
    assert_eq!(res_alb.albums[0].id, alb2_id);
    assert_eq!(res_alb.albums[0].preference, -1);

    let facets = FocusRepository::get_focus_facets(&pool, &q_fav)
        .await
        .unwrap();
    let pref_buckets = facets.facets.get("preference").unwrap();
    assert_eq!(pref_buckets.len(), 3);
    assert_eq!(
        (pref_buckets[0].value.as_str(), pref_buckets[0].count),
        ("favorite", 1)
    );
    assert_eq!(
        (pref_buckets[1].value.as_str(), pref_buckets[1].count),
        ("neutral", 1)
    );
    assert_eq!(
        (pref_buckets[2].value.as_str(), pref_buckets[2].count),
        ("banned", 1)
    );

    let summaries = CatalogQueryRepository::list_album_group_summaries(&pool, 50, 0, false)
        .await
        .unwrap();
    assert_eq!(
        summaries
            .iter()
            .find(|a| a.id == alb1_id)
            .unwrap()
            .preference,
        1
    );
}

#[tokio::test]
async fn test_smart_playlists_evaluation_banned_override_and_crud() {
    let pool = open_test_database().await.unwrap();
    let (_, _, _, t1_id, t2_id, t3_id) = seed_catalog(&pool).await;

    PreferenceRepository::set_entity_preference(&pool, "track", &t2_id, -1)
        .await
        .unwrap();

    let eval_hires = SmartPlaylistRepository::evaluate_smart_playlist_rows(&pool, "sp-hires")
        .await
        .unwrap();
    let hires_ids: Vec<&str> = eval_hires.tracks.iter().map(|t| t.id.as_str()).collect();
    assert!(hires_ids.contains(&t1_id.as_str()));
    assert!(hires_ids.contains(&t3_id.as_str()));
    assert!(!hires_ids.contains(&t2_id.as_str()));

    let eval_dsd = SmartPlaylistRepository::evaluate_smart_playlist_rows(&pool, "sp-dsd")
        .await
        .unwrap();
    assert_eq!(eval_dsd.tracks.len(), 1);
    assert_eq!(eval_dsd.tracks[0].id, t3_id);

    let banned_pl = SmartPlaylistRepository::create_smart_playlist(
        &pool,
        &CreateSmartPlaylistRequest {
            name: "Banned Review".into(),
            description: "Review banned tracks".into(),
            focus_query_json: r#"{"entity":"tracks","predicates":[{"facet":"preference","value":{"kind":"string","value":"banned"},"mode":"include"}]}"#.into(),
            exclude_banned: true,
            limit_count: Some(1),
            is_pinned: false,
            sort_order: None,
        },
    )
    .await
    .unwrap();
    let eval_ban = SmartPlaylistRepository::evaluate_smart_playlist_rows(&pool, &banned_pl.id)
        .await
        .unwrap();
    assert_eq!(eval_ban.total_matched, 1);
    assert_eq!(eval_ban.tracks[0].id, t2_id);

    let updated = SmartPlaylistRepository::update_smart_playlist(
        &pool,
        &UpdateSmartPlaylistRequest {
            id: "sp-all".into(),
            limit_count: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.limit_count, Some(1));
    let limited = SmartPlaylistRepository::evaluate_smart_playlist_rows(&pool, "sp-all")
        .await
        .unwrap();
    assert_eq!(limited.total_matched, 2);
    assert_eq!(limited.tracks.len(), 1);

    let cleared = SmartPlaylistRepository::update_smart_playlist(
        &pool,
        &UpdateSmartPlaylistRequest {
            id: "sp-all".into(),
            clear_limit: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(cleared.limit_count, None);

    let dup = SmartPlaylistRepository::duplicate_smart_playlist(&pool, &banned_pl.id, None)
        .await
        .unwrap();
    assert_eq!(dup.name, "Banned Review (Copy)");
    assert!(!dup.is_system_seed);
    assert!(
        SmartPlaylistRepository::delete_smart_playlist(&pool, &dup.id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn test_folder_recursive_track_ids_exclude_banned() {
    let pool = open_test_database().await.unwrap();
    let (_, _, _, t1_id, t2_id, t3_id) = seed_catalog(&pool).await;
    PreferenceRepository::set_entity_preference(&pool, "track", &t2_id, -1)
        .await
        .unwrap();

    let roots = FolderRepository::get_folder_roots(&pool).await.unwrap();
    assert!(!roots.is_empty());
    let root_id = &roots[0].id;

    let without_banned = FolderRepository::get_folder_recursive_track_ids(&pool, root_id, true)
        .await
        .unwrap();
    assert_eq!(without_banned.len(), 2);
    assert!(without_banned.contains(&t1_id));
    assert!(without_banned.contains(&t3_id));
    assert!(!without_banned.contains(&t2_id));

    let with_banned = FolderRepository::get_folder_recursive_track_ids(&pool, root_id, false)
        .await
        .unwrap();
    assert_eq!(with_banned.len(), 3);
    assert!(with_banned.contains(&t2_id));
}
