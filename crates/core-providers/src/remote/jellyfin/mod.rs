pub mod browse;
pub mod client;
pub mod models;

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use core_db::credential::CredentialStore;
use core_types::{CanonicalAlbum, ProviderKind, StreamKey, StreamSourceSpec, TrackSource};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, mpsc::Sender};
use tokio_util::sync::CancellationToken;

use self::models::CachedJellyfinTrackMeta;
use super::server_types::normalize_server_base_url;
use crate::error::ProviderError;
use crate::http::{HttpTransport, ReqwestHttpTransport};
use crate::media_provider::{MediaPlaylist, MediaProvider, ProviderHealth};
use crate::traits::{
    MusicProvider, ProviderCapabilities, ResolvedStream, StreamResolver, SyncProgress, SyncResult,
};

pub const JELLYFIN_CREDENTIAL_SERVICE: &str = "com.lumina.audio.jellyfin";
pub const JELLYFIN_CREDENTIAL_KEY: &str = "default";

fn default_device_id() -> String {
    "lumina-audio-desktop".to_string()
}

fn default_device_name() -> String {
    "Lumina Audio".to_string()
}

fn default_client_name() -> String {
    "LuminaAudio".to_string()
}

fn default_client_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JellyfinConfig {
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default = "default_device_id")]
    pub device_id: String,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default = "default_client_name")]
    pub client_name: String,
    #[serde(default = "default_client_version")]
    pub client_version: String,
}

impl std::fmt::Debug for JellyfinConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinConfig")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("user_id", &self.user_id)
            .field("device_id", &self.device_id)
            .finish()
    }
}

impl JellyfinConfig {
    pub fn with_credentials(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            username: Some(username.into()),
            password: Some(password.into()),
            api_key: None,
            user_id: None,
            device_id: default_device_id(),
            device_name: default_device_name(),
            client_name: default_client_name(),
            client_version: default_client_version(),
        }
    }

    pub fn with_api_key(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        user_id: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            username: None,
            password: None,
            api_key: Some(api_key.into()),
            user_id,
            device_id: default_device_id(),
            device_name: default_device_name(),
            client_name: default_client_name(),
            client_version: default_client_version(),
        }
    }

    pub fn normalized_base_url(&self) -> Result<String, ProviderError> {
        normalize_server_base_url(&self.base_url)
    }

    pub fn validate(&self, allow_stored_secret: bool) -> Result<(), ProviderError> {
        self.normalized_base_url()?;
        let has_key = self
            .api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_key {
            return Ok(());
        }
        let has_user = self
            .username
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_pass = self
            .password
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if has_user && (has_pass || allow_stored_secret) {
            return Ok(());
        }
        if allow_stored_secret {
            return Ok(());
        }
        Err(ProviderError::InvalidConfig(
            "Jellyfin requires either an API key or username + password".to_string(),
        ))
    }
}

#[derive(Clone)]
pub(super) struct JellyfinSession {
    pub(super) access_token: String,
    pub(super) user_id: String,
}

impl std::fmt::Debug for JellyfinSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JellyfinSession")
            .field("access_token", &"<redacted>")
            .field("user_id", &self.user_id)
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct StoredJellyfinSecret {
    base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_id: Option<String>,
    #[serde(default = "default_device_id")]
    device_id: String,
}

pub struct JellyfinProvider {
    pub(super) config: JellyfinConfig,
    pub(super) transport: Arc<dyn HttpTransport>,
    pub(super) credential_store: Option<Arc<dyn CredentialStore>>,
    pub(super) session: Arc<RwLock<Option<JellyfinSession>>>,
    pub(super) cached_albums: Arc<RwLock<Vec<CanonicalAlbum>>>,
    pub(super) cached_tracks: Arc<RwLock<Vec<TrackSource>>>,
    cached_track_meta: Arc<RwLock<HashMap<String, CachedJellyfinTrackMeta>>>,
    pub(super) online: Arc<RwLock<bool>>,
}

impl JellyfinProvider {
    pub fn new(config: JellyfinConfig, credential_store: Option<Arc<dyn CredentialStore>>) -> Self {
        Self::with_transport(
            config,
            Arc::new(ReqwestHttpTransport::new()),
            credential_store,
        )
    }

    pub fn with_transport(
        config: JellyfinConfig,
        transport: Arc<dyn HttpTransport>,
        credential_store: Option<Arc<dyn CredentialStore>>,
    ) -> Self {
        let initial_session = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|tok| {
                config
                    .user_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|uid| JellyfinSession {
                        access_token: tok.to_string(),
                        user_id: uid.to_string(),
                    })
            });

        Self {
            config,
            transport,
            credential_store,
            session: Arc::new(RwLock::new(initial_session)),
            cached_albums: Arc::new(RwLock::new(Vec::new())),
            cached_tracks: Arc::new(RwLock::new(Vec::new())),
            cached_track_meta: Arc::new(RwLock::new(HashMap::new())),
            online: Arc::new(RwLock::new(true)),
        }
    }

    pub fn config(&self) -> &JellyfinConfig {
        &self.config
    }

    pub async fn set_online(&self, online: bool) {
        *self.online.write().await = online;
    }

    pub async fn is_online(&self) -> bool {
        *self.online.read().await
    }

    pub(super) async fn save_session_to_store(
        &self,
        sess: &JellyfinSession,
    ) -> Result<(), ProviderError> {
        let Some(ref store) = self.credential_store else {
            return Ok(());
        };
        let payload = StoredJellyfinSecret {
            base_url: self.config.normalized_base_url()?,
            username: self.config.username.clone(),
            api_key: Some(sess.access_token.clone()),
            user_id: Some(sess.user_id.clone()),
            device_id: self.config.device_id.clone(),
        };
        let encoded = serde_json::to_string(&payload).map_err(|e| {
            ProviderError::Other(format!("Failed to serialize Jellyfin secret: {e}"))
        })?;
        store
            .set_secret(
                JELLYFIN_CREDENTIAL_SERVICE,
                JELLYFIN_CREDENTIAL_KEY,
                &encoded,
            )
            .await?;
        Ok(())
    }

    pub async fn save_credentials(&self) -> Result<(), ProviderError> {
        let Some(ref store) = self.credential_store else {
            return Ok(());
        };
        let sess_guard = self.session.read().await.clone();
        let token = sess_guard
            .as_ref()
            .map(|s| s.access_token.clone())
            .or_else(|| {
                self.config
                    .api_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let user_id = sess_guard
            .as_ref()
            .map(|s| s.user_id.clone())
            .or_else(|| self.config.user_id.clone());

        let payload = StoredJellyfinSecret {
            base_url: self.config.normalized_base_url()?,
            username: self.config.username.clone(),
            api_key: token,
            user_id,
            device_id: self.config.device_id.clone(),
        };
        let encoded = serde_json::to_string(&payload).map_err(|e| {
            ProviderError::Other(format!("Failed to serialize Jellyfin secret: {e}"))
        })?;
        store
            .set_secret(
                JELLYFIN_CREDENTIAL_SERVICE,
                JELLYFIN_CREDENTIAL_KEY,
                &encoded,
            )
            .await?;
        Ok(())
    }

    pub async fn delete_credentials(&self) -> Result<(), ProviderError> {
        if let Some(ref store) = self.credential_store {
            store
                .delete_secret(JELLYFIN_CREDENTIAL_SERVICE, JELLYFIN_CREDENTIAL_KEY)
                .await?;
        }
        *self.session.write().await = None;
        Ok(())
    }

    pub async fn load_config_from_store(
        store: &dyn CredentialStore,
    ) -> Result<Option<JellyfinConfig>, ProviderError> {
        let Some(raw) = store
            .get_secret(JELLYFIN_CREDENTIAL_SERVICE, JELLYFIN_CREDENTIAL_KEY)
            .await?
        else {
            return Ok(None);
        };
        let stored: StoredJellyfinSecret = serde_json::from_str(&raw).map_err(|e| {
            ProviderError::InvalidConfig(format!("Corrupted Jellyfin credentials: {e}"))
        })?;
        Ok(Some(JellyfinConfig {
            base_url: stored.base_url,
            username: stored.username,
            password: None,
            api_key: stored.api_key,
            user_id: stored.user_id,
            device_id: stored.device_id,
            device_name: default_device_name(),
            client_name: default_client_name(),
            client_version: default_client_version(),
        }))
    }
}

#[async_trait]
impl MusicProvider for JellyfinProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Jellyfin
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::jellyfin()
    }

    async fn is_authenticated(&self) -> bool {
        if self.session.read().await.is_some() {
            return true;
        }
        if self
            .config
            .api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
        if let Some(ref store) = self.credential_store
            && let Ok(Some(cfg)) = Self::load_config_from_store(store.as_ref()).await
        {
            return cfg.api_key.as_deref().is_some_and(|s| !s.trim().is_empty());
        }
        false
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        Ok(self.search_all(query, limit).await?.albums)
    }

    async fn resolve_stream(&self, track: &TrackSource) -> Result<ResolvedStream, ProviderError> {
        self.resolve_stream_impl(track).await
    }

    async fn sync_library(&self) -> Result<SyncResult, ProviderError> {
        self.sync_library_with_progress(None).await
    }

    async fn sync_library_with_progress(
        &self,
        progress_tx: Option<Sender<SyncProgress>>,
    ) -> Result<SyncResult, ProviderError> {
        self.sync_library_impl(progress_tx).await
    }

    async fn get_album(&self, external_album_id: &str) -> Result<CanonicalAlbum, ProviderError> {
        Ok(self.get_album_with_tracks(external_album_id).await?.0)
    }

    async fn get_track(&self, external_track_id: &str) -> Result<TrackSource, ProviderError> {
        self.get_track_by_id(external_track_id).await
    }

    async fn get_lyrics(&self, track: &TrackSource) -> Result<Option<String>, ProviderError> {
        self.fetch_lyrics(track).await
    }
}

#[async_trait]
impl StreamResolver for JellyfinProvider {
    fn provider_id(&self) -> &'static str {
        "jellyfin"
    }

    fn capabilities(&self) -> core_types::StreamProviderCapabilities {
        core_types::StreamProviderCapabilities::jellyfin()
    }

    async fn resolve_source(&self, key: &StreamKey) -> Result<StreamSourceSpec, ProviderError> {
        crate::traits::validate_stream_key("jellyfin", key)?;
        self.resolve_source_spec_for_track(&key.track_id, &key.quality_key)
            .await
    }
}

#[async_trait]
impl MediaProvider for JellyfinProvider {
    fn provider_id(&self) -> &'static str {
        "jellyfin"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        MusicProvider::search(self, query, limit).await
    }

    async fn get_track(&self, track_id: &str) -> Result<TrackSource, ProviderError> {
        self.get_track_by_id(track_id).await
    }

    async fn get_playlist(&self, playlist_id: &str) -> Result<MediaPlaylist, ProviderError> {
        self.get_playlist_detail(playlist_id).await
    }

    async fn resolve_stream(
        &self,
        track_id: &str,
        quality: &str,
        cancel_token: CancellationToken,
    ) -> Result<StreamSourceSpec, ProviderError> {
        if cancel_token.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        tokio::select! {
            biased;
            _ = cancel_token.cancelled() => Err(ProviderError::Cancelled),
            res = self.resolve_source_spec_for_track(track_id, quality) => res,
        }
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        match self.test_connection().await {
            Ok(res) => Ok(ProviderHealth {
                provider_id: "jellyfin".to_string(),
                healthy: res.ok,
                authenticated: res.ok,
                latency_ms: res.latency_ms,
                detail: res.detail,
            }),
            Err(e) => Ok(ProviderHealth {
                provider_id: "jellyfin".to_string(),
                healthy: false,
                authenticated: false,
                latency_ms: 0,
                detail: Some(e.to_string()),
            }),
        }
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        *self.session.write().await = None;
        Ok(())
    }
}
