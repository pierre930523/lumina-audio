mod format;
#[cfg(test)]
mod tests;
mod worker;

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::{Arc, Mutex, OnceLock};

use core_providers::PublicCoverArtLookup;

use crate::engine::get_engine;
use crate::error::{
    LUMINA_ERR_GENERAL, LUMINA_ERR_INVALID_UTF8, LUMINA_ERR_NULL_POINTER, LUMINA_OK,
    catch_unwind_ffi, set_last_error,
};

use self::format::{
    DEFAULT_DISCORD_CLIENT_ID, DiscordPlaybackStatus, DiscordPresenceUpdateInput,
    DiscordRpcConfigInput,
};
use self::worker::{DiscordRpcWorker, DiscordWorkerTiming, RealDiscordIpcTransport};

static DISCORD_COVER_LOOKUP: OnceLock<Arc<PublicCoverArtLookup>> = OnceLock::new();
static GLOBAL_DISCORD_RPC: OnceLock<Mutex<DiscordRpcHost>> = OnceLock::new();

#[derive(Default)]
struct DiscordRpcHost {
    config: DiscordRpcConfigInput,
    worker: Option<DiscordRpcWorker>,
}

fn cover_lookup() -> Arc<PublicCoverArtLookup> {
    Arc::clone(DISCORD_COVER_LOOKUP.get_or_init(|| Arc::new(PublicCoverArtLookup::live())))
}

fn resolve_client_id(config: &DiscordRpcConfigInput) -> String {
    if let Some(ref custom) = config.client_id {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(env_id) = std::env::var("LUMINA_DISCORD_CLIENT_ID") {
        let trimmed = env_id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_DISCORD_CLIENT_ID.to_string()
}

fn host_mutex() -> &'static Mutex<DiscordRpcHost> {
    GLOBAL_DISCORD_RPC.get_or_init(|| Mutex::new(DiscordRpcHost::default()))
}

impl DiscordRpcHost {
    fn ensure_worker(&mut self) -> &DiscordRpcWorker {
        if self.worker.is_none() {
            let client_id = resolve_client_id(&self.config);
            let lookup = cover_lookup();
            let engine = get_engine();
            let worker = DiscordRpcWorker::spawn(
                self.config.clone(),
                client_id,
                DiscordWorkerTiming::default(),
                Box::new(|id| Box::new(RealDiscordIpcTransport::new(id.to_string()))),
                Box::new(move |artist, album, title| {
                    let title_opt = (!title.trim().is_empty()).then_some(title);
                    engine
                        .runtime
                        .block_on(lookup.lookup_cover_url(artist, album, title_opt))
                        .map(|r| r.url)
                }),
            );
            self.worker = Some(worker);
        }
        self.worker.as_ref().expect("discord worker initialized")
    }

    fn set_config(&mut self, config: DiscordRpcConfigInput) {
        let client_id = resolve_client_id(&config);
        self.config = config.clone();
        if config.enabled {
            let worker = self.ensure_worker();
            worker.set_config(config, client_id);
        } else if let Some(ref worker) = self.worker {
            worker.set_config(config, client_id);
        }
    }

    fn update(&mut self, input: DiscordPresenceUpdateInput) {
        if !self.config.enabled {
            return;
        }
        if self.worker.is_none()
            && DiscordPlaybackStatus::from_str_lossy(&input.status)
                == DiscordPlaybackStatus::Stopped
        {
            return;
        }
        let worker = self.ensure_worker();
        worker.update(input);
    }

    fn shutdown(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown();
        }
    }
}

fn read_json_c_str<'a>(ptr: *const c_char, fn_name: &str) -> Result<&'a str, c_int> {
    if ptr.is_null() {
        set_last_error(format!("null pointer passed to {fn_name}"));
        return Err(LUMINA_ERR_NULL_POINTER);
    }
    match unsafe { CStr::from_ptr(ptr) }.to_str() {
        Ok(s) => Ok(s),
        Err(e) => {
            set_last_error(format!("invalid UTF-8 in {fn_name}: {e}"));
            Err(LUMINA_ERR_INVALID_UTF8)
        }
    }
}

pub(crate) fn shutdown_global_discord_rpc() {
    if let Some(lock) = GLOBAL_DISCORD_RPC.get() {
        let mut host = lock.lock().unwrap_or_else(|e| e.into_inner());
        host.shutdown();
    }
}

/// Configures Discord Rich Presence (`enabled`, `show_platform_source`, optional `client_id`).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_discord_rpc_set_config(config_json: *const c_char) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_discord_rpc_set_config", || {
        let raw = match read_json_c_str(config_json, "lumina_discord_rpc_set_config") {
            Ok(s) => s,
            Err(rc) => return Ok(rc),
        };
        let config: DiscordRpcConfigInput = serde_json::from_str(raw)
            .map_err(|e| anyhow::anyhow!("invalid discord config json: {e}"))?;
        let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
        host.set_config(config);
        Ok(LUMINA_OK)
    })
}

/// Schedules a debounced Discord Rich Presence update from playback state JSON.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_discord_rpc_update(payload_json: *const c_char) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_discord_rpc_update", || {
        let raw = match read_json_c_str(payload_json, "lumina_discord_rpc_update") {
            Ok(s) => s,
            Err(rc) => return Ok(rc),
        };
        let input: DiscordPresenceUpdateInput = serde_json::from_str(raw)
            .map_err(|e| anyhow::anyhow!("invalid discord payload json: {e}"))?;
        let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
        host.update(input);
        Ok(LUMINA_OK)
    })
}

/// Clears Discord Rich Presence and joins the background IPC worker thread.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_discord_rpc_shutdown() -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_discord_rpc_shutdown", || {
        shutdown_global_discord_rpc();
        Ok(LUMINA_OK)
    })
}
