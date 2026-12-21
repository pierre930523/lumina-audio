use std::collections::BTreeMap;

use core_db::repository::tags::TagRepository;
use core_db::{
    BulkEditRepository, DbError, ImmediateTx, LibraryRepository, SqlitePool, open_test_database,
    search_library,
};
use core_types::{
    AlbumMetadataLayer, AlbumVersion, AudioFormat, BulkEditEntityType, BulkEditPatch,
    BulkEditResult, CanonicalAlbum, CreateTagRequest, FieldPatchOp, MetadataPolicy, ProviderKind,
    TagSelectionState, TrackMetadataLayer, TrackSource, TriStateFieldValue,
};
use serde_json::{Value, json};

type TrackSeed<'a> = (&'a str, &'a str, Option<&'a str>, u16);
type TrackRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn seed_album(
    pool: &SqlitePool,
    artist: &str,
    title: &str,
    year: i32,
    tracks: &[TrackSeed<'_>],
) -> (String, String, Vec<String>) {
    let art = LibraryRepository::upsert_artist_by_mbid_or_name(pool, artist, None, None, None)
        .await
        .unwrap();
    let alb = CanonicalAlbum::new(title, artist)
        .unwrap()
        .with_album_artist(artist)
        .with_release_year(year)
        .unwrap();
    let saved_alb = LibraryRepository::insert_canonical_album(pool, &alb, Some(&art.id))
        .await
        .unwrap();
    let ver = AlbumVersion::new(
        &saved_alb.id,
        ProviderKind::Local,
        format!("dir:/{title}"),
        AudioFormat::cd_quality(),
    )
    .unwrap();
    let saved_ver = LibraryRepository::insert_album_version(pool, &ver)
        .await
        .unwrap();

    let mut tx = ImmediateTx::begin(pool).await.unwrap();
    let a_meta = AlbumMetadataLayer {
        title: Some(title.into()),
        sort_title: Some(CanonicalAlbum::derive_sort_title(title)),
        album_artist: Some(artist.into()),
        release_year: Some(year),
        ..Default::default()
    };
    LibraryRepository::write_album_file_meta_tx(tx.conn(), &saved_alb.id, &a_meta)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tids = Vec::with_capacity(tracks.len());
    for &(t_title, t_art, genre, no) in tracks {
        let mut trk = TrackSource::new(
            &saved_ver.id,
            ProviderKind::Local,
            format!("/{title}/{no:02}.flac"),
            t_title,
            1,
            no,
            210_000,
            AudioFormat::cd_quality(),
        )
        .unwrap()
        .with_artist_name(t_art)
        .with_album_artist(artist);
        if let Some(g) = genre {
            trk = trk.with_genre(g);
        }
        let saved_trk = LibraryRepository::insert_track_source(pool, &trk)
            .await
            .unwrap();
        let mut tx = ImmediateTx::begin(pool).await.unwrap();
        let t_meta = TrackMetadataLayer {
            title: Some(t_title.into()),
            artist_name: Some(t_art.into()),
            album_artist: Some(artist.into()),
            album_title: Some(title.into()),
            disc_number: Some(1),
            track_number: Some(no),
            genre: genre.map(str::to_string),
            ..Default::default()
        };
        LibraryRepository::write_track_file_meta_tx(tx.conn(), &saved_trk.id, &t_meta)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        tids.push(saved_trk.id);
    }

    LibraryRepository::resolve_primary_version(pool, &saved_alb.id)
        .await
        .unwrap();
    (saved_alb.id, saved_ver.id, tids)
}

async fn make_tag(pool: &SqlitePool, name: &str) -> String {
    let req = CreateTagRequest {
        name: name.into(),
        color: None,
    };
    TagRepository::create_tag(pool, &req).await.unwrap().id
}

async fn apply_patch(
    pool: &SqlitePool,
    et: BulkEditEntityType,
    ids: &[String],
    patch: BulkEditPatch,
) -> BulkEditResult {
    BulkEditRepository::apply_bulk_edit(pool, et, ids, &patch)
        .await
        .unwrap()
}

fn fields_patch(items: Vec<(&str, FieldPatchOp<Value>)>) -> BulkEditPatch {
    BulkEditPatch {
        fields: items.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        ..Default::default()
    }
}

fn set_v(value: Value) -> FieldPatchOp<Value> {
    FieldPatchOp::Set { value }
}

fn common_v(value: Value) -> TriStateFieldValue<Value> {
    TriStateFieldValue::Common { value }
}

fn common_s(value: &str) -> TriStateFieldValue<String> {
    TriStateFieldValue::Common {
        value: value.into(),
    }
}

async fn row_exists(pool: &SqlitePool, sql: &str, id: &str) -> bool {
    let r: Option<(String,)> = sqlx::query_as(sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .unwrap();
    r.is_some()
}

#[tokio::test]
async fn test_tri_state_summary_fields_and_tags() {
    let pool = open_test_database().await.unwrap();
    let (_, _, tids) = seed_album(
        &pool,
        "Miles Davis",
        "Kind of Blue",
        1959,
        &[
            ("So What", "Miles Davis", Some("Jazz"), 1),
            ("Freddie", "Miles & Coltrane", Some("Jazz"), 2),
            ("Blue in Green", "Bill Evans", Some("Jazz"), 3),
        ],
    )
    .await;

    let t_all = make_tag(&pool, "Audiophile").await;
    let t_some = make_tag(&pool, "Late Night").await;
    let t_none = make_tag(&pool, "Workout").await;
    let p_all = BulkEditPatch {
        add_tag_ids: vec![t_all.clone()],
        ..Default::default()
    };
    let p_some = BulkEditPatch {
        add_tag_ids: vec![t_some.clone()],
        ..Default::default()
    };
    apply_patch(&pool, BulkEditEntityType::Track, &tids, p_all).await;
    apply_patch(&pool, BulkEditEntityType::Track, &tids[..2], p_some).await;

    let dup = [
        tids[0].clone(),
        tids[1].clone(),
        tids[2].clone(),
        tids[0].clone(),
    ];
    let s = BulkEditRepository::get_bulk_edit_summary(&pool, BulkEditEntityType::Track, &dup)
        .await
        .unwrap();

    assert_eq!(s.entity_type, BulkEditEntityType::Track);
    assert_eq!((s.selected_count, s.has_user_edits_count), (3, 0));
    assert_eq!(s.meta_policy, common_s("inherit"));
    assert_eq!(s.fields["genre"], common_v(json!("Jazz")));
    assert_eq!(s.fields["album_title"], common_v(json!("Kind of Blue")));
    assert_eq!(s.fields["disc_number"], common_v(json!(1)));
    assert_eq!(s.fields["composer"], TriStateFieldValue::Empty);
    assert_eq!(s.fields["isrc"], TriStateFieldValue::Empty);
    assert!(matches!(
        &s.fields["title"],
        TriStateFieldValue::Mixed { distinct_count: 3, sample_values } if sample_values.len() == 3
    ));
    assert!(matches!(
        &s.fields["artist_name"],
        TriStateFieldValue::Mixed {
            distinct_count: 3,
            ..
        }
    ));

    let tags: BTreeMap<_, _> = s.tags.into_iter().map(|t| (t.tag_id.clone(), t)).collect();
    assert_eq!(
        (tags[&t_all].state, tags[&t_all].assigned_count),
        (TagSelectionState::All, 3)
    );
    assert_eq!(
        (tags[&t_some].state, tags[&t_some].assigned_count),
        (TagSelectionState::Some, 2)
    );
    assert_eq!(
        (tags[&t_none].state, tags[&t_none].assigned_count),
        (TagSelectionState::None, 0)
    );
}

#[tokio::test]
async fn test_mixed_protection_edits_only_genre_and_preserves_file_meta() {
    let pool = open_test_database().await.unwrap();
    let (_, _, tids) = seed_album(
        &pool,
        "Various Artists",
        "Jazz Sampler",
        1965,
        &[
            ("Track Alpha", "Artist One", Some("Bebop"), 1),
            ("Track Beta", "Artist Two", Some("Cool Jazz"), 2),
            ("Track Gamma", "Artist Three", None, 3),
        ],
    )
    .await;

    let mut fm_before = Vec::new();
    for tid in &tids {
        let (fm,): (Option<String>,) =
            sqlx::query_as("SELECT file_meta_json FROM track_sources WHERE id = ?")
                .bind(tid)
                .fetch_one(&pool)
                .await
                .unwrap();
        fm_before.push(fm);
    }

    let patch = fields_patch(vec![
        ("title", FieldPatchOp::Keep),
        ("artist_name", FieldPatchOp::Keep),
        ("genre", set_v(json!("Modal Jazz"))),
    ]);
    let res = apply_patch(&pool, BulkEditEntityType::Track, &tids, patch).await;
    assert_eq!(
        (res.updated_count, res.reverted_count, res.recomputed_groups),
        (3, 0, 1)
    );

    let expected = [
        ("Track Alpha", "Artist One"),
        ("Track Beta", "Artist Two"),
        ("Track Gamma", "Artist Three"),
    ];
    for (idx, tid) in tids.iter().enumerate() {
        let row: TrackRow = sqlx::query_as(
            "SELECT title, artist_name, genre, file_meta_json, user_edits_json \
             FROM track_sources WHERE id = ?",
        )
        .bind(tid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.0, expected[idx].0);
        assert_eq!(row.1.as_deref(), Some(expected[idx].1));
        assert_eq!(row.2.as_deref(), Some("Modal Jazz"));
        assert_eq!(row.3, fm_before[idx]);

        let ue = TrackMetadataLayer::from_json_opt(row.4.as_deref()).unwrap();
        assert_eq!(ue.genre.as_deref(), Some("Modal Jazz"));
        assert!(ue.title.is_none() && ue.artist_name.is_none());
    }
}

#[tokio::test]
async fn test_clear_single_field_restores_from_file_meta_without_touching_other_edits() {
    let pool = open_test_database().await.unwrap();
    let (_, _, tids) = seed_album(
        &pool,
        "John Coltrane",
        "A Love Supreme",
        1965,
        &[(
            "Acknowledgement",
            "John Coltrane",
            Some("Spiritual Jazz"),
            1,
        )],
    )
    .await;
    let tid = std::slice::from_ref(&tids[0]);

    let p_set = fields_patch(vec![
        ("genre", set_v(json!("Avant-Garde"))),
        ("composer", set_v(json!("John Coltrane"))),
    ]);
    apply_patch(&pool, BulkEditEntityType::Track, tid, p_set).await;

    let p_clear = fields_patch(vec![("genre", FieldPatchOp::Clear)]);
    apply_patch(&pool, BulkEditEntityType::Track, tid, p_clear).await;

    let (genre, composer, ue): (Option<String>, Option<String>, Option<String>) =
        sqlx::query_as("SELECT genre, composer, user_edits_json FROM track_sources WHERE id = ?")
            .bind(&tids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(genre.as_deref(), Some("Spiritual Jazz"));
    assert_eq!(composer.as_deref(), Some("John Coltrane"));
    let layer = TrackMetadataLayer::from_json_opt(ue.as_deref()).unwrap();
    assert!(layer.genre.is_none() && layer.composer.as_deref() == Some("John Coltrane"));
}

#[tokio::test]
async fn test_batch_tags_and_revert_to_file_meta_on_albums() {
    let pool = open_test_database().await.unwrap();
    let (alb1, _, _) = seed_album(
        &pool,
        "Pink Floyd",
        "Dark Side",
        1973,
        &[("Time", "Pink Floyd", Some("Prog Rock"), 1)],
    )
    .await;
    let (alb2, _, _) = seed_album(
        &pool,
        "Pink Floyd",
        "Wish You Were Here",
        1975,
        &[("Shine On", "Pink Floyd", Some("Prog Rock"), 1)],
    )
    .await;
    let t_classic = make_tag(&pool, "Classic").await;
    let t_temp = make_tag(&pool, "Temp").await;
    let aids = vec![alb1, alb2];

    let mut p1 = fields_patch(vec![("editorial_bio", set_v(json!("Masterpiece")))]);
    p1.meta_policy = FieldPatchOp::Set {
        value: "cloud".into(),
    };
    p1.add_tag_ids = vec![t_classic.clone(), t_temp.clone()];
    let r1 = apply_patch(&pool, BulkEditEntityType::Album, &aids, p1).await;
    assert_eq!(
        (r1.updated_count, r1.tags_added, r1.tags_removed),
        (2, 4, 0)
    );

    let s1 = BulkEditRepository::get_bulk_edit_summary(&pool, BulkEditEntityType::Album, &aids)
        .await
        .unwrap();
    assert_eq!(s1.has_user_edits_count, 2);
    assert_eq!(s1.meta_policy, common_s("cloud"));
    assert_eq!(s1.fields["editorial_bio"], common_v(json!("Masterpiece")));

    let p2 = BulkEditPatch {
        meta_policy: FieldPatchOp::Clear,
        remove_tag_ids: vec![t_temp.clone()],
        revert_to_file_meta: true,
        ..Default::default()
    };
    let r2 = apply_patch(&pool, BulkEditEntityType::Album, &aids, p2).await;
    assert_eq!(
        (r2.reverted_count, r2.updated_count, r2.tags_removed),
        (2, 2, 2)
    );

    let s2 = BulkEditRepository::get_bulk_edit_summary(&pool, BulkEditEntityType::Album, &aids)
        .await
        .unwrap();
    assert_eq!(s2.has_user_edits_count, 0);
    assert_eq!(s2.meta_policy, common_s(MetadataPolicy::Inherit.as_str()));
    assert_eq!(s2.fields["editorial_bio"], TriStateFieldValue::Empty);
    let tags: BTreeMap<_, _> = s2.tags.into_iter().map(|t| (t.tag_id.clone(), t)).collect();
    assert_eq!(tags[&t_classic].state, TagSelectionState::All);
    assert_eq!(tags[&t_temp].state, TagSelectionState::None);
}

#[tokio::test]
async fn test_moving_all_tracks_via_album_title_cleans_orphan_version_and_album() {
    let pool = open_test_database().await.unwrap();
    let (src_alb, src_ver, src_tids) = seed_album(
        &pool,
        "Daft Punk",
        "Discovery (Typo)",
        2001,
        &[
            ("One More Time", "Daft Punk", Some("Electronic"), 1),
            ("Aerodynamic", "Daft Punk", Some("Electronic"), 2),
        ],
    )
    .await;
    let (dst_alb, dst_ver, _) = seed_album(
        &pool,
        "Daft Punk",
        "Discovery",
        2001,
        &[("Digital Love", "Daft Punk", Some("Electronic"), 3)],
    )
    .await;

    let patch = fields_patch(vec![("album_title", set_v(json!("Discovery")))]);
    let res = apply_patch(&pool, BulkEditEntityType::Track, &src_tids, patch).await;
    assert_eq!(res.updated_count, 2);
    assert_eq!(
        (
            res.pruned_orphan_versions,
            res.pruned_orphan_albums,
            res.recomputed_groups
        ),
        (1, 1, 1)
    );

    assert!(
        !row_exists(
            &pool,
            "SELECT id FROM album_versions WHERE id = ?",
            &src_ver
        )
        .await
    );
    assert!(
        !row_exists(
            &pool,
            "SELECT id FROM canonical_albums WHERE id = ?",
            &src_alb
        )
        .await
    );

    let (cnt,): (i64,) = sqlx::query_as("SELECT track_count FROM album_versions WHERE id = ?")
        .bind(&dst_ver)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (prim,): (Option<String>,) =
        sqlx::query_as("SELECT primary_version_id FROM canonical_albums WHERE id = ?")
            .bind(&dst_alb)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cnt, 3);
    assert_eq!(prim.as_deref(), Some(dst_ver.as_str()));

    let hits = search_library(&pool, "Typo").await.unwrap();
    assert!(
        hits.iter()
            .all(|h| !(h.entity_type == "album" && h.entity_id == src_alb))
    );
}

#[tokio::test]
async fn test_validation_rejects_empty_ids_and_invalid_fields() {
    let pool = open_test_database().await.unwrap();
    let err = BulkEditRepository::get_bulk_edit_summary(&pool, BulkEditEntityType::Album, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, DbError::ConstraintViolation(_)));

    let patch = fields_patch(vec![("nonexistent_field", set_v(json!("oops")))]);
    let err = BulkEditRepository::apply_bulk_edit(
        &pool,
        BulkEditEntityType::Track,
        &["trk-1".into()],
        &patch,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, DbError::ConstraintViolation(_)));
}
