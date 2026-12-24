use std::collections::HashSet;

use core_types::{AudioFormat, TrackSource};
use serde_json::{Map, Value};

use super::innertube_models::{
    MUSIC_VIDEO_TYPE_ATV, clean_video_id, collect_objects_by_key, extract_music_video_type,
    extract_page_type, extract_text, extract_thumbnail, parse_duration_ms,
};
use super::innertube_parsers::build_track_source;
use crate::error::ProviderError;

enum PanelEntry<'a> {
    Single(&'a Map<String, Value>),
    Wrapper(&'a Map<String, Value>),
}

fn collect_panel_entries(root: &Value) -> Vec<PanelEntry<'_>> {
    let mut entries = Vec::new();
    for key in ["playlistPanelRenderer", "playlistPanelContinuation"] {
        for panel in collect_objects_by_key(root, key) {
            let Some(contents) = panel.get("contents").and_then(Value::as_array) else {
                continue;
            };
            for item in contents {
                let Some(map) = item.as_object() else {
                    continue;
                };
                if let Some(wrapper) = map
                    .get("playlistPanelVideoWrapperRenderer")
                    .and_then(Value::as_object)
                {
                    entries.push(PanelEntry::Wrapper(wrapper));
                } else if let Some(renderer) = map
                    .get("playlistPanelVideoRenderer")
                    .and_then(Value::as_object)
                {
                    entries.push(PanelEntry::Single(renderer));
                }
            }
        }
    }
    if !entries.is_empty() {
        return entries;
    }

    // Fallback for simplified fixtures without playlistPanelRenderer/playlistPanelContinuation.
    fn walk<'a>(node: &'a Value, out: &mut Vec<PanelEntry<'a>>) {
        match node {
            Value::Object(map) => {
                let skip_key = if let Some(wrapper) = map
                    .get("playlistPanelVideoWrapperRenderer")
                    .and_then(Value::as_object)
                {
                    out.push(PanelEntry::Wrapper(wrapper));
                    Some("playlistPanelVideoWrapperRenderer")
                } else if let Some(renderer) = map
                    .get("playlistPanelVideoRenderer")
                    .and_then(Value::as_object)
                {
                    out.push(PanelEntry::Single(renderer));
                    Some("playlistPanelVideoRenderer")
                } else {
                    None
                };
                for (k, v) in map {
                    if skip_key == Some(k.as_str()) {
                        continue;
                    }
                    walk(v, out);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, out);
                }
            }
            _ => {}
        }
    }

    walk(root, &mut entries);
    entries
}

fn panel_video_id(item: &Map<String, Value>) -> Option<String> {
    item.get("videoId")
        .and_then(Value::as_str)
        .and_then(clean_video_id)
}

fn collect_wrapper_candidates(wrapper: &Map<String, Value>) -> Vec<(String, &Map<String, Value>)> {
    let mut candidates = Vec::new();
    if let Some(primary) = wrapper
        .get("primaryRenderer")
        .and_then(|p| p.get("playlistPanelVideoRenderer"))
        .and_then(Value::as_object)
        && let Some(vid) = panel_video_id(primary)
    {
        candidates.push((vid, primary));
    }
    if let Some(counterparts) = wrapper.get("counterpart").and_then(Value::as_array) {
        for entry in counterparts {
            if let Some(renderer) = entry
                .get("counterpartRenderer")
                .and_then(|c| c.get("playlistPanelVideoRenderer"))
                .and_then(Value::as_object)
                && let Some(vid) = panel_video_id(renderer)
            {
                candidates.push((vid, renderer));
            }
        }
    }
    candidates
}

pub(super) fn select_panel_video_renderers<'a>(
    root: &'a Value,
    seed_video_id: Option<&str>,
    seen: &mut HashSet<String>,
) -> Vec<&'a Map<String, Value>> {
    let mut selected = Vec::new();
    for entry in collect_panel_entries(root) {
        match entry {
            PanelEntry::Wrapper(wrapper) => {
                let candidates = collect_wrapper_candidates(wrapper);
                if candidates.is_empty() {
                    continue;
                }
                let hits_seed =
                    seed_video_id.is_some_and(|seed| candidates.iter().any(|(vid, _)| vid == seed));
                let already_seen = candidates.iter().any(|(vid, _)| seen.contains(vid));
                if hits_seed || already_seen {
                    for (vid, _) in candidates {
                        seen.insert(vid);
                    }
                    continue;
                }
                let winner = candidates
                    .iter()
                    .find(|(_, item)| extract_music_video_type(item) == Some(MUSIC_VIDEO_TYPE_ATV))
                    .map(|(_, item)| *item)
                    .unwrap_or_else(|| candidates[0].1);
                for (vid, _) in candidates {
                    seen.insert(vid);
                }
                selected.push(winner);
            }
            PanelEntry::Single(renderer) => {
                let Some(vid) = panel_video_id(renderer) else {
                    continue;
                };
                if seed_video_id == Some(vid.as_str()) {
                    seen.insert(vid);
                    continue;
                }
                if seen.insert(vid) {
                    selected.push(renderer);
                }
            }
        }
    }
    selected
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

pub(super) fn panel_item_to_track(
    item: &Map<String, Value>,
    fallback_version_id: &str,
    track_number: u16,
    format: &AudioFormat,
) -> Result<Option<TrackSource>, ProviderError> {
    let Some(vid) = panel_video_id(item) else {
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
