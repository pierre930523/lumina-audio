use core_types::{AudioCodec, AudioFormat, CanonicalAlbum, TrackSource};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::ProviderError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServerTestResult {
    pub ok: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub api_version: Option<String>,
    pub open_subsonic: bool,
    pub latency_ms: u64,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteArtistSummary {
    pub id: String,
    pub name: String,
    pub album_count: Option<u32>,
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteSearchResults {
    pub artists: Vec<RemoteArtistSummary>,
    pub albums: Vec<CanonicalAlbum>,
    pub tracks: Vec<TrackSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePlaylistSummary {
    pub id: String,
    pub name: String,
    pub owner: Option<String>,
    pub song_count: Option<u32>,
    pub duration_ms: Option<u64>,
    pub cover_url: Option<String>,
}

/// Validates and normalizes an HTTP/HTTPS base URL for self-hosted servers.
pub fn normalize_server_base_url(raw: &str) -> Result<String, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::InvalidConfig(
            "Server URL cannot be empty".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        ProviderError::InvalidConfig(format!("Invalid server URL '{trimmed}': {e}"))
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(ProviderError::InvalidConfig(format!(
                "Unsupported server scheme '{other}': expected http or https"
            )));
        }
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return Err(ProviderError::InvalidConfig(format!(
            "Missing host in server URL '{trimmed}'"
        )));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Infers domain `AudioFormat`, container extension hint, and MIME type from server tags.
pub fn infer_audio_format_and_hint(
    codec_or_ext: Option<&str>,
    content_type: Option<&str>,
    sample_rate_hz: Option<u32>,
    bit_depth: Option<u8>,
    channels: Option<u8>,
) -> (AudioFormat, Option<String>, Option<String>) {
    let token = codec_or_ext
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_start_matches('.').to_ascii_lowercase())
        .or_else(|| codec_from_content_type(content_type));

    let ext = token.as_deref().unwrap_or("flac");
    let ch = channels.filter(|&c| (1..=32).contains(&c)).unwrap_or(2);

    let (codec, is_dsd, default_ext, default_mime) = match ext {
        "dsf" | "dsd" => (AudioCodec::Dsf, true, "dsf", "audio/dsf"),
        "dff" | "dsdiff" => (AudioCodec::Dsdiff, true, "dff", "audio/dsdiff"),
        "alac" => (AudioCodec::Alac, false, "m4a", "audio/mp4"),
        "m4a" | "mp4" => (AudioCodec::Alac, false, "m4a", "audio/mp4"),
        "wav" | "wave" | "pcm" => (AudioCodec::Wav, false, "wav", "audio/wav"),
        "aiff" | "aif" => (AudioCodec::Aiff, false, "aiff", "audio/aiff"),
        "mp3" | "mpeg" => (AudioCodec::Mp3, false, "mp3", "audio/mpeg"),
        "aac" | "adts" => (AudioCodec::Aac, false, "aac", "audio/aac"),
        "opus" | "ogg" | "oga" | "vorbis" => (AudioCodec::Opus, false, "opus", "audio/ogg"),
        _ => (AudioCodec::Flac, false, "flac", "audio/flac"),
    };

    let format = if is_dsd {
        let sr = sample_rate_hz
            .filter(|&r| (2_822_400..=50_000_000).contains(&r))
            .unwrap_or(2_822_400);
        AudioFormat::dsd(codec, sr, ch).unwrap_or_else(|_| AudioFormat::cd_quality())
    } else {
        let default_sr = if codec == AudioCodec::Opus {
            48_000
        } else {
            44_100
        };
        let sr = sample_rate_hz
            .filter(|&r| (8_000..=50_000_000).contains(&r))
            .unwrap_or(default_sr);
        let bd = bit_depth.filter(|&b| (8..=64).contains(&b)).unwrap_or(16);
        AudioFormat::pcm(codec, sr, bd, ch).unwrap_or_else(|_| AudioFormat::cd_quality())
    };

    let hint = token.or_else(|| Some(default_ext.to_string()));
    let mime = content_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| Some(default_mime.to_string()));

    (format, hint, mime)
}

fn codec_from_content_type(content_type: Option<&str>) -> Option<String> {
    let ct = content_type?.trim().to_ascii_lowercase();
    if ct.contains("flac") {
        Some("flac".to_string())
    } else if ct.contains("alac") || ct.contains("mp4") {
        Some("m4a".to_string())
    } else if ct.contains("wav") {
        Some("wav".to_string())
    } else if ct.contains("aiff") {
        Some("aiff".to_string())
    } else if ct.contains("dsf") {
        Some("dsf".to_string())
    } else if ct.contains("dsdiff") {
        Some("dff".to_string())
    } else if ct.contains("mpeg") || ct.contains("mp3") {
        Some("mp3".to_string())
    } else if ct.contains("aac") {
        Some("aac".to_string())
    } else if ct.contains("opus") || ct.contains("ogg") {
        Some("opus".to_string())
    } else {
        None
    }
}

/// Formats millisecond timestamp into `[mm:ss.xx]` LRC tag.
pub fn format_lrc_timestamp_ms(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_secs = total_cs / 100;
    let secs = total_secs % 60;
    let mins = total_secs / 60;
    format!("[{mins:02}:{secs:02}.{cs:02}]")
}
