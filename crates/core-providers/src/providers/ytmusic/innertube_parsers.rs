use std::collections::HashSet;

use core_types::{AudioCodec, AudioFormat, ProviderKind, TrackSource};
use serde_json::{Map, Value};

use super::innertube_models::{
    clean_video_id, collect_objects_by_key, extract_continuation_token, extract_page_type,
    extract_text, extract_thumbnail, extract_video_id_from_item, find_first_object_by_key,
    fixed_col_text, flex_col_runs, flex_col_text, normalize_playlist_browse_id, parse_duration_ms,
};
use crate::error::ProviderError;
use crate::media_provider::MediaPlaylist;

pub(super) fn opus_default_format() -> Result<AudioFormat, ProviderError> {
    Ok(AudioFormat::pcm(AudioCodec::Opus, 48_000, 16, 2)?)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_track_source(
    version_id: &str,
    external_track_id: &str,
    title: &str,
    track_number: u16,
    duration_ms: u64,
    artist_name: Option<String>,
    cover_url: Option<String>,
    format: AudioFormat,
) -> Result<TrackSource, ProviderError> {
    let safe_version = if version_id.trim().is_empty() {
        "ytmusic-track"
    } else {
        version_id.trim()
    };
    let safe_title = if title.trim().is_empty() {
        external_track_id
    } else {
        title.trim()
    };
    let mut track = TrackSource::new(
        safe_version,
        ProviderKind::YouTubeMusic,
        external_track_id,
        safe_title,
        1,
        track_number.max(1),
        duration_ms.max(1),
        format,
    )?;
    if let Some(artist) = artist_name.filter(|s| !s.trim().is_empty()) {
        track = track.with_artist_name(artist);
    }
    if let Some(cover) = cover_url.filter(|s| !s.trim().is_empty()) {
        track = track.with_cover_url(cover);
    }
    Ok(track)
}

fn parse_panel_byline(item: &Map<String, Value>) -> (Option<String>, Option<String>) {
    let byline = item
        .get("longBylineText")
        .filter(|v| extract_text(Some(v)).is_some())
        .or_else(|| item.get("shortBylineText"));
    let Some(byline_val) = byline else {
        return (None, None);
    };

    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;
    if let Some(runs) = byline_val.get("runs").and_then(Value::as_array) {
        let mut fallback_parts = Vec::new();
        for run in runs {
            let text = run
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() || text == "•" || text == "·" {
                continue;
            }
            let page_type = run.get("navigationEndpoint").and_then(extract_page_type);
            if page_type == Some("MUSIC_PAGE_TYPE_ARTIST")
                || page_type == Some("MUSIC_PAGE_TYPE_USER_CHANNEL")
            {
                artist.get_or_insert_with(|| text.to_string());
            } else if page_type == Some("MUSIC_PAGE_TYPE_ALBUM") {
                album.get_or_insert_with(|| text.to_string());
            } else {
                fallback_parts.push(text.to_string());
            }
        }
        if artist.is_none() {
            artist = fallback_parts.first().cloned();
        }
        if album.is_none()
            && fallback_parts.len() >= 2
            && parse_duration_ms(&fallback_parts[1]).is_none()
        {
            album = Some(fallback_parts[1].clone());
        }
        return (artist, album);
    }

    if let Some(raw) = extract_text(Some(byline_val)) {
        let mut parts = raw
            .split(['•', '·'])
            .map(str::trim)
            .filter(|s| !s.is_empty());
        artist = parts.next().map(ToOwned::to_owned);
        album = parts
            .next()
            .filter(|s| parse_duration_ms(s).is_none())
            .map(ToOwned::to_owned);
    }
    (artist, album)
}

fn panel_item_to_track(
    item: &Map<String, Value>,
    fallback_version_id: &str,
    track_number: u16,
    format: &AudioFormat,
) -> Result<Option<TrackSource>, ProviderError> {
    let Some(vid) = item
        .get("videoId")
        .and_then(Value::as_str)
        .and_then(clean_video_id)
    else {
        return Ok(None);
    };
    let title = extract_text(item.get("title")).unwrap_or_else(|| vid.clone());
    let (artist, album) = parse_panel_byline(item);
    let duration_ms = extract_text(item.get("lengthText"))
        .as_deref()
        .and_then(parse_duration_ms)
        .unwrap_or(1);
    let cover = extract_thumbnail(item.get("thumbnail"))
        .or_else(|| extract_thumbnail(item.get("thumbnailRenderer")));
    let version_id = album.as_deref().unwrap_or(fallback_version_id);

    Ok(Some(build_track_source(
        version_id,
        &vid,
        &title,
        track_number,
        duration_ms,
        artist,
        cover,
        format.clone(),
    )?))
}

pub(super) fn list_item_to_track(
    item: &Map<String, Value>,
    fallback_version_id: &str,
    track_number: u16,
    format: &AudioFormat,
) -> Result<Option<TrackSource>, ProviderError> {
    let Some(vid) = extract_video_id_from_item(item).and_then(|s| clean_video_id(&s)) else {
        return Ok(None);
    };

    let title = flex_col_text(item, 0).unwrap_or_else(|| vid.clone());
    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;
    let mut duration_ms: Option<u64> = None;
    let mut text_parts = Vec::new();
    for run in flex_col_runs(item, 1) {
        let text = run
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if text.is_empty() || text == "•" || text == "·" {
            continue;
        }
        let page_type = run.get("navigationEndpoint").and_then(extract_page_type);
        if page_type == Some("MUSIC_PAGE_TYPE_ARTIST") {
            artist.get_or_insert_with(|| text.to_string());
        } else if page_type == Some("MUSIC_PAGE_TYPE_ALBUM") {
            album.get_or_insert_with(|| text.to_string());
        } else if let Some(ms) = parse_duration_ms(text) {
            duration_ms.get_or_insert(ms);
        } else {
            text_parts.push(text.to_string());
        }
    }
    if artist.is_none() {
        artist = text_parts.first().cloned();
    }
    if album.is_none() && text_parts.len() >= 2 {
        album = Some(text_parts[1].clone());
    }
    if duration_ms.is_none() {
        duration_ms = fixed_col_text(item, 0)
            .as_deref()
            .and_then(parse_duration_ms);
    }

    let cover = extract_thumbnail(item.get("thumbnail"))
        .or_else(|| extract_thumbnail(item.get("thumbnailRenderer")));
    let version_id = album.as_deref().unwrap_or(fallback_version_id);

    Ok(Some(build_track_source(
        version_id,
        &vid,
        &title,
        track_number,
        duration_ms.unwrap_or(1),
        artist,
        cover,
        format.clone(),
    )?))
}

pub(super) fn parse_track_from_next(
    root: &Value,
    requested_track_id: &str,
) -> Result<Option<TrackSource>, ProviderError> {
    let target_vid = clean_video_id(requested_track_id);
    let format = opus_default_format()?;
    let panels = collect_objects_by_key(root, "playlistPanelVideoRenderer");

    let matched = panels
        .iter()
        .copied()
        .find(|item| {
            let vid = item
                .get("videoId")
                .and_then(Value::as_str)
                .and_then(clean_video_id);
            target_vid.is_some() && vid == target_vid
        })
        .or_else(|| {
            panels
                .iter()
                .copied()
                .find(|item| item.get("selected").and_then(Value::as_bool) == Some(true))
        })
        .or_else(|| panels.first().copied());

    match matched {
        Some(item) => panel_item_to_track(item, "ytmusic-track", 1, &format),
        None => Ok(None),
    }
}

pub(super) fn parse_track_from_player(
    root: &Value,
    requested_track_id: &str,
) -> Result<Option<TrackSource>, ProviderError> {
    let status = root
        .get("playabilityStatus")
        .and_then(|p| p.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let reason = root
        .get("playabilityStatus")
        .and_then(|p| p.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let Some(details) = root.get("videoDetails").and_then(Value::as_object) else {
        let lower_reason = reason.to_ascii_lowercase();
        if status.eq_ignore_ascii_case("LOGIN_REQUIRED") {
            return Err(ProviderError::AuthExpired(format!(
                "YouTube Music player requires login: {reason}"
            )));
        }
        if lower_reason.contains("country") || lower_reason.contains("region") {
            return Err(ProviderError::RegionBlocked(format!(
                "YouTube Music track region blocked: {reason}"
            )));
        }
        if status.eq_ignore_ascii_case("UNPLAYABLE") || status.eq_ignore_ascii_case("ERROR") {
            return Err(ProviderError::TrackUnavailable(format!(
                "YouTube Music track '{requested_track_id}' unavailable: {reason}"
            )));
        }
        return Ok(None);
    };

    let vid = details
        .get("videoId")
        .and_then(Value::as_str)
        .and_then(clean_video_id)
        .or_else(|| clean_video_id(requested_track_id))
        .unwrap_or_else(|| requested_track_id.trim().to_string());
    let title = details
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&vid)
        .to_string();
    let artist = details
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let duration_secs = details
        .get("lengthSeconds")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0);
    let cover = extract_thumbnail(details.get("thumbnail"));
    let format = opus_default_format()?;

    Ok(Some(build_track_source(
        "ytmusic-track",
        &vid,
        &title,
        1,
        duration_secs.saturating_mul(1000).max(1),
        artist,
        cover,
        format,
    )?))
}

pub(super) fn parse_playlist_from_browse(
    root: &Value,
    playlist_id: &str,
) -> Result<MediaPlaylist, ProviderError> {
    let (clean_id, _) = normalize_playlist_browse_id(playlist_id);
    let header = find_first_object_by_key(root, "musicResponsiveHeaderRenderer")
        .or_else(|| find_first_object_by_key(root, "musicDetailHeaderRenderer"))
        .or_else(|| find_first_object_by_key(root, "musicEditablePlaylistDetailHeaderRenderer"));

    let title = header
        .and_then(|h| extract_text(h.get("title")))
        .unwrap_or_else(|| "YouTube Music Playlist".to_string());
    let description = header.and_then(|h| extract_text(h.get("description")));
    let owner = header
        .and_then(|h| {
            extract_text(h.get("straplineTextOne")).or_else(|| extract_text(h.get("subtitle")))
        })
        .map(|s| s.split(['•', '·']).next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty());
    let artwork_url = header
        .and_then(|h| extract_thumbnail(h.get("thumbnail")))
        .or_else(|| extract_thumbnail(root.get("thumbnail")));

    let format = opus_default_format()?;
    let version_id = format!("ytmusic-playlist-{clean_id}");
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();

    for item in collect_objects_by_key(root, "musicResponsiveListItemRenderer") {
        let idx = (tracks.len() + 1) as u16;
        if let Some(track) = list_item_to_track(item, &version_id, idx, &format)? {
            if seen.insert(track.external_track_id.clone()) {
                tracks.push(track);
            }
        }
    }
    if tracks.is_empty() {
        for item in collect_objects_by_key(root, "playlistPanelVideoRenderer") {
            let idx = (tracks.len() + 1) as u16;
            if let Some(track) = panel_item_to_track(item, &version_id, idx, &format)? {
                if seen.insert(track.external_track_id.clone()) {
                    tracks.push(track);
                }
            }
        }
    }

    Ok(MediaPlaylist {
        id: clean_id,
        provider_id: "youtube_music".to_string(),
        title,
        description,
        owner,
        artwork_url,
        tracks,
    })
}

pub(super) fn parse_up_next(
    root: &Value,
    seed_video_id: &str,
    limit: usize,
) -> Result<(Vec<TrackSource>, Option<String>), ProviderError> {
    let clamped = limit.clamp(1, 50);
    let seed = clean_video_id(seed_video_id);
    let format = opus_default_format()?;
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();

    for item in collect_objects_by_key(root, "playlistPanelVideoRenderer") {
        if tracks.len() >= clamped {
            break;
        }
        let idx = (tracks.len() + 1) as u16;
        if let Some(track) = panel_item_to_track(item, "ytmusic-up-next", idx, &format)? {
            if seed.as_deref() == Some(track.external_track_id.as_str()) {
                continue;
            }
            if seen.insert(track.external_track_id.clone()) {
                tracks.push(track);
            }
        }
    }

    for item in collect_objects_by_key(root, "musicResponsiveListItemRenderer") {
        if tracks.len() >= clamped {
            break;
        }
        let idx = (tracks.len() + 1) as u16;
        if let Some(track) = list_item_to_track(item, "ytmusic-up-next", idx, &format)? {
            if seed.as_deref() == Some(track.external_track_id.as_str()) {
                continue;
            }
            if seen.insert(track.external_track_id.clone()) {
                tracks.push(track);
            }
        }
    }

    Ok((tracks, extract_continuation_token(root)))
}
