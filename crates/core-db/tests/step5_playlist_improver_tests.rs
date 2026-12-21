use core_db::{PlaylistImproverRepository as Repo, SqlitePool, open_test_database};
use core_types::{
    AddStaticPlaylistTracksRequest, ApplyPlaylistImprovementsRequest, CreateStaticPlaylistRequest,
    PlaylistImprovementKind as Kind, StaticPlaylistDetail,
};

struct Fix {
    pool: SqlitePool,
}

impl Fix {
    async fn new() -> Self {
        Self {
            pool: open_test_database().await.unwrap(),
        }
    }

    async fn album(&self, art: &str, artist: &str, alb: &str, title: &str) {
        sqlx::query("INSERT OR IGNORE INTO artists (id, name, sort_name) VALUES (?, ?, ?)")
            .bind(art)
            .bind(artist)
            .bind(artist)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO canonical_albums \
             (id, title, sort_title, primary_artist_id, created_at) \
             VALUES (?, ?, ?, ?, '2026-01-01T00:00:00Z')",
        )
        .bind(alb)
        .bind(title)
        .bind(title)
        .bind(art)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn ver(&self, vid: &str, alb: &str, prov: &str, fmt: (&str, i64, i64, i32), score: f64) {
        sqlx::query(
            "INSERT OR IGNORE INTO album_versions \
             (id, canonical_album_id, provider_id, external_album_id, codec, \
              sample_rate_hz, bit_depth, channels, is_dsd, quality_score) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 2, ?, ?)",
        )
        .bind(vid)
        .bind(alb)
        .bind(prov)
        .bind(format!("ext-{vid}"))
        .bind(fmt.0)
        .bind(fmt.1)
        .bind(fmt.2)
        .bind(fmt.3)
        .bind(score)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn t(&self, id: &str, vid: &str, title: &str, artist: &str, dur: i64) {
        let ext = format!("/fk/{id}.audio");
        self.t_ext(id, vid, &ext, title, artist, dur).await;
    }

    async fn t_ext(&self, id: &str, vid: &str, ext: &str, title: &str, artist: &str, dur: i64) {
        let (prov, codec, sr, bits, dsd): (String, String, i64, i64, i32) = sqlx::query_as(
            "SELECT provider_id, codec, sample_rate_hz, bit_depth, is_dsd \
             FROM album_versions WHERE id = ?",
        )
        .bind(vid)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO track_sources \
             (id, version_id, provider_id, external_track_id, title, artist_name, \
              disc_number, track_number, duration_ms, sample_rate_hz, bit_depth, \
              codec, is_dsd, file_status) \
             VALUES (?, ?, ?, ?, ?, ?, 1, 1, ?, ?, ?, ?, ?, 'present')",
        )
        .bind(id)
        .bind(vid)
        .bind(prov)
        .bind(ext)
        .bind(title)
        .bind(artist)
        .bind(dur)
        .bind(sr)
        .bind(bits)
        .bind(codec)
        .bind(dsd)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn missing(&self, id: &str) {
        sqlx::query("UPDATE track_sources SET file_status = 'missing' WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn isrc(&self, id: &str, isrc: &str) {
        sqlx::query("UPDATE track_sources SET isrc = ? WHERE id = ?")
            .bind(isrc)
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn pl(&self, name: &str, ids: &[&str]) -> StaticPlaylistDetail {
        let req = CreateStaticPlaylistRequest {
            name: name.into(),
            track_ids: ids.iter().map(|s| (*s).into()).collect(),
        };
        Repo::create_static_playlist(&self.pool, &req)
            .await
            .unwrap()
    }

    async fn order(&self, pid: &str) -> Vec<(i64, Option<String>)> {
        Repo::get_static_playlist_detail(&self.pool, pid)
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|i| (i.position, i.resolved_track_source_id))
            .collect()
    }
}

#[tokio::test]
async fn test_static_playlist_crud_and_ordering() {
    let f = Fix::new().await;
    f.album("a1", "Pink Floyd", "alb1", "DSOTM").await;
    f.ver("v1", "alb1", "local", ("flac", 96000, 24, 0), 800.0)
        .await;
    f.t("t1", "v1", "Speak to Me", "Pink Floyd", 90_000).await;
    f.t("t2", "v1", "Breathe", "Pink Floyd", 163_000).await;

    let pl = f.pl("Late Night Hi-Res", &["t1"]).await;
    let pid = &pl.playlist.id;
    assert_eq!(pl.playlist.provider_id, "user");
    assert_eq!(pl.playlist.source_path, format!("lumina://playlist/{pid}"));
    assert_eq!(
        (pl.playlist.track_count, pl.playlist.resolved_count),
        (1, 1)
    );
    assert_eq!((pl.items[0].position, pl.items[0].is_missing), (0, false));

    let req = AddStaticPlaylistTracksRequest {
        track_ids: vec!["t2".into()],
    };
    let added = Repo::add_tracks_to_static_playlist(&f.pool, pid, &req)
        .await
        .unwrap();
    assert_eq!(added.playlist.track_count, 2);
    assert_eq!(added.items[1].position, 1);
    assert_eq!(
        added.items[1].resolved_track_source_id.as_deref(),
        Some("t2")
    );

    let list = Repo::list_static_playlists(&f.pool).await.unwrap();
    assert_eq!((list.len(), list[0].track_count), (1, 2));

    assert!(Repo::delete_static_playlist(&f.pool, pid).await.unwrap());
    assert!(!Repo::delete_static_playlist(&f.pool, pid).await.unwrap());
    assert!(
        Repo::list_static_playlists(&f.pool)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn test_duplicate_detection_exact_and_normalized_keeps_highest_quality() {
    let f = Fix::new().await;
    f.album("a1", "Pink Floyd", "alb1", "Dark Side").await;
    f.ver("vm", "alb1", "local", ("mp3", 44100, 16, 0), 350.0)
        .await;
    f.ver("vh", "alb1", "local", ("flac", 96000, 24, 0), 820.0)
        .await;

    f.t("t-mp3", "vm", "Time (Remastered)!", "Pink Floyd", 413_000)
        .await;
    f.t("t-hr", "vh", "time remastered", "pink floyd", 414_500)
        .await;
    f.t("t-lv", "vh", "Time (Remastered)", "Pink Floyd", 422_000)
        .await;

    let pl = f.pl("Dup Test", &["t-mp3", "t-lv", "t-hr", "t-hr"]).await;
    let r = Repo::analyze_playlist_improvements(&f.pool, &pl.playlist.id)
        .await
        .unwrap();
    assert_eq!(
        (
            r.total_items,
            r.duplicate_count,
            r.repair_count,
            r.upgrade_count
        ),
        (4, 2, 0, 0)
    );

    let dups: Vec<_> = r
        .suggestions
        .iter()
        .filter(|s| s.kind == Kind::Duplicate)
        .collect();
    assert_eq!(
        (dups[0].position, dups[0].duplicate_of_position),
        (0, Some(2))
    );
    assert_eq!(
        dups[0]
            .candidate_track
            .as_ref()
            .map(|t| t.track_id.as_str()),
        Some("t-hr")
    );
    assert_eq!(
        (dups[1].position, dups[1].duplicate_of_position),
        (3, Some(2))
    );

    // Pure read-only guarantee
    assert_eq!(f.order(&pl.playlist.id).await.len(), 4);
}

#[tokio::test]
async fn test_repair_album_group_cross_library_unresolved_and_disk_missing() {
    let f = Fix::new().await;
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("01_missing_on_disk.flac");
    let pres = dir.path().join("01_healthy_on_disk.flac");
    std::fs::write(&pres, b"dummy").unwrap();

    f.album("a1", "Miles Davis", "kob", "Kind of Blue").await;
    f.album("a1", "Miles Davis", "cmp", "Best of Miles").await;
    f.album("a2", "Bill Evans", "ev1", "Waltz Old").await;
    f.album("a2", "Bill Evans", "ev2", "Waltz New").await;

    f.ver("vk1", "kob", "local", ("flac", 44100, 16, 0), 700.0)
        .await;
    f.ver("vk2", "kob", "local", ("flac", 96000, 24, 0), 800.0)
        .await;
    f.ver("vc", "cmp", "local", ("dsf", 2822400, 1, 1), 860.0)
        .await;
    f.ver("ve1", "ev1", "local", ("mp3", 44100, 16, 0), 320.0)
        .await;
    f.ver("ve2", "ev2", "local", ("flac", 192000, 24, 0), 840.0)
        .await;

    // 1. Same album group priority over higher-scoring cross-library compilation
    f.t("sw-bad", "vk1", "So What", "Miles Davis", 562_000)
        .await;
    f.missing("sw-bad").await;
    f.t("sw-grp", "vk2", "So What", "Miles Davis", 562_500)
        .await;
    f.t("sw-cmp", "vc", "So What", "Miles Davis", 562_000).await;

    // 2. Cross-library normalized (title, artist, duration ±3s) repair
    f.t("wz-bad", "ve1", "Waltz for Debby", "Bill Evans", 419_000)
        .await;
    f.missing("wz-bad").await;
    f.t("wz-ok", "ve2", "Waltz for Debby", "Bill Evans", 420_200)
        .await;

    // 3. Real local file missing on disk (DB still 'present') -> Smart disk check catches it
    f.t_ext(
        "dk-bad",
        "ve1",
        gone.to_str().unwrap(),
        "Foolish Heart",
        "Bill Evans",
        296_000,
    )
    .await;
    f.t_ext(
        "dk-ok",
        "ve2",
        pres.to_str().unwrap(),
        "Foolish Heart",
        "Bill Evans",
        296_500,
    )
    .await;

    let pl = f.pl("Repair Test", &["sw-bad", "wz-bad", "dk-bad"]).await;
    sqlx::query(
        "INSERT INTO playlist_items (playlist_id, position, raw_entry, resolved_track_source_id) \
         VALUES (?, 3, '/old/02 - Bill Evans - Waltz for Debby.flac', NULL)",
    )
    .bind(&pl.playlist.id)
    .execute(&f.pool)
    .await
    .unwrap();

    let r = Repo::analyze_playlist_improvements(&f.pool, &pl.playlist.id)
        .await
        .unwrap();
    let got: Vec<_> = r
        .suggestions
        .iter()
        .map(|s| {
            (
                s.position,
                s.kind,
                s.candidate_track.as_ref().map(|t| t.track_id.as_str()),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (0, Kind::Repair, Some("sw-grp")),
            (1, Kind::Repair, Some("wz-ok")),
            (2, Kind::Repair, Some("dk-ok")),
            (3, Kind::Repair, Some("wz-ok")),
        ]
    );

    let nd = Repo::analyze_playlist_improvements_with_options(&f.pool, &pl.playlist.id, false)
        .await
        .unwrap();
    assert_eq!((nd.repair_count, nd.upgrade_count), (3, 1));
}

#[tokio::test]
async fn test_upgrade_partial_apply_order_preservation_and_snapshot_revert() {
    let f = Fix::new().await;
    f.album("a1", "Daft Punk", "ram", "RAM").await;
    f.ver("vm", "ram", "local", ("mp3", 44100, 16, 0), 350.0)
        .await;
    f.ver("vq", "ram", "qobuz", ("flac", 44100, 16, 0), 680.0)
        .await;
    f.ver("vh", "ram", "local", ("flac", 88200, 24, 0), 810.0)
        .await;
    f.ver("vd", "ram", "local", ("dsf", 2822400, 1, 1), 860.0)
        .await;

    f.t("t-anc", "vd", "Give Life Back", "Daft Punk", 274_000)
        .await;
    f.t("t-d1", "vm", "Get Lucky", "Daft Punk", 369_000).await;
    f.t("t-d2", "vh", "Get Lucky", "Daft Punk", 369_500).await;
    f.t("t-brk", "vm", "Giorgio", "Daft Punk", 544_000).await;
    f.missing("t-brk").await;
    f.t("t-rep", "vh", "Giorgio", "Daft Punk", 544_000).await;
    f.t_ext(
        "t-str",
        "vq",
        "qobuz:999",
        "Instant Crush",
        "Daft Punk",
        337_000,
    )
    .await;
    f.t("t-dsd", "vd", "Instant Crush", "Daft Punk", 337_000)
        .await;
    f.isrc("t-str", "USQX91300105").await;
    f.isrc("t-dsd", "USQX91300105").await;

    let pl = f
        .pl("Mixed", &["t-anc", "t-d1", "t-brk", "t-str", "t-d2"])
        .await;
    let pid = &pl.playlist.id;

    let noop = Repo::apply_playlist_improvements(&f.pool, pid, &[])
        .await
        .unwrap();
    assert!(noop.snapshot_id.is_none());
    assert_eq!(noop.final_track_count, 5);

    let r = Repo::analyze_playlist_improvements(&f.pool, pid)
        .await
        .unwrap();
    assert_eq!(
        (r.duplicate_count, r.repair_count, r.upgrade_count),
        (1, 1, 1)
    );

    // Partial selection: apply ONLY duplicate + repair, leave upgrade untouched
    let ids = vec![
        r.suggestions[0].suggestion_id.clone(),
        r.suggestions[1].suggestion_id.clone(),
    ];
    let res1 = Repo::apply_playlist_improvements(&f.pool, pid, &ids)
        .await
        .unwrap();
    let snap1 = res1.snapshot_id.clone().expect("snapshot created");
    assert_eq!(
        (
            res1.duplicates_removed,
            res1.tracks_repaired,
            res1.tracks_upgraded
        ),
        (1, 1, 0)
    );
    assert_eq!(res1.final_track_count, 4);
    assert_eq!(
        f.order(pid).await,
        vec![
            (0, Some("t-anc".into())),
            (1, Some("t-rep".into())),
            (2, Some("t-str".into())),
            (3, Some("t-d2".into())),
        ]
    );

    // Second pass using apply_kinds: Upgrade
    let req2 = ApplyPlaylistImprovementsRequest {
        suggestion_ids: vec![],
        apply_kinds: Some(vec![Kind::Upgrade]),
        reason: Some("upgrade_pass".into()),
    };
    let res2 = Repo::apply_playlist_improvements_request(&f.pool, pid, &req2)
        .await
        .unwrap();
    assert_eq!(res2.tracks_upgraded, 1);
    let snap2 = res2.snapshot_id.clone().expect("2nd snapshot");

    let snaps = Repo::list_playlist_snapshots(&f.pool, pid).await.unwrap();
    assert_eq!(snaps.len(), 2);
    assert_eq!(
        (snaps[0].id.as_str(), snaps[0].reason.as_str()),
        (snap2.as_str(), "upgrade_pass")
    );
    assert_eq!(
        (snaps[1].id.as_str(), snaps[1].track_count),
        (snap1.as_str(), 5)
    );

    // Revert to snap1 -> restores exact original 5 items & positions 0..=4
    let rev = Repo::revert_playlist_snapshot(&f.pool, &snap1)
        .await
        .unwrap();
    assert_eq!(
        (rev.playlist_id.as_str(), rev.restored_track_count),
        (pid.as_str(), 5)
    );
    assert_eq!(
        f.order(pid).await,
        vec![
            (0, Some("t-anc".into())),
            (1, Some("t-d1".into())),
            (2, Some("t-brk".into())),
            (3, Some("t-str".into())),
            (4, Some("t-d2".into())),
        ]
    );
}
