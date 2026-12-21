pub mod client;
pub mod mapping;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use core_db::credential::CredentialStore;
use core_types::{CanonicalAlbum, ProviderKind, StreamKey, StreamSourceSpec, TrackSource};
use opensubsonic::{Auth, Client};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, mpsc::Sender};
use tokio_util::sync::CancellationToken;

use self::mapping::CachedSubsonicTrackMeta;
use super::server_types::normalize_server_base_url;
use crate::error::ProviderError;
use crate::media_provider::{MediaPlaylist, MediaProvider, ProviderHealth};
use crate::traits::{
    MusicProvider, ProviderCapabilities, ResolvedStream, StreamResolver, SyncProgress, SyncResult,
};

pub const OPENSUBSONIC_CREDENTIAL_SERVICE: &str = "com.lumina.audio.opensubsonic";
pub const OPENSUBSONIC_CREDENTIAL_KEY: &str = "default";

fn default_client_name() -> String {
    "LuminaAudio".to_string()
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenSubsonicConfig {
    pub base_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default)]
    pub legacy_plain_auth: bool,
    #[serde(default = "default_client_name")]
    pub client_name: String,
    #[serde(default)]
    pub allow_invalid_certs: bool,
}

impl std::fmt::Debug for OpenSubsonicConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenSubsonicConfig")
            .field("base_url", &self.base_url)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("legacy_plain_auth", &self.legacy_plain_auth)
            .field("client_name", &self.client_name)
            .field("allow_invalid_certs", &self.allow_invalid_certs)
            .finish()
    }
}

impl OpenSubsonicConfig {
    pub fn with_password(
        base_url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            username: username.into(),
            password: Some(password.into()),
            api_key: None,
            legacy_plain_auth: false,
            client_name: default_client_name(),
            allow_invalid_certs: false,
        }
    }

    pub fn with_api_key(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            username: String::new(),
            password: None,
            api_key: Some(api_key.into()),
            legacy_plain_auth: false,
            client_name: default_client_name(),
            allow_invalid_certs: false,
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
        if self.username.trim().is_empty() {
            return Err(ProviderError::InvalidConfig(
                "OpenSubsonic requires either an API key or username + password".to_string(),
            ));
        }
        let has_pass = self
            .password
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_pass && !allow_stored_secret {
            return Err(ProviderError::InvalidConfig(
                "OpenSubsonic password cannot be empty".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct StoredOpenSubsonicSecret {
    base_url: String,
    username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
    #[serde(default)]
    legacy_plain_auth: bool,
    #[serde(default)]
    allow_invalid_certs: bool,
}

pub struct OpenSubsonicProvider {
    pub(super) config: OpenSubsonicConfig,
    pub(super) credential_store: Option<Arc<dyn CredentialStore>>,
    pub(super) cached_albums: Arc<RwLock<Vec<CanonicalAlbum>>>,
    pub(super) cached_tracks: Arc<RwLock<Vec<TrackSource>>>,
    cached_track_meta: Arc<RwLock<HashMap<String, CachedSubsonicTrackMeta>>>,
    pub(super) online: Arc<RwLock<bool>>,
}

impl OpenSubsonicProvider {
    pub fn new(
        config: OpenSubsonicConfig,
        credential_store: Option<Arc<dyn CredentialStore>>,
    ) -> Self {
        Self {
            config,
            credential_store,
            cached_albums: Arc::new(RwLock::new(Vec::new())),
            cached_tracks: Arc::new(RwLock::new(Vec::new())),
            cached_track_meta: Arc::new(RwLock::new(HashMap::new())),
            online: Arc::new(RwLock::new(true)),
        }
    }

    pub fn config(&self) -> &OpenSubsonicConfig {
        &self.config
    }

    pub async fn set_online(&self, online: bool) {
        *self.online.write().await = online;
    }

    pub async fn is_online(&self) -> bool {
        *self.online.read().await
    }

    pub async fn save_credentials(&self) -> Result<(), ProviderError> {
        let Some(ref store) = self.credential_store else {
            return Ok(());
        };
        let normalized_url = self.config.normalized_base_url()?;
        let payload = StoredOpenSubsonicSecret {
            base_url: normalized_url,
            username: self.config.username.trim().to_string(),
            password: self
                .config
                .password
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            api_key: self
                .config
                .api_key
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            legacy_plain_auth: self.config.legacy_plain_auth,
            allow_invalid_certs: self.config.allow_invalid_certs,
        };
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| ProviderError::Other(format!("Failed to serialize secret: {e}")))?;
        store
            .set_secret(
                OPENSUBSONIC_CREDENTIAL_SERVICE,
                OPENSUBSONIC_CREDENTIAL_KEY,
                &encoded,
            )
            .await?;
        Ok(())
    }

    pub async fn delete_credentials(&self) -> Result<(), ProviderError> {
        if let Some(ref store) = self.credential_store {
            store
                .delete_secret(OPENSUBSONIC_CREDENTIAL_SERVICE, OPENSUBSONIC_CREDENTIAL_KEY)
                .await?;
        }
        Ok(())
    }

    pub async fn load_config_from_store(
        store: &dyn CredentialStore,
    ) -> Result<Option<OpenSubsonicConfig>, ProviderError> {
        let Some(raw) = store
            .get_secret(OPENSUBSONIC_CREDENTIAL_SERVICE, OPENSUBSONIC_CREDENTIAL_KEY)
            .await?
        else {
            return Ok(None);
        };
        let stored: StoredOpenSubsonicSecret = serde_json::from_str(&raw).map_err(|e| {
            ProviderError::InvalidConfig(format!("Corrupted OpenSubsonic credentials: {e}"))
        })?;
        Ok(Some(OpenSubsonicConfig {
            base_url: stored.base_url,
            username: stored.username,
            password: stored.password,
            api_key: stored.api_key,
            legacy_plain_auth: stored.legacy_plain_auth,
            client_name: default_client_name(),
            allow_invalid_certs: stored.allow_invalid_certs,
        }))
    }

    async fn resolve_auth(&self) -> Result<Auth, ProviderError> {
        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(Auth::api_key(key));
        }

        if !self.config.username.trim().is_empty()
            && let Some(pass) = self.config.password.as_deref().filter(|s| !s.is_empty())
        {
            return Ok(if self.config.legacy_plain_auth {
                Auth::plain(self.config.username.trim(), pass)
            } else {
                Auth::token(self.config.username.trim(), pass)
            });
        }

        if let Some(ref store) = self.credential_store
            && let Ok(Some(cfg)) = Self::load_config_from_store(store.as_ref()).await
        {
            if let Some(key) = cfg.api_key.as_deref().filter(|s| !s.trim().is_empty()) {
                return Ok(Auth::api_key(key.trim()));
            }
            if !cfg.username.trim().is_empty()
                && let Some(pass) = cfg.password.as_deref().filter(|s| !s.is_empty())
            {
                return Ok(if cfg.legacy_plain_auth {
                    Auth::plain(cfg.username.trim(), pass)
                } else {
                    Auth::token(cfg.username.trim(), pass)
                });
            }
        }

        Err(ProviderError::not_authenticated("opensubsonic"))
    }

    pub(super) async fn build_client(&self) -> Result<Client, ProviderError> {
        let base_url = self.config.normalized_base_url()?;
        let auth = self.resolve_auth().await?;
        let cname = if self.config.client_name.trim().is_empty() {
            default_client_name()
        } else {
            self.config.client_name.trim().to_string()
        };

        let mut client = Client::new(&base_url, auth)
            .map_err(|e| ProviderError::InvalidConfig(format!("OpenSubsonic client error: {e}")))?
            .with_client_name(&cname);

        if self.config.allow_invalid_certs {
            client = client.with_danger_accept_invalid_certs().map_err(|e| {
                ProviderError::InvalidConfig(format!("OpenSubsonic TLS client error: {e}"))
            })?;
        } else {
            // Note: opensubsonic 0.7.1 builds reqwest 0.13 with default rustls; set sane timeouts.
            let _ = Duration::from_secs(15);
        }

        Ok(client)
    }
}

#[async_trait]
impl MusicProvider for OpenSubsonicProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenSubsonic
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::opensubsonic()
    }

    async fn is_authenticated(&self) -> bool {
        self.resolve_auth().await.is_ok()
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
impl StreamResolver for OpenSubsonicProvider {
    fn provider_id(&self) -> &'static str {
        "opensubsonic"
    }

    fn capabilities(&self) -> core_types::StreamProviderCapabilities {
        core_types::StreamProviderCapabilities::opensubsonic()
    }

    async fn resolve_source(&self, key: &StreamKey) -> Result<StreamSourceSpec, ProviderError> {
        crate::traits::validate_stream_key("opensubsonic", key)?;
        self.resolve_source_spec_for_track(&key.track_id, &key.quality_key)
            .await
    }
}

#[async_trait]
impl MediaProvider for OpenSubsonicProvider {
    fn provider_id(&self) -> &'static str {
        "opensubsonic"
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
        let auth = self.is_authenticated().await;
        match self.test_connection().await {
            Ok(res) => Ok(ProviderHealth {
                provider_id: "opensubsonic".to_string(),
                healthy: res.ok,
                authenticated: auth && res.ok,
                latency_ms: res.latency_ms,
                detail: res.detail,
            }),
            Err(e) => Ok(ProviderHealth {
                provider_id: "opensubsonic".to_string(),
                healthy: false,
                authenticated: false,
                latency_ms: 0,
                detail: Some(e.to_string()),
            }),
        }
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        self.resolve_auth().await.map(|_| ())
    }
}
