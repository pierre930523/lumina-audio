use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::models::{LyricsManager, LyricsResult, LyricsSource};
use crate::http::{HttpRequest, HttpTransport, ReqwestHttpTransport, endpoint_url};

pub const DEFAULT_LRCLIB_BASE_URL: &str = "https://lrclib.net";
pub const LRCLIB_USER_AGENT: &str = concat!(
    "Lumina-Audio/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/lumina-audio/lumina-audio)"
);
pub const ONLINE_LYRICS_PREF_KEY: &str = "lyrics_online_enabled";

const POSITIVE_CACHE_TTL_SECS: i64 = 90 * 86_400;
const NEGATIVE_CACHE_TTL_SECS: i64 = 7 * 86_400;
const MAX_DURATION_DIFF_SECS: f64 = 10.0;

static DEFAULT_LRCLIB_TRANSPORT: OnceLock<ReqwestHttpTransport> = OnceLock::new();

#[derive(Debug, Clone)]
pub(super) struct OnlineLyricsQuery {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRecord {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    #[allow(dead_code)]
    album_name: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: Option<bool>,
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedOnlineLyrics {
    found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    synced_lyrics: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plain_lyrics: Option<String>,
    cached_at: i64,
}

enum LrclibFetchOutcome {
    Found {
        synced_lyrics: Option<String>,
        plain_lyrics: Option<String>,
    },
    NotFound,
    TransientError,
}

pub(super) fn default_lrclib_transport() -> &'static ReqwestHttpTransport {
    DEFAULT_LRCLIB_TRANSPORT.get_or_init(|| {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        ReqwestHttpTransport::with_client(client)
    })
}

pub(super) fn is_placeholder_metadata(val: &str) -> bool {
    let norm = val.trim().to_ascii_lowercase();
    norm.is_empty()
        || matches!(
            norm.as_str(),
            "unknown" | "unknown artist" | "unknown title" | "unknown album" | "various artists"
        )
}

fn normalize_text(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn clean_opt_text(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn cache_key_for(query: &OnlineLyricsQuery) -> String {
    // shortcut: cached in app_preferences without LRU eviction; move to a dedicated lyrics_cache table with size pruning if library exceeds tens of thousands of fetched tracks
    let bucket = query.duration_secs.map(|d| d / 5).unwrap_or(0);
    let seed = format!(
        "{}|{}|{}",
        normalize_text(&query.artist),
        normalize_text(&query.title),
        bucket
    );
    let digest = Sha256::digest(seed.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("lyrics_cache:lrclib:{hex}")
}

fn parse_cached_lyrics(synced: Option<&str>, plain: Option<&str>) -> Option<LyricsResult> {
    if let Some(s) = synced.map(str::trim).filter(|s| !s.is_empty())
        && let Some(res) = LyricsManager::parse_lrc(s, LyricsSource::OnlineLrclib)
        && res.found
    {
        return Some(res);
    }
    if let Some(p) = plain.map(str::trim).filter(|p| !p.is_empty())
        && let Some(res) = LyricsManager::parse_lyrics_str(p, LyricsSource::OnlineLrclib)
        && res.found
    {
        return Some(res);
    }
    None
}

fn pick_best_candidate(
    records: Vec<LrclibRecord>,
    query: &OnlineLyricsQuery,
) -> Option<LrclibRecord> {
    let norm_title = normalize_text(&query.title);
    let norm_artist = normalize_text(&query.artist);
    let mut best: Option<((u8, u8, u64), LrclibRecord)> = None;

    for record in records {
        let has_synced = record
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_plain = record
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_synced && !has_plain {
            continue;
        }

        let duration_diff_ms = match (query.duration_secs, record.duration) {
            (Some(q_secs), Some(r_secs)) if q_secs > 0 && r_secs.is_finite() => {
                let diff = (r_secs - q_secs as f64).abs();
                if diff > MAX_DURATION_DIFF_SECS {
                    continue;
                }
                (diff * 1000.0).round() as u64
            }
            _ => u64::MAX / 2,
        };

        let title_exact = normalize_text(&record.track_name) == norm_title;
        let artist_exact = normalize_text(&record.artist_name) == norm_artist;
        let meta_rank = if title_exact && artist_exact {
            0
        } else if title_exact || artist_exact {
            1
        } else {
            2
        };
        let sync_rank = if has_synced { 0 } else { 1 };
        let key = (sync_rank, meta_rank, duration_diff_ms);

        match &best {
            Some((best_key, _)) if *best_key <= key => {}
            _ => best = Some((key, record)),
        }
    }

    best.map(|(_, record)| record)
}

async fn fetch_lrclib(
    query: &OnlineLyricsQuery,
    transport: &dyn HttpTransport,
    base_url: &str,
) -> LrclibFetchOutcome {
    let has_album = query
        .album
        .as_deref()
        .is_some_and(|a| !is_placeholder_metadata(a));
    let has_duration = query.duration_secs.is_some_and(|d| d > 0);

    // Step A: Exact lookup when album and duration are known.
    if has_album && has_duration {
        let url = endpoint_url(base_url, "/api/get");
        let req = HttpRequest::get(url)
            .with_header("User-Agent", LRCLIB_USER_AGENT)
            .with_header("Accept", "application/json")
            .with_query("track_name", &query.title)
            .with_query("artist_name", &query.artist)
            .with_query("album_name", query.album.as_deref().unwrap_or_default())
            .with_query("duration", query.duration_secs.unwrap_or(0).to_string());

        match transport.execute(req).await {
            Ok(resp) if resp.status == 200 => {
                if let Ok(record) = serde_json::from_str::<LrclibRecord>(&resp.body) {
                    let synced = clean_opt_text(record.synced_lyrics);
                    let plain = clean_opt_text(record.plain_lyrics);
                    if synced.is_some() || plain.is_some() {
                        return LrclibFetchOutcome::Found {
                            synced_lyrics: synced,
                            plain_lyrics: plain,
                        };
                    }
                    if record.instrumental == Some(true) {
                        return LrclibFetchOutcome::NotFound;
                    }
                }
            }
            Ok(resp) if resp.status == 400 || resp.status == 404 => {}
            Ok(_) | Err(_) => return LrclibFetchOutcome::TransientError,
        }
    }

    // Step B: Structured search fallback.
    let search_url = endpoint_url(base_url, "/api/search");
    let search_req = HttpRequest::get(search_url)
        .with_header("User-Agent", LRCLIB_USER_AGENT)
        .with_header("Accept", "application/json")
        .with_query("track_name", &query.title)
        .with_query("artist_name", &query.artist);

    match transport.execute(search_req).await {
        Ok(resp) if resp.status == 200 => {
            let Ok(records) = serde_json::from_str::<Vec<LrclibRecord>>(&resp.body) else {
                return LrclibFetchOutcome::TransientError;
            };
            if let Some(best) = pick_best_candidate(records, query) {
                return LrclibFetchOutcome::Found {
                    synced_lyrics: clean_opt_text(best.synced_lyrics),
                    plain_lyrics: clean_opt_text(best.plain_lyrics),
                };
            }
            LrclibFetchOutcome::NotFound
        }
        Ok(resp) if resp.status == 404 => LrclibFetchOutcome::NotFound,
        Ok(_) | Err(_) => LrclibFetchOutcome::TransientError,
    }
}

pub(super) async fn lookup_or_fetch_lrclib(
    query: &OnlineLyricsQuery,
    pool: Option<&core_db::SqlitePool>,
    transport: &dyn HttpTransport,
    base_url: &str,
) -> Option<LyricsResult> {
    if is_placeholder_metadata(&query.title) || is_placeholder_metadata(&query.artist) {
        return None;
    }

    let now = Utc::now().timestamp();
    let cache_key = cache_key_for(query);

    if let Some(p) = pool
        && let Ok(Some(raw)) = core_db::LibraryRepository::get_preference(p, &cache_key).await
        && let Ok(cached) = serde_json::from_str::<CachedOnlineLyrics>(&raw)
    {
        let ttl = if cached.found {
            POSITIVE_CACHE_TTL_SECS
        } else {
            NEGATIVE_CACHE_TTL_SECS
        };
        if now.saturating_sub(cached.cached_at) < ttl {
            if !cached.found {
                return None;
            }
            if let Some(res) = parse_cached_lyrics(
                cached.synced_lyrics.as_deref(),
                cached.plain_lyrics.as_deref(),
            ) {
                return Some(res);
            }
        }
    }

    match fetch_lrclib(query, transport, base_url).await {
        LrclibFetchOutcome::Found {
            synced_lyrics,
            plain_lyrics,
        } => {
            let parsed = parse_cached_lyrics(synced_lyrics.as_deref(), plain_lyrics.as_deref())?;
            if let Some(p) = pool {
                let entry = CachedOnlineLyrics {
                    found: true,
                    synced_lyrics,
                    plain_lyrics,
                    cached_at: now,
                };
                if let Ok(json) = serde_json::to_string(&entry) {
                    let _ = core_db::LibraryRepository::set_preference(p, &cache_key, &json).await;
                }
            }
            Some(parsed)
        }
        LrclibFetchOutcome::NotFound => {
            if let Some(p) = pool {
                let entry = CachedOnlineLyrics {
                    found: false,
                    synced_lyrics: None,
                    plain_lyrics: None,
                    cached_at: now,
                };
                if let Ok(json) = serde_json::to_string(&entry) {
                    let _ = core_db::LibraryRepository::set_preference(p, &cache_key, &json).await;
                }
            }
            None
        }
        LrclibFetchOutcome::TransientError => None,
    }
}
