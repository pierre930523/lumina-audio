use core_types::{
    AlbumVersion, AudioCodec, AudioFormat, CanonicalAlbum, NormalizedLoudness, ProviderKind,
    StreamKey, StreamSourceSpec, TrackSource,
};

use super::models::{SelectedYtAudio, YtDlpInfoJson, YtDlpSearchOrPlaylist};
use crate::error::ProviderError;
use crate::local::extract_edition_label;
use crate::media_provider::MediaPlaylist;
use crate::traits::extract_expire_at_from_url;

pub(super) fn build_stream_spec_from_json(
    provider_id: &str,
    track_id: &str,
    quality: &str,
    raw: &str,
) -> Result<StreamSourceSpec, ProviderError> {
    let info: YtDlpInfoJson = parse_yt_dlp_single_json(raw)?;
    let selected = select_best_audio_stream(&info).ok_or_else(|| {
        ProviderError::StreamResolutionFailed(format!(
            "yt-dlp JSON output for '{track_id}' contained no playable audio stream URL"
        ))
    })?;

    let expire_at = extract_expire_at_from_url(&selected.url);
    let loudness = info
        .loudness_db
        .or(info.loudness_db_camel)
        .filter(|v| v.is_finite())
        .map(|v| NormalizedLoudness::from_ytm_loudness_db(v as f32));

    let hint_extension = selected.ext.clone().or_else(|| Some("webm".to_string()));
    let mime_type = selected
        .mime_type
        .or_else(|| infer_mime_type(hint_extension.as_deref(), selected.acodec.as_deref()));

    Ok(StreamSourceSpec::DirectRange {
        key: StreamKey::new(provider_id, track_id, quality),
        url: selected.url,
        headers: selected.headers,
        content_length: selected.content_length,
        bitrate_bps: selected.bitrate_bps,
        mime_type,
        hint_extension,
        expire_at,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness,
        album_loudness: None,
    })
}

pub(super) fn parse_yt_dlp_single_json(raw: &str) -> Result<YtDlpInfoJson, ProviderError> {
    let trimmed = raw.trim();
    if let Ok(parsed) = serde_json::from_str::<YtDlpInfoJson>(trimmed) {
        return Ok(parsed);
    }
    for line in trimmed.lines().rev() {
        let candidate = line.trim();
        if candidate.starts_with('{') {
            if let Ok(parsed) = serde_json::from_str::<YtDlpInfoJson>(candidate) {
                return Ok(parsed);
            }
        }
    }
    Err(ProviderError::StreamResolutionFailed(
        "Failed to parse yt-dlp JSON output".to_string(),
    ))
}

pub(super) fn select_best_audio_stream(info: &YtDlpInfoJson) -> Option<SelectedYtAudio> {
    if let Some(url) = info.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(SelectedYtAudio {
            url: url.to_string(),
            headers: info.http_headers.clone().unwrap_or_default(),
            content_length: info.filesize.or(info.filesize_approx),
            bitrate_bps: kbps_to_bps(info.abr.or(info.tbr)),
            ext: info.ext.clone(),
            acodec: info.acodec.clone(),
            mime_type: info.mime_type.clone(),
        });
    }

    let candidate = info
        .requested_formats
        .iter()
        .chain(info.formats.iter())
        .filter(|f| {
            f.url.as_deref().is_some_and(|u| !u.trim().is_empty())
                && f.acodec
                    .as_deref()
                    .is_none_or(|c| !c.eq_ignore_ascii_case("none"))
        })
        .max_by(|a, b| {
            let a_audio_only = a.vcodec.as_deref().is_some_and(|v| v == "none");
            let b_audio_only = b.vcodec.as_deref().is_some_and(|v| v == "none");
            a_audio_only.cmp(&b_audio_only).then_with(|| {
                a.abr
                    .or(a.tbr)
                    .unwrap_or(0.0)
                    .total_cmp(&b.abr.or(b.tbr).unwrap_or(0.0))
            })
        })?;

    Some(SelectedYtAudio {
        url: candidate.url.clone()?,
        headers: candidate
            .http_headers
            .clone()
            .or_else(|| info.http_headers.clone())
            .unwrap_or_default(),
        content_length: candidate.filesize.or(candidate.filesize_approx),
        bitrate_bps: kbps_to_bps(candidate.abr.or(candidate.tbr)),
        ext: candidate.ext.clone().or_else(|| info.ext.clone()),
        acodec: candidate.acodec.clone().or_else(|| info.acodec.clone()),
        mime_type: candidate.mime_type.clone(),
    })
}

fn kbps_to_bps(kbps: Option<f64>) -> Option<u64> {
    kbps.filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| (v * 1000.0).round() as u64)
}

pub(super) fn infer_audio_codec(acodec: Option<&str>, ext: Option<&str>) -> AudioCodec {
    let ac = acodec.unwrap_or("").to_ascii_lowercase();
    if ac.contains("opus") {
        return AudioCodec::Opus;
    }
    if ac.contains("mp4a") || ac.contains("aac") {
        return AudioCodec::Aac;
    }
    if ac.contains("flac") {
        return AudioCodec::Flac;
    }
    match ext.unwrap_or("").to_ascii_lowercase().as_str() {
        "m4a" | "mp4" | "aac" => AudioCodec::Aac,
        "mp3" => AudioCodec::Mp3,
        "flac" => AudioCodec::Flac,
        _ => AudioCodec::Opus,
    }
}

pub(super) fn infer_mime_type(ext: Option<&str>, acodec: Option<&str>) -> Option<String> {
    match ext.unwrap_or("").to_ascii_lowercase().as_str() {
        "webm" => Some(if acodec.is_some_and(|c| c.contains("opus")) {
            "audio/webm; codecs=\"opus\"".to_string()
        } else {
            "audio/webm".to_string()
        }),
        "m4a" | "mp4" => Some("audio/mp4".to_string()),
        "opus" | "ogg" => Some("audio/ogg".to_string()),
        "mp3" => Some("audio/mpeg".to_string()),
        "flac" => Some("audio/flac".to_string()),
        _ => None,
    }
}

pub(super) fn parse_yt_dlp_search_albums(raw: &str) -> Result<Vec<CanonicalAlbum>, ProviderError> {
    let parsed: YtDlpSearchOrPlaylist = serde_json::from_str(raw.trim())
        .map_err(|e| ProviderError::Network(format!("Failed to parse yt-dlp search JSON: {e}")))?;
    let format = AudioFormat::pcm(AudioCodec::Opus, 48_000, 16, 2)?;
    let mut albums = Vec::with_capacity(parsed.entries.len());
    for entry in parsed.entries {
        let thumb = entry.best_thumbnail();
        let Some(id) = entry.id.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let title = entry
            .album
            .or(entry.title)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Unknown Track".to_string());
        let artist = entry
            .artist
            .or(entry.uploader)
            .or(entry.channel)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Unknown Artist".to_string());
        let (base_title, edition) = extract_edition_label(&title);
        let mut album = CanonicalAlbum::new(&base_title, &artist)?;
        if let Some(thumb) = thumb {
            album = album.with_cover_url(thumb);
        }
        let mut version =
            AlbumVersion::new(&album.id, ProviderKind::YouTubeMusic, &id, format.clone())?;
        if let Some(ed) = edition {
            version = version.with_edition_label(ed);
        }
        album.add_version(version);
        albums.push(album);
    }
    Ok(albums)
}

pub(super) fn parse_yt_dlp_track(raw: &str, track_id: &str) -> Result<TrackSource, ProviderError> {
    let info: YtDlpInfoJson = parse_yt_dlp_single_json(raw)?;
    let codec = infer_audio_codec(info.acodec.as_deref(), info.ext.as_deref());
    let sample_rate = info.asr.filter(|&sr| sr > 0).unwrap_or(48_000);
    let format = AudioFormat::pcm(codec, sample_rate, 16, 2)?;
    let duration_ms = info
        .duration
        .filter(|d| d.is_finite() && *d > 0.0)
        .map(|d| (d * 1000.0).round() as u64)
        .unwrap_or(1)
        .max(1);
    let version_id = info
        .album
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ytmusic-track".to_string());

    Ok(TrackSource::new(
        version_id,
        ProviderKind::YouTubeMusic,
        info.id.unwrap_or_else(|| track_id.to_string()),
        info.title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| track_id.to_string()),
        info.disc_number.unwrap_or(1).max(1),
        info.track_number.unwrap_or(1).max(1),
        duration_ms,
        format,
    )?)
}

pub(super) fn parse_yt_dlp_playlist(
    raw: &str,
    playlist_id: &str,
) -> Result<MediaPlaylist, ProviderError> {
    let parsed: YtDlpSearchOrPlaylist = serde_json::from_str(raw.trim()).map_err(|e| {
        ProviderError::Network(format!("Failed to parse yt-dlp playlist JSON: {e}"))
    })?;
    let artwork_url = parsed.best_thumbnail();
    let format = AudioFormat::pcm(AudioCodec::Opus, 48_000, 16, 2)?;
    let version_id = format!("ytmusic-playlist-{playlist_id}");
    let mut tracks = Vec::with_capacity(parsed.entries.len());
    for (idx, entry) in parsed.entries.into_iter().enumerate() {
        let Some(id) = entry.id.filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let title = entry
            .title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let duration_ms = entry
            .duration
            .filter(|d| d.is_finite() && *d > 0.0)
            .map(|d| (d * 1000.0).round() as u64)
            .unwrap_or(1)
            .max(1);
        tracks.push(TrackSource::new(
            version_id.clone(),
            ProviderKind::YouTubeMusic,
            id,
            title,
            1,
            (idx + 1) as u16,
            duration_ms,
            format.clone(),
        )?);
    }

    Ok(MediaPlaylist {
        id: parsed.id.unwrap_or_else(|| playlist_id.to_string()),
        provider_id: "youtube_music".to_string(),
        title: parsed
            .title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "YouTube Music Playlist".to_string()),
        description: parsed.description.filter(|s| !s.trim().is_empty()),
        owner: parsed
            .uploader
            .or(parsed.channel)
            .filter(|s| !s.trim().is_empty()),
        artwork_url,
        tracks,
    })
}
