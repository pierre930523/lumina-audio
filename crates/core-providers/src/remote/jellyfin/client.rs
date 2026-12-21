use std::collections::BTreeMap;
use std::time::Instant;

use core_types::{AudioFormat, StreamKey, StreamSourceSpec, TrackSource};

use super::super::server_types::RemoteServerTestResult;
use super::models::{
    CachedJellyfinTrackMeta, JellyfinAuthResponse, JellyfinItem, JellyfinLyricsResponse,
    JellyfinPublicSystemInfo, JellyfinUserInfo, build_mediabrowser_auth_header,
    jellyfin_audio_item_to_track, jellyfin_lyrics_to_text,
};
use super::{JellyfinProvider, JellyfinSession};
use crate::error::ProviderError;
use crate::http::{HttpRequest, HttpResponse, endpoint_url};
use crate::traits::ResolvedStream;

impl JellyfinProvider {
    pub(super) async fn ensure_authenticated(&self) -> Result<JellyfinSession, ProviderError> {
        if let Some(sess) = self.session.read().await.clone() {
            return Ok(sess);
        }

        let base_url = self.config.normalized_base_url()?;
        if let Some(api_key) = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let uid = if let Some(u) = self
                .config
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                u.to_string()
            } else {
                self.fetch_user_id_with_token(&base_url, api_key).await?
            };
            let sess = JellyfinSession {
                access_token: api_key.to_string(),
                user_id: uid,
            };
            *self.session.write().await = Some(sess.clone());
            return Ok(sess);
        }

        if let Some(ref store) = self.credential_store
            && let Ok(Some(stored)) = Self::load_config_from_store(store.as_ref()).await
            && let Some(api_key) = stored.api_key.as_deref().filter(|s| !s.trim().is_empty())
            && self
                .config
                .password
                .as_deref()
                .is_none_or(|p| p.trim().is_empty())
        {
            let uid = match stored.user_id {
                Some(u) if !u.trim().is_empty() => u,
                _ => self.fetch_user_id_with_token(&base_url, api_key).await?,
            };
            let sess = JellyfinSession {
                access_token: api_key.to_string(),
                user_id: uid,
            };
            *self.session.write().await = Some(sess.clone());
            return Ok(sess);
        }

        let username = self
            .config
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ProviderError::not_authenticated("jellyfin"))?;
        let password = self
            .config
            .password
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ProviderError::not_authenticated("jellyfin"))?;

        let auth_url = endpoint_url(&base_url, "/Users/AuthenticateByName");
        let body = serde_json::json!({
            "Username": username,
            "Pw": password,
        })
        .to_string();
        let req = HttpRequest::post_json(auth_url, body).with_header(
            "Authorization",
            build_mediabrowser_auth_header(&self.config, None),
        );
        let resp = self.transport.execute(req).await?;
        Self::check_http_status(&resp, "AuthenticateByName")?;

        let parsed: JellyfinAuthResponse = serde_json::from_str(&resp.body).map_err(|e| {
            ProviderError::AuthenticationFailed(format!("Invalid Jellyfin auth response: {e}"))
        })?;
        if parsed.access_token.trim().is_empty() || parsed.user.id.trim().is_empty() {
            return Err(ProviderError::AuthenticationFailed(
                "Jellyfin login returned empty access token or user ID".to_string(),
            ));
        }

        let sess = JellyfinSession {
            access_token: parsed.access_token,
            user_id: parsed.user.id,
        };
        let _ = self.save_session_to_store(&sess).await;
        *self.session.write().await = Some(sess.clone());
        Ok(sess)
    }

    async fn fetch_user_id_with_token(
        &self,
        base_url: &str,
        token: &str,
    ) -> Result<String, ProviderError> {
        let me_req = HttpRequest::get(endpoint_url(base_url, "/Users/Me"))
            .with_header("X-Emby-Token", token)
            .with_header(
                "Authorization",
                build_mediabrowser_auth_header(&self.config, Some(token)),
            );
        let me_resp = self.transport.execute(me_req).await?;
        if me_resp.status == 200
            && let Ok(me) = serde_json::from_str::<JellyfinUserInfo>(&me_resp.body)
            && !me.id.trim().is_empty()
        {
            return Ok(me.id);
        }
        Self::check_http_status(&me_resp, "Users/Me")?;
        Err(ProviderError::AuthenticationFailed(
            "Unable to resolve Jellyfin user ID from token".to_string(),
        ))
    }

    pub(super) fn check_http_status(resp: &HttpResponse, ctx: &str) -> Result<(), ProviderError> {
        if resp.status == 401 || resp.status == 403 {
            return Err(ProviderError::AuthenticationFailed(format!(
                "Jellyfin {ctx} unauthorized (HTTP {})",
                resp.status
            )));
        }
        if resp.status == 404 {
            return Err(ProviderError::TrackNotFound(format!(
                "Jellyfin {ctx} not found (HTTP 404)"
            )));
        }
        if resp.status >= 400 {
            return Err(ProviderError::Network(format!(
                "Jellyfin {ctx} failed (HTTP {}): {}",
                resp.status, resp.body
            )));
        }
        Ok(())
    }

    pub(super) async fn authed_get(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<(JellyfinSession, String, HttpResponse), ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let base_url = self.config.normalized_base_url()?;
        let mut req = HttpRequest::get(endpoint_url(&base_url, path))
            .with_header("X-Emby-Token", &sess.access_token)
            .with_header(
                "Authorization",
                build_mediabrowser_auth_header(&self.config, Some(&sess.access_token)),
            );
        for (k, v) in query {
            req = req.with_query(*k, v);
        }
        let resp = self.transport.execute(req).await?;
        Ok((sess, base_url, resp))
    }

    pub(super) async fn cache_track_metas(&self, metas: Vec<(String, CachedJellyfinTrackMeta)>) {
        if metas.is_empty() {
            return;
        }
        let mut guard = self.cached_track_meta.write().await;
        for (k, v) in metas {
            guard.insert(k, v);
        }
    }

    pub(super) async fn store_sync_caches(
        &self,
        albums: Vec<core_types::CanonicalAlbum>,
        tracks: Vec<TrackSource>,
        metas: std::collections::HashMap<String, CachedJellyfinTrackMeta>,
    ) {
        *self.cached_albums.write().await = albums;
        *self.cached_tracks.write().await = tracks;
        *self.cached_track_meta.write().await = metas;
    }

    pub async fn test_connection(&self) -> Result<RemoteServerTestResult, ProviderError> {
        let start = Instant::now();
        let (sess, base_url, me_resp) = self.authed_get("/Users/Me", &[]).await?;
        Self::check_http_status(&me_resp, "Users/Me")?;

        let pub_req = HttpRequest::get(endpoint_url(&base_url, "/System/Info/Public"));
        let info = match self.transport.execute(pub_req).await {
            Ok(r) if r.status == 200 => {
                serde_json::from_str::<JellyfinPublicSystemInfo>(&r.body).ok()
            }
            _ => None,
        };
        let latency_ms = start.elapsed().as_millis() as u64;
        let server_name = info
            .as_ref()
            .and_then(|i| i.server_name.clone().or_else(|| i.product_name.clone()))
            .or_else(|| Some("Jellyfin".to_string()));
        let server_version = info.as_ref().and_then(|i| i.version.clone());

        Ok(RemoteServerTestResult {
            ok: true,
            server_name: server_name.clone(),
            server_version: server_version.clone(),
            api_version: None,
            open_subsonic: false,
            latency_ms,
            detail: Some(format!(
                "{} {} (user {})",
                server_name.as_deref().unwrap_or("Jellyfin"),
                server_version.as_deref().unwrap_or_default(),
                sess.user_id
            )),
        })
    }

    pub async fn get_track_by_id(&self, item_id: &str) -> Result<TrackSource, ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let (_, base_url, resp) = self
            .authed_get(&format!("/Users/{}/Items/{item_id}", sess.user_id), &[])
            .await?;
        Self::check_http_status(&resp, "get track")?;
        let item: JellyfinItem = serde_json::from_str(&resp.body)
            .map_err(|e| ProviderError::TrackNotFound(format!("Invalid track JSON: {e}")))?;
        let ver_id = item
            .album_id
            .as_deref()
            .map(|aid| format!("jellyfin-alb-{aid}"))
            .unwrap_or_else(|| "jellyfin-track".to_string());
        let (trk, meta) = jellyfin_audio_item_to_track(&item, &ver_id, &base_url)?;
        self.cached_track_meta
            .write()
            .await
            .insert(trk.external_track_id.clone(), meta);
        Ok(trk)
    }

    /// Builds a direct bit-perfect raw stream URL (`static=true`) plus auth headers.
    pub async fn build_raw_stream(
        &self,
        item_id: &str,
    ) -> Result<(String, Vec<(String, String)>), ProviderError> {
        let sess = self.ensure_authenticated().await?;
        let base_url = self.config.normalized_base_url()?;
        let url = endpoint_url(&base_url, &format!("/Audio/{item_id}/stream?static=true"));
        let headers = vec![
            ("X-Emby-Token".to_string(), sess.access_token.clone()),
            (
                "Authorization".to_string(),
                build_mediabrowser_auth_header(&self.config, Some(&sess.access_token)),
            ),
        ];
        Ok((url, headers))
    }

    pub async fn fetch_lyrics(&self, track: &TrackSource) -> Result<Option<String>, ProviderError> {
        let (_, _, resp) = self
            .authed_get(&format!("/Audio/{}/Lyrics", track.external_track_id), &[])
            .await?;
        if resp.status == 404 {
            return Ok(None);
        }
        Self::check_http_status(&resp, "get lyrics")?;
        let parsed: JellyfinLyricsResponse = match serde_json::from_str(&resp.body) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        Ok(jellyfin_lyrics_to_text(&parsed))
    }

    pub(super) async fn resolve_stream_impl(
        &self,
        track: &TrackSource,
    ) -> Result<ResolvedStream, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "Jellyfin server is offline".to_string(),
            ));
        }
        let (url, headers) = self.build_raw_stream(&track.external_track_id).await?;
        let cached = self
            .cached_track_meta
            .read()
            .await
            .get(&track.external_track_id)
            .cloned();
        let (format, hint) = match cached {
            Some(m) => (m.format, m.hint_extension),
            None => (
                track.format.clone(),
                Some(track.format.codec.default_file_extension().to_string()),
            ),
        };
        Ok(ResolvedStream::http_stream(url, format, headers, hint)
            .with_replay_gain_from_track(track))
    }

    pub(super) async fn resolve_source_spec_for_track(
        &self,
        track_id: &str,
        quality: &str,
    ) -> Result<StreamSourceSpec, ProviderError> {
        if !self.is_online().await {
            return Err(ProviderError::StreamResolutionFailed(
                "Jellyfin server is offline".to_string(),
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
                    .unwrap_or(CachedJellyfinTrackMeta {
                        format: AudioFormat::cd_quality(),
                        content_length: None,
                        bitrate_bps: None,
                        mime_type: Some("audio/flac".to_string()),
                        hint_extension: Some("flac".to_string()),
                    })
            }
        };

        let (url, hdr_vec) = self.build_raw_stream(track_id).await?;
        let headers: BTreeMap<String, String> = hdr_vec.into_iter().collect();
        let eff_quality = if quality.trim().is_empty() {
            "raw".to_string()
        } else {
            quality.trim().to_string()
        };

        Ok(StreamSourceSpec::DirectRange {
            key: StreamKey::new("jellyfin", track_id, eff_quality),
            url,
            headers,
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
            loudness: None,
            album_loudness: None,
        })
    }
}
