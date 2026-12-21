use std::sync::Arc;

use core_types::{ScrobbleBacklogEntry, ScrobbleTrackPayload};
use serde_json::{Map, Value, json};

use crate::http::{HttpRequest, HttpTransport, endpoint_url};

use super::rules::ScrobbleItemOutcome;

pub struct MalojaClient {
    base_url: String,
    api_key: String,
    transport: Arc<dyn HttpTransport>,
}

impl MalojaClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            api_key: api_key.into().trim().to_string(),
            transport,
        }
    }

    /// Maloja does not implement a "now playing" endpoint; no-op intentionally.
    pub async fn update_now_playing(&self, _payload: &ScrobbleTrackPayload) -> Result<(), String> {
        Ok(())
    }

    pub async fn submit_scrobbles(
        &self,
        entries: &[ScrobbleBacklogEntry],
    ) -> Vec<ScrobbleItemOutcome> {
        if self.base_url.is_empty() {
            return vec![
                ScrobbleItemOutcome::PermanentError(
                    "Maloja base_url is not configured".to_string()
                );
                entries.len()
            ];
        }

        let url = endpoint_url(&self.base_url, "/apis/mlj_1/newscrobble");
        let mut outcomes = Vec::with_capacity(entries.len());

        for entry in entries {
            let mut body = Map::new();
            body.insert("key".to_string(), json!(self.api_key));
            body.insert("artist".to_string(), json!(entry.artist.trim()));
            body.insert("title".to_string(), json!(entry.track.trim()));
            body.insert("time".to_string(), json!(entry.timestamp));
            if entry.duration_secs > 0 {
                body.insert("length".to_string(), json!(entry.duration_secs));
            }
            if let Some(album) = entry
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                body.insert("album".to_string(), json!(album));
            }
            if let Some(aa) = entry
                .album_artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                body.insert("albumartists".to_string(), json!([aa]));
            }

            let req = HttpRequest::post_json(&url, Value::Object(body).to_string());
            match self.transport.execute(req).await {
                Ok(resp) => {
                    if resp.status == 408 || resp.status == 429 || resp.status >= 500 {
                        outcomes.push(ScrobbleItemOutcome::TransientError(format!(
                            "Maloja HTTP {}: {}",
                            resp.status, resp.body
                        )));
                        break;
                    }
                    if !(200..300).contains(&resp.status) {
                        outcomes.push(ScrobbleItemOutcome::PermanentError(format!(
                            "Maloja HTTP {}: {}",
                            resp.status, resp.body
                        )));
                        continue;
                    }

                    let parsed = serde_json::from_str::<Value>(&resp.body).ok();
                    let status_fail = parsed
                        .as_ref()
                        .and_then(|v| v.get("status"))
                        .and_then(|s| s.as_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case("failure"));
                    let has_err = parsed.as_ref().and_then(|v| v.get("error")).is_some();

                    if status_fail || has_err {
                        let msg = parsed
                            .as_ref()
                            .and_then(|v| {
                                v.get("error")
                                    .and_then(|e| {
                                        e.get("desc")
                                            .and_then(|d| d.as_str())
                                            .or_else(|| e.as_str())
                                    })
                                    .or_else(|| v.get("desc").and_then(|d| d.as_str()))
                            })
                            .unwrap_or(&resp.body);
                        outcomes.push(ScrobbleItemOutcome::PermanentError(format!(
                            "Maloja error: {msg}"
                        )));
                    } else {
                        outcomes.push(ScrobbleItemOutcome::Accepted);
                    }
                }
                Err(e) => {
                    outcomes.push(ScrobbleItemOutcome::TransientError(e.to_string()));
                    break;
                }
            }
        }
        outcomes
    }
}
