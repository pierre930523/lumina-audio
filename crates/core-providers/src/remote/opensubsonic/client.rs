use std::collections::BTreeMap;
use std::time::Instant;

use core_types::{
    AudioFormat, CanonicalAlbum, ProviderKind, StreamKey, StreamSourceSpec, TrackSource,
};
use opensubsonic::{
    AlbumListOptions, AlbumListType, Error as SubsonicError, Search3Options, StreamOptions,
};
use tokio::sync::mpsc::Sender;

use super::super::server_types::{
    RemotePlaylistSummary, RemoteSearchResults, RemoteServerTestResult,
};
use super::OpenSubsonicProvider;
use super::mapping::{
    CachedSubsonicTrackMeta, album_id3_to_canonical, album_with_songs_to_canonical,
    artist_id3_to_summary, build_cover_url, child_to_track_source, playlist_to_summary,
    playlist_with_songs_to_media, structured_lyrics_to_text,
};
use crate::error::ProviderError;
use crate::media_provider::MediaPlaylist;
use crate::traits::{ResolvedStream, SyncProgress, SyncResult, SyncResultSummary};

const SYNC_ALBUM_PAGE_SIZE: i32 = 500;
const MAX_SYNC_PAGES: usize = 200;

fn map_subsonic_error(err: SubsonicError, context: &str) -> ProviderError {
    match err {
        SubsonicError::Api(api_err) => match api_err.code {
            40 | 41 | 44 => ProviderError::AuthenticationFailed(format!(
                "OpenSubsonic {context} auth error ({}): {}",
                api_err.code, api_err.message
            )),
            50 => ProviderError::AuthenticationFailed(format!(
                "OpenSubsonic {context} unauthorized (50): {}",
                api_err.message
            )),
            70 => ProviderError::TrackNotFound(format!(
                "OpenSubsonic {context} item not found (70): {}",
                api_err.message
            )),
            _ => ProviderError::Network(format!(
                "OpenSubsonic {context} API error ({}): {}",
                api_err.code, api_err.message
            )),
        },
        SubsonicError::Http(e) => {
            ProviderError::Network(format!("OpenSubsonic {context} HTTP error: {e:?}"))
        }
        SubsonicError::Parse(msg) => {
            ProviderError::Network(format!("OpenSubsonic {context} parse error: {msg}"))
        }
        SubsonicError::Url(e) => {
            ProviderError::InvalidConfig(format!("OpenSubsonic {context} invalid URL: {e}"))
        }
        other => ProviderError::Other(format!("OpenSubsonic {context}: {other}")),
    }
}

impl OpenSubsonicProvider {
    pub async fn test_connection(&self) -> Result<RemoteServerTestResult, ProviderError> {
        let client = self.build_client().await?;
        let start = Instant::now();
        let info = client
            .server_info()
            .await
            .map_err(|e| map_subsonic_error(e, "ping"))?;
        let latency_ms = start.elapsed().as_millis() as u64;
        Ok(RemoteServerTestResult {
            ok: true,
            server_name: info.server_type.clone(),
            server_version: info.server_version.clone(),
            api_version: info.version.clone(),
            open_subsonic: info.open_subsonic,
            latency_ms,
            detail: Some(format!(
                "{} {}",
                info.server_type.as_deref().unwrap_or("Subsonic"),
                info.server_version.as_deref().unwrap_or_default()
            )),
        })
    }

    pub async fn search_all(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<RemoteSearchResults, ProviderError> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Ok(RemoteSearchResults::default());
        }
        let client = self.build_client().await?;
        let lim = limit.clamp(1, 200) as i32;
        let opts = Search3Options::new()
            .artist_count(lim)
            .album_count(lim)
            .song_count(lim);
        let res = client
            .search3(q, &opts)
            .await
            .map_err(|e| map_subsonic_error(e, "search3"))?;

        let artists = res
            .artist
            .iter()
            .map(|a| artist_id3_to_summary(a, &client))
            .collect();

        let mut albums = Vec::with_capacity(res.album.len());
        for a in &res.album {
            if let Ok(mapped) = album_id3_to_canonical(a, &client) {
                albums.push(mapped);
            }
        }

        let mut tracks = Vec::with_capacity(res.song.len());
        let mut meta_writes = Vec::with_capacity(res.song.len());
        for s in &res.song {
            let synthetic_ver = s
                .album_id
                .as_deref()
                .map(|aid| format!("opensubsonic-alb-{aid}"))
                .unwrap_or_else(|| "opensubsonic-search".to_string());
            if let Ok((trk, meta)) = child_to_track_source(s, &synthetic_ver, Some(&client)) {
                meta_writes.push((trk.external_track_id.clone(), meta));
                tracks.push(trk);
            }
        }
        if !meta_writes.is_empty() {
            let mut guard = self.cached_track_meta.write().await;
            for (k, v) in meta_writes {
                guard.insert(k, v);
            }
        }

        Ok(RemoteSearchResults {
            artists,
            albums,
            tracks,
        })
    }

    pub async fn list_albums(
        &self,
        list_type: AlbumListType,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        let client = self.build_client().await?;
        let opts = AlbumListOptions::new()
            .size(limit.clamp(1, 500) as i32)
            .offset(offset as i32);
        let items = client
            .get_album_list2(list_type, &opts)
            .await
            .map_err(|e| map_subsonic_error(e, "getAlbumList2"))?;
        let mut out = Vec::with_capacity(items.len());
        for a in &items {
            if let Ok(mapped) = album_id3_to_canonical(a, &client) {
                out.push(mapped);
            }
        }
        Ok(out)
    }

    pub async fn get_album_with_tracks(
        &self,
        album_id: &str,
    ) -> Result<(CanonicalAlbum, Vec<TrackSource>), ProviderError> {
        let client = self.build_client().await?;
        let album = client
            .get_album(album_id)
            .await
            .map_err(|e| map_subsonic_error(e, "getAlbum"))?;
        let (canonical, tracks, metas) = album_with_songs_to_canonical(&album, &client)?;
        if !metas.is_empty() {
            let mut guard = self.cached_track_meta.write().await;
            for (k, v) in metas {
                guard.insert(k, v);
            }
        }
        Ok((canonical, tracks))
    }

    pub async fn get_track_by_id(&self, song_id: &str) -> Result<TrackSource, ProviderError> {
        let client = self.build_client().await?;
        let song = client
            .get_song(song_id)
            .await
            .map_err(|e| map_subsonic_error(e, "getSong"))?;
        let ver_id = song
            .album_id
            .as_deref()
            .map(|aid| format!("opensubsonic-alb-{aid}"))
            .unwrap_or_else(|| "opensubsonic-song".to_string());
        let (trk, meta) = child_to_track_source(&song, &ver_id, Some(&client))?;
        self.cached_track_meta
            .write()
            .await
            .insert(trk.external_track_id.clone(), meta);
        Ok(trk)
    }

    pub async fn list_playlists(&self) -> Result<Vec<RemotePlaylistSummary>, ProviderError> {
        let client = self.build_client().await?;
        let list = client
            .get_playlists(None)
            .await
            .map_err(|e| map_subsonic_error(e, "getPlaylists"))?;
        Ok(list
            .iter()
            .map(|p| playlist_to_summary(p, &client))
            .collect())
    }

    pub async fn get_playlist_detail(
        &self,
        playlist_id: &str,
    ) -> Result<MediaPlaylist, ProviderError> {
        let client = self.build_client().await?;
        let pl = client
            .get_playlist(playlist_id)
            .await
            .map_err(|e| map_subsonic_error(e, "getPlaylist"))?;
        playlist_with_songs_to_media(&pl, &client)
    }

    pub async fn cover_art_url(
        &self,
        cover_id: &str,
        size: Option<i32>,
    ) -> Result<String, ProviderError> {
        let client = self.build_client().await?;
        build_cover_url(&client, Some(cover_id), size)
            .ok_or_else(|| ProviderError::InvalidConfig("Empty OpenSubsonic cover_id".to_string()))
    }

    pub async fn fetch_cover_art(
        &self,
        cover_id: &str,
        size: Option<i32>,
    ) -> Result<Vec<u8>, ProviderError> {
        let client = self.build_client().await?;
        let bytes = client
            .get_cover_art(cover_id, size)
            .await
            .map_err(|e| map_subsonic_error(e, "getCoverArt"))?;
        Ok(bytes.to_vec())
    }

    pub async fn build_raw_stream_url(&self, song_id: &str) -> Result<String, ProviderError> {
        let client = self.build_client().await?;
        let opts = StreamOptions::new().format("raw").max_bit_rate(0);
        let url = client
            .stream_url(song_id, &opts)
            .map_err(|e| map_subsonic_error(e, "stream_url"))?;
        Ok(url.to_string())
    }

    pub async fn fetch_lyrics(&self, track: &TrackSource) -> Result<Option<String>, ProviderError> {
        let client = self.build_client().await?;
        if let Ok(list) = client
            .get_lyrics_by_song_id(&track.external_track_id, Some(false))
            .await
            && let Some(text) = structured_lyrics_to_text(&list)
        {
            return Ok(Some(text));
        }

        if let Ok(legacy) = client
            .get_lyrics(track.artist_name.as_deref(), Some(&track.title))
            .await
            && let Some(val) = legacy.value.map(|s| s.trim().to_string())
            && !val.is_empty()
        {
            return Ok(Some(val));
        }

        Ok(None)
    }

    pub(super) async fn resolve_stream_impl(
        &self,
        track: &TrackSource,
    ) -> Result<ResolvedStream, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "OpenSubsonic server is offline".to_string(),
            ));
        }
        let url = self.build_raw_stream_url(&track.external_track_id).await?;
        let cached = self
            .cached_track_meta
            .read()
            .await
            .get(&track.external_track_id)
            .cloned();

        let (format, hint) = match cached {
            Some(ref m) => (m.format.clone(), m.hint_extension.clone()),
            None => (
                track.format.clone(),
                Some(track.format.codec.default_file_extension().to_string()),
            ),
        };

        let mut stream = ResolvedStream::http_stream(url, format, Vec::new(), hint)
            .with_replay_gain_from_track(track);
        if let Some(m) = cached {
            stream = stream.with_replay_gain(
                m.replay_gain_track_db,
                m.replay_gain_album_db,
                m.replay_gain_track_peak,
                m.replay_gain_album_peak,
            );
        }
        Ok(stream)
    }

    pub(super) async fn resolve_source_spec_for_track(
        &self,
        track_id: &str,
        quality: &str,
    ) -> Result<StreamSourceSpec, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "OpenSubsonic server is offline".to_string(),
            ));
        }
        let cached = self.cached_track_meta.read().await.get(track_id).cloned();
        let meta = match cached {
            Some(m) => m,
            None => {
                let _ = self.get_track_by_id(track_id).await;
                self.cached_track_meta
                    .read()
                    .await
                    .get(track_id)
                    .cloned()
                    .unwrap_or(CachedSubsonicTrackMeta {
                        format: AudioFormat::cd_quality(),
                        content_length: None,
                        bitrate_bps: None,
                        mime_type: Some("audio/flac".to_string()),
                        hint_extension: Some("flac".to_string()),
                        loudness: None,
                        replay_gain_track_db: None,
                        replay_gain_album_db: None,
                        replay_gain_track_peak: None,
                        replay_gain_album_peak: None,
                    })
            }
        };

        let stream_url = self.build_raw_stream_url(track_id).await?;
        let eff_quality = if quality.trim().is_empty() {
            "raw".to_string()
        } else {
            quality.trim().to_string()
        };

        Ok(StreamSourceSpec::DirectRange {
            key: StreamKey::new("opensubsonic", track_id, eff_quality),
            url: stream_url,
            headers: BTreeMap::new(),
            content_length: meta.content_length,
            bitrate_bps: meta.bitrate_bps,
            mime_type: meta.mime_type,
            hint_extension: meta
                .hint_extension
                .or_else(|| Some(meta.format.codec.default_file_extension().to_string())),
            expire_at: None,
            init_range_end: None,
            index_range_start: None,
            index_range_end: None,
            loudness: meta.loudness,
            album_loudness: None,
        })
    }

    pub(super) async fn sync_library_impl(
        &self,
        progress_tx: Option<Sender<SyncProgress>>,
    ) -> Result<SyncResult, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "OpenSubsonic server is offline".to_string(),
            ));
        }
        let client = self.build_client().await?;
        let start = Instant::now();
        if let Some(ref tx) = progress_tx {
            let _ = tx
                .send(SyncProgress::Started {
                    provider: ProviderKind::OpenSubsonic,
                    total_files: None,
                })
                .await;
        }

        let mut album_ids = Vec::new();
        for page in 0..MAX_SYNC_PAGES {
            let offset = (page as i32) * SYNC_ALBUM_PAGE_SIZE;
            let opts = AlbumListOptions::new()
                .size(SYNC_ALBUM_PAGE_SIZE)
                .offset(offset);
            let batch = client
                .get_album_list2(AlbumListType::AlphabeticalByName, &opts)
                .await
                .map_err(|e| map_subsonic_error(e, "getAlbumList2"))?;
            let count = batch.len();
            album_ids.extend(batch.into_iter().map(|a| a.id));
            if count < SYNC_ALBUM_PAGE_SIZE as usize {
                break;
            }
        }

        let mut albums = Vec::with_capacity(album_ids.len());
        let mut all_tracks = Vec::new();
        let mut all_metas: Vec<(String, CachedSubsonicTrackMeta)> = Vec::new();
        let mut errors = Vec::new();
        let total = Some(album_ids.len());

        for (idx, aid) in album_ids.iter().enumerate() {
            match client.get_album(aid).await {
                Ok(detail) => match album_with_songs_to_canonical(&detail, &client) {
                    Ok((album, tracks, metas)) => {
                        if let Some(ref tx) = progress_tx {
                            let _ = tx
                                .send(SyncProgress::AlbumDiscovered {
                                    title: album.title.clone(),
                                    artist: album.artist_name.clone(),
                                })
                                .await;
                            let _ = tx
                                .send(SyncProgress::FileScanned {
                                    path: format!("opensubsonic://album/{aid}"),
                                    current: idx + 1,
                                    total,
                                })
                                .await;
                        }
                        albums.push(album);
                        all_tracks.extend(tracks);
                        all_metas.extend(metas);
                    }
                    Err(e) => errors.push(crate::traits::ScanErrorItem {
                        path: aid.clone(),
                        error: e.to_string(),
                    }),
                },
                Err(e) => errors.push(crate::traits::ScanErrorItem {
                    path: aid.clone(),
                    error: map_subsonic_error(e, "getAlbum").to_string(),
                }),
            }
        }

        *self.cached_albums.write().await = albums.clone();
        *self.cached_tracks.write().await = all_tracks.clone();
        if !all_metas.is_empty() {
            let mut guard = self.cached_track_meta.write().await;
            for (k, v) in all_metas {
                guard.insert(k, v);
            }
        }

        let tracks_count = all_tracks.len();
        let errors_count = errors.len();
        let duration_ms = start.elapsed().as_millis() as u64;
        if let Some(ref tx) = progress_tx {
            let _ = tx
                .send(SyncProgress::Completed {
                    summary: SyncResultSummary {
                        provider: ProviderKind::OpenSubsonic,
                        albums_count: albums.len(),
                        tracks_count,
                        errors_count,
                        duration_ms,
                    },
                })
                .await;
        }

        Ok(SyncResult {
            albums,
            tracks: all_tracks,
            scanned_files_count: tracks_count,
            successful_tracks_count: tracks_count,
            failed_files_count: errors_count,
            errors,
        })
    }
}
