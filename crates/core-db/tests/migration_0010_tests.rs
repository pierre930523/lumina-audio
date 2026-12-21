use core_db::open_test_database;
use sqlx::SqlitePool;

async fn table_exists(pool: &SqlitePool, name: &str) -> bool {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(name)
            .fetch_optional(pool)
            .await
            .unwrap();
    row.is_some()
}

async fn column_exists(pool: &SqlitePool, table: &str, col: &str) -> bool {
    let sql = format!("PRAGMA table_info({table})");
    let rows: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as(&sql).fetch_all(pool).await.unwrap();
    rows.iter().any(|(_, name, _, _, _, _)| name == col)
}

#[tokio::test]
async fn test_migration_0010_schema_constraints_and_cascades() {
    let pool = open_test_database().await.unwrap();

    for tbl in ["tags", "tag_links", "tag_items", "library_folders"] {
        assert!(table_exists(&pool, tbl).await, "missing table {tbl}");
    }

    assert!(column_exists(&pool, "track_sources", "folder_id").await);
    assert!(column_exists(&pool, "track_sources", "added_at").await);
    assert!(column_exists(&pool, "track_sources", "record_label").await);
    assert!(column_exists(&pool, "canonical_albums", "record_label").await);

    // Insert tags & test UNIQUE(normalized_name)
    let now = "2026-11-27T00:00:00Z";
    sqlx::query(
        "INSERT INTO tags (id, name, normalized_name, color, created_at, updated_at) \
         VALUES ('t1', 'Jazz', 'jazz', '#FFAA00', ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO tags (id, name, normalized_name, color, created_at, updated_at) \
         VALUES ('t2', 'Bebop', 'bebop', NULL, ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    let dup_res = sqlx::query(
        "INSERT INTO tags (id, name, normalized_name, color, created_at, updated_at) \
         VALUES ('t3', 'JAZZ', 'jazz', NULL, ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(&pool)
    .await;
    assert!(dup_res.is_err(), "duplicate normalized_name must fail");

    // Self-loop CHECK on tag_links must fail
    let self_link = sqlx::query(
        "INSERT INTO tag_links (parent_tag_id, child_tag_id, created_at) VALUES ('t1', 't1', ?)",
    )
    .bind(now)
    .execute(&pool)
    .await;
    assert!(self_link.is_err(), "self-loop tag link must fail");

    // Valid tag_link & tag_item
    sqlx::query(
        "INSERT INTO tag_links (parent_tag_id, child_tag_id, created_at) VALUES ('t1', 't2', ?)",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    let bad_entity = sqlx::query(
        "INSERT INTO tag_items (tag_id, entity_type, entity_id, created_at) \
         VALUES ('t1', 'playlist', 'pl-1', ?)",
    )
    .bind(now)
    .execute(&pool)
    .await;
    assert!(bad_entity.is_err(), "invalid entity_type must fail CHECK");

    sqlx::query(
        "INSERT INTO tag_items (tag_id, entity_type, entity_id, created_at) \
         VALUES ('t2', 'album_group', 'alb-1', ?)",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    // Deleting tag cascades tag_links and tag_items
    sqlx::query("DELETE FROM tags WHERE id = 't2'")
        .execute(&pool)
        .await
        .unwrap();

    let (link_cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tag_links")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (item_cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tag_items")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(link_cnt, 0);
    assert_eq!(item_cnt, 0);

    // Folder hierarchy & ON DELETE CASCADE
    sqlx::query(
        "INSERT INTO library_folders \
         (id, root_id, parent_id, name, norm_path, display_path, depth, direct_track_count, recursive_track_count, updated_at) \
         VALUES ('f1', NULL, NULL, 'Music', 'd:/music', 'D:\\Music', 0, 0, 1, ?)",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO library_folders \
         (id, root_id, parent_id, name, norm_path, display_path, depth, direct_track_count, recursive_track_count, updated_at) \
         VALUES ('f2', NULL, 'f1', 'Jazz', 'd:/music/jazz', 'D:\\Music\\Jazz', 1, 1, 1, ?)",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("DELETE FROM library_folders WHERE id = 'f1'")
        .execute(&pool)
        .await
        .unwrap();
    let (fld_cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM library_folders")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(fld_cnt, 0);
}
