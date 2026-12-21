use std::collections::BTreeMap;
use std::sync::Arc;

use core_types::{ScrobbleBacklogEntry, ScrobbleServiceKind, ScrobbleTrackPayload};

use crate::http::{HttpRequest, HttpTransport};
use crate::qobuz::md5_hex;

use super::rules::{ScrobbleDispatchError, ScrobbleItemOutcome};

pub const AUDIOSCROBBLER_BATCH_LIMIT: usize = 50;

pub fn sign_params(params: &BTreeMap<String, String>, api_secret: &str) -> String {
    let mut payload = String::new();
    for (k, v) in params {
        if k == "format" || k == "callback" || k == "api_sig" {
            continue;
        }
        payload.push_str(k);
        payload.push_str(v);
    }
    payload.push_str(api_secret);
    md5_hex(payload.as_bytes())
}

pub fn classify_audioscrobbler_error(code: i64, message: &str) -> ScrobbleDispatchError {
    let formatted = format!("AudioScrobbler error {code}: {message}");
    match code {
        8 | 11 | 16 | 29 => ScrobbleDispatchError::Transient(formatted),
        _ => ScrobbleDispatchError::Permanent(formatted),
    }
}

pub struct AudioScrobblerClient {
    service: ScrobbleServiceKind,
    base_url: String,
    api_key: String,
    api_secret: String,
    transport: Arc<dyn HttpTransport>,
}

impl AudioScrobblerClient {
    pub fn new(
        service: ScrobbleServiceKind,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        api_secret: impl Into<String>,
        transport: Arc<dyn HttpTransport>,
    ) -> Self {
        let raw_base = base_url.into();
        let resolved_base = if raw_base.trim().is_empty() {
            service.default_base_url().to_string()
        } else {
            raw_base.trim().to_string()
        };
        Self {
            service,
            base_url: resolved_base,
            api_key: api_key.into(),
            api_secret: api_secret.into(),
            transport,
        }
    }

    async fn post_signed(
        &self,
        mut params: BTreeMap<String, String>,
    ) -> Result<serde_json::Value, ScrobbleDispatchError> {
        params.insert("api_key".to_string(), self.api_key.clone());
        let sig = sign_params(&params, &self.api_secret);
        params.insert("api_sig".to_string(), sig);
        params.insert("format".to_string(), "json".to_string());

        let pairs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let req = HttpRequest::post_form(&self.base_url, &pairs);
        let resp = self
            .transport
            .execute(req)
            .await
            .map_err(|e| ScrobbleDispatchError::Transient(format!("{}: {e}", self.service)))?;

        let parsed_json = serde_json::from_str::<serde_json::Value>(&resp.body).ok();
        if let Some(code) = parsed_json
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|e| e.as_i64())
        {
            let msg = parsed_json
                .as_ref()
                .and_then(|v| v.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Unknown AudioScrobbler API error");
            return Err(classify_audioscrobbler_error(code, msg));
        }

        if resp.status == 408 || resp.status == 429 || resp.status >= 500 {
            return Err(ScrobbleDispatchError::Transient(format!(
                "HTTP {} from {}: {}",
                resp.status, self.service, resp.body
            )));
        }
        if !(200..300).contains(&resp.status) {
            return Err(ScrobbleDispatchError::Permanent(format!(
                "HTTP {} from {}: {}",
                resp.status, self.service, resp.body
            )));
        }

        parsed_json.ok_or_else(|| {
            ScrobbleDispatchError::Transient(format!(
                "Invalid JSON response from {}: {}",
                self.service, resp.body
            ))
        })
    }

    pub async fn get_mobile_session(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(String, String), ScrobbleDispatchError> {
        let mut params = BTreeMap::new();
        params.insert("method".to_string(), "auth.getMobileSession".to_string());
        params.insert("username".to_string(), username.trim().to_string());
        params.insert("password".to_string(), password.to_string());

        let json = self.post_signed(params).await?;
        let session = json.get("session").ok_or_else(|| {
            ScrobbleDispatchError::Permanent("Missing 'session' in auth response".to_string())
        })?;
        let key = session
            .get("key")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ScrobbleDispatchError::Permanent("Missing session key in auth response".to_string())
            })?
            .to_string();
        let name = session
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(username.trim())
            .to_string();
        Ok((key, name))
    }

    pub async fn update_now_playing(
        &self,
        session_key: &str,
        payload: &ScrobbleTrackPayload,
    ) -> Result<(), ScrobbleDispatchError> {
        let mut params = BTreeMap::new();
        params.insert("method".to_string(), "track.updateNowPlaying".to_string());
        params.insert("sk".to_string(), session_key.to_string());
        params.insert("artist".to_string(), payload.artist.trim().to_string());
        params.insert("track".to_string(), payload.track.trim().to_string());
        if payload.duration_secs > 0 {
            params.insert("duration".to_string(), payload.duration_secs.to_string());
        }
        if let Some(album) = payload
            .album
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.insert("album".to_string(), album.to_string());
        }
        if let Some(aa) = payload
            .album_artist
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.insert("albumArtist".to_string(), aa.to_string());
        }
        if let Some(num) = payload.track_number.filter(|&n| n > 0) {
            params.insert("trackNumber".to_string(), num.to_string());
        }
        if let Some(mbid) = payload
            .mbid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            params.insert("mbid".to_string(), mbid.to_string());
        }

        let _ = self.post_signed(params).await?;
        Ok(())
    }

    pub async fn submit_scrobbles(
        &self,
        session_key: &str,
        entries: &[ScrobbleBacklogEntry],
    ) -> Vec<ScrobbleItemOutcome> {
        let mut results = Vec::with_capacity(entries.len());
        for chunk in entries.chunks(AUDIOSCROBBLER_BATCH_LIMIT) {
            let mut params = BTreeMap::new();
            params.insert("method".to_string(), "track.scrobble".to_string());
            params.insert("sk".to_string(), session_key.to_string());

            for (idx, entry) in chunk.iter().enumerate() {
                params.insert(format!("artist[{idx}]"), entry.artist.clone());
                params.insert(format!("track[{idx}]"), entry.track.clone());
                params.insert(format!("timestamp[{idx}]"), entry.timestamp.to_string());
                if entry.duration_secs > 0 {
                    params.insert(format!("duration[{idx}]"), entry.duration_secs.to_string());
                }
                if let Some(album) = entry
                    .album
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    params.insert(format!("album[{idx}]"), album.to_string());
                }
                if let Some(aa) = entry
                    .album_artist
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    params.insert(format!("albumArtist[{idx}]"), aa.to_string());
                }
                if let Some(num) = entry.track_number.filter(|&n| n > 0) {
                    params.insert(format!("trackNumber[{idx}]"), num.to_string());
                }
                if let Some(mbid) = entry
                    .mbid
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    params.insert(format!("mbid[{idx}]"), mbid.to_string());
                }
            }

            match self.post_signed(params).await {
                Ok(json) => {
                    let parsed = extract_chunk_outcomes(&json, chunk.len());
                    results.extend(parsed);
                }
                Err(ScrobbleDispatchError::Transient(msg)) => {
                    results.extend(std::iter::repeat_n(
                        ScrobbleItemOutcome::TransientError(msg),
                        chunk.len(),
                    ));
                }
                Err(ScrobbleDispatchError::Permanent(msg)) => {
                    results.extend(std::iter::repeat_n(
                        ScrobbleItemOutcome::PermanentError(msg),
                        chunk.len(),
                    ));
                }
            }
        }
        results
    }
}

fn parse_single_scrobble_node(node: &serde_json::Value) -> ScrobbleItemOutcome {
    let ignored = node.get("ignoredMessage");
    let code_str = ignored.and_then(|im| {
        im.get("code").and_then(|c| {
            c.as_str()
                .map(str::to_string)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
        })
    });
    match code_str.as_deref() {
        None | Some("0") | Some("") => ScrobbleItemOutcome::Accepted,
        Some(other) => {
            let reason = ignored
                .and_then(|im| im.get("#text"))
                .and_then(|t| t.as_str())
                .unwrap_or("Scrobble ignored by server");
            ScrobbleItemOutcome::PermanentError(format!("Ignored (code {other}): {reason}"))
        }
    }
}

fn extract_chunk_outcomes(json: &serde_json::Value, expected: usize) -> Vec<ScrobbleItemOutcome> {
    let Some(scrobbles) = json.get("scrobbles") else {
        return vec![ScrobbleItemOutcome::Accepted; expected];
    };
    let Some(raw) = scrobbles.get("scrobble") else {
        return vec![ScrobbleItemOutcome::Accepted; expected];
    };
    match raw {
        serde_json::Value::Array(items) => {
            let mut out: Vec<ScrobbleItemOutcome> =
                items.iter().map(parse_single_scrobble_node).collect();
            while out.len() < expected {
                out.push(ScrobbleItemOutcome::Accepted);
            }
            out.truncate(expected);
            out
        }
        serde_json::Value::Object(_) => {
            let first = parse_single_scrobble_node(raw);
            let mut out = Vec::with_capacity(expected);
            for i in 0..expected {
                if i == 0 {
                    out.push(first.clone());
                } else {
                    out.push(ScrobbleItemOutcome::Accepted);
                }
            }
            out
        }
        _ => vec![ScrobbleItemOutcome::Accepted; expected],
    }
}
