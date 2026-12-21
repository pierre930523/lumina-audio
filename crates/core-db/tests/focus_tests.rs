use chrono::{Duration, Utc};
use core_db::repository::focus::FocusRepository;
use core_db::{LibraryRepository, open_test_database};
use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, FocusEntity, FocusFacet, FocusPredicate,
    FocusPredicateMode, FocusQuery, FocusQueryRequest, FocusSort, FocusSortDirection,
    FocusSortField, FocusValue, ProviderKind, TrackSource,
};
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};

struct Fx {
    alb1: String,
    alb2: String,
    alb3: String,
    alb4: String,
    trk1_1: String,
    trk1_2: String,
    trk3_1: String,
    trk3_2: String,
}

async fn run_sql(pool: &SqlitePool, sql: &str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

async fn add_trk(
    pool: &SqlitePool,
    ver: &str,
    prov: ProviderKind,
    ext: &str,
    meta: (&str, &str, &str, u16, u64),
    fmt: AudioFormat,
) -> String {
    let (title, artist, genre, num, dur) = meta;
    let t = TrackSource::new(ver, prov, ext, title, 1, num, dur, fmt)
        .unwrap()
        .with_artist_name(artist)
        .with_genre(genre);
    LibraryRepository::insert_track_source(pool, &t)
        .await
        .unwrap()
        .id
}

async fn add_alb(
    pool: &SqlitePool,
    title: &str,
    artist: &str,
    artist_id: &str,
    year: Option<i32>,
    cover: Option<&str>,
) -> String {
    let mut a = CanonicalAlbum::new(title, artist).unwrap();
    if let Some(y) = year {
        a = a.with_release_year(y).unwrap();
    }
    if let Some(c) = cover {
        a = a.with_cover_url(c);
    }
    LibraryRepository::insert_canonical_album(pool, &a, Some(artist_id))
        .await
        .unwrap();
    a.id
}

async fn add_ver(
    pool: &SqlitePool,
    alb: &str,
    prov: ProviderKind,
    ext: &str,
    fmt: AudioFormat,
) -> String {
    let v = AlbumVersion::new(alb, prov, ext, fmt).unwrap();
    LibraryRepository::insert_album_version(pool, &v)
        .await
        .unwrap();
    v.id
}

async fn seed_fx(pool: &SqlitePool) -> Fx {
    let recent = (Utc::now() - Duration::days(2)).to_rfc3339();
    let (y24, y25, y20) = (
        "2024-06-01T12:00:00+00:00",
        "2025-02-01T12:00:00+00:00",
        "2020-01-01T12:00:00+00:00",
    );

    run_sql(
        pool,
        &format!(
            "INSERT INTO profiles (id, name, avatar_color, is_default, created_at) VALUES \
             ('prof-1','prof-1','#007AFF',0,'{y20}'),('prof-2','prof-2','#007AFF',0,'{y20}'); \
             INSERT INTO watched_roots (id, provider_id, root_path, watch_mode, poll_interval_sec, is_online, updated_at) VALUES \
             ('root-main','local','D:\\Music','native_os',300,1,'{recent}'); \
             INSERT INTO library_folders (id, root_id, parent_id, name, norm_path, display_path, depth, direct_track_count, recursive_track_count, updated_at) VALUES \
             ('fld-root','root-main',NULL,'Music','d:/music','D:\\Music',0,0,4,'{recent}'), \
             ('fld-jazz','root-main','fld-root','Jazz','d:/music/jazz','D:\\Music\\Jazz',1,2,2,'{recent}'), \
             ('fld-rock','root-main','fld-root','Elec','d:/music/elec','D:\\Music\\Elec',1,2,2,'{recent}');"
        ),
    )
    .await;

    let miles =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, "Miles Davis", None, None, None)
            .await
            .unwrap();
    let floyd =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, "Pink Floyd", None, None, None)
            .await
            .unwrap();
    let daft =
        LibraryRepository::upsert_artist_by_mbid_or_name(pool, "Daft Punk", None, None, None)
            .await
            .unwrap();

    // Album 1: Kind of Blue (1959, Columbia, 2 versions incl hidden MP3)
    let alb1 = add_alb(
        pool,
        "Kind of Blue",
        "Miles Davis",
        &miles.id,
        Some(1959),
        Some("file:///kob.jpg"),
    )
    .await;
    run_sql(pool, &format!("UPDATE canonical_albums SET created_at='{recent}', record_label='Columbia' WHERE id='{alb1}'")).await;
    let hi = AudioFormat::pcm(AudioCodec::Flac, 96_000, 24, 2).unwrap();
    let v1a = add_ver(
        pool,
        &alb1,
        ProviderKind::Local,
        "d:/music/jazz/kob",
        hi.clone(),
    )
    .await;
    let trk1_1 = add_trk(
        pool,
        &v1a,
        ProviderKind::Local,
        "d:/music/jazz/kob/01.flac",
        ("So What", "Miles Davis", "Jazz", 1, 562_000),
        hi.clone(),
    )
    .await;
    let trk1_2 = add_trk(
        pool,
        &v1a,
        ProviderKind::Local,
        "d:/music/jazz/kob/02.flac",
        ("Freddie", "Miles Davis", "Jazz", 2, 586_000),
        hi,
    )
    .await;
    let mp3 = AudioFormat::pcm(AudioCodec::Mp3, 44_100, 16, 2).unwrap();
    let v1b = add_ver(
        pool,
        &alb1,
        ProviderKind::Local,
        "d:/music/jazz/kob-mp3",
        mp3.clone(),
    )
    .await;
    let t1m = add_trk(
        pool,
        &v1b,
        ProviderKind::Local,
        "d:/music/jazz/kob-mp3/01.mp3",
        ("So What MP3", "Miles Davis", "Jazz", 1, 562_000),
        mp3,
    )
    .await;
    run_sql(pool, &format!(
        "UPDATE album_versions SET is_hidden=1 WHERE id='{v1b}'; \
         UPDATE track_sources SET folder_id='fld-jazz', added_at='{recent}' WHERE id IN ('{trk1_1}','{trk1_2}','{t1m}');"
    )).await;

    // Album 2: DSOTM (1973, track-level Harvest, Qobuz DSD128 5.1, missing cover, multi-genre)
    let alb2 = add_alb(
        pool,
        "The Dark Side of the Moon",
        "Pink Floyd",
        &floyd.id,
        Some(1973),
        None,
    )
    .await;
    let dsd = AudioFormat::dsd(AudioCodec::Dsf, 5_644_800, 6).unwrap();
    let v2 = add_ver(pool, &alb2, ProviderKind::Qobuz, "qobuz:dsotm", dsd.clone()).await;
    let t2_1 = add_trk(
        pool,
        &v2,
        ProviderKind::Qobuz,
        "qobuz:t1",
        ("Time", "Pink Floyd", "Progressive Rock", 1, 413_000),
        dsd.clone(),
    )
    .await;
    let t2_2 = add_trk(
        pool,
        &v2,
        ProviderKind::Qobuz,
        "qobuz:t2",
        ("Money", "Pink Floyd", "Art Rock", 2, 382_000),
        dsd,
    )
    .await;
    run_sql(pool, &format!(
        "UPDATE canonical_albums SET created_at='{y24}' WHERE id='{alb2}'; \
         UPDATE track_sources SET added_at='{y24}', record_label='Harvest' WHERE id IN ('{t2_1}','{t2_2}');"
    )).await;

    // Album 3: RAM (2013, Columbia, local FLAC CD, manual edits)
    let alb3 = add_alb(
        pool,
        "Random Access Memories",
        "Daft Punk",
        &daft.id,
        Some(2013),
        Some("file:///ram.jpg"),
    )
    .await;
    let cd = AudioFormat::cd_quality();
    let v3 = add_ver(
        pool,
        &alb3,
        ProviderKind::Local,
        "d:/music/elec/ram",
        cd.clone(),
    )
    .await;
    let trk3_1 = add_trk(
        pool,
        &v3,
        ProviderKind::Local,
        "d:/music/elec/ram/01.flac",
        ("Give Life", "Daft Punk", "Electronic", 1, 274_000),
        cd.clone(),
    )
    .await;
    let trk3_2 = add_trk(
        pool,
        &v3,
        ProviderKind::Local,
        "d:/music/elec/ram/02.flac",
        ("Giorgio", "Daft Punk", "Electronic", 2, 544_000),
        cd,
    )
    .await;
    run_sql(pool, &format!(
        "UPDATE canonical_albums SET created_at='{y25}', record_label='Columbia', user_edits_json='{{\"title\":\"RAM\"}}' WHERE id='{alb3}'; \
         UPDATE track_sources SET folder_id='fld-rock', added_at='{y25}' WHERE id IN ('{trk3_1}','{trk3_2}');"
    )).await;

    // Album 4: Untitled Demo (NULL year, Tidal AAC 48/16 mono, Miles Davis)
    let alb4 = add_alb(
        pool,
        "Untitled Demo",
        "Miles Davis",
        &miles.id,
        None,
        Some("file:///demo.jpg"),
    )
    .await;
    let aac = AudioFormat::pcm(AudioCodec::Aac, 48_000, 16, 1).unwrap();
    let v4 = add_ver(pool, &alb4, ProviderKind::Tidal, "tidal:demo", aac.clone()).await;
    let t4 = add_trk(
        pool,
        &v4,
        ProviderKind::Tidal,
        "tidal:t1",
        ("Demo Sketch", "Miles Davis", "Jazz", 1, 180_000),
        aac,
    )
    .await;
    run_sql(
        pool,
        &format!(
            "UPDATE canonical_albums SET created_at='{y20}' WHERE id='{alb4}'; \
         UPDATE track_sources SET added_at='{y20}' WHERE id='{t4}';"
        ),
    )
    .await;

    LibraryRepository::record_play(pool, "prof-1", &trk1_1, 300_000)
        .await
        .unwrap();
    LibraryRepository::record_play(pool, "prof-2", &trk3_1, 200_000)
        .await
        .unwrap();

    run_sql(
        pool,
        &format!(
            "INSERT INTO tags (id, name, normalized_name, color, created_at, updated_at) VALUES \
         ('tag-mood','Mood','mood',NULL,'{recent}','{recent}'), \
         ('tag-night','Late Night','late night',NULL,'{recent}','{recent}'), \
         ('tag-midnight','Midnight Jazz','midnight jazz',NULL,'{recent}','{recent}'), \
         ('tag-audiophile','Audiophile','audiophile',NULL,'{recent}','{recent}'); \
         INSERT INTO tag_links (parent_tag_id, child_tag_id, created_at) VALUES \
         ('tag-mood','tag-night','{recent}'),('tag-night','tag-midnight','{recent}'); \
         INSERT INTO tag_items (tag_id, entity_type, entity_id, created_at) VALUES \
         ('tag-midnight','album_group','{alb1}','{recent}'), \
         ('tag-audiophile','artist','{}','{recent}'), \
         ('tag-night','track','{trk3_1}','{recent}');",
            miles.id
        ),
    )
    .await;

    Fx {
        alb1,
        alb2,
        alb3,
        alb4,
        trk1_1,
        trk1_2,
        trk3_1,
        trk3_2,
    }
}

fn inc(facet: FocusFacet, value: FocusValue) -> FocusPredicate {
    FocusPredicate {
        facet,
        value,
        mode: FocusPredicateMode::Include,
    }
}
fn exc(facet: FocusFacet, value: FocusValue) -> FocusPredicate {
    FocusPredicate {
        facet,
        value,
        mode: FocusPredicateMode::Exclude,
    }
}
fn sv(s: &str) -> FocusValue {
    FocusValue::String { value: s.into() }
}
fn iv(v: i64) -> FocusValue {
    FocusValue::Int { value: v }
}
fn q_alb(predicates: Vec<FocusPredicate>) -> FocusQuery {
    FocusQuery {
        predicates,
        ..Default::default()
    }
}
fn q_trk(predicates: Vec<FocusPredicate>) -> FocusQuery {
    FocusQuery {
        entity: FocusEntity::Tracks,
        predicates,
        ..Default::default()
    }
}
async fn alb_ids(pool: &SqlitePool, query: FocusQuery) -> Vec<String> {
    let req = FocusQueryRequest {
        query,
        limit: 50,
        offset: 0,
    };
    FocusRepository::query_focus_entities(pool, &req)
        .await
        .unwrap()
        .albums
        .into_iter()
        .map(|a| a.id)
        .collect()
}
async fn trk_ids(pool: &SqlitePool, query: FocusQuery) -> Vec<String> {
    let req = FocusQueryRequest {
        query,
        limit: 50,
        offset: 0,
    };
    FocusRepository::query_focus_entities(pool, &req)
        .await
        .unwrap()
        .tracks
        .into_iter()
        .map(|t| t.id)
        .collect()
}
fn to_set(v: Vec<String>) -> HashSet<String> {
    v.into_iter().collect()
}

#[tokio::test]
async fn test_focus_boolean_and_or_not_and_multi_valued_exclude() {
    let pool = open_test_database().await.unwrap();
    let fx = seed_fx(&pool).await;

    let and_res = alb_ids(
        &pool,
        q_alb(vec![
            inc(FocusFacet::Format, sv("flac")),
            inc(FocusFacet::Label, sv("columbia")),
        ]),
    )
    .await;
    assert_eq!(
        to_set(and_res),
        HashSet::from([fx.alb1.clone(), fx.alb3.clone()])
    );

    let or_res = alb_ids(
        &pool,
        q_alb(vec![
            inc(FocusFacet::Format, sv("dsd128")),
            inc(FocusFacet::Format, sv("aac")),
        ]),
    )
    .await;
    assert_eq!(
        to_set(or_res),
        HashSet::from([fx.alb2.clone(), fx.alb4.clone()])
    );

    assert!(
        alb_ids(
            &pool,
            q_alb(vec![
                inc(FocusFacet::Genre, sv("Progressive Rock")),
                exc(FocusFacet::Genre, sv("Art Rock"))
            ])
        )
        .await
        .is_empty()
    );

    let not_73 = alb_ids(&pool, q_alb(vec![exc(FocusFacet::ReleaseYear, iv(1973))])).await;
    assert_eq!(to_set(not_73), HashSet::from([fx.alb1, fx.alb3, fx.alb4]));
}

#[tokio::test]
async fn test_focus_all_12_facets_albums_and_tracks() {
    let pool = open_test_database().await.unwrap();
    let fx = seed_fx(&pool).await;

    assert_eq!(
        alb_ids(
            &pool,
            q_alb(vec![
                inc(FocusFacet::Format, sv("dsd")),
                inc(FocusFacet::Channels, iv(6)),
                inc(FocusFacet::Source, sv("qobuz")),
                inc(FocusFacet::Label, sv("HARVEST")),
            ])
        )
        .await,
        vec![fx.alb2.clone()]
    );

    assert_eq!(
        alb_ids(
            &pool,
            q_alb(vec![
                inc(FocusFacet::BitDepth, iv(24)),
                inc(FocusFacet::SampleRate, iv(96_000)),
                inc(FocusFacet::Source, sv("root:root-main")),
                inc(FocusFacet::AddedAt, sv("7d")),
            ])
        )
        .await,
        vec![fx.alb1.clone()]
    );

    let mut q_play = q_trk(vec![inc(FocusFacet::PlayStatus, sv("played"))]);
    q_play.profile_id = Some("prof-1".into());
    assert_eq!(trk_ids(&pool, q_play).await, vec![fx.trk1_1.clone()]);

    let yr = FocusValue::IntRange {
        min: Some(1970),
        max: Some(1979),
    };
    let dt = FocusValue::DateRange {
        from: Some("2024-01-01".into()),
        to: Some("2024-12-31".into()),
    };
    assert_eq!(
        alb_ids(
            &pool,
            q_alb(vec![
                inc(FocusFacet::ReleaseYear, yr),
                inc(FocusFacet::AddedAt, dt)
            ])
        )
        .await,
        vec![fx.alb2.clone()]
    );

    for (insp, exp) in [
        ("has_duplicates", &fx.alb1),
        ("missing_cover", &fx.alb2),
        ("has_manual_edits", &fx.alb3),
    ] {
        assert_eq!(
            alb_ids(&pool, q_alb(vec![inc(FocusFacet::Inspector, sv(insp))])).await,
            vec![exp.clone()],
            "inspector={insp}"
        );
    }

    assert!(
        alb_ids(&pool, q_alb(vec![inc(FocusFacet::Format, sv("mp3"))]))
            .await
            .is_empty()
    );
    let mut q_hid = q_alb(vec![inc(FocusFacet::Format, sv("mp3"))]);
    q_hid.include_hidden = true;
    let hidden = FocusRepository::query_focus_entities(
        &pool,
        &FocusQueryRequest {
            query: q_hid,
            limit: 50,
            offset: 0,
        },
    )
    .await
    .unwrap();
    assert_eq!(hidden.total_count, 1);
    assert!(hidden.albums[0].is_hidden);
}

#[tokio::test]
async fn test_focus_nested_tags_inheritance_and_exclude() {
    let pool = open_test_database().await.unwrap();
    let fx = seed_fx(&pool).await;

    assert_eq!(
        alb_ids(&pool, q_alb(vec![inc(FocusFacet::Tag, sv("tag-mood"))])).await,
        vec![fx.alb1.clone()]
    );
    assert_eq!(
        to_set(
            alb_ids(
                &pool,
                q_alb(vec![inc(FocusFacet::Tag, sv("tag-audiophile"))])
            )
            .await
        ),
        HashSet::from([fx.alb1.clone(), fx.alb4.clone()])
    );

    let trks = to_set(trk_ids(&pool, q_trk(vec![inc(FocusFacet::Tag, sv("tag-mood"))])).await);
    assert_eq!(trks, HashSet::from([fx.trk1_1, fx.trk1_2, fx.trk3_1]));
    assert!(!trks.contains(&fx.trk3_2));

    let excluded = to_set(alb_ids(&pool, q_alb(vec![exc(FocusFacet::Tag, sv("tag-mood"))])).await);
    assert_eq!(excluded, HashSet::from([fx.alb2, fx.alb3, fx.alb4]));
}

#[tokio::test]
async fn test_focus_sorting_and_deterministic_random_pagination() {
    let pool = open_test_database().await.unwrap();
    let fx = seed_fx(&pool).await;

    let mut q_yr = q_alb(vec![]);
    q_yr.sort = Some(FocusSort {
        field: FocusSortField::ReleaseYear,
        direction: FocusSortDirection::Desc,
        seed: None,
    });
    assert_eq!(
        alb_ids(&pool, q_yr).await,
        vec![fx.alb3, fx.alb2, fx.alb1, fx.alb4]
    );

    let mut rq = q_trk(vec![]);
    rq.sort = Some(FocusSort {
        field: FocusSortField::Random,
        direction: FocusSortDirection::Asc,
        seed: Some(987_654_321),
    });
    let full = trk_ids(&pool, rq.clone()).await;
    let mut paged = Vec::new();
    for offset in [0, 3, 6] {
        let req = FocusQueryRequest {
            query: rq.clone(),
            limit: 3,
            offset,
        };
        paged.extend(
            FocusRepository::query_focus_entities(&pool, &req)
                .await
                .unwrap()
                .tracks
                .into_iter()
                .map(|t| t.id),
        );
    }
    assert_eq!(full.len(), 7);
    assert_eq!(paged, full);
}

#[tokio::test]
async fn test_focus_disjunctive_cross_filtering_facets() {
    let pool = open_test_database().await.unwrap();
    let _fx = seed_fx(&pool).await;

    let facets =
        FocusRepository::get_focus_facets(&pool, &q_alb(vec![inc(FocusFacet::Format, sv("flac"))]))
            .await
            .unwrap();
    assert_eq!(facets.total_matched, 2);
    assert_eq!(
        (facets.year_range.min, facets.year_range.max),
        (Some(1959), Some(2013))
    );

    let fmt: HashMap<_, _> = facets.facets["format"]
        .iter()
        .map(|b| (b.value.as_str(), b.count))
        .collect();
    assert_eq!(
        (fmt.get("flac"), fmt.get("dsd128"), fmt.get("aac")),
        (Some(&2), Some(&1), Some(&1))
    );
    let lbl: HashMap<_, _> = facets.facets["label"]
        .iter()
        .map(|b| (b.value.as_str(), b.count))
        .collect();
    assert_eq!((lbl.get("columbia"), lbl.get("harvest")), (Some(&2), None));
    let tag: HashMap<_, _> = facets.facets["tag"]
        .iter()
        .map(|b| (b.value.as_str(), b.count))
        .collect();
    assert_eq!(
        (tag.get("tag-mood"), tag.get("tag-audiophile")),
        (Some(&1), Some(&1))
    );

    let exc_f = FocusRepository::get_focus_facets(
        &pool,
        &q_alb(vec![
            inc(FocusFacet::Format, sv("flac")),
            exc(FocusFacet::Label, sv("columbia")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(exc_f.total_matched, 0);
    let fmt_exc: HashMap<_, _> = exc_f.facets["format"]
        .iter()
        .map(|b| (b.value.as_str(), b.count))
        .collect();
    assert_eq!(
        (
            fmt_exc.get("flac"),
            fmt_exc.get("dsd128"),
            fmt_exc.get("aac")
        ),
        (None, Some(&1), Some(&1))
    );
}
