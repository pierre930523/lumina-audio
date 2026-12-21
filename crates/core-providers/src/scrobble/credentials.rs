use std::fmt;

use core_db::CredentialStore;
use core_types::ScrobbleServiceKind;

use crate::error::ProviderError;

pub const SCROBBLE_CREDENTIAL_SERVICE: &str = "com.lumina.audio.scrobble";

const fn lastfm_api_key_slot() -> &'static str {
    "lastfm.api_key"
}
const fn lastfm_api_secret_slot() -> &'static str {
    "lastfm.api_secret"
}
const fn lastfm_session_key_slot() -> &'static str {
    "lastfm.session_key"
}
const fn librefm_api_key_slot() -> &'static str {
    "librefm.api_key"
}
const fn librefm_api_secret_slot() -> &'static str {
    "librefm.api_secret"
}
const fn librefm_session_key_slot() -> &'static str {
    "librefm.session_key"
}
const fn listenbrainz_token_slot() -> &'static str {
    "listenbrainz.token"
}
const fn maloja_api_key_slot() -> &'static str {
    "maloja.api_key"
}

fn audioscrobbler_slots(
    service: ScrobbleServiceKind,
) -> Option<(&'static str, &'static str, &'static str)> {
    match service {
        ScrobbleServiceKind::LastFm => Some((
            lastfm_api_key_slot(),
            lastfm_api_secret_slot(),
            lastfm_session_key_slot(),
        )),
        ScrobbleServiceKind::LibreFm => Some((
            librefm_api_key_slot(),
            librefm_api_secret_slot(),
            librefm_session_key_slot(),
        )),
        ScrobbleServiceKind::ListenBrainz | ScrobbleServiceKind::Maloja => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum ScrobbleCredentials {
    AudioScrobbler {
        api_key: String,
        api_secret: String,
        session_key: String,
    },
    ListenBrainz {
        token: String,
    },
    Maloja {
        api_key: String,
    },
}

impl fmt::Debug for ScrobbleCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AudioScrobbler { .. } => f
                .debug_struct("AudioScrobblerCredentials")
                .field("api_key", &"[REDACTED]")
                .field("api_secret", &"[REDACTED]")
                .field("session_key", &"[REDACTED]")
                .finish(),
            Self::ListenBrainz { .. } => f
                .debug_struct("ListenBrainzCredentials")
                .field("token", &"[REDACTED]")
                .finish(),
            Self::Maloja { .. } => f
                .debug_struct("MalojaCredentials")
                .field("api_key", &"[REDACTED]")
                .finish(),
        }
    }
}

pub struct ScrobbleCredentialVault;

async fn read_trimmed(
    store: &dyn CredentialStore,
    slot: &str,
) -> Result<Option<String>, ProviderError> {
    Ok(store
        .get_secret(SCROBBLE_CREDENTIAL_SERVICE, slot)
        .await?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

impl ScrobbleCredentialVault {
    pub async fn load_audioscrobbler_partial(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
    ) -> Result<(Option<String>, Option<String>, Option<String>), ProviderError> {
        let Some((k_slot, sec_slot, ses_slot)) = audioscrobbler_slots(service) else {
            return Ok((None, None, None));
        };
        let api_key = read_trimmed(store, k_slot).await?;
        let api_secret = read_trimmed(store, sec_slot).await?;
        let session_key = read_trimmed(store, ses_slot).await?;
        Ok((api_key, api_secret, session_key))
    }

    pub async fn load(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
    ) -> Result<Option<ScrobbleCredentials>, ProviderError> {
        match service {
            ScrobbleServiceKind::LastFm | ScrobbleServiceKind::LibreFm => {
                let (api_key, api_secret, session_key) =
                    Self::load_audioscrobbler_partial(store, service).await?;
                match (api_key, api_secret, session_key) {
                    (Some(api_key), Some(api_secret), Some(session_key)) => {
                        Ok(Some(ScrobbleCredentials::AudioScrobbler {
                            api_key,
                            api_secret,
                            session_key,
                        }))
                    }
                    _ => Ok(None),
                }
            }
            ScrobbleServiceKind::ListenBrainz => {
                let token = read_trimmed(store, listenbrainz_token_slot()).await?;
                Ok(token.map(|t| ScrobbleCredentials::ListenBrainz { token: t }))
            }
            ScrobbleServiceKind::Maloja => {
                let api_key = read_trimmed(store, maloja_api_key_slot()).await?;
                Ok(api_key.map(|k| ScrobbleCredentials::Maloja { api_key: k }))
            }
        }
    }

    pub async fn has_credentials(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
    ) -> Result<bool, ProviderError> {
        Ok(Self::load(store, service).await?.is_some())
    }

    pub async fn save_audioscrobbler(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
        api_key: Option<&str>,
        api_secret: Option<&str>,
        session_key: Option<&str>,
    ) -> Result<(), ProviderError> {
        let Some((k_slot, sec_slot, ses_slot)) = audioscrobbler_slots(service) else {
            return Err(ProviderError::InvalidConfig(format!(
                "Service '{service}' does not use AudioScrobbler credentials"
            )));
        };
        if let Some(val) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
            store
                .set_secret(SCROBBLE_CREDENTIAL_SERVICE, k_slot, val)
                .await?;
        }
        if let Some(val) = api_secret.map(str::trim).filter(|s| !s.is_empty()) {
            store
                .set_secret(SCROBBLE_CREDENTIAL_SERVICE, sec_slot, val)
                .await?;
        }
        if let Some(val) = session_key.map(str::trim).filter(|s| !s.is_empty()) {
            store
                .set_secret(SCROBBLE_CREDENTIAL_SERVICE, ses_slot, val)
                .await?;
        }
        Ok(())
    }

    pub async fn save_token(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
        token: &str,
    ) -> Result<(), ProviderError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(ProviderError::InvalidConfig(format!(
                "Empty token/key for {service}"
            )));
        }
        let slot = match service {
            ScrobbleServiceKind::ListenBrainz => listenbrainz_token_slot(),
            ScrobbleServiceKind::Maloja => maloja_api_key_slot(),
            _ => {
                return Err(ProviderError::InvalidConfig(format!(
                    "Service '{service}' does not accept a single token"
                )));
            }
        };
        store
            .set_secret(SCROBBLE_CREDENTIAL_SERVICE, slot, trimmed)
            .await?;
        Ok(())
    }

    pub async fn clear(
        store: &dyn CredentialStore,
        service: ScrobbleServiceKind,
    ) -> Result<(), ProviderError> {
        match service {
            ScrobbleServiceKind::LastFm | ScrobbleServiceKind::LibreFm => {
                if let Some((k_slot, sec_slot, ses_slot)) = audioscrobbler_slots(service) {
                    store
                        .delete_secret(SCROBBLE_CREDENTIAL_SERVICE, k_slot)
                        .await?;
                    store
                        .delete_secret(SCROBBLE_CREDENTIAL_SERVICE, sec_slot)
                        .await?;
                    store
                        .delete_secret(SCROBBLE_CREDENTIAL_SERVICE, ses_slot)
                        .await?;
                }
            }
            ScrobbleServiceKind::ListenBrainz => {
                store
                    .delete_secret(SCROBBLE_CREDENTIAL_SERVICE, listenbrainz_token_slot())
                    .await?;
            }
            ScrobbleServiceKind::Maloja => {
                store
                    .delete_secret(SCROBBLE_CREDENTIAL_SERVICE, maloja_api_key_slot())
                    .await?;
            }
        }
        Ok(())
    }
}
