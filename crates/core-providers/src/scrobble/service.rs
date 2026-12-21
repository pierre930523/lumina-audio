use std::sync::Arc;

use chrono::Utc;
use core_db::{CredentialStore, ScrobbleRepository, SqlitePool};
use core_types::{
    ScrobbleFlushReport, ScrobbleServiceKind, ScrobbleServiceStatus, ScrobbleSettings,
    ScrobbleStatusSnapshot, ScrobbleTrackPayload,
};
use tokio::sync::Mutex;

use crate::error::ProviderError;
use crate::http::{HttpTransport, ReqwestHttpTransport};

use super::audioscrobbler::AudioScrobblerClient;
use super::credentials::{ScrobbleCredentialVault, ScrobbleCredentials};
use super::listenbrainz::ListenBrainzClient;
use super::maloja::MalojaClient;
use super::rules::{ScrobbleItemOutcome, compute_backoff_secs, is_track_eligible};

const FLUSH_CHUNK_SIZE: usize = 50;
const FLUSH_MAX_PER_SERVICE: usize = 500;

fn db_err(e: impl std::fmt::Display) -> ProviderError {
    ProviderError::Other(format!("Scrobble DB error: {e}"))
}

#[derive(Clone)]
pub struct ScrobbleManager {
    pub(super) pool: SqlitePool,
    pub(super) credentials: Arc<dyn CredentialStore>,
    pub(super) transport: Arc<dyn HttpTransport>,
    flush_lock: Arc<Mutex<()>>,
}

impl ScrobbleManager {
    pub fn new(
        pool: SqlitePool,
        credentials: Arc<dyn CredentialStore>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            pool,
            credentials,
            transport,
            flush_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_reqwest(pool: SqlitePool, credentials: Arc<dyn CredentialStore>) -> Self {
        Self::new(pool, credentials, Arc::new(ReqwestHttpTransport::new()))
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn credentials(&self) -> &Arc<dyn CredentialStore> {
        &self.credentials
    }

    pub async fn status_snapshot(&self) -> Result<ScrobbleStatusSnapshot, ProviderError> {
        let settings = ScrobbleRepository::get_settings(&self.pool)
            .await
            .map_err(db_err)?;
        let configs = ScrobbleRepository::list_service_configs(&self.pool)
            .await
            .map_err(db_err)?;
        let pending_map = ScrobbleRepository::count_pending_by_service(&self.pool)
            .await
            .map_err(db_err)?;

        let mut services = Vec::with_capacity(configs.len());
        let mut total_pending = 0_i64;
        for cfg in configs {
            let pending = pending_map.get(&cfg.service).copied().unwrap_or(0);
            total_pending += pending;
            let has_creds =
                ScrobbleCredentialVault::has_credentials(self.credentials.as_ref(), cfg.service)
                    .await?;
            let configured = match cfg.service {
                ScrobbleServiceKind::Maloja => {
                    has_creds
                        && cfg
                            .base_url
                            .as_deref()
                            .is_some_and(|u| !u.trim().is_empty())
                }
                _ => has_creds,
            };
            services.push(ScrobbleServiceStatus {
                service: cfg.service,
                enabled: cfg.enabled,
                configured,
                base_url: cfg.base_url,
                username: cfg.username,
                pending_count: pending,
                last_scrobble_at: cfg.last_scrobble_at,
                last_error: cfg.last_error,
            });
        }

        Ok(ScrobbleStatusSnapshot {
            threshold_percent: settings.threshold_percent,
            total_pending,
            services,
        })
    }

    pub async fn set_threshold_percent(
        &self,
        percent: u8,
    ) -> Result<ScrobbleSettings, ProviderError> {
        ScrobbleRepository::set_threshold_percent(&self.pool, percent)
            .await
            .map_err(|e| ProviderError::InvalidConfig(e.to_string()))
    }

    pub async fn send_now_playing(
        &self,
        payload: &ScrobbleTrackPayload,
    ) -> Result<usize, ProviderError> {
        let settings = ScrobbleRepository::get_settings(&self.pool)
            .await
            .map_err(db_err)?;
        if payload.artist.trim().is_empty()
            || payload.track.trim().is_empty()
            || !is_track_eligible(payload.duration_secs, &settings)
        {
            return Ok(0);
        }

        let configs = ScrobbleRepository::list_service_configs(&self.pool)
            .await
            .map_err(db_err)?;
        let mut sent = 0_usize;

        for cfg in configs.into_iter().filter(|c| c.enabled) {
            let Some(creds) =
                ScrobbleCredentialVault::load(self.credentials.as_ref(), cfg.service).await?
            else {
                continue;
            };
            let base_url = cfg
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cfg.service.default_base_url());
            match creds {
                ScrobbleCredentials::AudioScrobbler {
                    api_key,
                    api_secret,
                    session_key,
                } => {
                    let client = AudioScrobblerClient::new(
                        cfg.service,
                        base_url,
                        api_key,
                        api_secret,
                        Arc::clone(&self.transport),
                    );
                    if let Err(e) = client.update_now_playing(&session_key, payload).await {
                        tracing::debug!("NowPlaying failed for {}: {}", cfg.service, e.message());
                    } else {
                        sent += 1;
                    }
                }
                ScrobbleCredentials::ListenBrainz { token } => {
                    let client =
                        ListenBrainzClient::new(base_url, token, Arc::clone(&self.transport));
                    if let Err(e) = client.update_now_playing(payload).await {
                        tracing::debug!("NowPlaying failed for ListenBrainz: {}", e.message());
                    } else {
                        sent += 1;
                    }
                }
                ScrobbleCredentials::Maloja { api_key } => {
                    let client = MalojaClient::new(base_url, api_key, Arc::clone(&self.transport));
                    let _ = client.update_now_playing(payload).await;
                }
            }
        }
        Ok(sent)
    }

    pub async fn submit_track(
        &self,
        payload: &ScrobbleTrackPayload,
    ) -> Result<ScrobbleFlushReport, ProviderError> {
        let settings = ScrobbleRepository::get_settings(&self.pool)
            .await
            .map_err(db_err)?;
        if payload.artist.trim().is_empty()
            || payload.track.trim().is_empty()
            || !is_track_eligible(payload.duration_secs, &settings)
        {
            let remaining_pending = ScrobbleRepository::count_total_pending(&self.pool)
                .await
                .map_err(db_err)?;
            return Ok(ScrobbleFlushReport {
                remaining_pending,
                ..Default::default()
            });
        }

        let configs = ScrobbleRepository::list_service_configs(&self.pool)
            .await
            .map_err(db_err)?;
        for cfg in configs.into_iter().filter(|c| c.enabled) {
            if ScrobbleCredentialVault::has_credentials(self.credentials.as_ref(), cfg.service)
                .await?
            {
                ScrobbleRepository::enqueue_backlog(&self.pool, cfg.service, payload, None, 0)
                    .await
                    .map_err(db_err)?;
            }
        }

        self.flush_backlog(false).await
    }

    pub async fn flush_backlog(
        &self,
        ignore_backoff: bool,
    ) -> Result<ScrobbleFlushReport, ProviderError> {
        let _guard = self.flush_lock.lock().await;
        let configs = ScrobbleRepository::list_service_configs(&self.pool)
            .await
            .map_err(db_err)?;
        let now_secs = Utc::now().timestamp();
        let cutoff = if ignore_backoff { i64::MAX } else { now_secs };

        let mut report = ScrobbleFlushReport::default();

        for cfg in configs.into_iter().filter(|c| c.enabled) {
            let Some(creds) =
                ScrobbleCredentialVault::load(self.credentials.as_ref(), cfg.service).await?
            else {
                continue;
            };
            let base_url = cfg
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| cfg.service.default_base_url());
            if cfg.service == ScrobbleServiceKind::Maloja && base_url.is_empty() {
                continue;
            }

            let due = ScrobbleRepository::fetch_due_backlog(
                &self.pool,
                cfg.service,
                cutoff,
                FLUSH_MAX_PER_SERVICE,
            )
            .await
            .map_err(db_err)?;
            if due.is_empty() {
                continue;
            }

            let mut delete_ids = Vec::new();
            let mut latest_accepted_ts: Option<i64> = None;
            let mut service_last_err: Option<String> = None;

            'chunks: for chunk in due.chunks(FLUSH_CHUNK_SIZE) {
                let outcomes = match &creds {
                    ScrobbleCredentials::AudioScrobbler {
                        api_key,
                        api_secret,
                        session_key,
                    } => {
                        let client = AudioScrobblerClient::new(
                            cfg.service,
                            base_url,
                            api_key.as_str(),
                            api_secret.as_str(),
                            Arc::clone(&self.transport),
                        );
                        client.submit_scrobbles(session_key, chunk).await
                    }
                    ScrobbleCredentials::ListenBrainz { token } => {
                        let client = ListenBrainzClient::new(
                            base_url,
                            token.as_str(),
                            Arc::clone(&self.transport),
                        );
                        client.submit_scrobbles(chunk).await
                    }
                    ScrobbleCredentials::Maloja { api_key } => {
                        let client = MalojaClient::new(
                            base_url,
                            api_key.as_str(),
                            Arc::clone(&self.transport),
                        );
                        client.submit_scrobbles(chunk).await
                    }
                };

                for (idx, outcome) in outcomes.into_iter().enumerate() {
                    let Some(entry) = chunk.get(idx) else {
                        break;
                    };
                    match outcome {
                        ScrobbleItemOutcome::Accepted => {
                            report.submitted += 1;
                            delete_ids.push(entry.id);
                            latest_accepted_ts = Some(
                                latest_accepted_ts
                                    .map_or(entry.timestamp, |t| t.max(entry.timestamp)),
                            );
                        }
                        ScrobbleItemOutcome::PermanentError(msg) => {
                            report.dropped_permanent += 1;
                            delete_ids.push(entry.id);
                            let full = format!("{}: {msg}", cfg.service);
                            tracing::warn!("Scrobble permanent rejection ({full})");
                            service_last_err = Some(msg);
                            report.errors.push(full);
                        }
                        ScrobbleItemOutcome::TransientError(msg) => {
                            let next_retry = now_secs + compute_backoff_secs(entry.attempt_count);
                            ScrobbleRepository::mark_backlog_retry(
                                &self.pool,
                                &[entry.id],
                                next_retry,
                                &msg,
                            )
                            .await
                            .map_err(db_err)?;
                            report.deferred_retry += 1;
                            service_last_err = Some(msg.clone());
                            report.errors.push(format!("{}: {msg}", cfg.service));
                            break 'chunks;
                        }
                    }
                }
            }

            if !delete_ids.is_empty() {
                ScrobbleRepository::delete_backlog_ids(&self.pool, &delete_ids)
                    .await
                    .map_err(db_err)?;
            }
            if let Some(ts) = latest_accepted_ts {
                ScrobbleRepository::record_service_success(&self.pool, cfg.service, ts)
                    .await
                    .map_err(db_err)?;
            }
            if let Some(err_msg) = service_last_err {
                ScrobbleRepository::record_service_error(&self.pool, cfg.service, &err_msg)
                    .await
                    .map_err(db_err)?;
            }
        }

        report.remaining_pending = ScrobbleRepository::count_total_pending(&self.pool)
            .await
            .map_err(db_err)?;
        Ok(report)
    }
}
