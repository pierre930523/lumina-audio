use core_db::open_test_database;
use core_db::repository::library::{ArtworkCacheEntry, LibraryRepository};
use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource};

#[tokio::test]
async fn test_artwork_cache_overrides_merge_and_delete_cascade() {
    let pool = open_test_database().await.unwrap();
    let artist =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Art Artist", None, None, None)
            .await
            .unwrap();

    let mut alb1 = CanonicalAlbum::new("Art Album 1", "Art Artist").unwrap();
    alb1.id = "alb-art-1".into();
    let ver1 = AlbumVersion::new(
        &alb1.id,
        ProviderKind::Local,
        "v-art-1",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb1.add_version(ver1.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb1, Some(&artist.id))
        .await
        .unwrap();
    let trk1 = TrackSource::new(
        &ver1.id,
        ProviderKind::Local,
        "D:/Art/01.flac",
        "Art Track 1",
        1,
        1,
        120_000,
        AudioFormat::cd_quality(),
    )
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk1)
        .await
        .unwrap();

    let mut alb2 = CanonicalAlbum::new("Art Album 2", "Art Artist")
        .unwrap()
        .with_album_artist("Art Album Artist");
    alb2.id = "alb-art-2".into();
    let ver2 = AlbumVersion::new(
        &alb2.id,
        ProviderKind::Qobuz,
        "q-art-2",
        AudioFormat::cd_quality(),
    )
    .unwrap();
    alb2.add_version(ver2);
    LibraryRepository::insert_canonical_album(&pool, &alb2, Some(&artist.id))
        .await
        .unwrap();

    // Artwork cache CRUD & invalidation
    let entry_trk = ArtworkCacheEntry {
        cache_key: "trk:1:256".into(),
        track_id: Some(trk1.id.clone()),
        album_id: None,
        source_kind: "embedded".into(),
        mime_type: Some("image/webp".into()),
        width: Some(256),
        height: Some(256),
        max_dim: 256,
        cache_path: "C:/cache/t1_256.webp".into(),
        source_mtime: Some(500),
        updated_at: String::new(),
    };
    LibraryRepository::upsert_artwork_cache(&pool, &entry_trk)
        .await
        .unwrap();
    let got_trk = LibraryRepository::get_artwork_cache(&pool, "trk:1:256")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got_trk.cache_path, "C:/cache/t1_256.webp");

    let invalidated = LibraryRepository::invalidate_artwork_cache_for_track(&pool, &trk1.id)
        .await
        .unwrap();
    assert_eq!(invalidated, vec!["C:/cache/t1_256.webp".to_string()]);
    assert!(
        LibraryRepository::get_artwork_cache(&pool, "trk:1:256")
            .await
            .unwrap()
            .is_none()
    );

    // Album cache + delete_artwork_cache + clear_artwork_cache
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "alb:1:512".into(),
            track_id: None,
            album_id: Some(alb1.id.clone()),
            source_kind: "cover".into(),
            mime_type: Some("image/jpeg".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/a1_512.jpg".into(),
            source_mtime: None,
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "standalone:ph".into(),
            track_id: None,
            album_id: None,
            source_kind: "placeholder".into(),
            mime_type: None,
            width: None,
            height: None,
            max_dim: 0,
            cache_path: "C:/cache/ph.png".into(),
            source_mtime: None,
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(
        LibraryRepository::delete_artwork_cache(&pool, "standalone:ph")
            .await
            .unwrap()
    );
    assert!(
        !LibraryRepository::delete_artwork_cache(&pool, "standalone:ph")
            .await
            .unwrap()
    );

    // Overrides validation & CRUD
    assert!(
        LibraryRepository::set_artwork_override(&pool, "invalid", "x", "y")
            .await
            .is_err()
    );
    LibraryRepository::set_artwork_override(&pool, "album", &alb2.id, "D:/Covers/custom2.jpg")
        .await
        .unwrap();
    assert_eq!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb2.id)
            .await
            .unwrap()
            .unwrap()
            .image_path,
        "D:/Covers/custom2.jpg"
    );

    // merge_canonical_albums migrates album_artist and album artwork_override from alb2 -> alb1
    assert!(
        LibraryRepository::merge_canonical_albums(&pool, &alb1.id, &alb2.id)
            .await
            .unwrap()
    );
    let merged_alb = LibraryRepository::find_canonical_album_by_id(&pool, &alb1.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(merged_alb.album_artist.as_deref(), Some("Art Album Artist"));
    assert_eq!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb1.id)
            .await
            .unwrap()
            .unwrap()
            .image_path,
        "D:/Covers/custom2.jpg"
    );
    assert!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb2.id)
            .await
            .unwrap()
            .is_none()
    );
    // Stale target album artwork_cache was invalidated when alb2's override was adopted
    assert!(
        LibraryRepository::get_artwork_cache(&pool, "alb:1:512")
            .await
            .unwrap()
            .is_none()
    );

    // Insert fresh post-merge cache entry for alb1, then verify delete_canonical_album cascades it
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "alb:1:user:512".into(),
            track_id: None,
            album_id: Some(alb1.id.clone()),
            source_kind: "user".into(),
            mime_type: Some("image/jpeg".into()),
            width: Some(512),
            height: Some(512),
            max_dim: 512,
            cache_path: "C:/cache/a1_user_512.jpg".into(),
            source_mtime: None,
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();

    // delete_canonical_album cascades artwork_cache & cleans artwork_overrides
    LibraryRepository::delete_canonical_album(&pool, &alb1.id)
        .await
        .unwrap();
    assert!(
        LibraryRepository::get_artwork_cache(&pool, "alb:1:user:512")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        LibraryRepository::get_artwork_override(&pool, "album", &alb1.id)
            .await
            .unwrap()
            .is_none()
    );

    // clear_artwork_cache returns any remaining paths and empties table
    LibraryRepository::upsert_artwork_cache(
        &pool,
        &ArtworkCacheEntry {
            cache_key: "temp:1".into(),
            track_id: None,
            album_id: None,
            source_kind: "user".into(),
            mime_type: Some("image/png".into()),
            width: Some(128),
            height: Some(128),
            max_dim: 128,
            cache_path: "C:/cache/temp1.png".into(),
            source_mtime: None,
            updated_at: String::new(),
        },
    )
    .await
    .unwrap();
    let cleared = LibraryRepository::clear_artwork_cache(&pool).await.unwrap();
    assert_eq!(cleared, vec!["C:/cache/temp1.png".to_string()]);
    assert!(
        LibraryRepository::clear_artwork_cache(&pool)
            .await
            .unwrap()
            .is_empty()
    );
}
