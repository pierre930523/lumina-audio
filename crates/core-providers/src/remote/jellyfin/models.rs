use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use core_types::{AlbumVersion, AudioFormat, CanonicalAlbum, ProviderKind, TrackSource};
use serde::Deserialize;

use super::super::server_types::{
    RemoteArtistSummary, RemotePlaylistSummary, format_lrc_timestamp_ms,
    infer_audio_format_and_hint,
};
use super::JellyfinConfig;
use crate::error::ProviderError;
use crate::local::{extract_edition_label, normalize_album_base_title};

#[derive(Debug, Clone)]
pub(super) struct CachedJellyfinTrackMeta {
    pub(super) format: AudioFormat,
    pub(super) content_length: Option<u64>,
    pub(super) bitrate_bps: Option<u64>,
    pub(super) mime_type: Option<String>,
    pub(super) hint_extension: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
#[derive(Default)]
pub(super) struct JellyfinAuthResponse {
    pub(super) access_token: String,
    pub(super) user: JellyfinUserInfo,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinUserInfo {
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinPublicSystemInfo {
    pub(super) server_name: Option<String>,
    pub(super) version: Option<String>,
    pub(super) product_name: Option<String>,
    pub(super) id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinItemsResponse {
    pub(super) items: Vec<JellyfinItem>,
    pub(super) total_record_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinNamedId {
    pub(super) name: String,
    pub(super) id: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinItem {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(rename = "Type")]
    pub(super) item_type: String,
    pub(super) album_id: Option<String>,
    pub(super) album: Option<String>,
    pub(super) album_artist: Option<String>,
    pub(super) artists: Vec<String>,
    pub(super) artist_items: Vec<JellyfinNamedId>,
    pub(super) production_year: Option<i32>,
    pub(super) index_number: Option<i32>,
    pub(super) parent_index_number: Option<i32>,
    pub(super) run_time_ticks: Option<i64>,
    pub(super) container: Option<String>,
    pub(super) path: Option<String>,
    pub(super) size: Option<i64>,
    pub(super) child_count: Option<i64>,
    pub(super) genres: Vec<String>,
    pub(super) provider_ids: HashMap<String, String>,
    pub(super) image_tags: HashMap<String, String>,
    pub(super) album_primary_image_tag: Option<String>,
    pub(super) media_sources: Vec<JellyfinMediaSource>,
    pub(super) media_streams: Vec<JellyfinMediaStream>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinMediaSource {
    pub(super) id: Option<String>,
    pub(super) container: Option<String>,
    pub(super) size: Option<i64>,
    pub(super) bitrate: Option<i64>,
    pub(super) media_streams: Vec<JellyfinMediaStream>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinMediaStream {
    #[serde(rename = "Type")]
    pub(super) stream_type: String,
    pub(super) codec: Option<String>,
    pub(super) sample_rate: Option<i32>,
    pub(super) bit_depth: Option<i32>,
    pub(super) channels: Option<i32>,
    pub(super) bit_rate: Option<i32>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinLyricsResponse {
    pub(super) lyrics: Vec<JellyfinLyricLine>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub(super) struct JellyfinLyricLine {
    pub(super) start: Option<i64>,
    pub(super) text: Option<String>,
}

pub(super) fn build_mediabrowser_auth_header(cfg: &JellyfinConfig, token: Option<&str>) -> String {
    let client = cfg.client_name.replace('"', "");
    let device = cfg.device_name.replace('"', "");
    let device_id = cfg.device_id.replace('"', "");
    let version = cfg.client_version.replace('"', "");
    let mut header = format!(
        "MediaBrowser Client=\"{client}\", Device=\"{device}\", DeviceId=\"{device_id}\", Version=\"{version}\""
    );
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        header.push_str(&format!(", Token=\"{}\"", tok.replace('"', "")));
    }
    header
}

pub(super) fn ticks_to_ms(ticks: i64) -> u64 {
    if ticks <= 0 {
        0
    } else {
        (ticks as u64) / 10_000
    }
}

pub(super) fn jellyfin_cover_url(base_url: &str, item_id: &str, tag: Option<&str>) -> String {
    let b = base_url.trim_end_matches('/');
    match tag.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => format!("{b}/Items/{item_id}/Images/Primary?fillWidth=600&quality=90&tag={t}"),
        None => format!("{b}/Items/{item_id}/Images/Primary?fillWidth=600&quality=90"),
    }
}

pub(super) fn jellyfin_artist_item_to_summary(
    item: &JellyfinItem,
    base_url: &str,
) -> RemoteArtistSummary {
    let tag = item.image_tags.get("Primary").map(String::as_str);
    RemoteArtistSummary {
        id: item.id.clone(),
        name: item.name.clone(),
        album_count: item.child_count.and_then(|c| u32::try_from(c).ok()),
        cover_url: tag.map(|t| jellyfin_cover_url(base_url, &item.id, Some(t))),
    }
}

pub(super) fn jellyfin_playlist_item_to_summary(
    item: &JellyfinItem,
    base_url: &str,
) -> RemotePlaylistSummary {
    let tag = item.image_tags.get("Primary").map(String::as_str);
    let dur = item.run_time_ticks.filter(|&t| t > 0).map(ticks_to_ms);
    RemotePlaylistSummary {
        id: item.id.clone(),
        name: item.name.clone(),
        owner: None,
        song_count: item.child_count.and_then(|c| u32::try_from(c).ok()),
        duration_ms: dur,
        cover_url: tag.map(|t| jellyfin_cover_url(base_url, &item.id, Some(t))),
    }
}

pub(super) fn jellyfin_album_item_to_canonical(
    item: &JellyfinItem,
    base_url: &str,
) -> Result<CanonicalAlbum, ProviderError> {
    let title = if item.name.trim().is_empty() {
        item.id.clone()
    } else {
        item.name.trim().to_string()
    };
    let artist = item
        .album_artist
        .as_deref()
        .or_else(|| item.artists.first().map(String::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Artist");

    let (base_title, edition) = extract_edition_label(&title);
    let mut album = CanonicalAlbum::new(base_title, artist)?;
    if let Some(y) = item
        .production_year
        .filter(|&yr| (1000..=3000).contains(&yr))
    {
        album = album.with_release_year(y)?;
    }
    if let Some(mbid) = item
        .provider_ids
        .get("MusicBrainzAlbumGroup")
        .or_else(|| item.provider_ids.get("MusicBrainzAlbum"))
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        album = album.with_musicbrainz_id(mbid);
    }
    if let Some(tag) = item.image_tags.get("Primary") {
        album = album.with_cover_url(jellyfin_cover_url(base_url, &item.id, Some(tag)));
    }

    let mut ver = AlbumVersion::new(
        &album.id,
        ProviderKind::Jellyfin,
        &item.id,
        AudioFormat::cd_quality(),
    )?;
    if let Some(ed) = edition {
        ver = ver.with_edition_label(ed);
    }
    if let Some(cnt) = item.child_count.and_then(|c| u32::try_from(c).ok()) {
        ver.track_count = cnt;
    }
    album.add_version(ver);
    Ok(album)
}

pub(super) fn jellyfin_audio_item_to_track(
    item: &JellyfinItem,
    version_id: &str,
    base_url: &str,
) -> Result<(TrackSource, CachedJellyfinTrackMeta), ProviderError> {
    let primary_src = item.media_sources.first();
    let audio_stream = primary_src
        .and_then(|s| {
            s.media_streams
                .iter()
                .find(|ms| ms.stream_type.eq_ignore_ascii_case("Audio"))
        })
        .or_else(|| {
            item.media_streams
                .iter()
                .find(|ms| ms.stream_type.eq_ignore_ascii_case("Audio"))
        });

    let path_ext = item
        .path
        .as_deref()
        .and_then(|p| Path::new(p).extension().and_then(|e| e.to_str()));
    let codec_hint = audio_stream
        .and_then(|ms| ms.codec.as_deref())
        .or_else(|| primary_src.and_then(|s| s.container.as_deref()))
        .or(item.container.as_deref())
        .or(path_ext);

    let sr = audio_stream
        .and_then(|ms| ms.sample_rate)
        .and_then(|v| u32::try_from(v).ok());
    let bd = audio_stream
        .and_then(|ms| ms.bit_depth)
        .and_then(|v| u8::try_from(v).ok());
    let ch = audio_stream
        .and_then(|ms| ms.channels)
        .and_then(|v| u8::try_from(v).ok());

    let (format, hint_extension, mime_type) =
        infer_audio_format_and_hint(codec_hint, None, sr, bd, ch);

    let title = if item.name.trim().is_empty() {
        item.id.clone()
    } else {
        item.name.trim().to_string()
    };
    let disc = item
        .parent_index_number
        .unwrap_or(1)
        .max(1)
        .min(i32::from(u16::MAX)) as u16;
    let track_num = item
        .index_number
        .unwrap_or(1)
        .max(1)
        .min(i32::from(u16::MAX)) as u16;
    let duration_ms = item
        .run_time_ticks
        .map(ticks_to_ms)
        .filter(|&ms| ms > 0)
        .unwrap_or(180_000);

    let mut trk = TrackSource::new(
        version_id,
        ProviderKind::Jellyfin,
        &item.id,
        title,
        disc,
        track_num,
        duration_ms,
        format.clone(),
    )?;

    trk.artist_name = item
        .artists
        .first()
        .or(item.album_artist.as_ref())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    trk.album_artist = item
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| trk.artist_name.clone());
    trk.genre = item
        .genres
        .first()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    trk.release_year = item.production_year.filter(|&y| (1000..=3000).contains(&y));

    let content_length = primary_src
        .and_then(|s| s.size)
        .or(item.size)
        .and_then(|s| u64::try_from(s).ok());
    trk.file_size_bytes = content_length;

    let bitrate_bps = audio_stream
        .and_then(|ms| ms.bit_rate)
        .map(i64::from)
        .or_else(|| primary_src.and_then(|s| s.bitrate))
        .and_then(|b| u64::try_from(b).ok())
        .filter(|&b| b > 0);
    trk.bitrate_kbps = bitrate_bps.map(|b| (b / 1000) as u32);

    if let Some(tag) = item.image_tags.get("Primary") {
        trk.cover_url = Some(jellyfin_cover_url(base_url, &item.id, Some(tag)));
    } else if let (Some(aid), Some(atag)) = (&item.album_id, &item.album_primary_image_tag) {
        trk.cover_url = Some(jellyfin_cover_url(base_url, aid, Some(atag)));
    }

    let meta = CachedJellyfinTrackMeta {
        format,
        content_length,
        bitrate_bps,
        mime_type,
        hint_extension: path_ext.map(|e| e.to_ascii_lowercase()).or(hint_extension),
    };

    Ok((trk, meta))
}

pub(super) fn jellyfin_lyrics_to_text(resp: &JellyfinLyricsResponse) -> Option<String> {
    if resp.lyrics.is_empty() {
        return None;
    }
    let has_timing = resp.lyrics.iter().any(|l| l.start.is_some());
    let mut lines = Vec::with_capacity(resp.lyrics.len());
    for entry in &resp.lyrics {
        let text = entry.text.as_deref().unwrap_or("").trim();
        if has_timing {
            if let Some(ticks) = entry.start {
                lines.push(format!(
                    "{}{text}",
                    format_lrc_timestamp_ms(ticks_to_ms(ticks))
                ));
                continue;
            }
        }
        lines.push(text.to_string());
    }
    let joined = lines.join("\n");
    (!joined.trim().is_empty()).then_some(joined)
}

pub(super) fn group_jellyfin_items_into_library(
    items: &[JellyfinItem],
    base_url: &str,
) -> (
    Vec<CanonicalAlbum>,
    Vec<TrackSource>,
    HashMap<String, CachedJellyfinTrackMeta>,
) {
    let mut grouped: BTreeMap<String, Vec<&JellyfinItem>> = BTreeMap::new();
    for item in items {
        let key = item
            .album_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("id:{id}"))
            .unwrap_or_else(|| {
                let alb =
                    normalize_album_base_title(item.album.as_deref().unwrap_or("Unknown Album"));
                let art = item
                    .album_artist
                    .as_deref()
                    .or_else(|| item.artists.first().map(String::as_str))
                    .unwrap_or("Unknown Artist")
                    .to_ascii_lowercase();
                format!("name:{art}::{alb}")
            });
        grouped.entry(key).or_default().push(item);
    }

    let mut albums = Vec::with_capacity(grouped.len());
    let mut all_tracks = Vec::with_capacity(items.len());
    let mut all_metas = HashMap::with_capacity(items.len());

    for (group_key, mut group_items) in grouped {
        group_items.sort_by_key(|i| {
            (
                i.parent_index_number.unwrap_or(1),
                i.index_number.unwrap_or(1),
            )
        });
        let first = group_items[0];
        let raw_album = first
            .album
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Album");
        let raw_artist = first
            .album_artist
            .as_deref()
            .or_else(|| first.artists.first().map(String::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist");

        let (base_title, edition) = extract_edition_label(raw_album);
        let Ok(mut album) = CanonicalAlbum::new(base_title, raw_artist) else {
            continue;
        };
        if let Some(y) = first
            .production_year
            .filter(|&yr| (1000..=3000).contains(&yr))
        {
            let _ = album.release_year.insert(y);
        }
        if let Some(aid) = first.album_id.as_deref().filter(|s| !s.trim().is_empty()) {
            let tag = first.album_primary_image_tag.as_deref();
            album = album.with_cover_url(jellyfin_cover_url(base_url, aid, tag));
        }

        let ext_album_id = first
            .album_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(group_key);

        let Ok(mut first_pair) = jellyfin_audio_item_to_track(first, "tmp", base_url) else {
            continue;
        };
        let rep_format = first_pair.0.format.clone();
        let Ok(mut version) =
            AlbumVersion::new(&album.id, ProviderKind::Jellyfin, ext_album_id, rep_format)
        else {
            continue;
        };
        if let Some(ed) = edition {
            version = version.with_edition_label(ed);
        }

        let mut version_tracks = Vec::with_capacity(group_items.len());
        for item in group_items {
            if let Ok((mut trk, meta)) = jellyfin_audio_item_to_track(item, &version.id, base_url) {
                if album.cover_url.is_none() && trk.cover_url.is_some() {
                    album.cover_url = trk.cover_url.clone();
                } else if trk.cover_url.is_none() {
                    trk.cover_url = album.cover_url.clone();
                }
                all_metas.insert(trk.external_track_id.clone(), meta);
                version_tracks.push(trk);
            }
        }
        let _ = &mut first_pair;
        if !version_tracks.is_empty() {
            version.track_count = version_tracks.len() as u32;
            album.add_version(version);
            all_tracks.extend(version_tracks);
            albums.push(album);
        }
    }

    (albums, all_tracks, all_metas)
}
