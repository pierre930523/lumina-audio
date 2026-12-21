use core_types::{AlbumVersion, CanonicalAlbum, NormalizedLoudness, ProviderKind, TrackSource};
use opensubsonic::Client;
use opensubsonic::data::{
    AlbumId3, AlbumWithSongsId3, ArtistId3, Child, LyricsList, Playlist, PlaylistWithSongs,
};

use super::super::server_types::{
    RemoteArtistSummary, RemotePlaylistSummary, format_lrc_timestamp_ms,
    infer_audio_format_and_hint,
};
use crate::error::ProviderError;
use crate::media_provider::MediaPlaylist;

pub const DEFAULT_COVER_SIZE: i32 = 600;

#[derive(Debug, Clone)]
pub(super) struct CachedSubsonicTrackMeta {
    pub(super) format: core_types::AudioFormat,
    pub(super) content_length: Option<u64>,
    pub(super) bitrate_bps: Option<u64>,
    pub(super) mime_type: Option<String>,
    pub(super) hint_extension: Option<String>,
    pub(super) loudness: Option<NormalizedLoudness>,
    pub(super) replay_gain_track_db: Option<f64>,
    pub(super) replay_gain_album_db: Option<f64>,
    pub(super) replay_gain_track_peak: Option<f64>,
    pub(super) replay_gain_album_peak: Option<f64>,
}

pub(super) fn build_cover_url(
    client: &Client,
    cover_id: Option<&str>,
    size: Option<i32>,
) -> Option<String> {
    let cid = cover_id.map(str::trim).filter(|s| !s.is_empty())?;
    client
        .cover_art_url(cid, size.or(Some(DEFAULT_COVER_SIZE)))
        .ok()
        .map(|u| u.to_string())
}

pub(super) fn artist_id3_to_summary(a: &ArtistId3, client: &Client) -> RemoteArtistSummary {
    let cover_url = build_cover_url(client, a.cover_art.as_deref(), None)
        .or_else(|| a.artist_image_url.clone());
    RemoteArtistSummary {
        id: a.id.clone(),
        name: a.name.clone(),
        album_count: a.album_count.and_then(|c| u32::try_from(c).ok()),
        cover_url,
    }
}

pub(super) fn playlist_to_summary(p: &Playlist, client: &Client) -> RemotePlaylistSummary {
    RemotePlaylistSummary {
        id: p.id.clone(),
        name: p.name.clone(),
        owner: p.owner.clone(),
        song_count: p.song_count.and_then(|c| u32::try_from(c).ok()),
        duration_ms: p.duration.filter(|&d| d > 0).map(|d| (d as u64) * 1000),
        cover_url: build_cover_url(client, p.cover_art.as_deref(), None),
    }
}

pub(super) fn child_to_track_source(
    child: &Child,
    version_id: &str,
    client: Option<&Client>,
) -> Result<(TrackSource, CachedSubsonicTrackMeta), ProviderError> {
    let sr = child.sampling_rate.and_then(|v| u32::try_from(v).ok());
    let bd = child.bit_depth.and_then(|v| u8::try_from(v).ok());
    let ch = child.channel_count.and_then(|v| u8::try_from(v).ok());

    let (format, hint_extension, mime_type) = infer_audio_format_and_hint(
        child.suffix.as_deref(),
        child.content_type.as_deref(),
        sr,
        bd,
        ch,
    );

    let title = if child.title.trim().is_empty() {
        child.id.clone()
    } else {
        child.title.trim().to_string()
    };
    let disc = child
        .disc_number
        .unwrap_or(1)
        .max(1)
        .min(i32::from(u16::MAX)) as u16;
    let track_num = child.track.unwrap_or(1).max(1).min(i32::from(u16::MAX)) as u16;
    let duration_ms = child
        .duration
        .filter(|&s| s > 0)
        .map(|s| (s as u64).saturating_mul(1000))
        .unwrap_or(180_000);

    let mut trk = TrackSource::new(
        version_id,
        ProviderKind::OpenSubsonic,
        &child.id,
        title,
        disc,
        track_num,
        duration_ms,
        format.clone(),
    )?;

    trk.artist_name = child
        .display_artist
        .as_deref()
        .or(child.artist.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    trk.album_artist = child
        .display_album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| trk.artist_name.clone());
    trk.genre = child
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    trk.release_year = child.year.filter(|&y| (1000..=3000).contains(&y));
    trk.bitrate_kbps = child.bit_rate.and_then(|b| u32::try_from(b).ok());
    trk.file_size_bytes = child.size.and_then(|s| u64::try_from(s).ok());
    trk.isrc = child
        .isrc
        .as_ref()
        .and_then(|list| list.first())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(c) = client {
        trk.cover_url = build_cover_url(c, child.cover_art.as_deref(), None);
    }

    let mut loudness = None;
    if let Some(ref rg) = child.replay_gain {
        trk.replay_gain_track_db = rg.track_gain;
        trk.replay_gain_album_db = rg.album_gain;
        trk.replay_gain_track_peak = rg.track_peak;
        trk.replay_gain_album_peak = rg.album_peak;
        if let Some(tg) = rg.track_gain {
            loudness = Some(NormalizedLoudness::from_replay_gain(
                tg as f32,
                rg.track_peak.map(|p| p as f32),
            ));
        }
    }

    let bitrate_bps = child
        .bit_rate
        .filter(|&b| b > 0)
        .map(|kbps| (kbps as u64).saturating_mul(1000));

    let meta = CachedSubsonicTrackMeta {
        format,
        content_length: trk.file_size_bytes,
        bitrate_bps,
        mime_type,
        hint_extension,
        loudness,
        replay_gain_track_db: trk.replay_gain_track_db,
        replay_gain_album_db: trk.replay_gain_album_db,
        replay_gain_track_peak: trk.replay_gain_track_peak,
        replay_gain_album_peak: trk.replay_gain_album_peak,
    };

    Ok((trk, meta))
}

pub(super) fn album_id3_to_canonical(
    a: &AlbumId3,
    client: &Client,
) -> Result<CanonicalAlbum, ProviderError> {
    let title = if a.name.trim().is_empty() {
        a.id.clone()
    } else {
        a.name.trim().to_string()
    };
    let artist = a
        .display_artist
        .as_deref()
        .or(a.artist.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Artist");

    let mut album = CanonicalAlbum::new(title, artist)?;
    if let Some(year) = a.year.filter(|&y| (1000..=3000).contains(&y)) {
        album = album.with_release_year(year)?;
    }
    if let Some(mbid) = a
        .music_brainz_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        album = album.with_musicbrainz_id(mbid);
    }
    if let Some(cover) = build_cover_url(client, a.cover_art.as_deref(), None) {
        album = album.with_cover_url(cover);
    }

    let mut ver = AlbumVersion::new(
        &album.id,
        ProviderKind::OpenSubsonic,
        &a.id,
        core_types::AudioFormat::cd_quality(),
    )?;
    ver.track_count = a
        .song_count
        .and_then(|c| u32::try_from(c).ok())
        .unwrap_or(0);
    if let Some(ed) = a.version.as_deref().filter(|s| !s.trim().is_empty()) {
        ver = ver.with_edition_label(ed);
    }
    album.add_version(ver);
    Ok(album)
}

#[allow(clippy::type_complexity)]
pub(super) fn album_with_songs_to_canonical(
    a: &AlbumWithSongsId3,
    client: &Client,
) -> Result<
    (
        CanonicalAlbum,
        Vec<TrackSource>,
        Vec<(String, CachedSubsonicTrackMeta)>,
    ),
    ProviderError,
> {
    let title = if a.name.trim().is_empty() {
        a.id.clone()
    } else {
        a.name.trim().to_string()
    };
    let artist = a
        .display_artist
        .as_deref()
        .or(a.artist.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Artist");

    let mut album = CanonicalAlbum::new(title, artist)?;
    if let Some(year) = a.year.filter(|&y| (1000..=3000).contains(&y)) {
        album = album.with_release_year(year)?;
    }
    if let Some(mbid) = a
        .music_brainz_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        album = album.with_musicbrainz_id(mbid);
    }
    if let Some(cover) = build_cover_url(client, a.cover_art.as_deref(), None) {
        album = album.with_cover_url(cover);
    }

    let rep_format = a
        .song
        .first()
        .map(|s| {
            let sr = s.sampling_rate.and_then(|v| u32::try_from(v).ok());
            let bd = s.bit_depth.and_then(|v| u8::try_from(v).ok());
            let ch = s.channel_count.and_then(|v| u8::try_from(v).ok());
            infer_audio_format_and_hint(s.suffix.as_deref(), s.content_type.as_deref(), sr, bd, ch)
                .0
        })
        .unwrap_or_else(core_types::AudioFormat::cd_quality);

    let mut version = AlbumVersion::new(&album.id, ProviderKind::OpenSubsonic, &a.id, rep_format)?;
    if let Some(ed) = a.version.as_deref().filter(|s| !s.trim().is_empty()) {
        version = version.with_edition_label(ed);
    }

    let mut tracks = Vec::with_capacity(a.song.len());
    let mut metas = Vec::with_capacity(a.song.len());
    for child in &a.song {
        if child.is_dir {
            continue;
        }
        let (mut trk, meta) = child_to_track_source(child, &version.id, Some(client))?;
        if trk.cover_url.is_none() {
            trk.cover_url = album.cover_url.clone();
        }
        metas.push((trk.external_track_id.clone(), meta));
        tracks.push(trk);
    }

    version.track_count = tracks.len() as u32;
    album.add_version(version);
    Ok((album, tracks, metas))
}

pub(super) fn playlist_with_songs_to_media(
    p: &PlaylistWithSongs,
    client: &Client,
) -> Result<MediaPlaylist, ProviderError> {
    let synthetic_ver = format!("opensubsonic-pl-{}", p.id);
    let mut tracks = Vec::with_capacity(p.entry.len());
    for (idx, child) in p.entry.iter().enumerate() {
        let mut child_clone = child.clone();
        if child_clone.track.is_none() {
            child_clone.track = Some((idx + 1) as i32);
        }
        if let Ok((trk, _)) = child_to_track_source(&child_clone, &synthetic_ver, Some(client)) {
            tracks.push(trk);
        }
    }

    Ok(MediaPlaylist {
        id: p.id.clone(),
        provider_id: "opensubsonic".to_string(),
        title: p.name.clone(),
        description: p.comment.clone(),
        owner: p.owner.clone(),
        artwork_url: build_cover_url(client, p.cover_art.as_deref(), None),
        tracks,
    })
}

pub(super) fn structured_lyrics_to_text(list: &LyricsList) -> Option<String> {
    let best = list
        .structured_lyrics
        .iter()
        .find(|s| s.synced && !s.line.is_empty())
        .or_else(|| list.structured_lyrics.iter().find(|s| !s.line.is_empty()))?;

    let offset_ms = best.offset.unwrap_or(0.0);
    let mut out = Vec::with_capacity(best.line.len());
    for line in &best.line {
        let txt = line.value.trim();
        if best.synced {
            if let Some(start) = line.start {
                let adjusted = (start + offset_ms).max(0.0).round() as u64;
                out.push(format!("{}{txt}", format_lrc_timestamp_ms(adjusted)));
                continue;
            }
        }
        out.push(txt.to_string());
    }
    let joined = out.join("\n");
    (!joined.trim().is_empty()).then_some(joined)
}
