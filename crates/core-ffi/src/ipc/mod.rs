pub mod cli;
mod fallback;
pub mod format;
pub mod parser;
pub mod protocol;
pub mod transport;

#[cfg(test)]
mod tests;

use crate::engine::get_engine;
use crate::error::{
    LUMINA_ERR_GENERAL, LUMINA_ERR_INVALID_UTF8, LUMINA_ERR_NULL_POINTER, LUMINA_OK,
    catch_unwind_ffi, set_last_error, string_to_c_char,
};
use cli::execute_cli_args;
use protocol::{
    DEFAULT_RESPONSE_TIMEOUT_MS, IpcRequest, IpcResponse, default_socket_name, resolve_socket_name,
};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::sync::oneshot;
use transport::{IpcHandler, IpcServerHandle};

/// C-ABI callback invoked when a Local Socket IPC request arrives (safe with Dart `NativeCallable.listener`).
///
/// Ownership: `request_json` is a heap-allocated NUL-terminated UTF-8 string created via
/// `CString::into_raw`. Dart MUST free it with `lumina_string_free(request_json)`.
pub type LocalIpcRequestCallback = extern "C" fn(request_id: u64, request_json: *mut c_char);

static IPC_REQUEST_CB: RwLock<Option<LocalIpcRequestCallback>> = RwLock::new(None);
static NEXT_IPC_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static PENDING_IPC_REQUESTS: OnceLock<Mutex<HashMap<u64, oneshot::Sender<IpcResponse>>>> =
    OnceLock::new();
static GLOBAL_IPC_SERVER: OnceLock<Mutex<Option<IpcServerHandle>>> = OnceLock::new();

fn pending_ipc_requests() -> &'static Mutex<HashMap<u64, oneshot::Sender<IpcResponse>>> {
    PENDING_IPC_REQUESTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn global_ipc_server() -> &'static Mutex<Option<IpcServerHandle>> {
    GLOBAL_IPC_SERVER.get_or_init(|| Mutex::new(None))
}

struct PendingIpcCleanup {
    request_id: u64,
}

impl Drop for PendingIpcCleanup {
    fn drop(&mut self) {
        if let Ok(mut map) = pending_ipc_requests().lock() {
            map.remove(&self.request_id);
        }
    }
}

fn cancel_all_pending_ipc_requests() {
    if let Ok(mut map) = pending_ipc_requests().lock() {
        for (_, tx) in map.drain() {
            let _ = tx.send(IpcResponse::err(
                "unknown",
                "ipc_shutdown",
                "IPC host shutting down",
            ));
        }
    }
}

async fn dispatch_incoming_ipc_request(req: IpcRequest) -> IpcResponse {
    let cmd_name = req.command.name().to_string();
    let envelope = serde_json::json!({
        "version": req.version,
        "command_type": cmd_name,
        "command": req.command,
    });
    let Ok(payload_json) = serde_json::to_string(&envelope) else {
        return IpcResponse::err(cmd_name, "encode_error", "Failed to serialize IPC envelope");
    };

    let request_id = NEXT_IPC_REQUEST_ID.fetch_add(1, Ordering::SeqCst);
    let rx_and_cleanup = {
        let Ok(cb_guard) = IPC_REQUEST_CB.read() else {
            return fallback::execute_native_fallback(req);
        };
        let Some(cb) = *cb_guard else {
            drop(cb_guard);
            return fallback::execute_native_fallback(req);
        };
        let c_ptr = string_to_c_char(&payload_json);
        if c_ptr.is_null() {
            return IpcResponse::err(cmd_name, "encode_error", "IPC JSON contained NUL byte");
        }
        let (tx, rx) = oneshot::channel();
        {
            let Ok(mut map) = pending_ipc_requests().lock() else {
                unsafe {
                    drop(std::ffi::CString::from_raw(c_ptr));
                }
                return IpcResponse::err(cmd_name, "internal", "Pending IPC request map poisoned");
            };
            map.insert(request_id, tx);
        }
        let cleanup = PendingIpcCleanup { request_id };
        cb(request_id, c_ptr);
        Some((rx, cleanup))
    };

    if let Some((rx, _cleanup)) = rx_and_cleanup {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(4500)) => {
                IpcResponse::err(cmd_name, "ipc_handler_timeout", "Main window handler timed out")
            }
            res = rx => match res {
                Ok(resp) => resp,
                Err(_) => IpcResponse::err(cmd_name, "ipc_cancelled", "IPC request cancelled"),
            }
        }
    } else {
        fallback::execute_native_fallback(req)
    }
}

/// Stops the global Local Socket IPC server and clears pending requests and callback.
pub(crate) fn shutdown_global_ipc_server() {
    if let Ok(mut cb_guard) = IPC_REQUEST_CB.write() {
        *cb_guard = None;
    }
    if let Some(lock) = GLOBAL_IPC_SERVER.get()
        && let Ok(mut guard) = lock.lock()
        && let Some(mut handle) = guard.take()
    {
        handle.stop();
    }
    cancel_all_pending_ipc_requests();
}

/// Returns the default build-profile Local Socket name (must be freed with `lumina_string_free`).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_default_socket_name() -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_ipc_default_socket_name",
        || Ok(string_to_c_char(default_socket_name())),
    )
}

/// Registers (or clears with null) the Dart callback invoked for incoming Local Socket requests.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_set_request_callback(cb: Option<LocalIpcRequestCallback>) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_GENERAL,
        "lumina_ipc_set_request_callback",
        || {
            if let Ok(mut guard) = IPC_REQUEST_CB.write() {
                *guard = cb;
            }
            if cb.is_none() {
                cancel_all_pending_ipc_requests();
            }
            Ok(LUMINA_OK)
        },
    )
}

/// Starts the global Local Socket IPC server on the active build-profile socket (or override).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_server_start(socket_name_override: *const c_char) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_ipc_server_start", || {
        let override_str = if socket_name_override.is_null() {
            None
        } else {
            let s = unsafe { CStr::from_ptr(socket_name_override) }
                .to_str()
                .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in socket_name_override: {e}"))?
                .trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        };
        let target_name = resolve_socket_name(override_str.as_deref());
        let mut guard = global_ipc_server()
            .lock()
            .map_err(|_| anyhow::anyhow!("GLOBAL_IPC_SERVER lock poisoned"))?;
        if let Some(ref existing) = *guard
            && existing.socket_name() == target_name
        {
            return Ok(LUMINA_OK);
        }
        if let Some(mut prev) = guard.take() {
            prev.stop();
        }
        let engine = get_engine();
        let handler: IpcHandler = Arc::new(|req| Box::pin(dispatch_incoming_ipc_request(req)));
        let _enter = engine.runtime.enter();
        let handle = IpcServerHandle::start(target_name, handler)
            .map_err(|e| anyhow::anyhow!("Failed to bind IPC socket: {e}"))?;
        *guard = Some(handle);
        Ok(LUMINA_OK)
    })
}

/// Stops the global Local Socket IPC server.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_server_stop() -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_ipc_server_stop", || {
        shutdown_global_ipc_server();
        Ok(LUMINA_OK)
    })
}

/// Completes a pending Local Socket IPC request initiated via [`LocalIpcRequestCallback`].
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_complete_request(
    request_id: u64,
    response_json: *const c_char,
) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_ipc_complete_request", || {
        if request_id == 0 {
            set_last_error("request_id must be greater than 0");
            return Ok(LUMINA_ERR_GENERAL);
        }
        if response_json.is_null() {
            set_last_error("response_json must not be null");
            return Ok(LUMINA_ERR_NULL_POINTER);
        }
        let raw = match unsafe { CStr::from_ptr(response_json) }.to_str() {
            Ok(s) => s,
            Err(e) => {
                set_last_error(format!("Invalid UTF-8 in response_json: {e}"));
                return Ok(LUMINA_ERR_INVALID_UTF8);
            }
        };
        let resp: IpcResponse = serde_json::from_str(raw)
            .map_err(|e| anyhow::anyhow!("Invalid IpcResponse JSON: {e}"))?;
        if let Some(tx) = pending_ipc_requests()
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&request_id))
        {
            let _ = tx.send(resp);
        }
        Ok(LUMINA_OK)
    })
}

/// Probes local audio files and returns JSON metadata array (must be freed with `lumina_string_free`).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_probe_local_files(paths_json: *const c_char) -> *mut c_char {
    catch_unwind_ffi(std::ptr::null_mut(), "lumina_ipc_probe_local_files", || {
        if paths_json.is_null() {
            set_last_error("paths_json must not be null");
            return Ok(std::ptr::null_mut());
        }
        let raw = unsafe { CStr::from_ptr(paths_json) }
            .to_str()
            .map_err(|e| anyhow::anyhow!("Invalid UTF-8 in paths_json: {e}"))?;
        let paths: Vec<String> = serde_json::from_str(raw)
            .map_err(|e| anyhow::anyhow!("Invalid paths_json array: {e}"))?;
        let probed = fallback::probe_local_audio_files_json(&paths);
        let encoded = serde_json::to_string(&probed)?;
        Ok(string_to_c_char(&encoded))
    })
}

/// Parses & forwards CLI/Explorer arguments from a secondary GUI instance over Local Socket IPC.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ipc_forward_cli_args(
    args_json: *const c_char,
    timeout_ms: u32,
    retry_if_missing: c_int,
    out_exit_code: *mut c_int,
    out_should_focus: *mut c_int,
    out_stdout: *mut *mut c_char,
    out_stderr: *mut *mut c_char,
) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_ipc_forward_cli_args", || {
        if args_json.is_null() {
            set_last_error("args_json must not be null");
            return Ok(LUMINA_ERR_NULL_POINTER);
        }
        let raw = match unsafe { CStr::from_ptr(args_json) }.to_str() {
            Ok(s) => s,
            Err(e) => {
                set_last_error(format!("Invalid UTF-8 in args_json: {e}"));
                return Ok(LUMINA_ERR_INVALID_UTF8);
            }
        };
        let args: Vec<String> = serde_json::from_str(raw)
            .map_err(|e| anyhow::anyhow!("Invalid args_json array: {e}"))?;
        let cwd = std::env::current_dir().ok();
        let eff_timeout = if timeout_ms == 0 {
            DEFAULT_RESPONSE_TIMEOUT_MS
        } else {
            u64::from(timeout_ms)
        };
        let res = execute_cli_args(&args, cwd.as_deref(), eff_timeout, retry_if_missing != 0);
        if !out_exit_code.is_null() {
            unsafe {
                *out_exit_code = res.exit_code as c_int;
            }
        }
        if !out_should_focus.is_null() {
            unsafe {
                *out_should_focus = if res.should_focus { 1 } else { 0 };
            }
        }
        if !out_stdout.is_null() {
            unsafe {
                *out_stdout = if res.stdout.is_empty() {
                    std::ptr::null_mut()
                } else {
                    string_to_c_char(&res.stdout)
                };
            }
        }
        if !out_stderr.is_null() {
            unsafe {
                *out_stderr = if res.stderr.is_empty() {
                    std::ptr::null_mut()
                } else {
                    string_to_c_char(&res.stderr)
                };
            }
        }
        Ok(LUMINA_OK)
    })
}
