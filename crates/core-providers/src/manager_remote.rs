use std::sync::Arc;

use core_types::{CanonicalAlbum, ProviderKind, StreamKey, StreamSourceSpec, TrackSource};
use opensubsonic::AlbumListType;

use crate::error::ProviderError;
use crate::manager::ProviderManager;
use crate::media_provider::MediaPlaylist;
use crate::remote::{
    JELLYFIN_CREDENTIAL_KEY, JELLYFIN_CREDENTIAL_SERVICE, JellyfinConfig, JellyfinProvider,
    OPENSUBSONIC_CREDENTIAL_KEY, OPENSUBSONIC_CREDENTIAL_SERVICE, OpenSubsonicConfig,
    OpenSubsonicProvider, RemotePlaylistSummary, RemoteSearchResults, RemoteServerTestResult,
};
use crate::traits::StreamResolver;

impl ProviderManager {
    pub async fn configure_opensubsonic(
        &self,
        mut config: OpenSubsonicConfig,
        verify: bool,
    ) -> Result<Option<RemoteServerTestResult>, ProviderError> {
        let stored_opt =
            OpenSubsonicProvider::load_config_from_store(self.credential_store.as_ref())
                .await
                .ok()
                .flatten();
        if config.password.as_deref().is_none_or(str::is_empty)
            && config.api_key.as_deref().is_none_or(str::is_empty)
            && let Some(ref stored) = stored_opt
        {
            config.password = stored.password.clone();
            config.api_key = stored.api_key.clone();
        }
        config.validate(stored_opt.is_some())?;

        let provider = Arc::new(OpenSubsonicProvider::new(
            config,
            Some(self.credential_store.clone()),
        ));
        let test_res = if verify {
            Some(provider.test_connection().await?)
        } else {
            None
        };
        provider.save_credentials().await?;
        *self.opensubsonic_slot.write().await = Some(provider.clone());
        self.registry.register(provider).await;
        Ok(test_res)
    }

    pub async fn configure_jellyfin(
        &self,
        mut config: JellyfinConfig,
        verify: bool,
    ) -> Result<Option<RemoteServerTestResult>, ProviderError> {
        let stored_opt = JellyfinProvider::load_config_from_store(self.credential_store.as_ref())
            .await
            .ok()
            .flatten();
        if config.password.as_deref().is_none_or(str::is_empty)
            && config.api_key.as_deref().is_none_or(str::is_empty)
            && let Some(ref stored) = stored_opt
        {
            config.api_key = stored.api_key.clone();
            if config.user_id.is_none() {
                config.user_id = stored.user_id.clone();
            }
        }
        config.validate(stored_opt.is_some())?;

        let provider = Arc::new(JellyfinProvider::new(
            config,
            Some(self.credential_store.clone()),
        ));
        let test_res = if verify {
            Some(provider.test_connection().await?)
        } else {
            None
        };
        provider.save_credentials().await?;
        *self.jellyfin_slot.write().await = Some(provider.clone());
        self.registry.register(provider).await;
        Ok(test_res)
    }

    pub async fn test_opensubsonic_connection(
        &self,
        config: OpenSubsonicConfig,
    ) -> Result<RemoteServerTestResult, ProviderError> {
        config.validate(true)?;
        let provider = OpenSubsonicProvider::new(config, Some(self.credential_store.clone()));
        provider.test_connection().await
    }

    pub async fn test_jellyfin_connection(
        &self,
        config: JellyfinConfig,
    ) -> Result<RemoteServerTestResult, ProviderError> {
        config.validate(true)?;
        let provider = JellyfinProvider::new(config, Some(self.credential_store.clone()));
        provider.test_connection().await
    }

    pub async fn disconnect_provider(&self, kind: ProviderKind) -> Result<(), ProviderError> {
        self.registry.unregister(kind).await;
        match kind {
            ProviderKind::OpenSubsonic => {
                *self.opensubsonic_slot.write().await = None;
                self.credential_store
                    .delete_secret(OPENSUBSONIC_CREDENTIAL_SERVICE, OPENSUBSONIC_CREDENTIAL_KEY)
                    .await?;
            }
            ProviderKind::Jellyfin => {
                *self.jellyfin_slot.write().await = None;
                self.credential_store
                    .delete_secret(JELLYFIN_CREDENTIAL_SERVICE, JELLYFIN_CREDENTIAL_KEY)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn opensubsonic_provider(&self) -> Option<Arc<OpenSubsonicProvider>> {
        self.opensubsonic_slot.read().await.clone()
    }

    pub async fn jellyfin_provider(&self) -> Option<Arc<JellyfinProvider>> {
        self.jellyfin_slot.read().await.clone()
    }

    pub async fn resolve_source_spec(
        &self,
        track: &TrackSource,
    ) -> Result<Option<StreamSourceSpec>, ProviderError> {
        match track.provider {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                let key = StreamKey::new("opensubsonic", &track.external_track_id, "raw");
                Ok(Some(prov.resolve_source(&key).await?))
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                let key = StreamKey::new("jellyfin", &track.external_track_id, "raw");
                Ok(Some(prov.resolve_source(&key).await?))
            }
            _ => Ok(None),
        }
    }

    pub async fn remote_search(
        &self,
        kind: ProviderKind,
        query: &str,
        limit: usize,
    ) -> Result<RemoteSearchResults, ProviderError> {
        match kind {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                prov.search_all(query, limit).await
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                prov.search_all(query, limit).await
            }
            _ => Err(ProviderError::InvalidConfig(format!(
                "Provider '{kind}' does not support remote media server search"
            ))),
        }
    }

    pub async fn remote_list_albums(
        &self,
        kind: ProviderKind,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        match kind {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                prov.list_albums(AlbumListType::AlphabeticalByName, limit, offset)
                    .await
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                prov.list_albums(limit, offset).await
            }
            _ => Err(ProviderError::InvalidConfig(format!(
                "Provider '{kind}' does not support remote album listing"
            ))),
        }
    }

    pub async fn remote_get_album_tracks(
        &self,
        kind: ProviderKind,
        album_id: &str,
    ) -> Result<(CanonicalAlbum, Vec<TrackSource>), ProviderError> {
        match kind {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                prov.get_album_with_tracks(album_id).await
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                prov.get_album_with_tracks(album_id).await
            }
            _ => Err(ProviderError::InvalidConfig(format!(
                "Provider '{kind}' does not support remote album detail"
            ))),
        }
    }

    pub async fn remote_list_playlists(
        &self,
        kind: ProviderKind,
    ) -> Result<Vec<RemotePlaylistSummary>, ProviderError> {
        match kind {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                prov.list_playlists().await
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                prov.list_playlists().await
            }
            _ => Err(ProviderError::InvalidConfig(format!(
                "Provider '{kind}' does not support remote playlist listing"
            ))),
        }
    }

    pub async fn remote_get_playlist(
        &self,
        kind: ProviderKind,
        playlist_id: &str,
    ) -> Result<MediaPlaylist, ProviderError> {
        match kind {
            ProviderKind::OpenSubsonic => {
                let prov = self.opensubsonic_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'opensubsonic' not registered".into())
                })?;
                prov.get_playlist_detail(playlist_id).await
            }
            ProviderKind::Jellyfin => {
                let prov = self.jellyfin_slot.read().await.clone().ok_or_else(|| {
                    ProviderError::InvalidConfig("Provider 'jellyfin' not registered".into())
                })?;
                prov.get_playlist_detail(playlist_id).await
            }
            _ => Err(ProviderError::InvalidConfig(format!(
                "Provider '{kind}' does not support remote playlist detail"
            ))),
        }
    }
}
