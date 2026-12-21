use core_types::ScrobbleSettings;

pub const MIN_SCROBBLE_DURATION_SECS: u32 = 30;
pub const MIN_THRESHOLD_PERCENT: u8 = 50;
pub const MAX_THRESHOLD_PERCENT: u8 = 100;
pub const DEFAULT_THRESHOLD_PERCENT: u8 = 50;
pub const DEFAULT_MAX_PLAY_SECS: u32 = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrobbleDispatchError {
    Transient(String),
    Permanent(String),
}

impl ScrobbleDispatchError {
    pub fn message(&self) -> &str {
        match self {
            Self::Transient(msg) | Self::Permanent(msg) => msg,
        }
    }

    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrobbleItemOutcome {
    Accepted,
    PermanentError(String),
    TransientError(String),
}

pub fn clamp_threshold_percent(pct: u8) -> u8 {
    pct.clamp(MIN_THRESHOLD_PERCENT, MAX_THRESHOLD_PERCENT)
}

pub fn is_track_eligible(duration_secs: u32, settings: &ScrobbleSettings) -> bool {
    let min_dur = settings.min_duration_secs.max(MIN_SCROBBLE_DURATION_SECS);
    duration_secs >= min_dur
}

/// Computes the required accumulated play time (in seconds) before submitting a scrobble:
/// `min(ceil(duration_secs * threshold_percent / 100), settings.max_play_secs)`.
/// Returns `None` when the track is shorter than `min_duration_secs` (minimum 30s).
pub fn required_play_secs(duration_secs: u32, settings: &ScrobbleSettings) -> Option<u32> {
    if !is_track_eligible(duration_secs, settings) {
        return None;
    }
    let pct = u64::from(clamp_threshold_percent(settings.threshold_percent));
    let dur = u64::from(duration_secs);
    let pct_secs = (dur.saturating_mul(pct)).div_ceil(100);
    let cap_secs = u64::from(settings.max_play_secs.max(MIN_SCROBBLE_DURATION_SECS));
    Some(pct_secs.min(cap_secs).min(dur) as u32)
}

pub fn should_scrobble(duration_secs: u32, played_secs: u32, settings: &ScrobbleSettings) -> bool {
    required_play_secs(duration_secs, settings).is_some_and(|req| played_secs >= req)
}

pub fn compute_backoff_secs(attempt_count: u32) -> i64 {
    let exp = attempt_count.min(6);
    let secs = 30_i64.saturating_mul(1_i64 << exp);
    secs.min(1800)
}
