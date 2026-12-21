mod artwork;
mod backend;
#[cfg(test)]
mod tests;
mod types;

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use self::artwork::ArtworkResolverCache;
use self::backend::{OsMediaBackend, SouvlakiBackend};
use self::types::{
    MediaEventPayload, MediaMetadataInput, MediaPlaybackInput, MediaPlaybackKind, MediaSyncTracker,
    NormalizedMetadata, map_souvlaki_event,
};
use crate::engine::{EngineState, get_engine};
use crate::error::{
    LUMINA_ERR_GENERAL, LUMINA_ERR_INVALID_UTF8, LUMINA_ERR_NULL_POINTER, LUMINA_OK,
    catch_unwind_ffi, set_last_error, string_to_c_char,
};

pub type MediaControlEventCallback = extern "C" fn(*const c_char);

static MEDIA_EVENT_CB: RwLock<Option<MediaControlEventCallback>> = RwLock::new(None);
static MEDIA_ENABLED: AtomicBool = AtomicBool::new(true);
static GLOBAL_MEDIA_HOST: OnceLock<Mutex<MediaHostState>> = OnceLock::new();

#[derive(Default)]
struct MediaHostState {
    backend: Option<Box<dyn OsMediaBackend>>,
    artwork: ArtworkResolverCache,
    sync: MediaSyncTracker,
    last_raw_metadata: Option<MediaMetadataInput>,
    last_playback_kind: Option<MediaPlaybackKind>,
    last_playback_pos_ms: Option<u64>,
}

impl MediaHostState {
    fn ensure_backend(&mut self) -> Result<&mut dyn OsMediaBackend, String> {
        if self.backend.is_none() {
            let backend = SouvlakiBackend::new(|ev| {
                if let Some(payload) = map_souvlaki_event(&ev) {
                    dispatch_os_media_event(payload);
                }
            })?;
            self.backend = Some(Box::new(backend));
        }
        Ok(self.backend.as_deref_mut().expect("backend initialized"))
    }

    fn shutdown(&mut self) {
        if let Some(mut backend) = self.backend.take() {
            backend.shutdown();
        }
        self.artwork.cleanup_temp_files();
        self.sync.reset();
        self.last_raw_metadata = None;
        self.last_playback_kind = None;
        self.last_playback_pos_ms = None;
    }

    fn update_metadata(
        &mut self,
        input: MediaMetadataInput,
        engine: Option<&EngineState>,
    ) -> Result<(), String> {
        let cover_url = self.artwork.resolve_cover_url(&input, engine);
        let normalized = NormalizedMetadata::from_input(&input, cover_url);
        self.last_raw_metadata = Some(input);

        if !self.sync.should_push_metadata(&normalized) {
            return Ok(());
        }
        let backend = self.ensure_backend()?;
        backend.set_metadata(&normalized)
    }

    fn update_playback(&mut self, input: &MediaPlaybackInput) -> Result<(), String> {
        let kind = MediaPlaybackKind::from_str_lossy(&input.status);
        let raw_pos = input.position_ms.unwrap_or(0);
        let pos_ms = match input.duration_ms.filter(|&d| d > 0) {
            Some(dur) => raw_pos.min(dur),
            None => raw_pos,
        };
        let clamped_opt = input.position_ms.map(|_| pos_ms);
        let now_ms = EngineState::now_unix_ms();
        let force_sync = input.force_sync.unwrap_or(false);

        self.last_playback_kind = Some(kind);
        self.last_playback_pos_ms = clamped_opt;

        if !self
            .sync
            .should_push_playback(kind, pos_ms, now_ms, force_sync)
        {
            return Ok(());
        }
        let backend = self.ensure_backend()?;
        backend.set_playback(kind, clamped_opt)
    }
}

fn host_mutex() -> &'static Mutex<MediaHostState> {
    GLOBAL_MEDIA_HOST.get_or_init(|| Mutex::new(MediaHostState::default()))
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

fn dispatch_os_media_event(payload: MediaEventPayload) {
    if !MEDIA_ENABLED.load(Ordering::SeqCst) {
        return;
    }

    if let Ok(guard) = MEDIA_EVENT_CB.read()
        && let Some(cb) = *guard
    {
        if let Ok(json_str) = serde_json::to_string(&payload) {
            let ptr = string_to_c_char(&json_str);
            if !ptr.is_null() {
                cb(ptr as *const c_char);
            }
        }
        return;
    }

    let engine = get_engine();
    if !engine.initialized.load(Ordering::SeqCst) {
        return;
    }
    match payload.action.as_str() {
        "play" => {
            let _ = crate::playback::lumina_playback_resume();
        }
        "pause" => {
            let _ = crate::playback::lumina_playback_pause();
        }
        "toggle" => {
            let st = crate::playback::lumina_playback_get_state();
            if st == 2 {
                let _ = crate::playback::lumina_playback_pause();
            } else {
                let _ = crate::playback::lumina_playback_resume();
            }
        }
        "stop" => {
            let _ = crate::playback::lumina_playback_stop();
        }
        "set_position" => {
            if let Some(pos) = payload.position_ms {
                let _ = crate::playback::lumina_playback_seek(pos);
            }
        }
        _ => {}
    }
}

/// Releases global OS media controls and cleans up any cached cover files.
pub(crate) fn shutdown_global_media_controls() {
    if let Ok(mut cb_guard) = MEDIA_EVENT_CB.write() {
        *cb_guard = None;
    }
    if let Some(lock) = GLOBAL_MEDIA_HOST.get() {
        let mut host = lock.lock().unwrap_or_else(|e| e.into_inner());
        host.shutdown();
    }
}

/// Initializes the native OS media controls session (SMTC / Now Playing / MPRIS).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_init() -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_media_controls_init", || {
        if !MEDIA_ENABLED.load(Ordering::SeqCst) {
            return Ok(LUMINA_OK);
        }
        let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
        host.ensure_backend().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(LUMINA_OK)
    })
}

/// Enables or disables OS media controls & lock-screen/Bluetooth event forwarding (`0` / `1`).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_set_enabled(enabled: c_int) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_GENERAL,
        "lumina_media_controls_set_enabled",
        || {
            let is_enabled = enabled != 0;
            MEDIA_ENABLED.store(is_enabled, Ordering::SeqCst);
            if !is_enabled {
                if let Some(lock) = GLOBAL_MEDIA_HOST.get() {
                    let mut host = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(mut backend) = host.backend.take() {
                        backend.shutdown();
                    }
                    host.sync.reset();
                }
            } else {
                let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
                host.ensure_backend().map_err(|e| anyhow::anyhow!("{e}"))?;
            }
            Ok(LUMINA_OK)
        },
    )
}

/// Registers (or clears with null) the native-to-Dart media event callback.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_set_event_callback(
    cb: Option<MediaControlEventCallback>,
) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_GENERAL,
        "lumina_media_controls_set_event_callback",
        || {
            let mut guard = MEDIA_EVENT_CB
                .write()
                .map_err(|_| anyhow::anyhow!("MEDIA_EVENT_CB lock poisoned"))?;
            *guard = cb;
            Ok(LUMINA_OK)
        },
    )
}

/// Updates OS media metadata (title, artist, album, duration_ms, and cover URI/path/base64).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_update_metadata(metadata_json: *const c_char) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_GENERAL,
        "lumina_media_controls_update_metadata",
        || {
            let raw = match read_json_c_str(metadata_json, "lumina_media_controls_update_metadata")
            {
                Ok(s) => s,
                Err(rc) => return Ok(rc),
            };
            let input: MediaMetadataInput = serde_json::from_str(raw)
                .map_err(|e| anyhow::anyhow!("invalid metadata_json: {e}"))?;
            if !MEDIA_ENABLED.load(Ordering::SeqCst) {
                return Ok(LUMINA_OK);
            }
            let engine = get_engine();
            let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
            host.update_metadata(input, Some(&engine))
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(LUMINA_OK)
        },
    )
}

/// Updates OS media playback state (`stopped`/`paused`/`playing`) and timeline position.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_update_playback(playback_json: *const c_char) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_GENERAL,
        "lumina_media_controls_update_playback",
        || {
            let raw = match read_json_c_str(playback_json, "lumina_media_controls_update_playback")
            {
                Ok(s) => s,
                Err(rc) => return Ok(rc),
            };
            let input: MediaPlaybackInput = serde_json::from_str(raw)
                .map_err(|e| anyhow::anyhow!("invalid playback_json: {e}"))?;
            if !MEDIA_ENABLED.load(Ordering::SeqCst) {
                return Ok(LUMINA_OK);
            }
            let mut host = host_mutex().lock().unwrap_or_else(|e| e.into_inner());
            host.update_playback(&input)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(LUMINA_OK)
        },
    )
}

/// Shuts down the native OS media controls handle and cleans up temp artwork.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_media_controls_shutdown() -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_media_controls_shutdown", || {
        shutdown_global_media_controls();
        Ok(LUMINA_OK)
    })
}
