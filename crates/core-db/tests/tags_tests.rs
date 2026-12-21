use std::collections::{HashMap, HashSet};

use core_db::repository::tags::TagRepository;
use core_db::{LibraryRepository, open_test_database};
use core_types::{
    BatchTagItemsRequest, CreateTagRequest, TagBatchOp, TagEntityType, TagLinkRequest, TagSummary,
    UpdateTagRequest,
};
use sqlx::SqlitePool;

async fn mk_tag(pool: &SqlitePool, name: &str, color: Option<&str>) -> TagSummary {
    let req = CreateTagRequest {
        name: name.into(),
        color: color.map(str::to_string),
    };
    TagRepository::create_tag(pool, &req).await.unwrap()
}

async fn try_link(pool: &SqlitePool, p: &str, c: &str) -> core_db::Result<()> {
    let req = TagLinkRequest {
        parent_tag_id: p.into(),
        child_tag_id: c.into(),
    };
    TagRepository::link_tag_parent(pool, &req).await
}

async fn batch_op(
    pool: &SqlitePool,
    tags: &[&str],
    et: TagEntityType,
    ids: &[&str],
    op: TagBatchOp,
) -> u64 {
    let req = BatchTagItemsRequest {
        tag_ids: tags.iter().map(|s| (*s).to_string()).collect(),
        entity_type: et,
        entity_ids: ids.iter().map(|s| (*s).to_string()).collect(),
        op,
    };
    TagRepository::batch_update_tag_items(pool, &req)
        .await
        .unwrap()
        .affected
}

async fn add1(pool: &SqlitePool, tag: &str, et: TagEntityType, ids: &[&str]) -> u64 {
    batch_op(pool, &[tag], et, ids, TagBatchOp::Add).await
}

fn upd(id: &str, name: Option<&str>, color: Option<&str>, clear_color: bool) -> UpdateTagRequest {
    UpdateTagRequest {
        id: id.into(),
        name: name.map(str::to_string),
        color: color.map(str::to_string),
        clear_color,
    }
}

async fn seed(pool: &SqlitePool, art: &str, alb: &str, ver: &str, trk: &str, path: &str) {
    sqlx::query("INSERT OR IGNORE INTO artists (id, name, sort_name) VALUES (?, ?, ?)")
        .bind(art)
        .bind(art)
        .bind(art)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO canonical_albums \
         (id, title, sort_title, primary_artist_id, created_at) \
         VALUES (?, ?, ?, ?, '2026-11-27T00:00:00Z')",
    )
    .bind(alb)
    .bind(alb)
    .bind(alb)
    .bind(art)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO album_versions \
         (id, canonical_album_id, provider_id, external_album_id, codec, sample_rate_hz, bit_depth) \
         VALUES (?, ?, 'local', ?, 'flac', 44100, 16)",
    )
    .bind(ver)
    .bind(alb)
    .bind(format!("ext-{ver}"))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO track_sources \
         (id, version_id, provider_id, external_track_id, title, disc_number, track_number, \
          duration_ms, sample_rate_hz, bit_depth, codec, file_status) \
         VALUES (?, ?, 'local', ?, ?, 1, 1, 180000, 44100, 16, 'flac', 'present')",
    )
    .bind(trk)
    .bind(ver)
    .bind(path)
    .bind(trk)
    .execute(pool)
    .await
    .unwrap();
}

async fn count_items(pool: &SqlitePool, et: &str, eid: &str) -> i64 {
    sqlx::query_as::<_, (i64,)>(
        "SELECT COUNT(*) FROM tag_items WHERE entity_type = ? AND entity_id = ?",
    )
    .bind(et)
    .bind(eid)
    .fetch_one(pool)
    .await
    .unwrap()
    .0
}

fn by_id(tags: Vec<TagSummary>) -> HashMap<String, TagSummary> {
    tags.into_iter().map(|t| (t.id.clone(), t)).collect()
}

#[tokio::test]
async fn test_tag_crud_validation_and_cascade_delete() {
    let pool = open_test_database().await.unwrap();

    let empty = TagRepository::create_tag(
        &pool,
        &CreateTagRequest {
            name: "   ".into(),
            color: None,
        },
    )
    .await;
    assert!(empty.unwrap_err().to_string().contains("must not be empty"));

    let jazz = mk_tag(&pool, "  Jazz  ", Some(" #FFAA00 ")).await;
    assert_eq!(jazz.name, "Jazz");
    assert_eq!(jazz.color.as_deref(), Some("#FFAA00"));
    assert_eq!((jazz.direct_item_count, jazz.recursive_item_count), (0, 0));

    let dup = TagRepository::create_tag(
        &pool,
        &CreateTagRequest {
            name: "jAzZ".into(),
            color: None,
        },
    )
    .await;
    assert!(dup.unwrap_err().to_string().contains("already exists"));

    let bebop = mk_tag(&pool, "Bebop", None).await;

    // Case-only rename preserves color; duplicate rename fails
    let renamed = TagRepository::update_tag(&pool, &upd(&jazz.id, Some("JAZZ"), None, false))
        .await
        .unwrap();
    assert_eq!(renamed.name, "JAZZ");
    assert_eq!(renamed.color.as_deref(), Some("#FFAA00"));

    let conflict =
        TagRepository::update_tag(&pool, &upd(&jazz.id, Some("  bebop "), None, false)).await;
    assert!(conflict.unwrap_err().to_string().contains("already exists"));

    let recolored = TagRepository::update_tag(&pool, &upd(&jazz.id, None, Some("#00CC88"), false))
        .await
        .unwrap();
    assert_eq!(recolored.color.as_deref(), Some("#00CC88"));

    let cleared = TagRepository::update_tag(&pool, &upd(&jazz.id, None, Some("#112233"), true))
        .await
        .unwrap();
    assert_eq!(cleared.color, None);

    // Link + attach item, then delete and verify FK CASCADE cleans tag_links & tag_items
    try_link(&pool, &jazz.id, &bebop.id).await.unwrap();
    add1(&pool, &bebop.id, TagEntityType::AlbumGroup, &["alb-1"]).await;
    assert!(TagRepository::delete_tag(&pool, &bebop.id).await.unwrap());
    assert!(!TagRepository::delete_tag(&pool, &bebop.id).await.unwrap());

    let links: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tag_links")
        .fetch_one(&pool)
        .await
        .unwrap();
    let items: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tag_items")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((links.0, items.0), (0, 0));
}

#[tokio::test]
async fn test_dag_nesting_diamond_counts_and_subtree_expansion() {
    let pool = open_test_database().await.unwrap();
    let a = mk_tag(&pool, "A", None).await;
    let b = mk_tag(&pool, "B", None).await;
    let c = mk_tag(&pool, "C", None).await;
    let d = mk_tag(&pool, "D", None).await;

    // Multi-level diamond DAG: A -> B -> D and A -> C -> D
    for (p, ch) in [(&a, &b), (&a, &c), (&b, &d), (&c, &d)] {
        try_link(&pool, &p.id, &ch.id).await.unwrap();
    }

    add1(
        &pool,
        &d.id,
        TagEntityType::AlbumGroup,
        &["shared-id", "alb-d"],
    )
    .await;
    add1(&pool, &b.id, TagEntityType::AlbumGroup, &["shared-id"]).await;
    add1(&pool, &c.id, TagEntityType::Track, &["shared-id"]).await;
    add1(&pool, &a.id, TagEntityType::Artist, &["art-a"]).await;

    let t = by_id(TagRepository::list_tags(&pool).await.unwrap());
    assert!(t[&a.id].parent_ids.is_empty() && t[&a.id].child_ids.len() == 2);
    assert!(t[&d.id].parent_ids.len() == 2 && t[&d.id].child_ids.is_empty());
    assert_eq!(
        (t[&d.id].direct_item_count, t[&d.id].recursive_item_count),
        (2, 2)
    );
    assert_eq!(
        (t[&b.id].direct_item_count, t[&b.id].recursive_item_count),
        (1, 2)
    );
    assert_eq!(
        (t[&c.id].direct_item_count, t[&c.id].recursive_item_count),
        (1, 3)
    );
    assert_eq!(
        (t[&a.id].direct_item_count, t[&a.id].recursive_item_count),
        (1, 4)
    );

    let sub_a: HashSet<String> = TagRepository::expand_tag_subtree_ids(&pool, &a.id)
        .await
        .unwrap()
        .into_iter()
        .collect();
    let expected = HashSet::from([a.id.clone(), b.id.clone(), c.id.clone(), d.id.clone()]);
    assert_eq!(sub_a, expected);
    assert!(
        TagRepository::expand_tag_subtree_ids(&pool, "missing")
            .await
            .unwrap()
            .is_empty()
    );

    let unlink = TagLinkRequest {
        parent_tag_id: c.id.clone(),
        child_tag_id: d.id.clone(),
    };
    assert!(
        TagRepository::unlink_tag_parent(&pool, &unlink)
            .await
            .unwrap()
    );
    assert!(
        !TagRepository::unlink_tag_parent(&pool, &unlink)
            .await
            .unwrap()
    );
    let after = by_id(TagRepository::list_tags(&pool).await.unwrap());
    assert_eq!(after[&c.id].recursive_item_count, 1);
    assert_eq!(after[&d.id].parent_ids, vec![b.id.clone()]);
}

#[tokio::test]
async fn test_cycle_detection_self_two_node_and_three_node() {
    let pool = open_test_database().await.unwrap();
    let a = mk_tag(&pool, "A", None).await;
    let b = mk_tag(&pool, "B", None).await;
    let c = mk_tag(&pool, "C", None).await;

    let e1 = try_link(&pool, &a.id, &a.id).await.unwrap_err().to_string();
    assert!(e1.contains("TagCycleDetected"), "got: {e1}");

    try_link(&pool, &a.id, &b.id).await.unwrap();
    let e2 = try_link(&pool, &b.id, &a.id).await.unwrap_err().to_string();
    assert!(e2.contains("TagCycleDetected"), "got: {e2}");

    try_link(&pool, &b.id, &c.id).await.unwrap();
    let e3 = try_link(&pool, &c.id, &a.id).await.unwrap_err().to_string();
    assert!(e3.contains("TagCycleDetected"), "got: {e3}");
}

#[tokio::test]
async fn test_batch_update_and_get_entity_tags() {
    let pool = open_test_database().await.unwrap();
    let t1 = mk_tag(&pool, "Late Night", Some("#4455FF")).await;
    let t2 = mk_tag(&pool, "Audiophile", None).await;

    for (et, ids) in [
        (TagEntityType::AlbumGroup, vec!["alb-1", "alb-2"]),
        (TagEntityType::Track, vec!["trk-1", "trk-2"]),
        (TagEntityType::Artist, vec!["art-1"]),
    ] {
        let added = batch_op(&pool, &[&t1.id, &t2.id], et, &ids, TagBatchOp::Add).await;
        assert_eq!(added, (2 * ids.len()) as u64);
        assert_eq!(add1(&pool, &t1.id, et, &ids).await, 0);

        let attached = TagRepository::get_entity_tags(&pool, et, ids[0])
            .await
            .unwrap();
        let names: Vec<&str> = attached.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["Audiophile", "Late Night"]);

        let rm = batch_op(&pool, &[&t1.id], et, &[ids[0]], TagBatchOp::Remove).await;
        assert_eq!(rm, 1);
        let rem = TagRepository::get_entity_tags(&pool, et, ids[0])
            .await
            .unwrap();
        assert_eq!(rem.len(), 1);
        assert_eq!(rem[0].id, t2.id);
    }
}

#[tokio::test]
async fn test_integrity_hooks_merge_delete_prune_and_rebuild() {
    let pool = open_test_database().await.unwrap();
    let t_shared = mk_tag(&pool, "Shared", None).await;
    let t_src = mk_tag(&pool, "FromSrc", None).await;
    let t_keep = mk_tag(&pool, "Keep", None).await;

    // 1. merge_canonical_albums migrates source album tags & deletes source tag_items
    seed(
        &pool,
        "art-1",
        "alb-tgt",
        "ver-tgt",
        "trk-tgt",
        "c:/m/tgt.flac",
    )
    .await;
    seed(
        &pool,
        "art-1",
        "alb-src",
        "ver-src",
        "trk-src",
        "c:/m/src.flac",
    )
    .await;
    add1(
        &pool,
        &t_shared.id,
        TagEntityType::AlbumGroup,
        &["alb-tgt", "alb-src"],
    )
    .await;
    add1(&pool, &t_src.id, TagEntityType::AlbumGroup, &["alb-src"]).await;

    assert!(
        LibraryRepository::merge_canonical_albums(&pool, "alb-tgt", "alb-src")
            .await
            .unwrap()
    );
    assert_eq!(count_items(&pool, "album_group", "alb-src").await, 0);
    let tgt_ids: HashSet<String> =
        TagRepository::get_entity_tags(&pool, TagEntityType::AlbumGroup, "alb-tgt")
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
    assert_eq!(
        tgt_ids,
        HashSet::from([t_shared.id.clone(), t_src.id.clone()])
    );

    // 2. delete_canonical_album cleans album_group & child track tag_items
    add1(&pool, &t_keep.id, TagEntityType::Track, &["trk-tgt"]).await;
    LibraryRepository::delete_canonical_album(&pool, "alb-tgt")
        .await
        .unwrap();
    assert_eq!(count_items(&pool, "album_group", "alb-tgt").await, 0);
    assert_eq!(count_items(&pool, "track", "trk-tgt").await, 0);

    // 3. prune_missing_local_tracks cleans track, empty album_group, & orphan artist tag_items
    seed(
        &pool,
        "art-orphan",
        "alb-p",
        "ver-p",
        "trk-p",
        "c:/m/gone.flac",
    )
    .await;
    add1(&pool, &t_keep.id, TagEntityType::Track, &["trk-p"]).await;
    add1(&pool, &t_keep.id, TagEntityType::AlbumGroup, &["alb-p"]).await;
    add1(&pool, &t_keep.id, TagEntityType::Artist, &["art-orphan"]).await;

    let report = LibraryRepository::prune_missing_local_tracks(&pool, None, &HashSet::new())
        .await
        .unwrap();
    assert_eq!((report.tracks_pruned, report.albums_pruned), (1, 1));
    assert_eq!(count_items(&pool, "track", "trk-p").await, 0);
    assert_eq!(count_items(&pool, "album_group", "alb-p").await, 0);
    assert_eq!(count_items(&pool, "artist", "art-orphan").await, 0);

    // 4. Force Rebuild snapshots & remaps album_group tag_items when album grouping changes
    seed(
        &pool,
        "art-rb",
        "alb-old",
        "ver-old",
        "trk-rb",
        "c:/m/rb.flac",
    )
    .await;
    add1(&pool, &t_keep.id, TagEntityType::AlbumGroup, &["alb-old"]).await;

    let snapshot = LibraryRepository::snapshot_album_user_bindings(&pool)
        .await
        .unwrap();
    let _ = LibraryRepository::prepare_force_rebuild(&pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO canonical_albums (id, title, sort_title, primary_artist_id, created_at) \
         VALUES ('alb-new', 'New', 'New', 'art-rb', '2026-11-27T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO album_versions \
         (id, canonical_album_id, provider_id, external_album_id, codec, sample_rate_hz, bit_depth) \
         VALUES ('ver-new', 'alb-new', 'local', 'ext-ver-new', 'flac', 44100, 16)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE track_sources SET version_id = 'ver-new' WHERE id = 'trk-rb'")
        .execute(&pool)
        .await
        .unwrap();

    let _ = LibraryRepository::finalize_force_rebuild(&pool, &snapshot)
        .await
        .unwrap();
    assert_eq!(count_items(&pool, "album_group", "alb-old").await, 0);
    let remapped = TagRepository::get_entity_tags(&pool, TagEntityType::AlbumGroup, "alb-new")
        .await
        .unwrap();
    assert_eq!(remapped.len(), 1);
    assert_eq!(remapped[0].id, t_keep.id);
}
