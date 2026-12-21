use std::collections::HashMap;

use chrono::Utc;
use core_types::{
    ScrobbleBacklogEntry, ScrobbleServiceConfig, ScrobbleServiceKind, ScrobbleSettings,
    ScrobbleTrackPayload,
};
use sqlx::{Row, SqlitePool};

use crate::error::{DbError, Result};
use crate::repository::tx::ImmediateTx;

pub struct ScrobbleRepository;

fn sanitize_opt_text(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn truncate_error(msg: &str) -> String {
    const MAX_LEN: usize = 500;
    let trimmed = msg.trim();
    if trimmed.chars().count() <= MAX_LEN {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(MAX_LEN - 3).collect();
    format!("{prefix}...")
}

fn parse_service_config_row(row: &sqlx::sqlite::SqliteRow) -> Result<ScrobbleServiceConfig> {
    let raw_service: String = row.try_get("service")?;
    let service = ScrobbleServiceKind::from_str_lossy(&raw_service).ok_or_else(|| {
        DbError::ConstraintViolation(format!("Unknown scrobble service '{raw_service}'"))
    })?;
    let enabled_int: i64 = row.try_get("enabled")?;
    Ok(ScrobbleServiceConfig {
        service,
        enabled: enabled_int != 0,
        base_url: row.try_get("base_url")?,
        username: row.try_get("username")?,
        last_scrobble_at: row.try_get("last_scrobble_at")?,
        last_error: row.try_get("last_error")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn parse_backlog_row(row: &sqlx::sqlite::SqliteRow) -> Result<ScrobbleBacklogEntry> {
    let raw_service: String = row.try_get("service")?;
    let service = ScrobbleServiceKind::from_str_lossy(&raw_service).ok_or_else(|| {
        DbError::ConstraintViolation(format!("Unknown scrobble service '{raw_service}'"))
    })?;
    let duration_raw: i64 = row.try_get("duration_secs")?;
    let track_num_raw: Option<i64> = row.try_get("track_number")?;
    let attempt_raw: i64 = row.try_get("attempt_count")?;
    Ok(ScrobbleBacklogEntry {
        id: row.try_get("id")?,
        service,
        artist: row.try_get("artist")?,
        track: row.try_get("track")?,
        album: row.try_get("album")?,
        album_artist: row.try_get("album_artist")?,
        duration_secs: duration_raw.max(0) as u32,
        track_number: track_num_raw.filter(|&v| v > 0).map(|v| v as u32),
        timestamp: row.try_get("timestamp")?,
        mbid: row.try_get("mbid")?,
        isrc: row.try_get("isrc")?,
        source_track_id: row.try_get("source_track_id")?,
        attempt_count: attempt_raw.max(0) as u32,
        next_retry_at: row.try_get("next_retry_at")?,
        last_error: row.try_get("last_error")?,
        created_at: row.try_get("created_at")?,
    })
}

impl ScrobbleRepository {
    pub async fn get_settings(pool: &SqlitePool) -> Result<ScrobbleSettings> {
        let row = sqlx::query(
            "SELECT threshold_percent, min_duration_secs, max_play_secs
             FROM scrobble_settings WHERE id = 1",
        )
        .fetch_optional(pool)
        .await?;
        let Some(row) = row else {
            return Ok(ScrobbleSettings::default());
        };
        let pct: i64 = row.try_get("threshold_percent")?;
        let min_dur: i64 = row.try_get("min_duration_secs")?;
        let max_play: i64 = row.try_get("max_play_secs")?;
        Ok(ScrobbleSettings {
            threshold_percent: pct.clamp(50, 100) as u8,
            min_duration_secs: min_dur.max(30) as u32,
            max_play_secs: max_play.max(30) as u32,
        })
    }

    pub async fn set_threshold_percent(
        pool: &SqlitePool,
        threshold_percent: u8,
    ) -> Result<ScrobbleSettings> {
        if !(50..=100).contains(&threshold_percent) {
            return Err(DbError::ConstraintViolation(format!(
                "threshold_percent must be between 50 and 100 (got {threshold_percent})"
            )));
        }
        let now = Utc::now().to_rfc3339();
        let mut tx = ImmediateTx::begin(pool).await?;
        sqlx::query(
            "INSERT INTO scrobble_settings (id, threshold_percent, min_duration_secs, max_play_secs, updated_at)
             VALUES (1, ?, 30, 240, ?)
             ON CONFLICT(id) DO UPDATE SET
               threshold_percent = excluded.threshold_percent,
               updated_at = excluded.updated_at",
        )
        .bind(i64::from(threshold_percent))
        .bind(&now)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Self::get_settings(pool).await
    }

    pub async fn list_service_configs(pool: &SqlitePool) -> Result<Vec<ScrobbleServiceConfig>> {
        let rows = sqlx::query(
            "SELECT service, enabled, base_url, username, last_scrobble_at, last_error, updated_at
             FROM scrobble_service_states",
        )
        .fetch_all(pool)
        .await?;

        let mut by_service = HashMap::new();
        for row in &rows {
            let cfg = parse_service_config_row(row)?;
            by_service.insert(cfg.service, cfg);
        }

        let mut out = Vec::with_capacity(ScrobbleServiceKind::ALL.len());
        for kind in ScrobbleServiceKind::ALL {
            if let Some(cfg) = by_service.remove(&kind) {
                out.push(cfg);
            } else {
                out.push(ScrobbleServiceConfig {
                    service: kind,
                    enabled: false,
                    base_url: None,
                    username: None,
                    last_scrobble_at: None,
                    last_error: None,
                    updated_at: String::new(),
                });
            }
        }
        Ok(out)
    }

    pub async fn get_service_config(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
    ) -> Result<ScrobbleServiceConfig> {
        let row = sqlx::query(
            "SELECT service, enabled, base_url, username, last_scrobble_at, last_error, updated_at
             FROM scrobble_service_states WHERE service = ?",
        )
        .bind(service.as_str())
        .fetch_optional(pool)
        .await?;
        if let Some(row) = row {
            return parse_service_config_row(&row);
        }
        Ok(ScrobbleServiceConfig {
            service,
            enabled: false,
            base_url: None,
            username: None,
            last_scrobble_at: None,
            last_error: None,
            updated_at: String::new(),
        })
    }

    pub async fn upsert_service_config(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
        enabled: Option<bool>,
        base_url: Option<Option<&str>>,
        username: Option<Option<&str>>,
        clear_error: bool,
    ) -> Result<ScrobbleServiceConfig> {
        let current = Self::get_service_config(pool, service).await?;
        let next_enabled = enabled.unwrap_or(current.enabled);
        let next_base_url = match base_url {
            Some(v) => sanitize_opt_text(v),
            None => current.base_url,
        };
        let next_username = match username {
            Some(v) => sanitize_opt_text(v),
            None => current.username,
        };
        let next_error = if clear_error {
            None
        } else {
            current.last_error
        };
        let now = Utc::now().to_rfc3339();

        let mut tx = ImmediateTx::begin(pool).await?;
        sqlx::query(
            "INSERT INTO scrobble_service_states
                (service, enabled, base_url, username, last_scrobble_at, last_error, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(service) DO UPDATE SET
                enabled = excluded.enabled,
                base_url = excluded.base_url,
                username = excluded.username,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at",
        )
        .bind(service.as_str())
        .bind(if next_enabled { 1_i64 } else { 0_i64 })
        .bind(&next_base_url)
        .bind(&next_username)
        .bind(current.last_scrobble_at)
        .bind(&next_error)
        .bind(&now)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;

        Self::get_service_config(pool, service).await
    }

    pub async fn record_service_success(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
        scrobbled_at: i64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = ImmediateTx::begin(pool).await?;
        sqlx::query(
            "UPDATE scrobble_service_states
             SET last_scrobble_at = ?, last_error = NULL, updated_at = ?
             WHERE service = ?",
        )
        .bind(scrobbled_at)
        .bind(&now)
        .bind(service.as_str())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn record_service_error(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
        error_msg: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let truncated = truncate_error(error_msg);
        let mut tx = ImmediateTx::begin(pool).await?;
        sqlx::query(
            "UPDATE scrobble_service_states
             SET last_error = ?, updated_at = ?
             WHERE service = ?",
        )
        .bind(&truncated)
        .bind(&now)
        .bind(service.as_str())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn enqueue_backlog(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
        payload: &ScrobbleTrackPayload,
        last_error: Option<&str>,
        next_retry_at: i64,
    ) -> Result<i64> {
        let artist = payload.artist.trim();
        let track = payload.track.trim();
        if artist.is_empty() || track.is_empty() {
            return Err(DbError::ConstraintViolation(
                "Scrobble payload requires non-empty artist and track".into(),
            ));
        }
        if payload.duration_secs < 30 {
            return Err(DbError::ConstraintViolation(format!(
                "Tracks shorter than 30 seconds cannot be scrobbled (got {}s)",
                payload.duration_secs
            )));
        }
        let timestamp = payload.timestamp.max(0);
        let now_secs = Utc::now().timestamp();
        let err_truncated = last_error.map(truncate_error);

        let mut tx = ImmediateTx::begin(pool).await?;
        sqlx::query(
            "INSERT INTO scrobble_backlog (
                service, artist, track, album, album_artist, duration_secs,
                track_number, timestamp, mbid, isrc, source_track_id,
                attempt_count, next_retry_at, last_error, created_at
             )
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)
             ON CONFLICT(service, artist, track, timestamp) DO UPDATE SET
                album = COALESCE(excluded.album, scrobble_backlog.album),
                album_artist = COALESCE(excluded.album_artist, scrobble_backlog.album_artist),
                duration_secs = excluded.duration_secs,
                track_number = COALESCE(excluded.track_number, scrobble_backlog.track_number),
                mbid = COALESCE(excluded.mbid, scrobble_backlog.mbid),
                isrc = COALESCE(excluded.isrc, scrobble_backlog.isrc),
                source_track_id = COALESCE(excluded.source_track_id, scrobble_backlog.source_track_id),
                next_retry_at = MIN(scrobble_backlog.next_retry_at, excluded.next_retry_at),
                last_error = COALESCE(excluded.last_error, scrobble_backlog.last_error)",
        )
        .bind(service.as_str())
        .bind(artist)
        .bind(track)
        .bind(sanitize_opt_text(payload.album.as_deref()))
        .bind(sanitize_opt_text(payload.album_artist.as_deref()))
        .bind(i64::from(payload.duration_secs))
        .bind(payload.track_number.filter(|&n| n > 0).map(i64::from))
        .bind(timestamp)
        .bind(sanitize_opt_text(payload.mbid.as_deref()))
        .bind(sanitize_opt_text(payload.isrc.as_deref()))
        .bind(sanitize_opt_text(payload.source_track_id.as_deref()))
        .bind(next_retry_at.max(0))
        .bind(err_truncated)
        .bind(now_secs)
        .execute(tx.conn())
        .await?;

        let (id,): (i64,) = sqlx::query_as(
            "SELECT id FROM scrobble_backlog
             WHERE service = ? AND artist = ? AND track = ? AND timestamp = ?",
        )
        .bind(service.as_str())
        .bind(artist)
        .bind(track)
        .bind(timestamp)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn fetch_due_backlog(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
        now_secs: i64,
        limit: usize,
    ) -> Result<Vec<ScrobbleBacklogEntry>> {
        let clamped_limit = limit.clamp(1, 500) as i64;
        let rows = sqlx::query(
            "SELECT id, service, artist, track, album, album_artist, duration_secs,
                    track_number, timestamp, mbid, isrc, source_track_id,
                    attempt_count, next_retry_at, last_error, created_at
             FROM scrobble_backlog
             WHERE service = ? AND next_retry_at <= ?
             ORDER BY timestamp ASC, id ASC
             LIMIT ?",
        )
        .bind(service.as_str())
        .bind(now_secs)
        .bind(clamped_limit)
        .fetch_all(pool)
        .await?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in &rows {
            entries.push(parse_backlog_row(row)?);
        }
        Ok(entries)
    }

    pub async fn delete_backlog_ids(pool: &SqlitePool, ids: &[i64]) -> Result<u64> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut total = 0_u64;
        let mut tx = ImmediateTx::begin(pool).await?;
        for chunk in ids.chunks(100) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("DELETE FROM scrobble_backlog WHERE id IN ({placeholders})");
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(*id);
            }
            let res = query.execute(tx.conn()).await?;
            total += res.rows_affected();
        }
        tx.commit().await?;
        Ok(total)
    }

    pub async fn mark_backlog_retry(
        pool: &SqlitePool,
        ids: &[i64],
        next_retry_at: i64,
        last_error: &str,
    ) -> Result<u64> {
        if ids.is_empty() {
            return Ok(0);
        }
        let truncated = truncate_error(last_error);
        let mut total = 0_u64;
        let mut tx = ImmediateTx::begin(pool).await?;
        for chunk in ids.chunks(100) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "UPDATE scrobble_backlog
                 SET attempt_count = attempt_count + 1,
                     next_retry_at = ?,
                     last_error = ?
                 WHERE id IN ({placeholders})"
            );
            let mut query = sqlx::query(&sql)
                .bind(next_retry_at.max(0))
                .bind(&truncated);
            for id in chunk {
                query = query.bind(*id);
            }
            let res = query.execute(tx.conn()).await?;
            total += res.rows_affected();
        }
        tx.commit().await?;
        Ok(total)
    }

    pub async fn count_pending_by_service(
        pool: &SqlitePool,
    ) -> Result<HashMap<ScrobbleServiceKind, i64>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT service, COUNT(*) AS cnt FROM scrobble_backlog GROUP BY service",
        )
        .fetch_all(pool)
        .await?;
        let mut counts = HashMap::new();
        for (raw_service, cnt) in rows {
            if let Some(kind) = ScrobbleServiceKind::from_str_lossy(&raw_service) {
                counts.insert(kind, cnt);
            }
        }
        Ok(counts)
    }

    pub async fn count_total_pending(pool: &SqlitePool) -> Result<i64> {
        let (cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM scrobble_backlog")
            .fetch_one(pool)
            .await?;
        Ok(cnt)
    }

    pub async fn clear_backlog_for_service(
        pool: &SqlitePool,
        service: ScrobbleServiceKind,
    ) -> Result<u64> {
        let mut tx = ImmediateTx::begin(pool).await?;
        let res = sqlx::query("DELETE FROM scrobble_backlog WHERE service = ?")
            .bind(service.as_str())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected())
    }
}
