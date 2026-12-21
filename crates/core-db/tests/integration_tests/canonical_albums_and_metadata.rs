use core_db::open_test_database;
use core_db::repository::library::{LibraryRepository, normalize_match_key};
use core_db::repository::profile::ProfileRepository;
use core_db::search::{rebuild_search_index, search_library, sync_album_fts};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, Profile, ProviderKind, TrackSource,
};

#[tokio::test]
async fn test_canonical_album_cross_source_match_merge_dedup_and_details() {
    let pool = open_test_database().await.unwrap();

    assert_eq!(
        normalize_match_key("  The Dark Side of the Moon! "),
        "the dark side of the moon"
    );

    let prof = ProfileRepository::create_profile(
        &pool,
        &Profile {
            id: "prof-dedup".into(),
            name: "Dedup User".into(),
            avatar_color: "#FF9500".into(),
            is_default: true,
        },
    )
    .await
    .unwrap();

    let primary_artist = LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "Pink Floyd",
        Some("mb-art-pf"),
        Some("British rock band"),
        None,
    )
    .await
    .unwrap();

    let producer =
        LibraryRepository::upsert_artist_by_mbid_or_name(&pool, "Alan Parsons", None, None, None)
            .await
            .unwrap();

    // Source 1: Local FLAC album
    let mut alb1 = CanonicalAlbum::new("Dark Side of the Moon", "Pink Floyd")
        .unwrap()
        .with_release_year(1973)
        .unwrap();
    alb1.id = "alb-local".into();
    let ver1 = AlbumVersion::new(
        &alb1.id,
        ProviderKind::Local,
        "loc-dsotm",
        AudioFormat::pcm(AudioCodec::Flac, 96000, 24, 2).unwrap(),
    )
    .unwrap()
    .with_edition_label("2011 Remaster");
    alb1.add_version(ver1.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb1, Some(&primary_artist.id))
        .await
        .unwrap();

    let trk1 = TrackSource::new(
        &ver1.id,
        ProviderKind::Local,
        "loc-time",
        "Time",
        1,
        4,
        413_000,
        AudioFormat::pcm(AudioCodec::Flac, 96000, 24, 2).unwrap(),
    )
    .unwrap()
    .with_isrc("GBAYE7300004")
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk1)
        .await
        .unwrap();

    // Source 2: Qobuz album with punctuation difference, UPC + MBID
    let mut alb2 = CanonicalAlbum::new("Dark Side of the Moon!", "Pink Floyd")
        .unwrap()
        .with_musicbrainz_id("mb-rg-dsotm");
    alb2.id = "alb-qobuz".into();
    let ver2 = AlbumVersion::new(
        &alb2.id,
        ProviderKind::Qobuz,
        "qobuz-dsotm",
        AudioFormat::pcm(AudioCodec::Flac, 192000, 24, 2).unwrap(),
    )
    .unwrap()
    .with_edition_label("Hi-Res 24/192");
    alb2.add_version(ver2.clone());
    LibraryRepository::insert_canonical_album(&pool, &alb2, Some(&primary_artist.id))
        .await
        .unwrap();
    LibraryRepository::update_canonical_album_metadata(
        &pool,
        &alb2.id,
        Some("5099902987620"),
        None,
        Some("Iconic 1973 concept album"),
        Some("https://example.com/dsotm.jpg"),
    )
    .await
    .unwrap();

    let trk2 = TrackSource::new(
        &ver2.id,
        ProviderKind::Qobuz,
        "q-time",
        "Time",
        1,
        4,
        413_000,
        AudioFormat::pcm(AudioCodec::Flac, 192000, 24, 2).unwrap(),
    )
    .unwrap()
    .with_isrc("GBAYE7300004")
    .unwrap();
    LibraryRepository::insert_track_source(&pool, &trk2)
        .await
        .unwrap();

    // Credits & favorites on both before merge (including overlapping credit & favorite)
    let c1 = LibraryRepository::upsert_album_credit(&pool, &alb1.id, &producer.id, "Engineer")
        .await
        .unwrap();
    let c1_dup = LibraryRepository::upsert_album_credit(&pool, &alb1.id, &producer.id, "Engineer")
        .await
        .unwrap();
    assert_eq!(c1, c1_dup);
    LibraryRepository::upsert_album_credit(&pool, &alb2.id, &producer.id, "Engineer")
        .await
        .unwrap();
    LibraryRepository::upsert_album_credit(&pool, &alb2.id, &producer.id, "Producer")
        .await
        .unwrap();

    LibraryRepository::add_favorite(&pool, &prof.id, "album", &alb1.id)
        .await
        .unwrap();
    LibraryRepository::add_favorite(&pool, &prof.id, "album", &alb2.id)
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    sync_album_fts(
        &mut tx,
        &alb2.id,
        &alb2.title,
        Some("Pink Floyd"),
        Some(1973),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // Cross-source match checks (MBID, UPC, ISRC, Normalized key)
    assert_eq!(
        LibraryRepository::find_canonical_album_match(
            &pool,
            "Unrelated",
            "Nobody",
            None,
            Some("mb-rg-dsotm"),
            &[]
        )
        .await
        .unwrap()
        .unwrap()
        .id,
        "alb-qobuz"
    );
    assert_eq!(
        LibraryRepository::find_canonical_album_match(
            &pool,
            "Unrelated",
            "Nobody",
            Some("5099902987620"),
            None,
            &[]
        )
        .await
        .unwrap()
        .unwrap()
        .id,
        "alb-qobuz"
    );
    assert!(
        !LibraryRepository::find_canonical_album_ids_by_isrcs(
            &pool,
            &["GB-AYE-73-00004".to_string()]
        )
        .await
        .unwrap()
        .is_empty()
    );

    // Deduplicate canonical albums -> merges alb-local into richer alb-qobuz
    let merged = LibraryRepository::deduplicate_canonical_albums(&pool)
        .await
        .unwrap();
    assert_eq!(merged, 1);

    // Confirm surviving album has both versions, both tracks, deduplicated credits, favorite, and cover/year backfill
    let listed = LibraryRepository::list_canonical_albums(&pool, 20, 0)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let survivor_id = listed[0].id.clone();

    let detail = LibraryRepository::get_album_detail(&pool, &survivor_id)
        .await
        .unwrap()
        .expect("album detail should exist");
    assert_eq!(detail.album.release_year, Some(1973));
    assert_eq!(
        detail.album.musicbrainz_release_group_id.as_deref(),
        Some("mb-rg-dsotm")
    );
    assert_eq!(
        detail.album.cover_url.as_deref(),
        Some("https://example.com/dsotm.jpg")
    );
    assert_eq!(detail.versions.len(), 2);
    assert_eq!(
        detail
            .versions
            .iter()
            .map(|v| v.tracks.len())
            .sum::<usize>(),
        2
    );
    assert_eq!(detail.credits.len(), 2); // Engineer (deduped) + Producer

    assert!(
        LibraryRepository::is_favorite(&pool, &prof.id, "album", &survivor_id)
            .await
            .unwrap()
    );

    // Artist detail includes credited album even when not primary_artist_id
    LibraryRepository::mark_album_enriched(&pool, &survivor_id)
        .await
        .unwrap();
    let producer_detail = LibraryRepository::get_artist_detail(&pool, &producer.id)
        .await
        .unwrap()
        .expect("producer detail should exist");
    assert_eq!(producer_detail.albums.len(), 1);
    assert_eq!(producer_detail.albums[0].id, survivor_id);
    assert_eq!(producer_detail.credits.len(), 2);
}

#[tokio::test]
async fn test_metadata_hydration_channels_dsd_and_fts_subtitle() {
    let pool = open_test_database().await.unwrap();

    let artist = LibraryRepository::upsert_artist_by_mbid_or_name(
        &pool,
        "Various Artists",
        None,
        None,
        None,
    )
    .await
    .unwrap();

    let mut album = CanonicalAlbum::new("SACD Multi-Ch Compilation", "Various Artists")
        .unwrap()
        .with_album_artist("Various Artists (Album Artist)");
    album.id = "alb-sacd".into();

    let ver_mono = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "ext-mono",
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 1).unwrap(),
    )
    .unwrap();
    let ver_dsd_6ch = AlbumVersion::new(
        &album.id,
        ProviderKind::Local,
        "ext-dsd6",
        AudioFormat::dsd(AudioCodec::Dsf, 2_822_400, 6).unwrap(),
    )
    .unwrap();
    album.add_version(ver_mono.clone());
    album.add_version(ver_dsd_6ch.clone());

    LibraryRepository::insert_canonical_album(&pool, &album, Some(&artist.id))
        .await
        .unwrap();

    let fetched_album = LibraryRepository::find_canonical_album_by_id(&pool, &album.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fetched_album.album_artist.as_deref(),
        Some("Various Artists (Album Artist)")
    );

    let trk_mono = TrackSource::new(
        &ver_mono.id,
        ProviderKind::Local,
        "D:/Music/mono.flac",
        "Mono Lead",
        1,
        1,
        120_000,
        AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 1).unwrap(),
    )
    .unwrap()
    .with_artist_name("坂本龍一")
    .with_album_artist("Various Artists (Album Artist)")
    .with_genre("Ambient")
    .with_composer("Ryuichi Sakamoto");

    let trk_dsd = TrackSource::new(
        &ver_dsd_6ch.id,
        ProviderKind::Local,
        "D:/Music/surround.dsf",
        "Surround Finale",
        1,
        2,
        240_000,
        AudioFormat::dsd(AudioCodec::Dsf, 2_822_400, 6).unwrap(),
    )
    .unwrap()
    .with_artist_name("陳奕迅")
    .with_genre("Classical");

    LibraryRepository::upsert_track_source_with_cache(
        &pool,
        &trk_mono,
        Some("[00:10.00]Instrumental"),
        Some(1_700_000_000),
        Some(12_345_678),
        Some("hash-mono-1"),
    )
    .await
    .unwrap();
    LibraryRepository::insert_track_sources_batch(&pool, std::slice::from_ref(&trk_dsd))
        .await
        .unwrap();

    let hydrated_mono = LibraryRepository::find_track_source_by_id(&pool, &trk_mono.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hydrated_mono.format.channels, 1);
    assert!(!hydrated_mono.format.is_dsd);
    assert_eq!(hydrated_mono.artist_name.as_deref(), Some("坂本龍一"));
    assert_eq!(
        hydrated_mono.album_artist.as_deref(),
        Some("Various Artists (Album Artist)")
    );
    assert_eq!(hydrated_mono.genre.as_deref(), Some("Ambient"));
    assert_eq!(hydrated_mono.composer.as_deref(), Some("Ryuichi Sakamoto"));
    assert!(hydrated_mono.has_lyrics);
    assert_eq!(
        LibraryRepository::get_track_embedded_lyrics(&pool, &trk_mono.id)
            .await
            .unwrap()
            .as_deref(),
        Some("[00:10.00]Instrumental")
    );

    let hydrated_dsd = LibraryRepository::find_track_sources_by_version(&pool, &ver_dsd_6ch.id)
        .await
        .unwrap();
    assert_eq!(hydrated_dsd.len(), 1);
    assert_eq!(hydrated_dsd[0].format.channels, 6);
    assert!(hydrated_dsd[0].format.is_dsd);
    assert_eq!(hydrated_dsd[0].artist_name.as_deref(), Some("陳奕迅"));
    assert_eq!(hydrated_dsd[0].genre.as_deref(), Some("Classical"));
    assert!(!hydrated_dsd[0].has_lyrics);

    // FTS5 rebuild indexes track-level artist_name rather than only album artist
    rebuild_search_index(&pool).await.unwrap();
    let fts_hits = search_library(&pool, "坂本龍一").await.unwrap();
    assert!(
        fts_hits
            .iter()
            .any(|h| h.entity_type == "track" && h.entity_id == trk_mono.id),
        "expected track FTS hit for track-level artist_name, got {fts_hits:?}"
    );
}
