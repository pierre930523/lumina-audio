use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrobbleServiceKind {
    #[serde(alias = "last_fm")]
    LastFm,
    #[serde(alias = "libre_fm")]
    LibreFm,
    #[serde(alias = "listen_brainz")]
    ListenBrainz,
    Maloja,
}

impl ScrobbleServiceKind {
    pub const ALL: [ScrobbleServiceKind; 4] = [
        ScrobbleServiceKind::LastFm,
        ScrobbleServiceKind::LibreFm,
        ScrobbleServiceKind::ListenBrainz,
        ScrobbleServiceKind::Maloja,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            ScrobbleServiceKind::LastFm => "lastfm",
            ScrobbleServiceKind::LibreFm => "librefm",
            ScrobbleServiceKind::ListenBrainz => "listenbrainz",
            ScrobbleServiceKind::Maloja => "maloja",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lastfm" | "last_fm" | "last.fm" => Some(ScrobbleServiceKind::LastFm),
            "librefm" | "libre_fm" | "libre.fm" => Some(ScrobbleServiceKind::LibreFm),
            "listenbrainz" | "listen_brainz" => Some(ScrobbleServiceKind::ListenBrainz),
            "maloja" => Some(ScrobbleServiceKind::Maloja),
            _ => None,
        }
    }

    pub const fn all() -> &'static [ScrobbleServiceKind] {
        &Self::ALL
    }

    pub const fn default_base_url(self) -> &'static str {
        match self {
            ScrobbleServiceKind::LastFm => "https://ws.audioscrobbler.com/2.0/",
            ScrobbleServiceKind::LibreFm => "https://libre.fm/2.0/",
            ScrobbleServiceKind::ListenBrainz => "https://api.listenbrainz.org",
            ScrobbleServiceKind::Maloja => "",
        }
    }
}

impl fmt::Display for ScrobbleServiceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleTrackPayload {
    pub artist: String,
    pub track: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    pub duration_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    pub timestamp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_track_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleSettings {
    pub threshold_percent: u8,
    pub min_duration_secs: u32,
    pub max_play_secs: u32,
}

impl Default for ScrobbleSettings {
    fn default() -> Self {
        Self {
            threshold_percent: 50,
            min_duration_secs: 30,
            max_play_secs: 240,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleServiceConfig {
    pub service: ScrobbleServiceKind,
    pub enabled: bool,
    pub base_url: Option<String>,
    pub username: Option<String>,
    pub last_scrobble_at: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleBacklogEntry {
    pub id: i64,
    pub service: ScrobbleServiceKind,
    pub artist: String,
    pub track: String,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub duration_secs: u32,
    pub track_number: Option<u32>,
    pub timestamp: i64,
    pub mbid: Option<String>,
    pub isrc: Option<String>,
    pub source_track_id: Option<String>,
    pub attempt_count: u32,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

impl ScrobbleBacklogEntry {
    pub fn to_payload(&self) -> ScrobbleTrackPayload {
        ScrobbleTrackPayload {
            artist: self.artist.clone(),
            track: self.track.clone(),
            album: self.album.clone(),
            album_artist: self.album_artist.clone(),
            duration_secs: self.duration_secs,
            track_number: self.track_number,
            timestamp: self.timestamp,
            mbid: self.mbid.clone(),
            isrc: self.isrc.clone(),
            source_track_id: self.source_track_id.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleServiceStatus {
    pub service: ScrobbleServiceKind,
    pub enabled: bool,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub pending_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scrobble_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleStatusSnapshot {
    pub threshold_percent: u8,
    pub total_pending: i64,
    pub services: Vec<ScrobbleServiceStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleFlushReport {
    pub submitted: usize,
    pub dropped_permanent: usize,
    pub deferred_retry: usize,
    pub remaining_pending: i64,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleServiceConfigureRequest {
    pub service: ScrobbleServiceKind,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_secret: Option<String>,
    #[serde(default)]
    pub session_key: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub clear_credentials: Option<bool>,
}

impl fmt::Debug for ScrobbleServiceConfigureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrobbleServiceConfigureRequest")
            .field("service", &self.service)
            .field("enabled", &self.enabled)
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "api_secret",
                &self.api_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "session_key",
                &self.session_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("clear_credentials", &self.clear_credentials)
            .finish()
    }
}
