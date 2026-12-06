use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use core_types::{CanonicalAlbum, StreamSourceSpec, TrackSource};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::innertube::InnerTubeClient;
use super::innertube_auth::load_cookie_auth;
use super::innertube_models::{clean_video_id, normalize_playlist_browse_id};
use super::innertube_parsers::{
    parse_playlist_from_browse, parse_track_from_next, parse_track_from_player, parse_up_next,
};
use super::innertube_recs::{parse_home_recommendations, parse_playlist_cards};
use super::innertube_search::parse_search_albums;
use super::models::{YtMusicConfig, YtMusicCredentialRefresher};
use super::runner::{
    GuardedProcessRunner, YtDlpCommandRunner, build_yt_dlp_process_spec, classify_yt_dlp_error,
    format_health_detail, resolve_yt_dlp_runtime, yt_dlp_format_selector, yt_playlist_url,
    yt_track_url,
};
use super::yt_dlp_json::{
    build_stream_spec_from_json, parse_yt_dlp_playlist, parse_yt_dlp_search_albums,
    parse_yt_dlp_track,
};
use crate::error::ProviderError;
use crate::http::HttpTransport;
use crate::media_provider::{MediaPlaylist, MediaProvider, ProviderHealth};
use crate::process_guard::ProcessSpec;
use crate::resilience::{RetryPolicy, SingleFlightRefreshGate, execute_with_retry};

/// Dual-track YouTube Music [`MediaProvider`]: pure-Rust InnerTube for metadata/recommendations
/// plus guarded `yt-dlp` (slim zipapp or standalone exe) + JS runtime for stream URL resolution.
pub struct YtMusicProvider {
    config: RwLock<YtMusicConfig>,
    runner: Arc<dyn YtDlpCommandRunner>,
    innertube: InnerTubeClient,
    refresh_gate: SingleFlightRefreshGate,
    refresher: Option<YtMusicCredentialRefresher>,
}

impl YtMusicProvider {
    pub fn new(config: YtMusicConfig) -> Self {
        Self::with_runner(config, Arc::new(GuardedProcessRunner))
    }

    pub fn with_runner(config: YtMusicConfig, runner: Arc<dyn YtDlpCommandRunner>) -> Self {
        Self {
            config: RwLock::new(config),
            runner,
            innertube: InnerTubeClient::live(),
            refresh_gate: SingleFlightRefreshGate::new(),
            refresher: None,
        }
    }

    pub fn with_transport(config: YtMusicConfig, transport: Arc<dyn HttpTransport>) -> Self {
        Self::with_runner_and_transport(config, Arc::new(GuardedProcessRunner), transport)
    }

    pub fn with_runner_and_transport(
        config: YtMusicConfig,
        runner: Arc<dyn YtDlpCommandRunner>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            runner,
            innertube: InnerTubeClient::new(transport),
            refresh_gate: SingleFlightRefreshGate::new(),
            refresher: None,
        }
    }

    pub fn with_credential_refresher(mut self, refresher: YtMusicCredentialRefresher) -> Self {
        self.refresher = Some(refresher);
        self
    }

    pub async fn build_yt_dlp_spec(
        &self,
        extra_args: Vec<String>,
    ) -> Result<(ProcessSpec, RetryPolicy), ProviderError> {
        let cfg = self.config.read().await.clone();
        let spec = build_yt_dlp_process_spec(&cfg, extra_args)?;
        Ok((spec, cfg.retry_policy))
    }

    async fn refresh_once_inner(
        &self,
        observed_epoch: u64,
        cancel: &CancellationToken,
    ) -> Result<(), ProviderError> {
        let Some(refresher) = self.refresher.clone() else {
            return Ok(());
        };

        self.refresh_gate
            .refresh_once(observed_epoch, cancel, || async {
                let updated = (refresher)().await?;
                let mut cfg = self.config.write().await;
                if updated.cookies_file.is_some() {
                    cfg.cookies_file = updated.cookies_file;
                }
                if updated.cookies_from_browser.is_some() {
                    cfg.cookies_from_browser = updated.cookies_from_browser;
                }
                if updated.cookies_header.is_some() {
                    cfg.cookies_header = updated.cookies_header;
                }
                Ok(())
            })
            .await
            .map(|_| ())
    }

    async fn run_with_auth_refresh<T, F, Fut>(
        &self,
        cancel: &CancellationToken,
        op: F,
    ) -> Result<T, ProviderError>
    where
        F: Fn(YtMusicConfig) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProviderError>>,
    {
        let mut retried = false;
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            let observed_epoch = self.refresh_gate.current_epoch();
            let cfg = self.config.read().await.clone();
            match op(cfg).await {
                Ok(val) => return Ok(val),
                Err(err) if err.is_auth_expired() && !retried && self.refresher.is_some() => {
                    retried = true;
                    self.refresh_once_inner(observed_epoch, cancel).await?;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn run_yt_dlp_json(
        &self,
        args: Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<String, ProviderError> {
        self.run_with_auth_refresh(cancel, |cfg| {
            let args = args.clone();
            let cancel = cancel.clone();
            async move {
                let spec = build_yt_dlp_process_spec(&cfg, args)?;
                let output = execute_with_retry(&cfg.retry_policy, &cancel, |_| {
                    let spec_clone = spec.clone();
                    let child_cancel = cancel.child_token();
                    async move {
                        self.runner
                            .run(&spec_clone, child_cancel)
                            .await
                            .map_err(classify_yt_dlp_error)
                    }
                })
                .await?;
                Ok(output.stdout_string_lossy())
            }
        })
        .await
    }

    async fn browse_innertube(
        &self,
        browse_id: &str,
        cancel: &CancellationToken,
    ) -> Result<serde_json::Value, ProviderError> {
        let bid = browse_id.to_string();
        self.run_with_auth_refresh(cancel, |cfg| {
            let bid = bid.clone();
            let tok = cancel.clone();
            async move { self.innertube.post_browse(&cfg, &bid, None, &tok).await }
        })
        .await
    }

    async fn run_yt_dlp_fallback<T, F>(
        &self,
        args: Vec<String>,
        cancel: &CancellationToken,
        orig_err: ProviderError,
        parse: F,
    ) -> Result<T, ProviderError>
    where
        F: FnOnce(&str) -> Result<T, ProviderError>,
    {
        if !self.has_yt_dlp_fallback().await {
            return Err(orig_err);
        }
        warn!(error = %orig_err, "InnerTube query failed; falling back to yt-dlp");
        match self.run_yt_dlp_json(args, cancel).await {
            Ok(raw) => parse(&raw),
            Err(_) => Err(orig_err),
        }
    }

    async fn has_yt_dlp_fallback(&self) -> bool {
        let cfg = self.config.read().await;
        resolve_yt_dlp_runtime(&cfg.binary_locator).is_ok()
    }

    /// Fetches "Up Next / Radio" tracks from InnerTube `/youtubei/v1/next` for autoplay/queue expansion.
    pub async fn get_up_next(
        &self,
        seed_video_id: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<TrackSource>, ProviderError> {
        let (tracks, _) = self
            .get_up_next_continuation(seed_video_id, None, limit, cancel)
            .await?;
        Ok(tracks)
    }

    /// Fetches paginated "Up Next / Radio" tracks and continuation token from `/youtubei/v1/next`.
    pub async fn get_up_next_continuation(
        &self,
        seed_video_id: &str,
        continuation: Option<&str>,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<(Vec<TrackSource>, Option<String>), ProviderError> {
        let vid = clean_video_id(seed_video_id)
            .ok_or_else(|| ProviderError::track_not_found("youtube_music", seed_video_id))?;
        let playlist_id = format!("RDAMVM{vid}");
        let cont_owned = continuation.map(ToOwned::to_owned);
        let json = self
            .run_with_auth_refresh(&cancel, |cfg| {
                let vid = vid.clone();
                let pl = playlist_id.clone();
                let cont = cont_owned.clone();
                let tok = cancel.clone();
                async move {
                    self.innertube
                        .post_next(&cfg, &vid, Some(&pl), cont.as_deref(), &tok)
                        .await
                }
            })
            .await?;

        parse_up_next(&json, &vid, limit)
    }

    /// Fetches YouTube Music home shelves / personalized recommendations via `/youtubei/v1/browse`.
    pub async fn get_home_recommendations(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<MediaPlaylist>, ProviderError> {
        let home_json = self.browse_innertube("FEmusic_home", &cancel).await?;
        let mut recs = parse_home_recommendations(&home_json)?;
        if recs.is_empty() {
            let explore_json = self.browse_innertube("FEmusic_explore", &cancel).await?;
            recs = parse_home_recommendations(&explore_json)?;
        }
        Ok(recs)
    }

    /// Fetches personalized playlists (`FEmusic_liked_playlists` when cookie-authenticated, else home playlist cards).
    pub async fn get_personalized_playlists(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<MediaPlaylist>, ProviderError> {
        let cfg_snapshot = self.config.read().await.clone();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let has_cookie_auth = load_cookie_auth(
            cfg_snapshot.cookies_file.as_deref(),
            cfg_snapshot.cookies_header.as_deref(),
            now_secs,
        )
        .is_some();

        let browse_id = if has_cookie_auth {
            "FEmusic_liked_playlists"
        } else {
            "FEmusic_home"
        };
        let json = self.browse_innertube(browse_id, &cancel).await?;
        Ok(parse_playlist_cards(&json))
    }
}

#[async_trait]
impl MediaProvider for YtMusicProvider {
    fn provider_id(&self) -> &'static str {
        "youtube_music"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        let cancel = CancellationToken::new();
        let clamped_limit = limit.clamp(1, 50);
        let q = query.trim().to_string();
        if q.is_empty() {
            return Ok(Vec::new());
        }

        let innertube_res = self
            .run_with_auth_refresh(&cancel, |cfg| {
                let q = q.clone();
                let tok = cancel.clone();
                async move { self.innertube.post_search(&cfg, &q, None, &tok).await }
            })
            .await;

        match innertube_res {
            Ok(json) => parse_search_albums(&json, clamped_limit),
            Err(ProviderError::Cancelled) => Err(ProviderError::Cancelled),
            Err(err) => {
                let args = vec![
                    "--flat-playlist".into(),
                    "-J".into(),
                    format!("ytsearch{clamped_limit}:{q}"),
                ];
                self.run_yt_dlp_fallback(args, &cancel, err, parse_yt_dlp_search_albums)
                    .await
            }
        }
    }

    async fn get_track(&self, track_id: &str) -> Result<TrackSource, ProviderError> {
        let vid = clean_video_id(track_id)
            .ok_or_else(|| ProviderError::track_not_found("youtube_music", track_id))?;
        let cancel = CancellationToken::new();

        let next_res = self
            .run_with_auth_refresh(&cancel, |cfg| {
                let vid = vid.clone();
                let tok = cancel.clone();
                async move { self.innertube.post_next(&cfg, &vid, None, None, &tok).await }
            })
            .await;

        let mut last_err = match next_res {
            Ok(json) => match parse_track_from_next(&json, &vid)? {
                Some(track) => return Ok(track),
                None => None,
            },
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
            Err(err) => Some(err),
        };

        let player_res = self
            .run_with_auth_refresh(&cancel, |cfg| {
                let vid = vid.clone();
                let tok = cancel.clone();
                async move { self.innertube.post_player(&cfg, &vid, &tok).await }
            })
            .await;

        match player_res {
            Ok(json) => match parse_track_from_player(&json, &vid) {
                Ok(Some(track)) => return Ok(track),
                Ok(None) => {}
                Err(
                    err @ (ProviderError::TrackUnavailable(_) | ProviderError::RegionBlocked(_)),
                ) => {
                    return Err(err);
                }
                Err(err) => {
                    last_err.get_or_insert(err);
                }
            },
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
            Err(err) => {
                last_err.get_or_insert(err);
            }
        }

        let err =
            last_err.unwrap_or_else(|| ProviderError::track_not_found("youtube_music", track_id));
        let args = vec!["--no-playlist".into(), "-j".into(), yt_track_url(track_id)];
        self.run_yt_dlp_fallback(args, &cancel, err, |raw| parse_yt_dlp_track(raw, track_id))
            .await
    }

    async fn get_playlist(&self, playlist_id: &str) -> Result<MediaPlaylist, ProviderError> {
        if playlist_id.trim().is_empty() {
            return Err(ProviderError::AlbumNotFound(
                "YouTube Music playlist id cannot be empty".to_string(),
            ));
        }
        let cancel = CancellationToken::new();
        let (_, browse_id) = normalize_playlist_browse_id(playlist_id);

        match self.browse_innertube(&browse_id, &cancel).await {
            Ok(json) => parse_playlist_from_browse(&json, playlist_id),
            Err(ProviderError::Cancelled) => Err(ProviderError::Cancelled),
            Err(err) => {
                let args = vec![
                    "--flat-playlist".into(),
                    "-J".into(),
                    yt_playlist_url(playlist_id),
                ];
                self.run_yt_dlp_fallback(args, &cancel, err, |raw| {
                    parse_yt_dlp_playlist(raw, playlist_id)
                })
                .await
            }
        }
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
        if track_id.trim().is_empty() {
            return Err(ProviderError::track_not_found("youtube_music", track_id));
        }

        let format_selector = yt_dlp_format_selector(quality);
        let raw = self
            .run_yt_dlp_json(
                vec![
                    "--no-playlist".to_string(),
                    "-j".to_string(),
                    "-f".to_string(),
                    format_selector.to_string(),
                    yt_track_url(track_id),
                ],
                &cancel_token,
            )
            .await?;

        build_stream_spec_from_json(self.provider_id(), track_id, quality, &raw)
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        let start = Instant::now();
        let cfg = self.config.read().await.clone();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let has_cookie_auth = load_cookie_auth(
            cfg.cookies_file.as_deref(),
            cfg.cookies_header.as_deref(),
            now_secs,
        )
        .is_some();
        let has_browser_auth = cfg
            .cookies_from_browser
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let authenticated = has_cookie_auth || cfg.cookies_file.is_some() || has_browser_auth;
        let (healthy, detail) = format_health_detail(&cfg, has_cookie_auth, has_browser_auth);
        Ok(ProviderHealth {
            provider_id: self.provider_id().to_string(),
            healthy,
            authenticated,
            latency_ms: start.elapsed().as_millis() as u64,
            detail: Some(detail),
        })
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        let cancel = CancellationToken::new();
        let epoch = self.refresh_gate.current_epoch();
        self.refresh_once_inner(epoch, &cancel).await
    }
}
