use core_db::repository::album_assets::NewAlbumAsset;
use core_db::{AlbumAssetRepository, ImmediateTx, LibraryRepository, open_test_database};
use core_types::{
    AlbumAssetKind, AlbumAssetRole, AlbumAssetSourceKind, AlbumVersion, AudioCodec, AudioFormat,
    CanonicalAlbum, ProviderKind, TrackSource,
};

async fn seed_album_version_and_track(
    pool: &sqlx::SqlitePool,
    album_id: &str,
    version_id: &str,
    track_id: &str,
    quality_score: i64,
) {
    let album = CanonicalAlbum::with_id(album_id, format!("Album {album_id}"), "Test Artist")
        .unwrap()
        .with_album_artist("Test Artist");
    let _ = LibraryRepository::insert_canonical_album(pool, &album, None).await;

    let fmt = AudioFormat {
        codec: AudioCodec::Flac,
        sample_rate_hz: 96_000,
        bit_depth: 24,
        channels: 2,
        is_dsd: false,
    };
    let mut version = AlbumVersion::new(
        album_id,
        ProviderKind::Local,
        format!("ext-{version_id}"),
        fmt.clone(),
    )
    .unwrap();
    version.id = version_id.to_string();
    LibraryRepository::insert_album_version(pool, &version)
        .await
        .unwrap();

    sqlx::query("UPDATE album_versions SET quality_score = ? WHERE id = ?")
        .bind(quality_score)
        .bind(version_id)
        .execute(pool)
        .await
        .unwrap();

    let mut track = TrackSource::new(
        version_id,
        ProviderKind::Local,
        format!("/music/{album_id}/{version_id}/{track_id}.flac"),
        "Track 1",
        1,
        1,
        180_000,
        fmt,
    )
    .unwrap();
    track.id = track_id.to_string();
    LibraryRepository::insert_track_source(pool, &track)
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn file_asset(
    kind: AlbumAssetKind,
    role: AlbumAssetRole,
    path: &str,
    mime: &str,
    dims: Option<(u32, u32)>,
    size: u64,
    name: &str,
    sort_order: i64,
) -> NewAlbumAsset {
    NewAlbumAsset {
        asset_kind: kind,
        source_kind: AlbumAssetSourceKind::File,
        role,
        file_path: Some(path.into()),
        embedded_track_id: None,
        embedded_pic_index: None,
        mime_type: mime.into(),
        width: dims.map(|(w, _)| w),
        height: dims.map(|(_, h)| h),
        file_size: Some(size),
        display_name: name.into(),
        sort_order,
    }
}

#[tokio::test]
async fn test_album_assets_schema_has_zero_blob_columns() {
    let pool = open_test_database().await.unwrap();
    let cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(album_assets)")
            .fetch_all(&pool)
            .await
            .unwrap();

    assert!(!cols.is_empty(), "album_assets table must exist");
    for (_, name, col_type, _, _, _) in &cols {
        assert!(
            !col_type.to_ascii_uppercase().contains("BLOB"),
            "album_assets column '{name}' must NEVER be a BLOB (got '{col_type}')"
        );
        let lower_name = name.to_ascii_lowercase();
        assert!(
            lower_name != "data" && lower_name != "bytes" && lower_name != "blob",
            "album_assets must remain metadata-only (unexpected column '{name}')"
        );
    }
}

#[tokio::test]
async fn test_replace_album_version_assets_idempotency_and_pruning() {
    let pool = open_test_database().await.unwrap();
    seed_album_version_and_track(&pool, "alb-1", "ver-1", "trk-1", 100).await;

    let initial = vec![
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Front,
            "/music/alb-1/cover.jpg",
            "image/jpeg",
            Some((1000, 1000)),
            120_000,
            "cover.jpg",
            0,
        ),
        // Duplicate path in input slice should deduplicate cleanly.
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Front,
            "/music/alb-1/cover.jpg",
            "image/jpeg",
            Some((1000, 1000)),
            120_000,
            "cover.jpg",
            1,
        ),
        file_asset(
            AlbumAssetKind::Pdf,
            AlbumAssetRole::Booklet,
            "/music/alb-1/Scans/booklet.pdf",
            "application/pdf",
            None,
            450_000,
            "booklet.pdf",
            2,
        ),
        NewAlbumAsset {
            asset_kind: AlbumAssetKind::Image,
            source_kind: AlbumAssetSourceKind::Embedded,
            role: AlbumAssetRole::Back,
            file_path: None,
            embedded_track_id: Some("trk-1".into()),
            embedded_pic_index: Some(0),
            mime_type: "image/png".into(),
            width: Some(800),
            height: Some(800),
            file_size: Some(90_000),
            display_name: "Embedded Back Cover #1".into(),
            sort_order: 3,
        },
    ];

    let inserted = AlbumAssetRepository::replace_album_version_assets(&pool, "ver-1", &initial)
        .await
        .unwrap();
    assert_eq!(inserted, 3);

    let first_resp = AlbumAssetRepository::get_album_assets(&pool, "ver-1")
        .await
        .unwrap();
    assert_eq!(first_resp.total_count, 3);
    assert_eq!(first_resp.pdfs.len(), 1);
    assert_eq!(first_resp.images.len(), 2);
    let cover_id_before = first_resp.images[0].id.clone();
    let cover_created_before = first_resp.images[0].created_at.clone();
    let pdf_id_before = first_resp.pdfs[0].id.clone();

    let updated = vec![
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Front,
            "/music/alb-1/cover.jpg",
            "image/jpeg",
            Some((1500, 1500)),
            250_000,
            "cover.jpg",
            0,
        ),
        file_asset(
            AlbumAssetKind::Pdf,
            AlbumAssetRole::Booklet,
            "/music/alb-1/Scans/booklet.pdf",
            "application/pdf",
            None,
            450_000,
            "booklet.pdf",
            1,
        ),
    ];

    let mut tx = ImmediateTx::begin(&pool).await.unwrap();
    let kept = AlbumAssetRepository::replace_album_version_assets_tx(tx.conn(), "ver-1", &updated)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(kept, 2);

    let second_resp = AlbumAssetRepository::get_album_assets(&pool, "ver-1")
        .await
        .unwrap();
    assert_eq!(second_resp.total_count, 2);
    assert_eq!(second_resp.images.len(), 1);
    assert_eq!(second_resp.images[0].id, cover_id_before);
    assert_eq!(second_resp.images[0].created_at, cover_created_before);
    assert_eq!(second_resp.images[0].width, Some(1500));
    assert_eq!(second_resp.images[0].file_size, Some(250_000));
    assert_eq!(second_resp.pdfs[0].id, pdf_id_before);

    let fetched = AlbumAssetRepository::get_asset_by_id(&pool, &pdf_id_before)
        .await
        .unwrap()
        .expect("asset should exist by id");
    assert_eq!(fetched.display_name, "booklet.pdf");
    assert!(
        AlbumAssetRepository::get_asset_by_id(&pool, "non-existent")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn test_get_album_assets_role_sorting_and_tiebreakers() {
    let pool = open_test_database().await.unwrap();
    seed_album_version_and_track(&pool, "alb-sort", "ver-sort", "trk-sort", 100).await;

    let assets = vec![
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Other,
            "/m/z.webp",
            "image/webp",
            Some((10, 10)),
            10,
            "z_other.webp",
            0,
        ),
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Booklet,
            "/m/p2.jpg",
            "image/jpeg",
            Some((10, 10)),
            10,
            "page02.jpg",
            5,
        ),
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Booklet,
            "/m/p1.jpg",
            "image/jpeg",
            Some((10, 10)),
            10,
            "page01.jpg",
            5,
        ),
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Media,
            "/m/d1.png",
            "image/png",
            Some((10, 10)),
            10,
            "disc1.png",
            99,
        ),
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Back,
            "/m/back.png",
            "image/png",
            Some((10, 10)),
            10,
            "back.png",
            50,
        ),
        file_asset(
            AlbumAssetKind::Image,
            AlbumAssetRole::Front,
            "/m/cov.jpg",
            "image/jpeg",
            Some((10, 10)),
            10,
            "cover.jpg",
            100,
        ),
    ];

    AlbumAssetRepository::replace_album_version_assets(&pool, "ver-sort", &assets)
        .await
        .unwrap();

    let resp = AlbumAssetRepository::get_album_assets(&pool, "ver-sort")
        .await
        .unwrap();
    let ordered: Vec<(AlbumAssetRole, &str)> = resp
        .images
        .iter()
        .map(|a| (a.role, a.display_name.as_str()))
        .collect();
    assert_eq!(
        ordered,
        vec![
            (AlbumAssetRole::Front, "cover.jpg"),
            (AlbumAssetRole::Back, "back.png"),
            (AlbumAssetRole::Media, "disc1.png"),
            (AlbumAssetRole::Booklet, "page01.jpg"),
            (AlbumAssetRole::Booklet, "page02.jpg"),
            (AlbumAssetRole::Other, "z_other.webp"),
        ]
    );
}

#[tokio::test]
async fn test_get_album_assets_canonical_album_id_fallback() {
    let pool = open_test_database().await.unwrap();
    seed_album_version_and_track(&pool, "alb-fb", "ver-low", "trk-low", 50).await;
    seed_album_version_and_track(&pool, "alb-fb", "ver-high", "trk-high", 200).await;

    sqlx::query("UPDATE canonical_albums SET primary_version_id = ? WHERE id = ?")
        .bind("ver-high")
        .bind("alb-fb")
        .execute(&pool)
        .await
        .unwrap();

    AlbumAssetRepository::replace_album_version_assets(
        &pool,
        "ver-low",
        &[file_asset(
            AlbumAssetKind::Pdf,
            AlbumAssetRole::Booklet,
            "/music/low/booklet.pdf",
            "application/pdf",
            None,
            100,
            "low_booklet.pdf",
            0,
        )],
    )
    .await
    .unwrap();

    AlbumAssetRepository::replace_album_version_assets(
        &pool,
        "ver-high",
        &[file_asset(
            AlbumAssetKind::Pdf,
            AlbumAssetRole::Booklet,
            "/music/high/booklet.pdf",
            "application/pdf",
            None,
            200,
            "high_booklet.pdf",
            0,
        )],
    )
    .await
    .unwrap();

    let low = AlbumAssetRepository::get_album_assets(&pool, "ver-low")
        .await
        .unwrap();
    assert_eq!(low.album_version_id, "ver-low");
    assert_eq!(low.pdfs[0].display_name, "low_booklet.pdf");

    let by_album = AlbumAssetRepository::get_album_assets(&pool, "alb-fb")
        .await
        .unwrap();
    assert_eq!(by_album.album_version_id, "ver-high");
    assert_eq!(by_album.pdfs[0].display_name, "high_booklet.pdf");

    sqlx::query("UPDATE canonical_albums SET primary_version_id = NULL WHERE id = ?")
        .bind("alb-fb")
        .execute(&pool)
        .await
        .unwrap();
    let fallback = AlbumAssetRepository::get_album_assets(&pool, "alb-fb")
        .await
        .unwrap();
    assert_eq!(fallback.album_version_id, "ver-high");
    assert_eq!(fallback.pdfs[0].display_name, "high_booklet.pdf");

    let unknown = AlbumAssetRepository::get_album_assets(&pool, "does-not-exist")
        .await
        .unwrap();
    assert_eq!(unknown.total_count, 0);
}
