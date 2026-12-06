use std::collections::HashSet;

use core_types::{AudioFormat, TrackSource};
use serde_json::{Map, Value};

use super::innertube_models::{
    clean_video_id, collect_objects_by_key, extract_browse_id, extract_page_type, extract_text,
    extract_thumbnail, flex_col_text,
};
use super::innertube_parsers::{build_track_source, list_item_to_track, opus_default_format};
use crate::error::ProviderError;
use crate::media_provider::MediaPlaylist;

fn two_row_item_to_track(
    item: &Map<String, Value>,
    version_id: &str,
    track_number: u16,
    format: &AudioFormat,
) -> Result<Option<TrackSource>, ProviderError> {
    let Some(vid) = item
        .get("navigationEndpoint")
        .and_then(|n| n.get("watchEndpoint"))
        .and_then(|w| w.get("videoId"))
        .and_then(Value::as_str)
        .and_then(clean_video_id)
    else {
        return Ok(None);
    };
    let title = extract_text(item.get("title")).unwrap_or_else(|| vid.clone());
    let subtitle = extract_text(item.get("subtitle")).unwrap_or_default();
    let artist = subtitle
        .split(['•', '·'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let cover = extract_thumbnail(item.get("thumbnailRenderer"))
        .or_else(|| extract_thumbnail(item.get("thumbnail")));

    Ok(Some(build_track_source(
        version_id,
        &vid,
        &title,
        track_number,
        1,
        artist,
        cover,
        format.clone(),
    )?))
}

pub(super) fn parse_playlist_cards(node: &Value) -> Vec<MediaPlaylist> {
    let mut playlists = Vec::new();
    let mut seen = HashSet::new();

    for item in collect_objects_by_key(node, "musicTwoRowItemRenderer") {
        let nav = item.get("navigationEndpoint");
        let Some(bid) = extract_browse_id(nav) else {
            continue;
        };
        let page_type = nav.and_then(extract_page_type);
        if page_type != Some("MUSIC_PAGE_TYPE_PLAYLIST")
            && !bid.starts_with("VL")
            && !bid.starts_with("PL")
            && !bid.starts_with("RD")
        {
            continue;
        }
        if !seen.insert(bid.to_string()) {
            continue;
        }
        playlists.push(MediaPlaylist {
            id: bid.to_string(),
            provider_id: "youtube_music".to_string(),
            title: extract_text(item.get("title"))
                .unwrap_or_else(|| "YouTube Music Playlist".to_string()),
            description: extract_text(item.get("subtitle")),
            owner: None,
            artwork_url: extract_thumbnail(item.get("thumbnailRenderer"))
                .or_else(|| extract_thumbnail(item.get("thumbnail"))),
            tracks: Vec::new(),
        });
    }

    for item in collect_objects_by_key(node, "musicResponsiveListItemRenderer") {
        let nav = item.get("navigationEndpoint");
        let Some(bid) = extract_browse_id(nav) else {
            continue;
        };
        let page_type = nav.and_then(extract_page_type);
        if page_type != Some("MUSIC_PAGE_TYPE_PLAYLIST") && !bid.starts_with("VL") {
            continue;
        }
        if !seen.insert(bid.to_string()) {
            continue;
        }
        let title = flex_col_text(item, 0).unwrap_or_else(|| "YouTube Music Playlist".to_string());
        playlists.push(MediaPlaylist {
            id: bid.to_string(),
            provider_id: "youtube_music".to_string(),
            title,
            description: None,
            owner: None,
            artwork_url: extract_thumbnail(item.get("thumbnail")),
            tracks: Vec::new(),
        });
    }

    playlists
}

fn collect_tracks_in_node(
    node: &Value,
    version_id: &str,
    format: &AudioFormat,
) -> Result<Vec<TrackSource>, ProviderError> {
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();
    for item in collect_objects_by_key(node, "musicResponsiveListItemRenderer") {
        let n = (tracks.len() + 1) as u16;
        if let Some(t) = list_item_to_track(item, version_id, n, format)? {
            if seen.insert(t.external_track_id.clone()) {
                tracks.push(t);
            }
        }
    }
    for item in collect_objects_by_key(node, "musicTwoRowItemRenderer") {
        let n = (tracks.len() + 1) as u16;
        if let Some(t) = two_row_item_to_track(item, version_id, n, format)? {
            if seen.insert(t.external_track_id.clone()) {
                tracks.push(t);
            }
        }
    }
    Ok(tracks)
}

pub(super) fn parse_home_recommendations(
    root: &Value,
) -> Result<Vec<MediaPlaylist>, ProviderError> {
    let format = opus_default_format()?;
    let mut results = Vec::new();
    let mut seen_playlist_ids = HashSet::new();

    let mut shelves: Vec<(&Map<String, Value>, bool)> = Vec::new();
    for c in collect_objects_by_key(root, "musicCarouselShelfRenderer") {
        shelves.push((c, true));
    }
    for s in collect_objects_by_key(root, "musicShelfRenderer") {
        shelves.push((s, false));
    }

    for (idx, (shelf, is_carousel)) in shelves.into_iter().enumerate() {
        let shelf_val = Value::Object(shelf.clone());
        let (title, description) = if is_carousel {
            let header = shelf.get("header").and_then(|h| {
                h.get("musicCarouselShelfBasicHeaderRenderer")
                    .and_then(Value::as_object)
                    .or_else(|| h.as_object())
            });
            (
                header.and_then(|h| extract_text(h.get("title"))),
                header.and_then(|h| extract_text(h.get("strapline"))),
            )
        } else {
            (
                extract_text(shelf.get("title")),
                extract_text(shelf.get("subtitle")),
            )
        };

        let shelf_id = format!("ytm-home-shelf-{idx}");
        let tracks = collect_tracks_in_node(&shelf_val, &shelf_id, &format)?;
        if !tracks.is_empty() {
            let artwork_url = tracks.first().and_then(|t| t.cover_url.clone());
            results.push(MediaPlaylist {
                id: shelf_id,
                provider_id: "youtube_music".to_string(),
                title: title.unwrap_or_else(|| "YouTube Music Recommendations".to_string()),
                description,
                owner: Some("YouTube Music".to_string()),
                artwork_url,
                tracks,
            });
        }

        for pl in parse_playlist_cards(&shelf_val) {
            if seen_playlist_ids.insert(pl.id.clone()) {
                results.push(pl);
            }
        }
    }

    if results.is_empty() {
        let tracks = collect_tracks_in_node(root, "ytm-home-0", &format)?;
        if !tracks.is_empty() {
            let artwork_url = tracks.first().and_then(|t| t.cover_url.clone());
            results.push(MediaPlaylist {
                id: "ytm-home-0".to_string(),
                provider_id: "youtube_music".to_string(),
                title: "YouTube Music Home".to_string(),
                description: None,
                owner: Some("YouTube Music".to_string()),
                artwork_url,
                tracks,
            });
        }
        for pl in parse_playlist_cards(root) {
            if seen_playlist_ids.insert(pl.id.clone()) {
                results.push(pl);
            }
        }
    }

    Ok(results)
}
