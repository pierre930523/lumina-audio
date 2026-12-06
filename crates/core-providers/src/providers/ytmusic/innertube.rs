use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use super::innertube_auth::load_cookie_auth;
use super::models::YtMusicConfig;
use crate::error::ProviderError;
use crate::http::{HttpRequest, HttpResponse, HttpTransport, ReqwestHttpTransport, endpoint_url};
use crate::resilience::{parse_retry_after, send_http_with_retry};

pub const DEFAULT_INNERTUBE_BASE_URL: &str = "https://music.youtube.com";
pub(super) const WEB_REMIX_CLIENT_NAME: &str = "WEB_REMIX";
pub(super) const WEB_REMIX_CLIENT_NAME_HEADER: &str = "67";
pub(super) const WEB_REMIX_CLIENT_VERSION: &str = "1.20241120.01.00";
pub(super) const DEFAULT_DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Pure-Rust YouTube Music InnerTube HTTP client (`WEB_REMIX` client context).
pub struct InnerTubeClient {
    transport: Arc<dyn HttpTransport>,
    visitor_data: RwLock<Option<String>>,
}

impl InnerTubeClient {
    pub fn new(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            transport,
            visitor_data: RwLock::new(None),
        }
    }

    pub fn live() -> Self {
        Self::new(Arc::new(ReqwestHttpTransport::new()))
    }

    pub async fn post_search(
        &self,
        cfg: &YtMusicConfig,
        query: &str,
        params: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        let mut payload = Map::new();
        payload.insert("query".to_string(), Value::String(query.to_string()));
        if let Some(p) = params.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("params".to_string(), Value::String(p.to_string()));
        }
        self.post_endpoint(cfg, "search", &[], payload, cancel)
            .await
    }

    pub async fn post_browse(
        &self,
        cfg: &YtMusicConfig,
        browse_id: &str,
        continuation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        let mut payload = Map::new();
        payload.insert("browseId".to_string(), Value::String(browse_id.to_string()));
        let mut query = Vec::new();
        if let Some(cont) = continuation.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("continuation".to_string(), Value::String(cont.to_string()));
            query.push(("ctoken", cont.to_string()));
            query.push(("continuation", cont.to_string()));
        }
        self.post_endpoint(cfg, "browse", &query, payload, cancel)
            .await
    }

    pub async fn post_next(
        &self,
        cfg: &YtMusicConfig,
        video_id: &str,
        playlist_id: Option<&str>,
        continuation: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        let mut payload = Map::new();
        payload.insert("videoId".to_string(), Value::String(video_id.to_string()));
        payload.insert("isAudioOnly".to_string(), Value::Bool(true));
        if let Some(pl) = playlist_id.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("playlistId".to_string(), Value::String(pl.to_string()));
        }
        let mut query = Vec::new();
        if let Some(cont) = continuation.map(str::trim).filter(|s| !s.is_empty()) {
            payload.insert("continuation".to_string(), Value::String(cont.to_string()));
            query.push(("ctoken", cont.to_string()));
            query.push(("continuation", cont.to_string()));
        }
        self.post_endpoint(cfg, "next", &query, payload, cancel)
            .await
    }

    pub async fn post_player(
        &self,
        cfg: &YtMusicConfig,
        video_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        let mut payload = Map::new();
        payload.insert("videoId".to_string(), Value::String(video_id.to_string()));
        self.post_endpoint(cfg, "player", &[], payload, cancel)
            .await
    }

    pub async fn post_endpoint(
        &self,
        cfg: &YtMusicConfig,
        endpoint: &str,
        query: &[(&str, String)],
        mut payload: Map<String, Value>,
        cancel: &CancellationToken,
    ) -> Result<Value, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let base_url = cfg
            .innertube_base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_INNERTUBE_BASE_URL);
        let origin = base_url.trim_end_matches('/');
        let url = endpoint_url(origin, &format!("youtubei/v1/{endpoint}"));

        let hl = cfg
            .innertube_hl
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("en");
        let gl = cfg
            .innertube_gl
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("US");

        let cached_vd = self.visitor_data.read().await.clone();
        let mut client_obj = Map::new();
        client_obj.insert("clientName".to_string(), json!(WEB_REMIX_CLIENT_NAME));
        client_obj.insert("clientVersion".to_string(), json!(WEB_REMIX_CLIENT_VERSION));
        client_obj.insert("hl".to_string(), json!(hl));
        client_obj.insert("gl".to_string(), json!(gl));
        if let Some(ref vd) = cached_vd {
            client_obj.insert("visitorData".to_string(), json!(vd));
        }

        payload.insert(
            "context".to_string(),
            Value::Object(Map::from_iter([(
                "client".to_string(),
                Value::Object(client_obj),
            )])),
        );

        let body = serde_json::to_string(&Value::Object(payload)).map_err(|e| {
            ProviderError::Network(format!("Failed to serialize InnerTube payload: {e}"))
        })?;

        let user_agent = cfg
            .user_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_DESKTOP_USER_AGENT);

        let mut req = HttpRequest::post_json(url, body)
            .with_query("prettyPrint", "false")
            .with_header("Origin", origin)
            .with_header("X-Origin", origin)
            .with_header("Referer", format!("{origin}/"))
            .with_header("X-Youtube-Client-Name", WEB_REMIX_CLIENT_NAME_HEADER)
            .with_header("X-Youtube-Client-Version", WEB_REMIX_CLIENT_VERSION)
            .with_header("User-Agent", user_agent);

        for (k, v) in query {
            req = req.with_query(*k, v.clone());
        }
        if let Some(ref vd) = cached_vd {
            req = req.with_header("X-Goog-Visitor-Id", vd.clone());
        }

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(auth) = load_cookie_auth(
            cfg.cookies_file.as_deref(),
            cfg.cookies_header.as_deref(),
            now_secs,
        ) {
            req = req
                .with_header("Cookie", auth.cookie_header.clone())
                .with_header("X-Goog-AuthUser", "0")
                .with_header("Authorization", auth.authorization_header(now_secs, origin));
        }

        let resp =
            send_http_with_retry(self.transport.as_ref(), &req, &cfg.retry_policy, cancel).await?;
        map_innertube_status(&resp, endpoint)?;

        let json: Value = serde_json::from_str(&resp.body).map_err(|e| {
            ProviderError::Network(format!(
                "Failed to parse InnerTube '{endpoint}' JSON response: {e}"
            ))
        })?;

        if let Some(vd) = json
            .get("responseContext")
            .and_then(|rc| rc.get("visitorData"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.visitor_data.write().await = Some(vd.to_string());
        }

        Ok(json)
    }
}

fn map_innertube_status(resp: &HttpResponse, endpoint: &str) -> Result<(), ProviderError> {
    let lower = resp.body.to_ascii_lowercase();
    let is_geo = lower.contains("not available in your country")
        || lower.contains("region")
        || lower.contains("geo-block")
        || lower.contains("geoblock");

    match resp.status {
        200..=299 => Ok(()),
        401 => Err(ProviderError::AuthExpired(format!(
            "YouTube Music InnerTube '{endpoint}' unauthorized (HTTP 401)"
        ))),
        403 if is_geo => Err(ProviderError::RegionBlocked(format!(
            "YouTube Music InnerTube '{endpoint}' region blocked (HTTP 403)"
        ))),
        403 => Err(ProviderError::AuthExpired(format!(
            "YouTube Music InnerTube '{endpoint}' forbidden (HTTP 403)"
        ))),
        404 => Err(ProviderError::AlbumNotFound(format!(
            "YouTube Music InnerTube '{endpoint}' resource not found (HTTP 404)"
        ))),
        429 => Err(ProviderError::rate_limited(
            format!("YouTube Music InnerTube '{endpoint}' rate limited (HTTP 429)"),
            resp.header("retry-after").and_then(parse_retry_after),
        )),
        451 => Err(ProviderError::RegionBlocked(format!(
            "YouTube Music InnerTube '{endpoint}' region blocked (HTTP 451)"
        ))),
        _ => Err(ProviderError::Network(format!(
            "YouTube Music InnerTube '{endpoint}' failed (HTTP {}): {}",
            resp.status, resp.body
        ))),
    }
}
