use std::sync::Arc;

use core_types::{ScrobbleBacklogEntry, ScrobbleServiceKind, ScrobbleTrackPayload};
use serde_json::{Map, Value, json};

use crate::http::{HttpRequest, HttpTransport, endpoint_url};

use super::rules::{ScrobbleDispatchError, ScrobbleItemOutcome};

pub const LISTENBRAINZ_BATCH_LIMIT: usize = 50;

fn user_agent() -> String {
    format!(
        "LuminaAudio/{} (https://github.com/lumina-audio)",
        env!("CARGO_PKG_VERSION")
    )
}

fn build_track_metadata_json(payload: &ScrobbleTrackPayload) -> Value {
    let mut additional = Map::new();
    additional.insert("media_player".to_string(), json!("Lumina Audio"));
    additional.insert("submission_client".to_string(), json!("Lumina Audio"));
    additional.insert(
        "submission_client_version".to_string(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    if payload.duration_secs > 0 {
        additional.insert(
            "duration_ms".to_string(),
            json!(u64::from(payload.duration_secs) * 1000),
        );
    }
    if let Some(num) = payload.track_number.filter(|&n| n > 0) {
        additional.insert("tracknumber".to_string(), json!(num));
    }
    if let Some(mbid) = payload
        .mbid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        additional.insert("recording_mbid".to_string(), json!(mbid));
    }
    if let Some(isrc) = payload
        .isrc
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        additional.insert("isrc".to_string(), json!(isrc));
    }

    let mut meta = Map::new();
    meta.insert("artist_name".to_string(), json!(payload.artist.trim()));
    meta.insert("track_name".to_string(), json!(payload.track.trim()));
    if let Some(album) = payload
        .album
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        meta.insert("release_name".to_string(), json!(album));
    }
    meta.insert("additional_info".to_string(), Value::Object(additional));
    Value::Object(meta)
}

fn classify_http_failure(status: u16, body: &str) -> ScrobbleDispatchError {
    let msg = format!("ListenBrainz HTTP {status}: {body}");
    if status == 408 || status == 429 || status >= 500 {
        ScrobbleDispatchError::Transient(msg)
    } else {
        ScrobbleDispatchError::Permanent(msg)
    }
}

pub struct ListenBrainzClient {
    base_url: String,
    token: String,
    transport: Arc<dyn HttpTransport>,
}

impl ListenBrainzClient {
    pub fn new(
        base_url: impl Into<String>,
        token: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        let raw_base = base_url.into();
        let resolved_base = if raw_base.trim().is_empty() {
            ScrobbleServiceKind::ListenBrainz
                .default_base_url()
                .to_string()
        } else {
            raw_base.trim().trim_end_matches('/').to_string()
        };
        Self {
            base_url: resolved_base,
            token: token.into().trim().to_string(),
            transport,
        }
    }

    pub async fn validate_token(&self) -> Result<String, ScrobbleDispatchError> {
        let url = endpoint_url(&self.base_url, "/1/validate-token");
        let req = HttpRequest::get(url)
            .with_header("Authorization", format!("Token {}", self.token))
            .with_header("User-Agent", user_agent());
        let resp = self
            .transport
            .execute(req)
            .await
            .map_err(|e| ScrobbleDispatchError::Transient(e.to_string()))?;

        if !(200..300).contains(&resp.status) {
            return Err(classify_http_failure(resp.status, &resp.body));
        }

        let json: Value = serde_json::from_str(&resp.body).map_err(|_| {
            ScrobbleDispatchError::Transient(format!(
                "Invalid ListenBrainz validate-token JSON: {}",
                resp.body
            ))
        })?;
        let valid = json.get("valid").and_then(|v| v.as_bool()).unwrap_or(false);
        if !valid {
            let reason = json
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Invalid ListenBrainz token");
            return Err(ScrobbleDispatchError::Permanent(reason.to_string()));
        }
        Ok(json
            .get("user_name")
            .and_then(|u| u.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string())
    }

    pub async fn update_now_playing(
        &self,
        payload: &ScrobbleTrackPayload,
    ) -> Result<(), ScrobbleDispatchError> {
        let body = json!({
            "listen_type": "playing_now",
            "payload": [{
                "track_metadata": build_track_metadata_json(payload),
            }],
        });
        let url = endpoint_url(&self.base_url, "/1/submit-listens");
        let req = HttpRequest::post_json(url, body.to_string())
            .with_header("Authorization", format!("Token {}", self.token))
            .with_header("User-Agent", user_agent());
        let resp = self
            .transport
            .execute(req)
            .await
            .map_err(|e| ScrobbleDispatchError::Transient(e.to_string()))?;
        if (200..300).contains(&resp.status) {
            Ok(())
        } else {
            Err(classify_http_failure(resp.status, &resp.body))
        }
    }

    pub async fn submit_scrobbles(
        &self,
        entries: &[ScrobbleBacklogEntry],
    ) -> Vec<ScrobbleItemOutcome> {
        let mut results = Vec::with_capacity(entries.len());
        let url = endpoint_url(&self.base_url, "/1/submit-listens");

        for chunk in entries.chunks(LISTENBRAINZ_BATCH_LIMIT) {
            let listen_type = if chunk.len() == 1 { "single" } else { "import" };
            let listens: Vec<Value> = chunk
                .iter()
                .map(|entry| {
                    let payload = entry.to_payload();
                    json!({
                        "listened_at": entry.timestamp,
                        "track_metadata": build_track_metadata_json(&payload),
                    })
                })
                .collect();

            let body = json!({
                "listen_type": listen_type,
                "payload": listens,
            });
            let req = HttpRequest::post_json(&url, body.to_string())
                .with_header("Authorization", format!("Token {}", self.token))
                .with_header("User-Agent", user_agent());

            match self.transport.execute(req).await {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    results.extend(std::iter::repeat_n(
                        ScrobbleItemOutcome::Accepted,
                        chunk.len(),
                    ));
                }
                Ok(resp) => {
                    let err = classify_http_failure(resp.status, &resp.body);
                    let outcome = match err {
                        ScrobbleDispatchError::Transient(msg) => {
                            ScrobbleItemOutcome::TransientError(msg)
                        }
                        ScrobbleDispatchError::Permanent(msg) => {
                            ScrobbleItemOutcome::PermanentError(msg)
                        }
                    };
                    results.extend(std::iter::repeat_n(outcome, chunk.len()));
                }
                Err(e) => {
                    results.extend(std::iter::repeat_n(
                        ScrobbleItemOutcome::TransientError(e.to_string()),
                        chunk.len(),
                    ));
                }
            }
        }
        results
    }
}
