use std::sync::Arc;

use core_db::ScrobbleRepository;
use core_types::{
    ScrobbleServiceConfig, ScrobbleServiceConfigureRequest, ScrobbleServiceKind,
    ScrobbleServiceStatus,
};

use crate::error::ProviderError;

use super::audioscrobbler::AudioScrobblerClient;
use super::credentials::ScrobbleCredentialVault;
use super::listenbrainz::ListenBrainzClient;
use super::service::ScrobbleManager;

fn db_err(e: impl std::fmt::Display) -> ProviderError {
    ProviderError::Other(format!("Scrobble DB error: {e}"))
}

fn sanitize_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn normalize_http_base_url(
    raw: &str,
    service: ScrobbleServiceKind,
) -> Result<String, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(ProviderError::InvalidConfig(format!(
            "Base URL for {service} must start with http:// or https://"
        )));
    }
    Ok(trimmed.to_string())
}

impl ScrobbleManager {
    pub async fn configure_service(
        &self,
        req: ScrobbleServiceConfigureRequest,
    ) -> Result<ScrobbleServiceStatus, ProviderError> {
        if req.clear_credentials == Some(true) {
            ScrobbleCredentialVault::clear(self.credentials.as_ref(), req.service).await?;
            let _ = ScrobbleRepository::clear_backlog_for_service(&self.pool, req.service)
                .await
                .map_err(db_err)?;
            ScrobbleRepository::upsert_service_config(
                &self.pool,
                req.service,
                Some(false),
                None,
                Some(None),
                true,
            )
            .await
            .map_err(db_err)?;
            return self.service_status(req.service).await;
        }

        let current_cfg = ScrobbleRepository::get_service_config(&self.pool, req.service)
            .await
            .map_err(db_err)?;

        let next_base_url: Option<Option<&str>> = match req.base_url.as_deref() {
            Some(raw) => {
                let normalized = normalize_http_base_url(raw, req.service)?;
                if normalized.is_empty() {
                    Some(None)
                } else {
                    Some(Some(raw.trim()))
                }
            }
            None => None,
        };

        match req.service {
            ScrobbleServiceKind::LastFm | ScrobbleServiceKind::LibreFm => {
                self.configure_audioscrobbler(&req, &current_cfg, next_base_url)
                    .await?;
            }
            ScrobbleServiceKind::ListenBrainz => {
                self.configure_listenbrainz(&req, &current_cfg, next_base_url)
                    .await?;
            }
            ScrobbleServiceKind::Maloja => {
                self.configure_maloja(&req, &current_cfg, next_base_url)
                    .await?;
            }
        }

        self.service_status(req.service).await
    }

    async fn service_status(
        &self,
        service: ScrobbleServiceKind,
    ) -> Result<ScrobbleServiceStatus, ProviderError> {
        let snapshot = self.status_snapshot().await?;
        snapshot
            .services
            .into_iter()
            .find(|s| s.service == service)
            .ok_or_else(|| ProviderError::InvalidConfig(format!("Missing status for {service}")))
    }

    async fn configure_audioscrobbler(
        &self,
        req: &ScrobbleServiceConfigureRequest,
        current_cfg: &ScrobbleServiceConfig,
        next_base_url: Option<Option<&str>>,
    ) -> Result<(), ProviderError> {
        let (old_key, old_secret, old_sk) = ScrobbleCredentialVault::load_audioscrobbler_partial(
            self.credentials.as_ref(),
            req.service,
        )
        .await?;

        let api_key = sanitize_opt(req.api_key.as_deref()).or(old_key.as_deref());
        let api_secret = sanitize_opt(req.api_secret.as_deref()).or(old_secret.as_deref());
        let direct_sk = sanitize_opt(req.session_key.as_deref());
        let password = req.password.as_deref().filter(|s| !s.is_empty());
        let mut resolved_username = sanitize_opt(req.username.as_deref()).map(str::to_string);
        let mut exchanged_sk: Option<String> = None;

        if direct_sk.is_none() && password.is_some() {
            let username = resolved_username
                .as_deref()
                .or(current_cfg.username.as_deref())
                .ok_or_else(|| {
                    ProviderError::InvalidConfig(
                        "Username is required for mobile session login".into(),
                    )
                })?;
            let key = api_key.ok_or_else(|| {
                ProviderError::InvalidConfig("API Key is required for AudioScrobbler login".into())
            })?;
            let secret = api_secret.ok_or_else(|| {
                ProviderError::InvalidConfig(
                    "API Secret is required for AudioScrobbler login".into(),
                )
            })?;
            let effective_base = match next_base_url {
                Some(Some(u)) => u.to_string(),
                Some(None) => req.service.default_base_url().to_string(),
                None => current_cfg
                    .base_url
                    .clone()
                    .unwrap_or_else(|| req.service.default_base_url().to_string()),
            };
            let client = AudioScrobblerClient::new(
                req.service,
                effective_base,
                key,
                secret,
                Arc::clone(&self.transport),
            );
            let (sk, canonical_name) = client
                .get_mobile_session(username, password.unwrap_or_default())
                .await
                .map_err(|e| {
                    if e.is_transient() {
                        ProviderError::Network(e.message().to_string())
                    } else {
                        ProviderError::AuthenticationFailed(e.message().to_string())
                    }
                })?;
            exchanged_sk = Some(sk);
            resolved_username = Some(canonical_name);
        }

        ScrobbleCredentialVault::save_audioscrobbler(
            self.credentials.as_ref(),
            req.service,
            sanitize_opt(req.api_key.as_deref()),
            sanitize_opt(req.api_secret.as_deref()),
            direct_sk.or(exchanged_sk.as_deref()),
        )
        .await?;

        let has_full = api_key.is_some()
            && api_secret.is_some()
            && (direct_sk.is_some() || exchanged_sk.is_some() || old_sk.is_some());
        let next_enabled = req.enabled.or_else(|| {
            if exchanged_sk.is_some() || direct_sk.is_some() {
                Some(has_full)
            } else {
                None
            }
        });

        let user_opt = resolved_username.as_deref().map(Some);
        ScrobbleRepository::upsert_service_config(
            &self.pool,
            req.service,
            next_enabled,
            next_base_url,
            user_opt,
            true,
        )
        .await
        .map_err(db_err)?;
        Ok(())
    }

    async fn configure_listenbrainz(
        &self,
        req: &ScrobbleServiceConfigureRequest,
        current_cfg: &ScrobbleServiceConfig,
        next_base_url: Option<Option<&str>>,
    ) -> Result<(), ProviderError> {
        let mut resolved_username = sanitize_opt(req.username.as_deref()).map(str::to_string);
        let mut offline_warn: Option<String> = None;
        let token_supplied = sanitize_opt(req.token.as_deref());

        if let Some(tok) = token_supplied {
            let effective_base = match next_base_url {
                Some(Some(u)) => u.to_string(),
                Some(None) => req.service.default_base_url().to_string(),
                None => current_cfg
                    .base_url
                    .clone()
                    .unwrap_or_else(|| req.service.default_base_url().to_string()),
            };
            let client = ListenBrainzClient::new(effective_base, tok, Arc::clone(&self.transport));
            match client.validate_token().await {
                Ok(uname) if !uname.trim().is_empty() => {
                    resolved_username = Some(uname);
                }
                Ok(_) => {}
                Err(err) if !err.is_transient() => {
                    return Err(ProviderError::AuthenticationFailed(
                        err.message().to_string(),
                    ));
                }
                Err(err) => {
                    offline_warn = Some(err.message().to_string());
                }
            }
            ScrobbleCredentialVault::save_token(
                self.credentials.as_ref(),
                ScrobbleServiceKind::ListenBrainz,
                tok,
            )
            .await?;
        }

        let next_enabled = req.enabled.or(if token_supplied.is_some() {
            Some(true)
        } else {
            None
        });
        ScrobbleRepository::upsert_service_config(
            &self.pool,
            ScrobbleServiceKind::ListenBrainz,
            next_enabled,
            next_base_url,
            resolved_username.as_deref().map(Some),
            offline_warn.is_none(),
        )
        .await
        .map_err(db_err)?;
        if let Some(warn) = offline_warn {
            ScrobbleRepository::record_service_error(
                &self.pool,
                ScrobbleServiceKind::ListenBrainz,
                &warn,
            )
            .await
            .map_err(db_err)?;
        }
        Ok(())
    }

    async fn configure_maloja(
        &self,
        req: &ScrobbleServiceConfigureRequest,
        current_cfg: &ScrobbleServiceConfig,
        next_base_url: Option<Option<&str>>,
    ) -> Result<(), ProviderError> {
        let effective_base = match next_base_url {
            Some(Some(u)) => Some(u),
            Some(None) => None,
            None => current_cfg.base_url.as_deref(),
        };
        let token_supplied =
            sanitize_opt(req.token.as_deref()).or(sanitize_opt(req.api_key.as_deref()));
        if token_supplied.is_some() && effective_base.is_none_or(|u| u.trim().is_empty()) {
            return Err(ProviderError::InvalidConfig(
                "Maloja server base URL is required".into(),
            ));
        }
        if let Some(key) = token_supplied {
            ScrobbleCredentialVault::save_token(
                self.credentials.as_ref(),
                ScrobbleServiceKind::Maloja,
                key,
            )
            .await?;
        }

        let has_creds = ScrobbleCredentialVault::has_credentials(
            self.credentials.as_ref(),
            ScrobbleServiceKind::Maloja,
        )
        .await?;
        let next_enabled = req.enabled.or_else(|| {
            if token_supplied.is_some() && has_creds && effective_base.is_some() {
                Some(true)
            } else {
                None
            }
        });
        ScrobbleRepository::upsert_service_config(
            &self.pool,
            ScrobbleServiceKind::Maloja,
            next_enabled,
            next_base_url,
            sanitize_opt(req.username.as_deref()).map(Some),
            true,
        )
        .await
        .map_err(db_err)?;
        Ok(())
    }
}
