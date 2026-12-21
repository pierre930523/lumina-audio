use core_db::{
    BookmarkRepository, CatalogQueryRepository, LibraryRepository, ListenLaterRepository,
    PreferenceRepository, SqlitePool, open_test_database,
};
use core_types::{
    AddListenLaterRequest, AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum,
    CreateBookmarkRequest, ProviderKind, TrackSource, UpdateBookmarkRequest,
};

async fn seed_two_albums(pool: &SqlitePool) -> (String, String) {
    let art =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, "Miles Davis", None, None, None)
            .await
            .unwrap();
    let alb1 = CanonicalAlbum::with_id("alb-1", "Kind of Blue", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(pool, &alb1, Some(&art.id))
        .await
        .unwrap();
    let v1 = AlbumVersion::new(
        &alb1.id,
        ProviderKind::Local,
        "local:alb-1",
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(pool, &v1)
        .await
        .unwrap();
    let t1 = TrackSource::new(
        &v1.id,
        ProviderKind::Local,
        r"D:\Music\Miles\KindOfBlue\01.flac",
        "So What",
        1,
        1,
        562_000,
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(pool, &t1)
        .await
        .unwrap();

    let alb2 = CanonicalAlbum::with_id("alb-2", "Kind of Blue (Alt)", &art.name).unwrap();
    LibraryRepository::insert_canonical_album(pool, &alb2, Some(&art.id))
        .await
        .unwrap();
    let v2 = AlbumVersion::new(
        &alb2.id,
        ProviderKind::Local,
        "local:alb-2",
        AudioFormat::pcm(AudioCodec::Flac, 44_100, 16, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_album_version(pool, &v2)
        .await
        .unwrap();
    let t2 = TrackSource::new(
        &v2.id,
        ProviderKind::Local,
        r"D:\Music\Miles\KindOfBlueAlt\01.flac",
        "So What",
        1,
        1,
        562_000,
        AudioFormat::pcm(AudioCodec::Flac, 44_100, 16, 2).unwrap(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(pool, &t2)
        .await
        .unwrap();

    (alb1.id, alb2.id)
}

#[tokio::test]
async fn test_bookmarks_crud_and_reorder() {
    let pool = open_test_database().await.unwrap();
    let b1 = BookmarkRepository::create_bookmark(
        &pool,
        &CreateBookmarkRequest {
            name: "Hi-Res Albums".into(),
            target_route: "albums".into(),
            focus_query_json: Some(r#"{"entity":"albums","predicates":[]}"#.into()),
            view_state_json: Some(r#"{"view_mode":"grid"}"#.into()),
            sort_order: None,
        },
    )
    .await
    .unwrap();
    let b2 = BookmarkRepository::create_bookmark(
        &pool,
        &CreateBookmarkRequest {
            name: "Favorites".into(),
            target_route: "library".into(),
            focus_query_json: None,
            view_state_json: None,
            sort_order: None,
        },
    )
    .await
    .unwrap();

    let reordered = BookmarkRepository::reorder_bookmarks(&pool, &[b2.id.clone(), b1.id.clone()])
        .await
        .unwrap();
    assert_eq!(reordered[0].id, b2.id);
    assert_eq!(reordered[1].id, b1.id);

    let updated = BookmarkRepository::update_bookmark(
        &pool,
        &UpdateBookmarkRequest {
            id: b1.id.clone(),
            name: Some("Hi-Res Updated".into()),
            clear_view_state: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.name, "Hi-Res Updated");
    assert_eq!(updated.view_state_json, None);
    assert!(
        BookmarkRepository::delete_bookmark(&pool, &b2.id)
            .await
            .unwrap()
    );
    assert_eq!(
        BookmarkRepository::list_bookmarks(&pool)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn test_listen_later_isolation_dedup_status_note_and_promote() {
    let pool = open_test_database().await.unwrap();
    let (alb1_id, _) = seed_two_albums(&pool).await;

    let albums_before = CatalogQueryRepository::list_album_group_summaries(&pool, 100, 0, true)
        .await
        .unwrap()
        .len();
    let tracks_before = CatalogQueryRepository::list_all_present_tracks(&pool)
        .await
        .unwrap()
        .len();

    let ext = ListenLaterRepository::add_to_listen_later(
        &pool,
        &AddListenLaterRequest {
            source_kind: "external".into(),
            entity_type: "album".into(),
            entity_id: None,
            provider_id: Some("qobuz".into()),
            external_id: Some("qobuz-alb-999".into()),
            title: "A Love Supreme".into(),
            artist_name: "John Coltrane".into(),
            album_title: "A Love Supreme".into(),
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            track_count: Some(4),
            metadata_json: Some(r#"{"year":1965}"#.into()),
            note: "Listen tonight".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(ext.status, "pending");

    let ext_dup = ListenLaterRepository::add_to_listen_later(
        &pool,
        &AddListenLaterRequest {
            source_kind: "external".into(),
            entity_type: "album".into(),
            entity_id: None,
            provider_id: Some("QOBUZ".into()),
            external_id: Some("qobuz-alb-999".into()),
            title: "A Love Supreme".into(),
            artist_name: "John Coltrane".into(),
            album_title: "A Love Supreme".into(),
            cover_url: None,
            track_count: None,
            metadata_json: None,
            note: "Updated note".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(ext_dup.id, ext.id);
    assert_eq!(ext_dup.note, "Updated note");

    // External snapshot MUST NOT touch canonical_albums or track_sources
    assert_eq!(
        CatalogQueryRepository::list_album_group_summaries(&pool, 100, 0, true)
            .await
            .unwrap()
            .len(),
        albums_before
    );
    assert_eq!(
        CatalogQueryRepository::list_all_present_tracks(&pool)
            .await
            .unwrap()
            .len(),
        tracks_before
    );

    let lib_item = ListenLaterRepository::add_to_listen_later(
        &pool,
        &AddListenLaterRequest {
            source_kind: "library".into(),
            entity_type: "album".into(),
            entity_id: Some(alb1_id.clone()),
            provider_id: None,
            external_id: None,
            title: "Kind of Blue".into(),
            artist_name: "Miles Davis".into(),
            album_title: "Kind of Blue".into(),
            cover_url: None,
            track_count: Some(1),
            metadata_json: None,
            note: String::new(),
        },
    )
    .await
    .unwrap();
    let noted = ListenLaterRepository::update_listen_later_note(&pool, &lib_item.id, "Masterpiece")
        .await
        .unwrap();
    assert_eq!(noted.note, "Masterpiece");

    let listened = ListenLaterRepository::mark_listen_later_status(&pool, &lib_item.id, "listened")
        .await
        .unwrap();
    assert_eq!(listened.status, "listened");
    assert!(listened.listened_at.is_some());

    assert_eq!(
        ListenLaterRepository::list_listen_later(&pool, Some("pending"))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ListenLaterRepository::list_listen_later(&pool, Some("listened"))
            .await
            .unwrap()
            .len(),
        1
    );

    let promoted = ListenLaterRepository::mark_listen_later_promoted(&pool, &ext.id, &alb1_id)
        .await
        .unwrap();
    assert_eq!(
        promoted.promoted_entity_id.as_deref(),
        Some(alb1_id.as_str())
    );
    assert_eq!(promoted.status, "listened");

    let resolved =
        ListenLaterRepository::resolve_promoted_entity_id(&pool, "album", "local", "local:alb-1")
            .await
            .unwrap();
    assert_eq!(resolved.as_deref(), Some(alb1_id.as_str()));

    assert!(
        ListenLaterRepository::remove_listen_later(&pool, &lib_item.id)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn test_album_merge_preserves_preference_and_remaps_listen_later() {
    let pool = open_test_database().await.unwrap();
    let (target_id, source_id) = seed_two_albums(&pool).await;

    PreferenceRepository::set_entity_preference(&pool, "album_group", &source_id, 1)
        .await
        .unwrap();
    let ll = ListenLaterRepository::add_to_listen_later(
        &pool,
        &AddListenLaterRequest {
            source_kind: "library".into(),
            entity_type: "album".into(),
            entity_id: Some(source_id.clone()),
            provider_id: None,
            external_id: None,
            title: "Kind of Blue (Alt)".into(),
            artist_name: "Miles Davis".into(),
            album_title: "Kind of Blue (Alt)".into(),
            cover_url: None,
            track_count: Some(1),
            metadata_json: None,
            note: "Keep on merge".into(),
        },
    )
    .await
    .unwrap();

    LibraryRepository::merge_canonical_albums(&pool, &target_id, &source_id)
        .await
        .unwrap();

    let merged_album = LibraryRepository::find_canonical_album_by_id(&pool, &target_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(merged_album.preference, 1);

    let remapped_ll = ListenLaterRepository::get_listen_later_item(&pool, &ll.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remapped_ll.entity_id.as_deref(), Some(target_id.as_str()));
}
