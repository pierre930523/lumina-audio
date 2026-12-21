use discord_rich_presence::activity::{
    Activity, ActivityType, Assets, StatusDisplayType, Timestamps,
};
use serde::{Deserialize, Serialize};

pub const DEFAULT_DISCORD_CLIENT_ID: &str = "1352248102920065064";
pub const DEFAULT_LARGE_IMAGE_KEY: &str = "lumina_logo";
pub const DEFAULT_PAUSED_IMAGE_KEY: &str = "lumina_paused";
pub const DISCORD_TEXT_MIN_UTF16: usize = 2;
pub const DISCORD_TEXT_MAX_UTF16: usize = 128;
pub const DISCORD_IMAGE_URL_MAX_UTF16: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscordPlaybackStatus {
    Playing,
    Paused,
    Stopped,
}

impl DiscordPlaybackStatus {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "playing" | "buffering" | "loading" | "seeking" => Self::Playing,
            "paused" => Self::Paused,
            _ => Self::Stopped,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordRpcConfigInput {
    pub enabled: bool,
    pub show_platform_source: bool,
    pub client_id: Option<String>,
}

impl Default for DiscordRpcConfigInput {
    fn default() -> Self {
        Self {
            enabled: true,
            show_platform_source: true,
            client_id: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordPresenceUpdateInput {
    pub status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub provider_id: Option<String>,
    pub provider_name: Option<String>,
    pub uri: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub captured_at_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltPresence {
    pub details: String,
    pub state: String,
    pub large_image: String,
    pub large_text: String,
    pub small_image: Option<String>,
    pub small_text: Option<String>,
    pub start_timestamp_ms: Option<i64>,
    pub end_timestamp_ms: Option<i64>,
}

impl BuiltPresence {
    pub fn to_activity(&self) -> Activity<'_> {
        let mut assets = Assets::new()
            .large_image(self.large_image.as_str())
            .large_text(self.large_text.as_str());
        if let Some(ref small_img) = self.small_image {
            assets = assets.small_image(small_img.as_str());
        }
        if let Some(ref small_txt) = self.small_text {
            assets = assets.small_text(small_txt.as_str());
        }

        let mut activity = Activity::new()
            .activity_type(ActivityType::Listening)
            .status_display_type(StatusDisplayType::Details)
            .details(self.details.as_str())
            .state(self.state.as_str())
            .assets(assets);

        if let Some(start_ms) = self.start_timestamp_ms {
            let mut ts = Timestamps::new().start(start_ms);
            if let Some(end_ms) = self.end_timestamp_ms {
                ts = ts.end(end_ms);
            }
            activity = activity.timestamps(ts);
        }

        activity
    }
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Truncates `input` so its UTF-16 code-unit count never exceeds `max_units`,
/// appending `'…'` (1 UTF-16 unit) when clipped without splitting surrogate pairs.
pub fn truncate_utf16(input: &str, max_units: usize) -> String {
    let trimmed = input.trim();
    if max_units == 0 || trimmed.is_empty() {
        return String::new();
    }
    if utf16_len(trimmed) <= max_units {
        return trimmed.to_string();
    }
    if max_units == 1 {
        let first = trimmed.chars().next().unwrap_or('…');
        return if first.len_utf16() <= 1 {
            first.to_string()
        } else {
            "…".to_string()
        };
    }

    let budget = max_units - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in trimmed.chars() {
        let w = ch.len_utf16();
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    out.push('…');
    out
}

/// Normalizes a Discord RPC text field to satisfy `[2, max_units]` UTF-16 units.
pub fn sanitize_discord_text(input: &str, max_units: usize) -> Option<String> {
    if max_units < DISCORD_TEXT_MIN_UTF16 {
        return None;
    }
    let truncated = truncate_utf16(input, max_units);
    if truncated.is_empty() {
        return None;
    }
    let len = utf16_len(&truncated);
    if len == 1 {
        Some(format!("{truncated}\u{200B}"))
    } else {
        Some(truncated)
    }
}

pub fn is_public_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || utf16_len(trimmed) > DISCORD_IMAGE_URL_MAX_UTF16 {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || lower.ends_with(".local") {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified())
            }
            std::net::IpAddr::V6(v6) => !(v6.is_loopback() || v6.is_unspecified()),
        };
    }
    true
}

pub fn format_platform_label(
    provider_id: Option<&str>,
    provider_name: Option<&str>,
    uri: Option<&str>,
) -> String {
    let pid = provider_id.unwrap_or("").trim().to_ascii_lowercase();
    let pname = provider_name.unwrap_or("").trim().to_ascii_lowercase();
    let raw_uri = uri.unwrap_or("").trim().to_ascii_lowercase();

    for candidate in [pid.as_str(), pname.as_str()] {
        if candidate.is_empty() {
            continue;
        }
        if candidate.contains("qobuz") {
            return "Qobuz".to_string();
        }
        if candidate.contains("tidal") {
            return "Tidal".to_string();
        }
        if candidate.contains("deezer") {
            return "Deezer".to_string();
        }
        if candidate.contains("youtube") || candidate == "ytm" {
            return "YouTube Music".to_string();
        }
        if candidate.contains("apple") {
            return "Apple Music".to_string();
        }
        if candidate.contains("podcast") || candidate == "rss" {
            return "Podcast".to_string();
        }
        if candidate == "smb" || candidate == "webdav" || candidate == "nas" {
            return "NAS".to_string();
        }
        if candidate.contains("opensubsonic") || candidate.contains("navidrome") {
            return "OpenSubsonic".to_string();
        }
        if candidate.contains("jellyfin") {
            return "Jellyfin".to_string();
        }
        if candidate == "local" || candidate == "local library" {
            return "Local Library".to_string();
        }
    }

    if raw_uri.starts_with("smb://")
        || raw_uri.starts_with("webdav://")
        || raw_uri.starts_with("webdavs://")
        || raw_uri.starts_with("\\\\")
    {
        return "NAS".to_string();
    }

    if let Some(name) = provider_name.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    "Local Library".to_string()
}

pub fn build_presence(
    input: &DiscordPresenceUpdateInput,
    resolved_cover_url: Option<&str>,
    show_platform_source: bool,
    now_unix_ms: i64,
) -> Option<BuiltPresence> {
    let status = DiscordPlaybackStatus::from_str_lossy(&input.status);
    if status == DiscordPlaybackStatus::Stopped {
        return None;
    }
    if input.title.trim().is_empty() && input.artist.trim().is_empty() {
        return None;
    }

    let details = sanitize_discord_text(&input.title, DISCORD_TEXT_MAX_UTF16)
        .unwrap_or_else(|| "Lumina Audio".to_string());
    let artist = input.artist.trim();
    let artist_display = if artist.is_empty() {
        "Unknown Artist"
    } else {
        artist
    };

    let platform = show_platform_source.then(|| {
        format_platform_label(
            input.provider_id.as_deref(),
            input.provider_name.as_deref(),
            input.uri.as_deref(),
        )
    });

    let raw_state = match (&status, &platform) {
        (DiscordPlaybackStatus::Playing, Some(p)) => format!("{artist_display} · {p}"),
        (DiscordPlaybackStatus::Playing, None) => artist_display.to_string(),
        (DiscordPlaybackStatus::Paused, Some(p)) => format!("{artist_display} · Paused · {p}"),
        (DiscordPlaybackStatus::Paused, None) => format!("{artist_display} · Paused"),
        (DiscordPlaybackStatus::Stopped, _) => unreachable!(),
    };
    let state = sanitize_discord_text(&raw_state, DISCORD_TEXT_MAX_UTF16)
        .unwrap_or_else(|| "Lumina Audio".to_string());

    let large_image = resolved_cover_url
        .map(str::trim)
        .filter(|u| is_public_https_url(u))
        .or_else(|| {
            input
                .cover_url
                .as_deref()
                .map(str::trim)
                .filter(|u| is_public_https_url(u))
        })
        .map(ToString::to_string)
        .unwrap_or_else(|| DEFAULT_LARGE_IMAGE_KEY.to_string());

    let large_text = sanitize_discord_text(&input.album, DISCORD_TEXT_MAX_UTF16)
        .unwrap_or_else(|| "Lumina Audio".to_string());

    let (small_image, small_text) = match (&status, &platform) {
        (DiscordPlaybackStatus::Paused, Some(p)) => (
            Some(DEFAULT_PAUSED_IMAGE_KEY.to_string()),
            sanitize_discord_text(&format!("Paused · {p}"), DISCORD_TEXT_MAX_UTF16),
        ),
        (DiscordPlaybackStatus::Paused, None) => (
            Some(DEFAULT_PAUSED_IMAGE_KEY.to_string()),
            Some("Paused".to_string()),
        ),
        (DiscordPlaybackStatus::Playing, Some(p)) => (
            Some(DEFAULT_LARGE_IMAGE_KEY.to_string()),
            sanitize_discord_text(&format!("Playing via {p}"), DISCORD_TEXT_MAX_UTF16),
        ),
        (DiscordPlaybackStatus::Playing, None) => (None, None),
        (DiscordPlaybackStatus::Stopped, _) => unreachable!(),
    };

    let (start_timestamp_ms, end_timestamp_ms) = if status == DiscordPlaybackStatus::Playing {
        let anchor = input
            .captured_at_unix_ms
            .filter(|&v| v > 0)
            .unwrap_or(now_unix_ms);
        let pos_ms = if input.duration_ms > 0 {
            input.position_ms.min(input.duration_ms)
        } else {
            input.position_ms
        };
        let start = anchor.saturating_sub(i64::try_from(pos_ms).unwrap_or(i64::MAX));
        let end = (input.duration_ms > 0)
            .then(|| start.saturating_add(i64::try_from(input.duration_ms).unwrap_or(i64::MAX)));
        (Some(start), end)
    } else {
        (None, None)
    };

    Some(BuiltPresence {
        details,
        state,
        large_image,
        large_text,
        small_image,
        small_text,
        start_timestamp_ms,
        end_timestamp_ms,
    })
}
