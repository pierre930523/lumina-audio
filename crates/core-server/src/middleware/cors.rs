use axum::extract::DefaultBodyLimit;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderValue, Method};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, CorsLayer};
use url::Url;

pub const MAX_BODY_LIMIT_BYTES: usize = 10 * 1024 * 1024; // 10MB

fn normalize_origin(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    if !matches!(parsed.path(), "" | "/") {
        return None;
    }
    Some(parsed.origin().ascii_serialization())
}

/// Returns `true` only for strict loopback origins (`localhost`, `127.0.0.1`, `[::1]`)
/// or origins matching an explicit normalized whitelist entry.
pub fn is_origin_allowed(origin: &HeaderValue, extra_allowed: &[String]) -> bool {
    let Ok(raw) = origin.to_str() else {
        return false;
    };
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return false;
    }
    if matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) {
        return true;
    }
    let normalized = parsed.origin().ascii_serialization();
    extra_allowed.iter().any(|entry| {
        normalize_origin(entry)
            .as_deref()
            .is_some_and(|allowed| allowed == normalized)
    })
}

pub fn build_cors_layer() -> CorsLayer {
    build_cors_layer_with_origins(Vec::new())
}

pub fn build_cors_layer_with_origins(allowed_origins: Vec<String>) -> CorsLayer {
    let whitelist: Arc<Vec<String>> = Arc::new(
        allowed_origins
            .into_iter()
            .filter_map(|o| normalize_origin(&o))
            .collect(),
    );
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _req_parts| {
            is_origin_allowed(origin, whitelist.as_slice())
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([AUTHORIZATION, CONTENT_TYPE])
}

pub fn build_body_limit_layer() -> DefaultBodyLimit {
    DefaultBodyLimit::max(MAX_BODY_LIMIT_BYTES)
}
