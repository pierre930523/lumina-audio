use std::collections::HashSet;

use core_types::{AlbumVersion, CanonicalAlbum, ProviderKind};
use serde_json::Value;

use super::innertube_models::{
    collect_objects_by_key, extract_browse_id, extract_page_type, extract_text, extract_thumbnail,
    extract_video_id_from_item, flex_col_runs, flex_col_text, parse_duration_ms,
    parse_subtitle_parts, parse_year_token,
};
use super::innertube_parsers::opus_default_format;
use crate::error::ProviderError;
use crate::local::extract_edition_label;

#[allow(clippy::too_many_arguments)]
fn push_album_entry(
    out: &mut Vec<CanonicalAlbum>,
    seen: &mut HashSet<String>,
    external_id: String,
    raw_title: &str,
    artist: &str,
    year: Option<i32>,
    cover: Option<String>,
    format: &core_types::AudioFormat,
) -> Result<(), ProviderError> {
    let id_trimmed = external_id.trim();
    if id_trimmed.is_empty() || !seen.insert(id_trimmed.to_string()) {
        return Ok(());
    }
    let (base_title, edition) = extract_edition_label(raw_title);
    let safe_title = if base_title.trim().is_empty() {
        "Unknown Track"
    } else {
        base_title.as_str()
    };
    let safe_artist = if artist.trim().is_empty() {
        "Unknown Artist"
    } else {
        artist.trim()
    };
    let mut album = CanonicalAlbum::new(safe_title, safe_artist)?;
    if let Some(y) = year {
        if let Ok(updated) = album.clone().with_release_year(y) {
            album = updated;
        }
    }
    if let Some(url) = cover.filter(|s| !s.trim().is_empty()) {
        album = album.with_cover_url(url);
    }
    let mut version = AlbumVersion::new(
        &album.id,
        ProviderKind::YouTubeMusic,
        id_trimmed,
        format.clone(),
    )?;
    if let Some(ed) = edition {
        version = version.with_edition_label(ed);
    }
    album.add_version(version);
    out.push(album);
    Ok(())
}

pub(super) fn parse_search_albums(
    root: &Value,
    limit: usize,
) -> Result<Vec<CanonicalAlbum>, ProviderError> {
    let clamped = limit.clamp(1, 50);
    let format = opus_default_format()?;
    let mut albums = Vec::new();
    let mut seen = HashSet::new();

    for card in collect_objects_by_key(root, "musicCardShelfRenderer") {
        if albums.len() >= clamped {
            break;
        }
        let nav = card.get("onTap");
        let ext_id = extract_browse_id(nav).map(ToOwned::to_owned).or_else(|| {
            nav.and_then(|n| n.get("watchEndpoint"))
                .and_then(|w| w.get("videoId"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
        if let Some(id) = ext_id {
            let title = extract_text(card.get("title")).unwrap_or_else(|| "Unknown Track".into());
            let sub = extract_text(card.get("subtitle")).unwrap_or_default();
            let (artist, _, year) = parse_subtitle_parts(&sub);
            let cover = extract_thumbnail(card.get("thumbnail"));
            push_album_entry(
                &mut albums,
                &mut seen,
                id,
                &title,
                artist.as_deref().unwrap_or("Unknown Artist"),
                year,
                cover,
                &format,
            )?;
        }
    }

    for item in collect_objects_by_key(root, "musicTwoRowItemRenderer") {
        if albums.len() >= clamped {
            break;
        }
        let nav = item.get("navigationEndpoint");
        let page_type = nav.and_then(extract_page_type);
        let ext_id = if let Some(bid) = extract_browse_id(nav) {
            (page_type == Some("MUSIC_PAGE_TYPE_ALBUM") || bid.starts_with("MPRE"))
                .then(|| bid.to_string())
        } else {
            nav.and_then(|n| n.get("watchEndpoint"))
                .and_then(|w| w.get("videoId"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let Some(id) = ext_id else {
            continue;
        };
        let title = extract_text(item.get("title")).unwrap_or_else(|| "Unknown Track".into());
        let sub = extract_text(item.get("subtitle")).unwrap_or_default();
        let (artist, _, year) = parse_subtitle_parts(&sub);
        let cover = extract_thumbnail(item.get("thumbnailRenderer"))
            .or_else(|| extract_thumbnail(item.get("thumbnail")));
        push_album_entry(
            &mut albums,
            &mut seen,
            id,
            &title,
            artist.as_deref().unwrap_or("Unknown Artist"),
            year,
            cover,
            &format,
        )?;
    }

    for item in collect_objects_by_key(root, "musicResponsiveListItemRenderer") {
        if albums.len() >= clamped {
            break;
        }
        let nav = item.get("navigationEndpoint");
        let page_type = nav.and_then(extract_page_type);
        let ext_id = if page_type == Some("MUSIC_PAGE_TYPE_ALBUM")
            || extract_browse_id(nav).is_some_and(|b| b.starts_with("MPRE"))
        {
            extract_browse_id(nav).map(ToOwned::to_owned)
        } else {
            extract_video_id_from_item(item)
        };
        let Some(id) = ext_id else {
            continue;
        };
        let title = flex_col_text(item, 0).unwrap_or_else(|| "Unknown Track".into());
        let mut artist: Option<String> = None;
        let mut year: Option<i32> = None;
        for run in flex_col_runs(item, 1) {
            let text = run
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if text.is_empty() || text == "•" || text == "·" {
                continue;
            }
            if run.get("navigationEndpoint").and_then(extract_page_type)
                == Some("MUSIC_PAGE_TYPE_ARTIST")
            {
                artist = Some(text.to_string());
            } else if let Some(y) = parse_year_token(text) {
                year.get_or_insert(y);
            } else if artist.is_none()
                && parse_duration_ms(text).is_none()
                && !matches!(
                    text.to_ascii_lowercase().as_str(),
                    "song" | "video" | "album" | "single" | "ep"
                )
            {
                artist = Some(text.to_string());
            }
        }
        let cover = extract_thumbnail(item.get("thumbnail"))
            .or_else(|| extract_thumbnail(item.get("thumbnailRenderer")));
        push_album_entry(
            &mut albums,
            &mut seen,
            id,
            &title,
            artist.as_deref().unwrap_or("Unknown Artist"),
            year,
            cover,
            &format,
        )?;
    }

    Ok(albums)
}
