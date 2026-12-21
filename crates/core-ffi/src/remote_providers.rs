use std::ffi::CStr;
use std::os::raw::c_char;

use core_providers::{JellyfinConfig, OpenSubsonicConfig, RemoteServerTestResult};
use core_types::ProviderKind;
use serde::Deserialize;

use crate::engine::get_engine;
use crate::error::{catch_unwind_ffi, set_last_error, string_to_c_char};

#[derive(Debug, Deserialize)]
pub(crate) struct OpenSubsonicCfgJson {
    pub(crate) base_url: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) legacy_plain_auth: Option<bool>,
    pub(crate) client_name: Option<String>,
    pub(crate) allow_invalid_certs: Option<bool>,
    pub(crate) verify: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct JellyfinCfgJson {
    pub(crate) base_url: Option<String>,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) user_id: Option<String>,
    pub(crate) verify: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RemoteBrowseRequestJson {
    action: String,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    album_id: Option<String>,
    playlist_id: Option<String>,
}

pub(crate) fn build_opensubsonic_config(
    req: OpenSubsonicCfgJson,
) -> anyhow::Result<OpenSubsonicConfig> {
    let base_url = req
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("OpenSubsonic base_url is required"))?;
    let mut cfg = if let Some(key) = req.api_key.filter(|s| !s.trim().is_empty()) {
        OpenSubsonicConfig::with_api_key(base_url, key.trim())
    } else {
        OpenSubsonicConfig {
            base_url,
            username: req.username.unwrap_or_default().trim().to_string(),
            password: req.password.filter(|s| !s.is_empty()),
            api_key: None,
            legacy_plain_auth: req.legacy_plain_auth.unwrap_or(false),
            client_name: req
                .client_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "LuminaAudio".to_string()),
            allow_invalid_certs: req.allow_invalid_certs.unwrap_or(false),
        }
    };
    if let Some(allow) = req.allow_invalid_certs {
        cfg.allow_invalid_certs = allow;
    }
    if let Some(legacy) = req.legacy_plain_auth {
        cfg.legacy_plain_auth = legacy;
    }
    Ok(cfg)
}

pub(crate) fn build_jellyfin_config(req: JellyfinCfgJson) -> anyhow::Result<JellyfinConfig> {
    let base_url = req
        .base_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Jellyfin base_url is required"))?;
    let mut cfg = if let Some(key) = req.api_key.filter(|s| !s.trim().is_empty()) {
        JellyfinConfig::with_api_key(base_url, key.trim(), req.user_id)
    } else {
        JellyfinConfig::with_credentials(
            base_url,
            req.username.unwrap_or_default().trim(),
            req.password.unwrap_or_default(),
        )
    };
    if cfg.username.as_deref().is_some_and(|s| s.is_empty()) {
        cfg.username = None;
    }
    if cfg.password.as_deref().is_some_and(|s| s.is_empty()) {
        cfg.password = None;
    }
    Ok(cfg)
}

/// Tests connectivity and credentials for a self-hosted remote provider (`opensubsonic`, `jellyfin`).
/// Returns a JSON `RemoteServerTestResult`. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_provider_test_connection(
    provider_kind: *const c_char,
    config_json: *const c_char,
) -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_provider_test_connection",
        || {
            if provider_kind.is_null() || config_json.is_null() {
                set_last_error("provider_kind or config_json is null");
                return Ok(std::ptr::null_mut());
            }
            let kind_str = unsafe { CStr::from_ptr(provider_kind).to_str()? };
            let cfg_str = unsafe { CStr::from_ptr(config_json).to_str()? };
            let kind: ProviderKind = kind_str
                .parse()
                .map_err(|e: core_types::ValidationError| anyhow::anyhow!(e.to_string()))?;

            let engine = get_engine();
            let res: RemoteServerTestResult = engine.runtime.block_on(async {
                match kind {
                    ProviderKind::OpenSubsonic => {
                        let req: OpenSubsonicCfgJson = serde_json::from_str(cfg_str)?;
                        let cfg = build_opensubsonic_config(req)?;
                        match engine
                            .provider_manager
                            .test_opensubsonic_connection(cfg)
                            .await
                        {
                            Ok(r) => Ok(r),
                            Err(e) => Ok(RemoteServerTestResult {
                                ok: false,
                                server_name: None,
                                server_version: None,
                                api_version: None,
                                open_subsonic: false,
                                latency_ms: 0,
                                detail: Some(e.to_string()),
                            }),
                        }
                    }
                    ProviderKind::Jellyfin => {
                        let req: JellyfinCfgJson = serde_json::from_str(cfg_str)?;
                        let cfg = build_jellyfin_config(req)?;
                        match engine.provider_manager.test_jellyfin_connection(cfg).await {
                            Ok(r) => Ok(r),
                            Err(e) => Ok(RemoteServerTestResult {
                                ok: false,
                                server_name: None,
                                server_version: None,
                                api_version: None,
                                open_subsonic: false,
                                latency_ms: 0,
                                detail: Some(e.to_string()),
                            }),
                        }
                    }
                    _ => Err(anyhow::anyhow!(
                        "Provider '{kind}' does not support remote connection test"
                    )),
                }
            })?;

            let json_str = serde_json::to_string(&res)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}

/// Browses or searches a configured OpenSubsonic/Jellyfin server (`search`, `albums`,
/// `album_tracks`, `playlists`, `playlist_tracks`). Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_provider_remote_browse(
    provider_kind: *const c_char,
    request_json: *const c_char,
) -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_provider_remote_browse",
        || {
            if provider_kind.is_null() || request_json.is_null() {
                set_last_error("provider_kind or request_json is null");
                return Ok(std::ptr::null_mut());
            }
            let kind_str = unsafe { CStr::from_ptr(provider_kind).to_str()? };
            let req_str = unsafe { CStr::from_ptr(request_json).to_str()? };
            let kind: ProviderKind = kind_str
                .parse()
                .map_err(|e: core_types::ValidationError| anyhow::anyhow!(e.to_string()))?;
            let req: RemoteBrowseRequestJson = serde_json::from_str(req_str)?;

            let engine = get_engine();
            let val = engine.runtime.block_on(async {
                match req.action.trim().to_ascii_lowercase().as_str() {
                    "search" => {
                        let res = engine
                            .provider_manager
                            .remote_search(
                                kind,
                                req.query.as_deref().unwrap_or(""),
                                req.limit.unwrap_or(25),
                            )
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        Ok(serde_json::to_value(res)?)
                    }
                    "albums" => {
                        let albums = engine
                            .provider_manager
                            .remote_list_albums(
                                kind,
                                req.limit.unwrap_or(50),
                                req.offset.unwrap_or(0),
                            )
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        Ok(serde_json::to_value(albums)?)
                    }
                    "album_tracks" => {
                        let aid = req
                            .album_id
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| anyhow::anyhow!("album_id is required"))?;
                        let (album, tracks) = engine
                            .provider_manager
                            .remote_get_album_tracks(kind, aid)
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        Ok(serde_json::json!({ "album": album, "tracks": tracks }))
                    }
                    "playlists" => {
                        let playlists = engine
                            .provider_manager
                            .remote_list_playlists(kind)
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        Ok(serde_json::to_value(playlists)?)
                    }
                    "playlist_tracks" => {
                        let pid = req
                            .playlist_id
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| anyhow::anyhow!("playlist_id is required"))?;
                        let playlist = engine
                            .provider_manager
                            .remote_get_playlist(kind, pid)
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                        Ok(serde_json::to_value(playlist)?)
                    }
                    other => Err(anyhow::anyhow!("Unsupported remote browse action: {other}")),
                }
            })?;

            let json_str = serde_json::to_string(&val)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}
