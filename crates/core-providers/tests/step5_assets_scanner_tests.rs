use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;

use core_db::repository::album_assets::NewAlbumAsset;
use core_db::{AlbumAssetRepository, LibraryRepository, open_test_database};
use core_providers::{
    IngestionConfig, IngestionPipeline, classify_asset_role, extract_embedded_asset_descriptors,
    index_assets_for_album_version, read_album_asset_bytes, resolve_safe_asset_file_path,
    scan_album_dir_assets,
};
use core_types::{
    AlbumAssetKind, AlbumAssetRole, AlbumAssetSourceKind, AlbumVersion, AudioCodec, AudioFormat,
    CanonicalAlbum, ExtractedPicture, PictureType, ProviderKind, TrackSource,
};
use image::{ImageFormat, RgbImage};
use tempfile::tempdir;

fn write_test_image(path: &Path, width: u32, height: u32, format: ImageFormat) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    RgbImage::new(width, height)
        .save_with_format(path, format)
        .unwrap();
}

fn encode_test_image_bytes(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    RgbImage::new(width, height)
        .write_to(&mut cursor, format)
        .unwrap();
    cursor.into_inner()
}

fn write_minimal_wav(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut f = fs::File::create(path).unwrap();
    let data_size: u32 = 4;
    let riff_size: u32 = 36 + data_size;
    f.write_all(b"RIFF").unwrap();
    f.write_all(&riff_size.to_le_bytes()).unwrap();
    f.write_all(b"WAVEfmt ").unwrap();
    f.write_all(&16u32.to_le_bytes()).unwrap();
    f.write_all(&1u16.to_le_bytes()).unwrap();
    f.write_all(&2u16.to_le_bytes()).unwrap();
    f.write_all(&44_100u32.to_le_bytes()).unwrap();
    f.write_all(&(44_100u32 * 4).to_le_bytes()).unwrap();
    f.write_all(&4u16.to_le_bytes()).unwrap();
    f.write_all(&16u16.to_le_bytes()).unwrap();
    f.write_all(b"data").unwrap();
    f.write_all(&data_size.to_le_bytes()).unwrap();
    f.write_all(&[0u8; 4]).unwrap();
    f.flush().unwrap();
}

async fn seed_version(
    pool: &core_db::SqlitePool,
    album_id: &str,
    version_id: &str,
    track_path: &Path,
) {
    let album = CanonicalAlbum::with_id(album_id, "Asset Test Album", "Asset Artist")
        .unwrap()
        .with_album_artist("Asset Artist");
    LibraryRepository::insert_canonical_album(pool, &album, None)
        .await
        .unwrap();

    let fmt = AudioFormat {
        codec: AudioCodec::Wav,
        sample_rate_hz: 44_100,
        bit_depth: 16,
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

    let mut track = TrackSource::new(
        version_id,
        ProviderKind::Local,
        track_path.to_string_lossy().to_string(),
        "Track 1",
        1,
        1,
        1000,
        fmt,
    )
    .unwrap();
    track.id = "trk-asset-1".to_string();
    LibraryRepository::insert_track_source(pool, &track)
        .await
        .unwrap();
}

#[test]
fn test_classify_asset_role_heuristics() {
    assert_eq!(
        classify_asset_role("booklet.pdf", true),
        AlbumAssetRole::Booklet
    );
    assert_eq!(
        classify_asset_role("cover.pdf", true),
        AlbumAssetRole::Booklet
    );
    assert_eq!(
        classify_asset_role("cover.jpg", false),
        AlbumAssetRole::Front
    );
    assert_eq!(
        classify_asset_role("Folder.PNG", false),
        AlbumAssetRole::Front
    );
    assert_eq!(
        classify_asset_role("Front_Scan.jpg", false),
        AlbumAssetRole::Front
    );
    assert_eq!(classify_asset_role("Back.png", false), AlbumAssetRole::Back);
    assert_eq!(
        classify_asset_role("back_cover.jpg", false),
        AlbumAssetRole::Back
    );
    assert_eq!(
        classify_asset_role("rear_tray.jpeg", false),
        AlbumAssetRole::Back
    );
    assert_eq!(
        classify_asset_role("disc1_cd.png", false),
        AlbumAssetRole::Media
    );
    assert_eq!(
        classify_asset_role("Vinyl_SideA.jpg", false),
        AlbumAssetRole::Media
    );
    assert_eq!(classify_asset_role("CD2.jpg", false), AlbumAssetRole::Media);
    assert_eq!(
        classify_asset_role("liner_notes.jpg", false),
        AlbumAssetRole::Booklet
    );
    assert_eq!(
        classify_asset_role("page_03.png", false),
        AlbumAssetRole::Booklet
    );
    assert_eq!(
        classify_asset_role("scan01.webp", false),
        AlbumAssetRole::Booklet
    );
    assert_eq!(
        classify_asset_role("other.webp", false),
        AlbumAssetRole::Other
    );
    assert_eq!(
        classify_asset_role("band_photo.jpg", false),
        AlbumAssetRole::Other
    );
}

#[test]
fn test_scan_album_dir_assets_dimensions_roles_and_depth_bounds() {
    let dir = tempdir().unwrap();
    let album_dir = dir.path();

    write_test_image(&album_dir.join("cover.jpg"), 120, 80, ImageFormat::Jpeg);
    write_test_image(&album_dir.join("Back.png"), 100, 90, ImageFormat::Png);
    fs::create_dir_all(album_dir.join("Scans")).unwrap();
    let pdf_bytes = b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
    fs::write(album_dir.join("Scans").join("booklet.pdf"), pdf_bytes).unwrap();
    write_test_image(
        &album_dir.join("Artwork/disc1_cd.png"),
        64,
        64,
        ImageFormat::Png,
    );
    write_test_image(
        &album_dir.join("Covers/other.webp"),
        48,
        32,
        ImageFormat::WebP,
    );

    // Must be ignored (hidden, depth > 1, non-whitelisted dir, non-asset extension):
    write_test_image(
        &album_dir.join(".hidden_cover.jpg"),
        16,
        16,
        ImageFormat::Jpeg,
    );
    write_test_image(
        &album_dir.join("Scans/nested/too_deep.png"),
        16,
        16,
        ImageFormat::Png,
    );
    write_test_image(
        &album_dir.join("Extras/ignored.png"),
        16,
        16,
        ImageFormat::Png,
    );
    fs::write(album_dir.join("notes.txt"), b"not an asset").unwrap();

    let discovered = scan_album_dir_assets(album_dir);
    assert_eq!(discovered.len(), 5);

    let summary: Vec<_> = discovered
        .iter()
        .map(|a| {
            (
                a.display_name.as_str(),
                a.asset_kind,
                a.role,
                a.width,
                a.height,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "cover.jpg",
                AlbumAssetKind::Image,
                AlbumAssetRole::Front,
                Some(120),
                Some(80)
            ),
            (
                "Back.png",
                AlbumAssetKind::Image,
                AlbumAssetRole::Back,
                Some(100),
                Some(90)
            ),
            (
                "disc1_cd.png",
                AlbumAssetKind::Image,
                AlbumAssetRole::Media,
                Some(64),
                Some(64)
            ),
            (
                "booklet.pdf",
                AlbumAssetKind::Pdf,
                AlbumAssetRole::Booklet,
                None,
                None
            ),
            (
                "other.webp",
                AlbumAssetKind::Image,
                AlbumAssetRole::Other,
                Some(48),
                Some(32)
            ),
        ]
    );

    let pdf = discovered
        .iter()
        .find(|a| a.asset_kind == AlbumAssetKind::Pdf)
        .unwrap();
    assert_eq!(pdf.mime_type, "application/pdf");
    assert_eq!(pdf.file_size, Some(pdf_bytes.len() as u64));
}

#[test]
fn test_extract_embedded_asset_descriptors_header_only_dimensions() {
    let png_bytes = encode_test_image_bytes(32, 24, ImageFormat::Png);
    let jpg_bytes = encode_test_image_bytes(40, 20, ImageFormat::Jpeg);
    let pictures = vec![
        ExtractedPicture {
            picture_type: PictureType::FrontCover,
            mime_type: "image/png".into(),
            data: png_bytes.clone(),
        },
        ExtractedPicture {
            picture_type: PictureType::BackCover,
            mime_type: "".into(),
            data: jpg_bytes.clone(),
        },
        ExtractedPicture {
            picture_type: PictureType::Media,
            mime_type: "image/png".into(),
            data: png_bytes.clone(),
        },
        ExtractedPicture {
            picture_type: PictureType::LeafletPage,
            mime_type: "image/png".into(),
            data: png_bytes.clone(),
        },
    ];

    let descs = extract_embedded_asset_descriptors("trk-1", Path::new("/music/01.flac"), &pictures);
    assert_eq!(descs.len(), 4);
    assert_eq!(
        (descs[0].role, descs[0].width, descs[0].height),
        (AlbumAssetRole::Front, Some(32), Some(24))
    );
    assert_eq!(descs[0].file_size, png_bytes.len() as u64);
    assert_eq!(
        (
            descs[1].role,
            descs[1].mime_type.as_str(),
            descs[1].width,
            descs[1].height
        ),
        (AlbumAssetRole::Back, "image/jpeg", Some(40), Some(20))
    );
    assert_eq!(descs[2].role, AlbumAssetRole::Media);
    assert_eq!(descs[3].role, AlbumAssetRole::Booklet);
}

#[tokio::test]
async fn test_index_safe_read_and_security_rejections() {
    let dir = tempdir().unwrap();
    let album_dir = dir.path().join("AlbumA");
    fs::create_dir_all(album_dir.join("Scans")).unwrap();

    let wav_path = album_dir.join("01 - Intro.wav");
    write_minimal_wav(&wav_path);
    write_test_image(&album_dir.join("cover.jpg"), 80, 60, ImageFormat::Jpeg);
    let pdf_bytes = b"%PDF-1.4\n%LuminaBooklet\n%%EOF\n";
    fs::write(album_dir.join("Scans/booklet.pdf"), pdf_bytes).unwrap();
    fs::write(dir.path().join("secret.pdf"), b"%PDF-1.4\nSECRET\n").unwrap();
    let notes_txt = album_dir.join("notes.txt");
    fs::write(&notes_txt, b"plain text").unwrap();

    let pool = open_test_database().await.unwrap();
    seed_version(&pool, "alb-sec", "ver-sec", &wav_path).await;

    let count = index_assets_for_album_version(
        &pool,
        "ver-sec",
        std::slice::from_ref(&album_dir),
        &[("trk-asset-1".to_string(), wav_path.clone())],
    )
    .await
    .unwrap();
    assert_eq!(count, 2);

    let resp = AlbumAssetRepository::get_album_assets(&pool, "alb-sec")
        .await
        .unwrap();
    assert_eq!((resp.pdfs.len(), resp.images.len()), (1, 1));

    let pdf_id = &resp.pdfs[0].id;
    let (mime, name, resolved) = resolve_safe_asset_file_path(&pool, pdf_id).await.unwrap();
    assert_eq!(
        (mime.as_str(), name.as_str(), resolved.is_file()),
        ("application/pdf", "booklet.pdf", true)
    );

    let (read_mime, read_name, bytes) = read_album_asset_bytes(&pool, pdf_id).await.unwrap();
    assert_eq!(
        (read_mime.as_str(), read_name.as_str(), bytes.as_slice()),
        ("application/pdf", "booklet.pdf", pdf_bytes.as_slice())
    );

    assert!(
        resolve_safe_asset_file_path(&pool, "unregistered-id")
            .await
            .is_err()
    );
    assert!(
        read_album_asset_bytes(&pool, "unregistered-id")
            .await
            .is_err()
    );

    let bad = |kind, path: String, mime: &str, name: &str, sort: i64| NewAlbumAsset {
        asset_kind: kind,
        source_kind: AlbumAssetSourceKind::File,
        role: AlbumAssetRole::Booklet,
        file_path: Some(path),
        embedded_track_id: None,
        embedded_pic_index: None,
        mime_type: mime.into(),
        width: None,
        height: None,
        file_size: Some(10),
        display_name: name.into(),
        sort_order: sort,
    };

    AlbumAssetRepository::replace_album_version_assets(
        &pool,
        "ver-sec",
        &[
            bad(
                AlbumAssetKind::Pdf,
                format!("{}/../secret.pdf", album_dir.to_string_lossy()),
                "application/pdf",
                "traversal.pdf",
                0,
            ),
            bad(
                AlbumAssetKind::Pdf,
                notes_txt.to_string_lossy().into(),
                "application/pdf",
                "notes.txt",
                1,
            ),
            bad(
                AlbumAssetKind::Image,
                album_dir.to_string_lossy().into(),
                "image/png",
                "dir_as_image",
                2,
            ),
        ],
    )
    .await
    .unwrap();

    let tampered = AlbumAssetRepository::get_album_assets(&pool, "ver-sec")
        .await
        .unwrap();
    for asset in tampered.pdfs.iter().chain(tampered.images.iter()) {
        assert!(
            resolve_safe_asset_file_path(&pool, &asset.id)
                .await
                .is_err()
        );
        assert!(read_album_asset_bytes(&pool, &asset.id).await.is_err());
    }
}

#[tokio::test]
async fn test_ingestion_pipeline_indexes_album_assets_on_commit() {
    let dir = tempdir().unwrap();
    let album_dir = dir.path().join("Artist - Debut");
    fs::create_dir_all(album_dir.join("Scans")).unwrap();

    write_minimal_wav(&album_dir.join("01 - Opening.wav"));
    write_test_image(&album_dir.join("cover.jpg"), 64, 64, ImageFormat::Jpeg);
    write_test_image(&album_dir.join("Back.png"), 64, 64, ImageFormat::Png);
    fs::write(album_dir.join("Scans/booklet.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

    let pool = open_test_database().await.unwrap();
    let pipeline = IngestionPipeline::new(pool.clone(), IngestionConfig::default());
    let summary = pipeline.scan_root(dir.path(), "local").await.unwrap();
    assert_eq!(summary.added, 1);

    let albums = core_db::CatalogQueryRepository::list_album_summaries(&pool, 10, 0)
        .await
        .unwrap();
    assert_eq!(albums.len(), 1);

    let assets = AlbumAssetRepository::get_album_assets(&pool, &albums[0].id)
        .await
        .unwrap();
    assert_eq!(assets.pdfs.len(), 1);
    assert_eq!(assets.images.len(), 2);
    assert_eq!(assets.images[0].role, AlbumAssetRole::Front);
    assert_eq!(assets.images[1].role, AlbumAssetRole::Back);
    assert_eq!(assets.pdfs[0].display_name, "booklet.pdf");
}
