use std::time::Instant;

use core_types::{CanonicalAlbum, ProviderKind, TrackSource};
use tokio::sync::mpsc::Sender;

use super::super::server_types::{RemotePlaylistSummary, RemoteSearchResults};
use super::JellyfinProvider;
use super::models::{
    JellyfinItem, JellyfinItemsResponse, group_jellyfin_items_into_library,
    jellyfin_album_item_to_canonical, jellyfin_artist_item_to_summary,
    jellyfin_audio_item_to_track, jellyfin_cover_url, jellyfin_playlist_item_to_summary,
};
use crate::error::ProviderError;
use crate::media_provider::MediaPlaylist;
use crate::traits::{SyncProgress, SyncResult, SyncResultSummary};

const AUDIO_FIELDS: &str = "MediaSources,MediaStreams,Path,Genres,ProductionYear,ProviderIds";
const SYNC_PAGE_SIZE: usize = 500;
const MAX_SYNC_PAGES: usize = 200;

impl JellyfinProvider {
    pub async fn search_all(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<RemoteSearchResults, ProviderError> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Ok(RemoteSearchResults::default());
        }
        let sess = self.ensure_authenticated().await?;
        let lim = limit.clamp(1, 200).to_string();
        let (_, base_url, resp) = self
            .authed_get(
                &format!("/Users/{}/Items", sess.user_id),
                &[
                    ("SearchTerm", q.to_string()),
                    ("Recursive", "true".to_string()),
                    (
                        "IncludeItemTypes",
                        "MusicArtist,MusicAlbum,Audio".to_string(),
                    ),
                    ("Fields", AUDIO_FIELDS.to_string()),
                    ("Limit", lim),
                ],
            )
            .await?;
        Self::check_http_status(&resp, "Items search")?;

        let parsed: JellyfinItemsResponse = serde_json::from_str(&resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid Jellyfin search JSON: {e}")))?;

        let mut artists = Vec::new();
        let mut albums = Vec::new();
        let mut tracks = Vec::new();
        let mut metas = Vec::new();

        for item in &parsed.items {
            match item.item_type.as_str() {
                "MusicArtist" => artists.push(jellyfin_artist_item_to_summary(item, &base_url)),
                "MusicAlbum" => {
                    if let Ok(a) = jellyfin_album_item_to_canonical(item, &base_url) {
                        albums.push(a);
                    }
                }
                "Audio" => {
                    let ver_id = item
                        .album_id
                        .as_deref()
                        .map(|aid| format!("jellyfin-alb-{aid}"))
                        .unwrap_or_else(|| "jellyfin-search".to_string());
                    if let Ok((trk, meta)) = jellyfin_audio_item_to_track(item, &ver_id, &base_url)
                    {
                        metas.push((trk.external_track_id.clone(), meta));
                        tracks.push(trk);
                    }
                }
                _ => {}
            }
        }
        self.cache_track_metas(metas).await;

        Ok(RemoteSearchResults {
            artists,
            albums,
            tracks,
        })
    }

    pub async fn list_albums(
        &self,
        limit: usize,
        start_index: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let (_, base_url, resp) = self
            .authed_get(
                &format!("/Users/{}/Items", sess.user_id),
                &[
                    ("IncludeItemTypes", "MusicAlbum".to_string()),
                    ("Recursive", "true".to_string()),
                    ("SortBy", "SortName".to_string()),
                    ("SortOrder", "Ascending".to_string()),
                    ("Fields", "Genres,ProductionYear,ProviderIds".to_string()),
                    ("StartIndex", start_index.to_string()),
                    ("Limit", limit.clamp(1, 500).to_string()),
                ],
            )
            .await?;
        Self::check_http_status(&resp, "list albums")?;
        let parsed: JellyfinItemsResponse = serde_json::from_str(&resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid Jellyfin albums JSON: {e}")))?;

        Ok(parsed
            .items
            .iter()
            .filter_map(|item| jellyfin_album_item_to_canonical(item, &base_url).ok())
            .collect())
    }

    pub async fn get_album_with_tracks(
        &self,
        album_id: &str,
    ) -> Result<(CanonicalAlbum, Vec<TrackSource>), ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let (_, base_url, album_resp) = self
            .authed_get(&format!("/Users/{}/Items/{album_id}", sess.user_id), &[])
            .await?;
        Self::check_http_status(&album_resp, "get album")?;
        let album_item: JellyfinItem = serde_json::from_str(&album_resp.body)
            .map_err(|e| ProviderError::AlbumNotFound(format!("Invalid album JSON: {e}")))?;
        let mut canonical = jellyfin_album_item_to_canonical(&album_item, &base_url)?;

        let (_, _, tracks_resp) = self
            .authed_get(
                &format!("/Users/{}/Items", sess.user_id),
                &[
                    ("ParentId", album_id.to_string()),
                    ("IncludeItemTypes", "Audio".to_string()),
                    (
                        "SortBy",
                        "ParentIndexNumber,IndexNumber,SortName".to_string(),
                    ),
                    ("Fields", AUDIO_FIELDS.to_string()),
                ],
            )
            .await?;
        Self::check_http_status(&tracks_resp, "get album tracks")?;
        let parsed: JellyfinItemsResponse = serde_json::from_str(&tracks_resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid album tracks JSON: {e}")))?;

        let ver_id = canonical
            .versions
            .first()
            .map(|v| v.id.clone())
            .unwrap_or_else(|| format!("jellyfin-alb-{album_id}"));
        let mut tracks = Vec::with_capacity(parsed.items.len());
        let mut metas = Vec::with_capacity(parsed.items.len());
        for item in &parsed.items {
            if let Ok((mut trk, meta)) = jellyfin_audio_item_to_track(item, &ver_id, &base_url) {
                if trk.cover_url.is_none() {
                    trk.cover_url = canonical.cover_url.clone();
                }
                metas.push((trk.external_track_id.clone(), meta));
                tracks.push(trk);
            }
        }
        if let (Some(ver), Some(first)) = (canonical.versions.first_mut(), tracks.first()) {
            ver.format = first.format.clone();
            ver.track_count = tracks.len() as u32;
        }
        self.cache_track_metas(metas).await;
        Ok((canonical, tracks))
    }

    pub async fn list_playlists(&self) -> Result<Vec<RemotePlaylistSummary>, ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let (_, base_url, resp) = self
            .authed_get(
                &format!("/Users/{}/Items", sess.user_id),
                &[
                    ("IncludeItemTypes", "Playlist".to_string()),
                    ("Recursive", "true".to_string()),
                    ("SortBy", "SortName".to_string()),
                ],
            )
            .await?;
        Self::check_http_status(&resp, "list playlists")?;
        let parsed: JellyfinItemsResponse = serde_json::from_str(&resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid playlists JSON: {e}")))?;
        Ok(parsed
            .items
            .iter()
            .map(|item| jellyfin_playlist_item_to_summary(item, &base_url))
            .collect())
    }

    pub async fn get_playlist_detail(
        &self,
        playlist_id: &str,
    ) -> Result<MediaPlaylist, ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let (_, base_url, pl_resp) = self
            .authed_get(&format!("/Users/{}/Items/{playlist_id}", sess.user_id), &[])
            .await?;
        Self::check_http_status(&pl_resp, "get playlist")?;
        let pl_item: JellyfinItem = serde_json::from_str(&pl_resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid playlist JSON: {e}")))?;

        let (_, _, items_resp) = self
            .authed_get(
                &format!("/Playlists/{playlist_id}/Items"),
                &[
                    ("UserId", sess.user_id),
                    ("Fields", AUDIO_FIELDS.to_string()),
                ],
            )
            .await?;
        Self::check_http_status(&items_resp, "get playlist items")?;
        let parsed: JellyfinItemsResponse = serde_json::from_str(&items_resp.body)
            .map_err(|e| ProviderError::Network(format!("Invalid playlist items JSON: {e}")))?;

        let ver_id = format!("jellyfin-pl-{playlist_id}");
        let mut tracks = Vec::with_capacity(parsed.items.len());
        for (idx, item) in parsed.items.iter().enumerate() {
            let mut cloned = item.clone();
            if cloned.index_number.is_none() {
                cloned.index_number = Some((idx + 1) as i32);
            }
            if let Ok((trk, _)) = jellyfin_audio_item_to_track(&cloned, &ver_id, &base_url) {
                tracks.push(trk);
            }
        }

        let artwork_url = pl_item
            .image_tags
            .get("Primary")
            .map(|tag| jellyfin_cover_url(&base_url, &pl_item.id, Some(tag)));

        Ok(MediaPlaylist {
            id: pl_item.id,
            provider_id: "jellyfin".to_string(),
            title: pl_item.name,
            description: None,
            owner: None,
            artwork_url,
            tracks,
        })
    }

    pub(super) async fn sync_library_impl(
        &self,
        progress_tx: Option<Sender<SyncProgress>>,
    ) -> Result<SyncResult, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "Jellyfin server is offline".to_string(),
            ));
        }
        let start = Instant::now();
        let sess = self.ensure_authenticated().await?;
        let base_url = self.config.normalized_base_url()?;
        if let Some(ref tx) = progress_tx {
            let _ = tx
                .send(SyncProgress::Started {
                    provider: ProviderKind::Jellyfin,
                    total_files: None,
                })
                .await;
        }

        let mut all_items = Vec::new();
        for page in 0..MAX_SYNC_PAGES {
            let start_index = page * SYNC_PAGE_SIZE;
            let (_, _, resp) = self
                .authed_get(
                    &format!("/Users/{}/Items", sess.user_id),
                    &[
                        ("IncludeItemTypes", "Audio".to_string()),
                        ("Recursive", "true".to_string()),
                        ("Fields", AUDIO_FIELDS.to_string()),
                        ("StartIndex", start_index.to_string()),
                        ("Limit", SYNC_PAGE_SIZE.to_string()),
                    ],
                )
                .await?;
            Self::check_http_status(&resp, "sync audio items")?;
            let parsed: JellyfinItemsResponse = serde_json::from_str(&resp.body)
                .map_err(|e| ProviderError::Network(format!("Invalid Jellyfin sync JSON: {e}")))?;
            let count = parsed.items.len();
            all_items.extend(parsed.items);
            if count < SYNC_PAGE_SIZE {
                break;
            }
        }

        let (albums, tracks, metas) = group_jellyfin_items_into_library(&all_items, &base_url);
        let tracks_count = tracks.len();
        self.store_sync_caches(albums.clone(), tracks.clone(), metas)
            .await;

        let duration_ms = start.elapsed().as_millis() as u64;
        if let Some(ref tx) = progress_tx {
            let _ = tx
                .send(SyncProgress::Completed {
                    summary: SyncResultSummary {
                        provider: ProviderKind::Jellyfin,
                        albums_count: albums.len(),
                        tracks_count,
                        errors_count: 0,
                        duration_ms,
                    },
                })
                .await;
        }

        Ok(SyncResult {
            albums,
            tracks,
            scanned_files_count: tracks_count,
            successful_tracks_count: tracks_count,
            failed_files_count: 0,
            errors: Vec::new(),
        })
    }
}
