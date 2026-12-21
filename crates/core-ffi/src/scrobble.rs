use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::Arc;
use std::time::Duration;

use core_db::SqlitePool;
use core_providers::ScrobbleManager;
use core_types::{ScrobbleServiceConfigureRequest, ScrobbleTrackPayload};

use crate::engine::{EngineState, get_engine};
use crate::error::{
    LUMINA_ERR_GENERAL, LUMINA_ERR_NULL_POINTER, LUMINA_OK, catch_unwind_ffi, set_last_error,
    string_to_c_char,
};

fn read_c_str<'a>(ptr: *const c_char, name: &str) -> anyhow::Result<&'a str> {
    if ptr.is_null() {
        anyhow::bail!("{name} is null");
    }
    Ok(unsafe { CStr::from_ptr(ptr) }.to_str()?)
}

pub(crate) fn init_scrobble_manager_for_pool(engine: &EngineState, pool: SqlitePool) {
    let mgr = Arc::new(ScrobbleManager::with_reqwest(
        pool,
        Arc::clone(&engine.scrobble_cred_store),
    ));
    if let Ok(mut lock) = engine.scrobble_manager.write() {
        *lock = Some(Arc::clone(&mgr));
    }
    engine.runtime.spawn(async move {
        if let Err(e) = mgr.flush_backlog(false).await {
            tracing::debug!("Startup scrobble backlog flush skipped: {e}");
        }
    });
}

pub(crate) fn ensure_scrobble_manager(
    engine: &EngineState,
) -> anyhow::Result<Arc<ScrobbleManager>> {
    if let Ok(guard) = engine.scrobble_manager.read()
        && let Some(ref mgr) = *guard
    {
        return Ok(Arc::clone(mgr));
    }

    let pool = crate::library::ensure_db_pool(engine)?;
    let mgr = Arc::new(ScrobbleManager::with_reqwest(
        pool,
        Arc::clone(&engine.scrobble_cred_store),
    ));
    if let Ok(mut guard) = engine.scrobble_manager.write() {
        *guard = Some(Arc::clone(&mgr));
    }
    Ok(mgr)
}

pub(crate) fn trigger_background_backlog_flush(engine: &EngineState, delay: Duration) {
    let Some(mgr) = engine.scrobble_manager.read().ok().and_then(|g| g.clone()) else {
        return;
    };
    engine.runtime.spawn(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Err(e) = mgr.flush_backlog(true).await {
            tracing::debug!("Network-recovery scrobble flush skipped: {e}");
        }
    });
}

/// Returns a JSON `ScrobbleStatusSnapshot`. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_get_status() -> *mut c_char {
    catch_unwind_ffi(std::ptr::null_mut(), "lumina_scrobble_get_status", || {
        let engine = get_engine();
        let mgr = ensure_scrobble_manager(&engine)?;
        let snapshot = engine
            .runtime
            .block_on(mgr.status_snapshot())
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let json_str = serde_json::to_string(&snapshot)?;
        Ok(string_to_c_char(&json_str))
    })
}

/// Configures a scrobble service (`lastfm`, `librefm`, `listenbrainz`, `maloja`)
/// storing secrets exclusively in OS Keyring (`KeyringStore`).
/// Returns `ScrobbleServiceStatus` JSON. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_configure_service(req_json: *const c_char) -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_scrobble_configure_service",
        || {
            let raw = read_c_str(req_json, "req_json")?;
            let req: ScrobbleServiceConfigureRequest = serde_json::from_str(raw)?;
            let engine = get_engine();
            let mgr = ensure_scrobble_manager(&engine)?;
            let status = engine
                .runtime
                .block_on(mgr.configure_service(req))
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let json_str = serde_json::to_string(&status)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}

/// Updates the scrobble threshold percentage (`50..=100`).
/// Returns updated `ScrobbleSettings` JSON. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_set_threshold(threshold_percent: c_int) -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_scrobble_set_threshold",
        || {
            if !(50..=100).contains(&threshold_percent) {
                anyhow::bail!(
                    "threshold_percent must be between 50 and 100 (got {threshold_percent})"
                );
            }
            let engine = get_engine();
            let mgr = ensure_scrobble_manager(&engine)?;
            let settings = engine
                .runtime
                .block_on(mgr.set_threshold_percent(threshold_percent as u8))
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let json_str = serde_json::to_string(&settings)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}

/// Dispatches a non-blocking "Now Playing" update to all enabled scrobble services.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_now_playing(payload_json: *const c_char) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_scrobble_now_playing", || {
        if payload_json.is_null() {
            set_last_error("payload_json is null");
            return Ok(LUMINA_ERR_NULL_POINTER);
        }
        let raw = read_c_str(payload_json, "payload_json")?;
        let payload: ScrobbleTrackPayload = serde_json::from_str(raw)?;
        let engine = get_engine();
        let mgr = ensure_scrobble_manager(&engine)?;
        engine.runtime.spawn(async move {
            let _ = mgr.send_now_playing(&payload).await;
        });
        Ok(LUMINA_OK)
    })
}

/// Enqueues a scrobble track into SQLite backlog and immediately flushes due items.
/// Returns `ScrobbleFlushReport` JSON. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_submit(payload_json: *const c_char) -> *mut c_char {
    catch_unwind_ffi(std::ptr::null_mut(), "lumina_scrobble_submit", || {
        let raw = read_c_str(payload_json, "payload_json")?;
        let payload: ScrobbleTrackPayload = serde_json::from_str(raw)?;
        let engine = get_engine();
        let mgr = ensure_scrobble_manager(&engine)?;
        let report = engine
            .runtime
            .block_on(mgr.submit_track(&payload))
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let json_str = serde_json::to_string(&report)?;
        Ok(string_to_c_char(&json_str))
    })
}

/// Immediately flushes all pending scrobble backlog items across enabled services.
/// Returns `ScrobbleFlushReport` JSON. Caller must free with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_scrobble_flush_backlog() -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_scrobble_flush_backlog",
        || {
            let engine = get_engine();
            let mgr = ensure_scrobble_manager(&engine)?;
            let report = engine
                .runtime
                .block_on(mgr.flush_backlog(true))
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let json_str = serde_json::to_string(&report)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_db::{MemoryCredentialStore, open_test_database};
    use core_providers::{HttpResponse, MockHttpTransport};
    use core_types::ScrobbleServiceKind;

    #[test]
    fn scrobble_ffi_null_guards_and_threshold_validation() {
        assert_eq!(
            lumina_scrobble_now_playing(std::ptr::null()),
            LUMINA_ERR_NULL_POINTER
        );
        assert!(lumina_scrobble_configure_service(std::ptr::null()).is_null());
        assert!(lumina_scrobble_submit(std::ptr::null()).is_null());
        assert!(lumina_scrobble_set_threshold(40).is_null());
        assert!(lumina_scrobble_set_threshold(105).is_null());
    }

    #[tokio::test]
    async fn scrobble_manager_roundtrip_under_ffi_runtime() {
        let pool = open_test_database().await.unwrap();
        let creds = Arc::new(MemoryCredentialStore::new());
        let transport = Arc::new(MockHttpTransport::new());
        transport
            .register_method_fn("POST", "/1/submit-listens", |_req| {
                Ok(HttpResponse::ok_json(r#"{"status":"ok"}"#))
            })
            .await;
        transport
            .register_method_fn("GET", "/1/validate-token", |_req| {
                Ok(HttpResponse::ok_json(
                    r#"{"valid":true,"user_name":"ffi_user"}"#,
                ))
            })
            .await;

        let mgr = ScrobbleManager::new(pool, creds, transport);
        let status = mgr
            .configure_service(ScrobbleServiceConfigureRequest {
                service: ScrobbleServiceKind::ListenBrainz,
                enabled: Some(true),
                base_url: None,
                username: None,
                api_key: None,
                api_secret: None,
                session_key: None,
                password: None,
                token: Some("tok-1".into()),
                clear_credentials: None,
            })
            .await
            .unwrap();
        assert!(status.configured);
        assert_eq!(status.username.as_deref(), Some("ffi_user"));

        let report = mgr
            .submit_track(&ScrobbleTrackPayload {
                artist: "Artist".into(),
                track: "Song".into(),
                album: None,
                album_artist: None,
                duration_secs: 180,
                track_number: None,
                timestamp: 1_700_005_000,
                mbid: None,
                isrc: None,
                source_track_id: None,
            })
            .await
            .unwrap();
        assert_eq!(report.submitted, 1);
        assert_eq!(report.remaining_pending, 0);
    }
}
