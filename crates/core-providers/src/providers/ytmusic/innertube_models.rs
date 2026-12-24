use serde_json::{Map, Value};

pub(super) const MUSIC_VIDEO_TYPE_ATV: &str = "MUSIC_VIDEO_TYPE_ATV";

pub(super) fn extract_music_video_type(item: &Map<String, Value>) -> Option<&str> {
    let watch = item
        .get("navigationEndpoint")
        .and_then(|n| n.get("watchEndpoint"))
        .or_else(|| item.get("watchEndpoint"));
    watch?
        .get("watchEndpointMusicSupportedConfigs")?
        .get("watchEndpointMusicConfig")?
        .get("musicVideoType")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn collect_objects_by_key<'a>(
    node: &'a Value,
    key: &str,
) -> Vec<&'a Map<String, Value>> {
    fn walk<'a>(cur: &'a Value, key: &str, out: &mut Vec<&'a Map<String, Value>>) {
        match cur {
            Value::Object(map) => {
                if let Some(Value::Object(inner)) = map.get(key) {
                    out.push(inner);
                }
                for v in map.values() {
                    walk(v, key, out);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, key, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(node, key, &mut out);
    out
}

pub(super) fn find_first_object_by_key<'a>(
    node: &'a Value,
    key: &str,
) -> Option<&'a Map<String, Value>> {
    match node {
        Value::Object(map) => {
            if let Some(Value::Object(inner)) = map.get(key) {
                return Some(inner);
            }
            for v in map.values() {
                if let Some(found) = find_first_object_by_key(v, key) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr
            .iter()
            .find_map(|item| find_first_object_by_key(item, key)),
        _ => None,
    }
}

pub(super) fn find_in_map<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Option<&'a Map<String, Value>> {
    if let Some(Value::Object(inner)) = map.get(key) {
        return Some(inner);
    }
    for v in map.values() {
        if let Some(found) = find_first_object_by_key(v, key) {
            return Some(found);
        }
    }
    None
}

pub(super) fn extract_text(node: Option<&Value>) -> Option<String> {
    let val = node?;
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Object(map) => {
            if let Some(simple) = map.get("simpleText").and_then(Value::as_str) {
                let trimmed = simple.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            if let Some(runs) = map.get("runs").and_then(Value::as_array) {
                let mut buf = String::new();
                for run in runs {
                    if let Some(text) = run.get("text").and_then(Value::as_str) {
                        buf.push_str(text);
                    }
                }
                let trimmed = buf.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) fn extract_thumbnail(node: Option<&Value>) -> Option<String> {
    let val = node?;
    let list = if let Some(arr) = val.as_array() {
        arr
    } else if let Some(arr) = find_first_object_by_key(val, "musicThumbnailRenderer")
        .or_else(|| find_first_object_by_key(val, "croppedSquareThumbnailRenderer"))
        .and_then(|m| {
            m.get("thumbnail")
                .and_then(|t| t.get("thumbnails"))
                .or_else(|| m.get("thumbnails"))
        })
        .and_then(Value::as_array)
    {
        arr
    } else {
        val.get("thumbnails")
            .or_else(|| val.get("thumbnail").and_then(|t| t.get("thumbnails")))
            .and_then(Value::as_array)?
    };

    let mut best_url: Option<String> = None;
    let mut best_area = 0i64;
    let mut last_url: Option<String> = None;
    for item in list {
        let Some(raw) = item.get("url").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let normalized = if raw.starts_with("//") {
            format!("https:{raw}")
        } else {
            raw.to_string()
        };
        let w = item.get("width").and_then(Value::as_i64).unwrap_or(0);
        let h = item.get("height").and_then(Value::as_i64).unwrap_or(0);
        let area = if w > 0 && h > 0 { w * h } else { 0 };
        if area > 0 && area >= best_area {
            best_area = area;
            best_url = Some(normalized.clone());
        }
        last_url = Some(normalized);
    }
    best_url.or(last_url)
}

pub(super) fn parse_duration_ms(raw: &str) -> Option<u64> {
    let parts: Vec<u64> = raw
        .trim()
        .split(':')
        .map(|p| p.trim().parse::<u64>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let secs = match parts.as_slice() {
        [m, s] if *s < 60 => m.saturating_mul(60).saturating_add(*s),
        [h, m, s] if *m < 60 && *s < 60 => h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*s),
        _ => return None,
    };
    Some(secs.saturating_mul(1000).max(1))
}

pub(super) fn extract_continuation_token(root: &Value) -> Option<String> {
    let from_next = find_first_object_by_key(root, "nextContinuationData")
        .or_else(|| find_first_object_by_key(root, "nextRadioContinuationData"))
        .and_then(|m| m.get("continuation"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(tok) = from_next {
        return Some(tok.to_string());
    }
    find_first_object_by_key(root, "continuationCommand")
        .and_then(|m| m.get("token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn clean_video_id(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    while let Some(rest) = s
        .strip_prefix("streaming:youtube_music:")
        .or_else(|| s.strip_prefix("youtube_music:"))
        .or_else(|| s.strip_prefix("ytm:"))
    {
        s = rest.trim();
    }
    if s.is_empty() {
        return None;
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        if let Ok(parsed) = url::Url::parse(s) {
            if parsed.host_str().is_some_and(|h| h.ends_with("youtu.be")) {
                return parsed
                    .path_segments()
                    .and_then(|mut segs| segs.find(|seg| !seg.is_empty()))
                    .map(ToOwned::to_owned);
            }
            if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
        return None;
    }
    Some(s.to_string())
}

pub(super) fn normalize_playlist_browse_id(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    let clean = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        url::Url::parse(trimmed)
            .ok()
            .and_then(|u| {
                u.query_pairs()
                    .find(|(k, _)| k == "list")
                    .map(|(_, v)| v.trim().to_string())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| trimmed.to_string())
    } else {
        trimmed.to_string()
    };

    let browse_id = if clean.starts_with("VL")
        || clean.starts_with("MPRE")
        || clean.starts_with("FE")
        || clean.starts_with("UC")
        || clean.starts_with("MPSP")
    {
        clean.clone()
    } else {
        format!("VL{clean}")
    };
    (clean, browse_id)
}

pub(super) fn extract_page_type(node: &Value) -> Option<&str> {
    find_first_object_by_key(node, "browseEndpointContextMusicConfig")
        .and_then(|m| m.get("pageType"))
        .and_then(Value::as_str)
}

pub(super) fn extract_browse_id(nav: Option<&Value>) -> Option<&str> {
    nav.and_then(|v| v.get("browseEndpoint"))
        .and_then(|b| b.get("browseId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn extract_video_id_from_item(item: &Map<String, Value>) -> Option<String> {
    if let Some(vid) = item
        .get("playlistItemData")
        .and_then(|p| p.get("videoId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(vid.to_string());
    }
    if let Some(vid) = item
        .get("videoId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(vid.to_string());
    }
    find_in_map(item, "watchEndpoint")
        .and_then(|w| w.get("videoId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn flex_col_runs(item: &Map<String, Value>, idx: usize) -> Vec<&Map<String, Value>> {
    item.get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|cols| cols.get(idx))
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
        .and_then(|r| r.get("text"))
        .and_then(|t| t.get("runs"))
        .and_then(Value::as_array)
        .map(|runs| runs.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default()
}

pub(super) fn flex_col_text(item: &Map<String, Value>, idx: usize) -> Option<String> {
    item.get("flexColumns")
        .and_then(Value::as_array)
        .and_then(|cols| cols.get(idx))
        .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
        .and_then(|r| extract_text(r.get("text")))
}

pub(super) fn fixed_col_text(item: &Map<String, Value>, idx: usize) -> Option<String> {
    item.get("fixedColumns")
        .and_then(Value::as_array)
        .and_then(|cols| cols.get(idx))
        .and_then(|c| c.get("musicResponsiveListItemFixedColumnRenderer"))
        .and_then(|r| extract_text(r.get("text")))
}

pub(super) fn parse_year_token(text: &str) -> Option<i32> {
    let trimmed = text.trim();
    if trimmed.len() == 4 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let year = trimmed.parse::<i32>().ok()?;
        if (1900..=2100).contains(&year) {
            return Some(year);
        }
    }
    None
}

pub(super) fn parse_subtitle_parts(
    subtitle: &str,
) -> (Option<String>, Option<String>, Option<i32>) {
    let parts: Vec<&str> = subtitle
        .split(['•', '·'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut artist = None;
    let mut album = None;
    let mut year = None;
    for part in parts {
        if let Some(y) = parse_year_token(part) {
            year.get_or_insert(y);
        } else if parse_duration_ms(part).is_some()
            || matches!(
                part.to_ascii_lowercase().as_str(),
                "album" | "single" | "ep" | "song" | "video" | "playlist"
            )
        {
            continue;
        } else if artist.is_none() {
            artist = Some(part.to_string());
        } else if album.is_none() {
            album = Some(part.to_string());
        }
    }
    (artist, album, year)
}
