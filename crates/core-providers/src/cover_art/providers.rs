use std::time::Duration;

use serde::Deserialize;

use crate::http::{HttpRequest, HttpTransport, endpoint_url};

/// Upgrades an Apple/iTunes artwork thumbnail URL to `600x600bb` over `https://`.
pub fn upgrade_itunes_artwork_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let https_raw = if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    };
    let mut parsed = url::Url::parse(&https_raw).ok()?;
    if parsed.scheme() != "https" || !is_public_host(parsed.host_str()?) {
        return None;
    }

    let path = parsed.path().to_string();
    if let Some((prefix, last_seg)) = path.rsplit_once('/')
        && let Some(upgraded_seg) = replace_dimensions_bb(last_seg)
    {
        let new_path = if prefix.is_empty() {
            format!("/{upgraded_seg}")
        } else {
            format!("{prefix}/{upgraded_seg}")
        };
        parsed.set_path(&new_path);
    }

    Some(parsed.to_string())
}

fn replace_dimensions_bb(segment: &str) -> Option<String> {
    let lower = segment.to_ascii_lowercase();
    let bb_idx = lower.find("bb")?;
    let before = &segment[..bb_idx];
    let x_idx = before.rfind(['x', 'X'])?;
    let w_part = &before[..x_idx];
    let h_part = &before[x_idx + 1..];
    if w_part.is_empty()
        || h_part.is_empty()
        || !w_part.chars().all(|c| c.is_ascii_digit())
        || !h_part.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let suffix = &segment[bb_idx + 2..];
    Some(format!("600x600bb{suffix}"))
}

async fn execute_json(
    transport: &dyn HttpTransport,
    timeout: Duration,
    req: HttpRequest,
) -> Result<Option<String>, ()> {
    let resp = match tokio::time::timeout(timeout, transport.execute(req)).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) | Err(_) => return Err(()),
    };
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status == 408 || resp.status == 429 || resp.status >= 500 {
        return Err(());
    }
    if !(200..300).contains(&resp.status) {
        return Ok(None);
    }
    Ok(Some(resp.body))
}

pub(crate) async fn query_deezer(
    transport: &dyn HttpTransport,
    base_url: &str,
    user_agent: &str,
    timeout: Duration,
    artist: &str,
    album: &str,
    title: &str,
) -> Result<Option<String>, ()> {
    let (path, query) = if !album.is_empty() {
        let q = if artist.is_empty() {
            format!("album:\"{}\"", escape_search_quotes(album))
        } else {
            format!(
                "artist:\"{}\" album:\"{}\"",
                escape_search_quotes(artist),
                escape_search_quotes(album)
            )
        };
        ("search/album", q)
    } else {
        let q = if artist.is_empty() {
            format!("track:\"{}\"", escape_search_quotes(title))
        } else {
            format!(
                "artist:\"{}\" track:\"{}\"",
                escape_search_quotes(artist),
                escape_search_quotes(title)
            )
        };
        ("search/track", q)
    };

    let req = HttpRequest::get(endpoint_url(base_url, path))
        .with_header("User-Agent", user_agent)
        .with_header("Accept", "application/json")
        .with_query("q", query)
        .with_query("limit", "5");

    let Some(body) = execute_json(transport, timeout, req).await? else {
        return Ok(None);
    };
    let Ok(parsed) = serde_json::from_str::<DeezerSearchResponse>(&body) else {
        return Ok(None);
    };

    Ok(parsed.data.into_iter().find_map(|item| {
        let nested = item.album.as_ref();
        [
            item.cover_xl.as_deref(),
            item.cover_big.as_deref(),
            item.cover_medium.as_deref(),
            item.cover.as_deref(),
            nested.and_then(|a| a.cover_xl.as_deref()),
            nested.and_then(|a| a.cover_big.as_deref()),
            nested.and_then(|a| a.cover_medium.as_deref()),
            nested.and_then(|a| a.cover.as_deref()),
        ]
        .into_iter()
        .flatten()
        .find_map(normalize_deezer_cover_url)
    }))
}

pub(crate) async fn query_itunes(
    transport: &dyn HttpTransport,
    base_url: &str,
    user_agent: &str,
    timeout: Duration,
    artist: &str,
    album: &str,
    title: &str,
) -> Result<Option<String>, ()> {
    let target = if !album.is_empty() { album } else { title };
    let term = if artist.is_empty() {
        target.to_string()
    } else {
        format!("{artist} {target}")
    };
    let entity = if !album.is_empty() { "album" } else { "song" };

    let req = HttpRequest::get(endpoint_url(base_url, "search"))
        .with_header("User-Agent", user_agent)
        .with_header("Accept", "application/json")
        .with_query("term", term)
        .with_query("media", "music")
        .with_query("entity", entity)
        .with_query("limit", "5");

    let Some(body) = execute_json(transport, timeout, req).await? else {
        return Ok(None);
    };
    let Ok(parsed) = serde_json::from_str::<ItunesSearchResponse>(&body) else {
        return Ok(None);
    };

    let artist_lower = artist.to_lowercase();
    let target_lower = target.to_lowercase();
    let multiple = parsed.results.len() > 1;

    let mut ranked: Vec<(u8, String)> = parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let art_url = item
                .artwork_url100
                .as_deref()
                .or(item.artwork_url60.as_deref())
                .and_then(upgrade_itunes_artwork_url)?;
            let cand_artist = item.artist_name.unwrap_or_default().to_lowercase();
            let cand_album = item.collection_name.unwrap_or_default().to_lowercase();
            let cand_track = item.track_name.unwrap_or_default().to_lowercase();
            let artist_hit = artist_lower.is_empty()
                || cand_artist.contains(&artist_lower)
                || artist_lower.contains(&cand_artist);
            let title_hit = cand_album.contains(&target_lower)
                || target_lower.contains(&cand_album)
                || (!cand_track.is_empty()
                    && (cand_track.contains(&target_lower) || target_lower.contains(&cand_track)));
            if !artist_hit && !title_hit {
                return None;
            }
            if multiple && !artist_lower.is_empty() && !artist_hit {
                return None;
            }
            let score = u8::from(artist_hit) + u8::from(title_hit);
            Some((score, art_url))
        })
        .collect();

    ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
    Ok(ranked.into_iter().next().map(|(_, url)| url))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn query_musicbrainz_caa(
    transport: &dyn HttpTransport,
    musicbrainz_base_url: &str,
    caa_base_url: &str,
    user_agent: &str,
    timeout: Duration,
    min_score: u8,
    artist: &str,
    album: &str,
) -> Result<Option<String>, ()> {
    let query = if artist.is_empty() {
        format!("releasegroup:\"{}\"", escape_search_quotes(album))
    } else {
        format!(
            "releasegroup:\"{}\" AND artist:\"{}\"",
            escape_search_quotes(album),
            escape_search_quotes(artist)
        )
    };

    let mb_req = HttpRequest::get(endpoint_url(musicbrainz_base_url, "release-group"))
        .with_header("User-Agent", user_agent)
        .with_header("Accept", "application/json")
        .with_query("query", query)
        .with_query("fmt", "json")
        .with_query("limit", "5");

    let Some(mb_body) = execute_json(transport, timeout, mb_req).await? else {
        return Ok(None);
    };
    let Ok(mb_parsed) = serde_json::from_str::<MbReleaseGroupSearch>(&mb_body) else {
        return Ok(None);
    };

    let best = mb_parsed
        .release_groups
        .into_iter()
        .filter_map(|rg| {
            let id = rg.id.trim().to_string();
            let score = rg.score.as_ref().and_then(ScoreValue::as_u8)?;
            if id.is_empty() || score < min_score {
                return None;
            }
            Some((score, id))
        })
        .max_by_key(|(score, _)| *score);

    let Some((_, mbid)) = best else {
        return Ok(None);
    };

    let caa_req = HttpRequest::get(endpoint_url(caa_base_url, &format!("release-group/{mbid}")))
        .with_header("User-Agent", user_agent)
        .with_header("Accept", "application/json");

    let Some(caa_body) = execute_json(transport, timeout, caa_req).await? else {
        return Ok(None);
    };
    let Ok(caa_parsed) = serde_json::from_str::<CaaReleaseResponse>(&caa_body) else {
        return Ok(None);
    };

    let front_or_first = caa_parsed
        .images
        .iter()
        .find(|img| img.front)
        .or_else(|| caa_parsed.images.first());
    let Some(img) = front_or_first else {
        return Ok(None);
    };

    let raw_url = img
        .thumbnails
        .as_ref()
        .and_then(|t| {
            t.w500
                .as_deref()
                .or(t.large.as_deref())
                .or(t.w1200.as_deref())
                .or(t.w250.as_deref())
                .or(t.small.as_deref())
        })
        .or(img.image.as_deref());

    Ok(raw_url.and_then(normalize_public_https_url))
}

fn escape_search_quotes(raw: &str) -> String {
    raw.replace('"', "\\\"")
}

fn normalize_deezer_cover_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.contains("/images/cover//") {
        return None;
    }
    normalize_public_https_url(trimmed)
}

fn normalize_public_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upgraded = if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("https://{rest}")
    } else {
        trimmed.to_string()
    };
    let parsed = url::Url::parse(&upgraded).ok()?;
    if parsed.scheme() != "https" || !is_public_host(parsed.host_str()?) {
        return None;
    }
    Some(parsed.to_string())
}

fn is_public_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "localhost" || lower.ends_with(".local") {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified())
            }
            std::net::IpAddr::V6(v6) => !(v6.is_loopback() || v6.is_unspecified()),
        };
    }
    true
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeezerSearchResponse {
    data: Vec<DeezerSearchItem>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeezerSearchItem {
    cover_xl: Option<String>,
    cover_big: Option<String>,
    cover_medium: Option<String>,
    cover: Option<String>,
    album: Option<DeezerAlbumArt>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeezerAlbumArt {
    cover_xl: Option<String>,
    cover_big: Option<String>,
    cover_medium: Option<String>,
    cover: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ItunesSearchResponse {
    results: Vec<ItunesSearchItem>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ItunesSearchItem {
    artist_name: Option<String>,
    collection_name: Option<String>,
    track_name: Option<String>,
    artwork_url100: Option<String>,
    artwork_url60: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct MbReleaseGroupSearch {
    release_groups: Vec<MbReleaseGroupItem>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct MbReleaseGroupItem {
    id: String,
    score: Option<ScoreValue>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ScoreValue {
    Int(u64),
    Str(String),
}

impl ScoreValue {
    fn as_u8(&self) -> Option<u8> {
        match self {
            Self::Int(v) => u8::try_from(*v).ok(),
            Self::Str(s) => s.trim().parse::<u8>().ok(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CaaReleaseResponse {
    images: Vec<CaaImageItem>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CaaImageItem {
    front: bool,
    image: Option<String>,
    thumbnails: Option<CaaThumbnails>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CaaThumbnails {
    #[serde(rename = "500")]
    w500: Option<String>,
    large: Option<String>,
    #[serde(rename = "1200")]
    w1200: Option<String>,
    #[serde(rename = "250")]
    w250: Option<String>,
    small: Option<String>,
}
