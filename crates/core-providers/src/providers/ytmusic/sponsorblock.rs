use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::http::{HttpRequest, HttpTransport, ReqwestHttpTransport, endpoint_url};

use super::innertube_models::clean_video_id;

pub const DEFAULT_SPONSORBLOCK_BASE_URL: &str = "https://sponsor.ajay.app";
pub const DEFAULT_SPONSORBLOCK_TIMEOUT: Duration = Duration::from_secs(5);
pub const SPONSORBLOCK_MIN_SEGMENT_SECS: f64 = 0.5;
pub const SPONSORBLOCK_DURATION_TOLERANCE_SECS: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SponsorBlockCategory {
    MusicOfftopic,
    Sponsor,
    Selfpromo,
    Intro,
    Outro,
    Interaction,
}

impl SponsorBlockCategory {
    pub fn default_categories() -> Vec<Self> {
        vec![Self::MusicOfftopic, Self::Sponsor, Self::Selfpromo]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MusicOfftopic => "music_offtopic",
            Self::Sponsor => "sponsor",
            Self::Selfpromo => "selfpromo",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Interaction => "interaction",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "music_offtopic" => Some(Self::MusicOfftopic),
            "sponsor" => Some(Self::Sponsor),
            "selfpromo" => Some(Self::Selfpromo),
            "intro" => Some(Self::Intro),
            "outro" => Some(Self::Outro),
            "interaction" => Some(Self::Interaction),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub category: SponsorBlockCategory,
    #[serde(default)]
    pub categories: Vec<SponsorBlockCategory>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawSponsorSegment {
    pub segment: [f64; 2],
    #[serde(default)]
    pub category: String,
    #[serde(rename = "actionType", default)]
    pub action_type: Option<String>,
    #[serde(rename = "videoDuration", default)]
    pub video_duration: f64,
}

#[derive(Debug, Deserialize)]
struct SponsorBlockHashEntry {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(default)]
    segments: Vec<RawSponsorSegment>,
}

/// Computes SHA-256 of `video_id` and returns only the first 4 lowercase hex chars
/// (2 bytes) for SponsorBlock privacy prefix lookups.
pub fn sha256_prefix_4(video_id: &str) -> String {
    let digest = Sha256::digest(video_id.as_bytes());
    format!("{:02x}{:02x}", digest[0], digest[1])
}

/// Filters raw SponsorBlock entries by category/actionType/duration sanity,
/// converts to milliseconds, sorts ascending, and merges overlapping/touching intervals.
pub fn merge_and_filter_segments(
    raw_segments: &[RawSponsorSegment],
    allowed: &HashSet<SponsorBlockCategory>,
    track_duration_secs: Option<f64>,
) -> Vec<SkipSegment> {
    let clean_track_dur = track_duration_secs.filter(|d| d.is_finite() && *d > 0.0);
    let tol = clean_track_dur.map(|d| (d * 0.05).max(SPONSORBLOCK_DURATION_TOLERANCE_SECS));

    let mut parsed: Vec<(u64, u64, SponsorBlockCategory)> = Vec::new();
    for raw in raw_segments {
        if let Some(ref action) = raw.action_type
            && !action.eq_ignore_ascii_case("skip")
        {
            continue;
        }
        let Some(cat) = SponsorBlockCategory::from_str_lossy(&raw.category) else {
            continue;
        };
        if !allowed.contains(&cat) {
            continue;
        }

        let start = raw.segment[0];
        let mut end = raw.segment[1];
        if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
            continue;
        }
        if (end - start) < SPONSORBLOCK_MIN_SEGMENT_SECS {
            continue;
        }

        let raw_vd = raw.video_duration;
        if let (Some(d), Some(tol_val)) = (clean_track_dur, tol) {
            if raw_vd.is_finite() && raw_vd > 0.0 && (raw_vd - d).abs() > tol_val {
                continue;
            }
            if start >= d + tol_val || end > d + tol_val || (end - start) >= d * 0.95 {
                continue;
            }
            if end > d {
                end = d;
            }
            if (end - start) < SPONSORBLOCK_MIN_SEGMENT_SECS {
                continue;
            }
        } else if raw_vd.is_finite()
            && raw_vd > 0.0
            && (start >= raw_vd || end > raw_vd + SPONSORBLOCK_DURATION_TOLERANCE_SECS)
        {
            continue;
        }

        let start_ms = (start * 1000.0).round() as u64;
        let end_ms = (end * 1000.0).round() as u64;
        if end_ms > start_ms {
            parsed.push((start_ms, end_ms, cat));
        }
    }

    parsed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

    let mut merged: Vec<(u64, u64, BTreeSet<SponsorBlockCategory>)> = Vec::new();
    for (start_ms, end_ms, cat) in parsed {
        if let Some(last) = merged.last_mut()
            && start_ms <= last.1
        {
            if end_ms > last.1 {
                last.1 = end_ms;
            }
            last.2.insert(cat);
            continue;
        }
        let mut set = BTreeSet::new();
        set.insert(cat);
        merged.push((start_ms, end_ms, set));
    }

    merged
        .into_iter()
        .map(|(start_ms, end_ms, cats)| {
            let primary = if cats.contains(&SponsorBlockCategory::MusicOfftopic) {
                SponsorBlockCategory::MusicOfftopic
            } else {
                *cats.iter().next().unwrap_or(&SponsorBlockCategory::Sponsor)
            };
            SkipSegment {
                start_ms,
                end_ms,
                category: primary,
                categories: cats.into_iter().collect(),
            }
        })
        .collect()
}

#[derive(Clone)]
pub struct SponsorBlockClient {
    base_url: String,
    timeout: Duration,
    transport: Arc<dyn HttpTransport>,
}

impl SponsorBlockClient {
    pub fn live() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_SPONSORBLOCK_TIMEOUT)
            .timeout(DEFAULT_SPONSORBLOCK_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: DEFAULT_SPONSORBLOCK_BASE_URL.to_string(),
            timeout: DEFAULT_SPONSORBLOCK_TIMEOUT,
            transport: Arc::new(ReqwestHttpTransport::with_client(client)),
        }
    }

    pub fn with_transport(transport: Arc<dyn HttpTransport>) -> Self {
        Self::with_base_url_and_timeout(
            DEFAULT_SPONSORBLOCK_BASE_URL,
            DEFAULT_SPONSORBLOCK_TIMEOUT,
            transport,
        )
    }

    pub fn with_base_url_and_timeout(
        base_url: impl Into<String>,
        timeout: Duration,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            timeout,
            transport,
        }
    }

    pub async fn fetch_skip_segments(
        &self,
        raw_video_id: &str,
        categories: &[SponsorBlockCategory],
        track_duration_secs: Option<f64>,
    ) -> Vec<SkipSegment> {
        let Some(clean_id) = clean_video_id(raw_video_id) else {
            return Vec::new();
        };
        if clean_id.len() != 11
            || !clean_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Vec::new();
        }
        if categories.is_empty() {
            return Vec::new();
        }

        let allowed: HashSet<SponsorBlockCategory> = categories.iter().copied().collect();
        let mut unique_cats: BTreeSet<&'static str> = BTreeSet::new();
        for cat in &allowed {
            unique_cats.insert(cat.as_str());
        }
        let Ok(cats_json) = serde_json::to_string(&unique_cats.into_iter().collect::<Vec<_>>())
        else {
            return Vec::new();
        };

        let prefix = sha256_prefix_4(&clean_id);
        let url = endpoint_url(&self.base_url, &format!("/api/skipSegments/{prefix}"));
        let req = HttpRequest::get(url)
            .with_query("categories", cats_json)
            .with_query("actionTypes", r#"["skip"]"#)
            .with_header("Accept", "application/json")
            .with_header(
                "User-Agent",
                format!("LuminaAudio/{}", env!("CARGO_PKG_VERSION")),
            );

        let resp = match tokio::time::timeout(self.timeout, self.transport.execute(req)).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                debug!("SponsorBlock request failed for prefix {prefix}: {err}");
                return Vec::new();
            }
            Err(_) => {
                debug!("SponsorBlock request timed out for prefix {prefix}");
                return Vec::new();
            }
        };

        if resp.status == 404 {
            return Vec::new();
        }
        if !(200..300).contains(&resp.status) {
            debug!(
                "SponsorBlock returned HTTP {} for prefix {prefix}",
                resp.status
            );
            return Vec::new();
        }

        let Ok(entries) = serde_json::from_str::<Vec<SponsorBlockHashEntry>>(&resp.body) else {
            debug!("SponsorBlock returned malformed JSON for prefix {prefix}");
            return Vec::new();
        };

        let mut matched_raw = Vec::new();
        for entry in entries {
            if entry.video_id == clean_id {
                matched_raw.extend(entry.segments);
            }
        }
        merge_and_filter_segments(&matched_raw, &allowed, track_duration_secs)
    }
}
