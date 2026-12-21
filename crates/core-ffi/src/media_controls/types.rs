use serde::{Deserialize, Serialize};
use souvlaki::{MediaControlEvent, SeekDirection};

/// Raw metadata JSON payload sent from Dart/FFI or Rust callers.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct MediaMetadataInput {
    #[serde(default)]
    pub track_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub cover_base64: Option<String>,
    #[serde(default)]
    pub cover_mime: Option<String>,
}

/// Raw playback state JSON payload sent from Dart/FFI or Rust callers.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct MediaPlaybackInput {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub position_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub force_sync: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPlaybackKind {
    Stopped,
    Paused,
    Playing,
}

impl MediaPlaybackKind {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "playing" => Self::Playing,
            "paused" => Self::Paused,
            _ => Self::Stopped,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NormalizedMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub cover_url: Option<String>,
}

impl NormalizedMetadata {
    pub fn from_input(input: &MediaMetadataInput, resolved_cover_url: Option<String>) -> Self {
        Self {
            title: clean_opt(input.title.as_deref()),
            artist: clean_opt(input.artist.as_deref()),
            album: clean_opt(input.album.as_deref()),
            duration_ms: input.duration_ms.filter(|&d| d > 0),
            cover_url: resolved_cover_url,
        }
    }
}

pub fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaEventPayload {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<u64>,
}

pub fn map_souvlaki_event(ev: &MediaControlEvent) -> Option<MediaEventPayload> {
    let payload = match ev {
        MediaControlEvent::Play => MediaEventPayload {
            action: "play".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Pause => MediaEventPayload {
            action: "pause".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Toggle => MediaEventPayload {
            action: "toggle".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Next => MediaEventPayload {
            action: "next".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Previous => MediaEventPayload {
            action: "previous".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Stop => MediaEventPayload {
            action: "stop".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Raise => MediaEventPayload {
            action: "raise".to_string(),
            delta_ms: None,
            position_ms: None,
        },
        MediaControlEvent::Seek(dir) => MediaEventPayload {
            action: "seek_by".to_string(),
            delta_ms: Some(match dir {
                SeekDirection::Forward => 10_000,
                SeekDirection::Backward => -10_000,
            }),
            position_ms: None,
        },
        MediaControlEvent::SeekBy(dir, dur) => {
            let mag = dur.as_millis().min(i64::MAX as u128) as i64;
            MediaEventPayload {
                action: "seek_by".to_string(),
                delta_ms: Some(match dir {
                    SeekDirection::Forward => mag,
                    SeekDirection::Backward => -mag,
                }),
                position_ms: None,
            }
        }
        MediaControlEvent::SetPosition(pos) => MediaEventPayload {
            action: "set_position".to_string(),
            delta_ms: None,
            position_ms: Some(pos.0.as_millis().min(u64::MAX as u128) as u64),
        },
        MediaControlEvent::SetVolume(_)
        | MediaControlEvent::OpenUri(_)
        | MediaControlEvent::Quit => return None,
    };
    Some(payload)
}

/// Deduplicates metadata and playback timeline pushes so steady playback does not spam OS APIs.
#[derive(Debug, Default)]
pub struct MediaSyncTracker {
    last_metadata: Option<NormalizedMetadata>,
    last_status: Option<MediaPlaybackKind>,
    last_pos_ms: u64,
    last_pushed_at_ms: u64,
}

impl MediaSyncTracker {
    pub const DRIFT_THRESHOLD_MS: u64 = 1_500;

    pub fn should_push_metadata(&mut self, next: &NormalizedMetadata) -> bool {
        if self.last_metadata.as_ref() == Some(next) {
            return false;
        }
        self.last_metadata = Some(next.clone());
        true
    }

    pub fn should_push_playback(
        &mut self,
        kind: MediaPlaybackKind,
        pos_ms: u64,
        now_ms: u64,
        force_sync: bool,
    ) -> bool {
        let should_push = match self.last_status {
            None => true,
            Some(prev) if prev != kind => true,
            Some(_) if force_sync => true,
            Some(MediaPlaybackKind::Stopped) => false,
            Some(MediaPlaybackKind::Paused) => pos_ms != self.last_pos_ms,
            Some(MediaPlaybackKind::Playing) => {
                let elapsed = now_ms.saturating_sub(self.last_pushed_at_ms);
                let expected_pos = self.last_pos_ms.saturating_add(elapsed);
                pos_ms.abs_diff(expected_pos) >= Self::DRIFT_THRESHOLD_MS
            }
        };
        if should_push {
            self.last_status = Some(kind);
            self.last_pos_ms = pos_ms;
            self.last_pushed_at_ms = now_ms;
        }
        should_push
    }

    pub fn reset(&mut self) {
        self.last_metadata = None;
        self.last_status = None;
        self.last_pos_ms = 0;
        self.last_pushed_at_ms = 0;
    }
}
