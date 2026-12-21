use super::{WakeLockBackend, WakeLockMode};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, EXECUTION_STATE,
    SetThreadExecutionState,
};

enum WorkerCommand {
    Apply {
        mode: WakeLockMode,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
    #[cfg(test)]
    ThreadId(mpsc::SyncSender<thread::ThreadId>),
    Shutdown,
}

/// Maps a logical [`WakeLockMode`] to the exact Win32 `EXECUTION_STATE` bitmask.
pub(crate) fn execution_state_flags(mode: WakeLockMode) -> EXECUTION_STATE {
    match mode {
        WakeLockMode::None => ES_CONTINUOUS,
        WakeLockMode::System => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
        WakeLockMode::Display => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
    }
}

fn apply_execution_state(mode: WakeLockMode) -> Result<(), String> {
    let flags = execution_state_flags(mode);
    // SAFETY: `SetThreadExecutionState` takes a plain bitmask value with no pointers.
    // It is thread-affine and is invoked exclusively on the dedicated `lumina-wake-lock` thread.
    let prev = unsafe { SetThreadExecutionState(flags) };
    if prev.0 == 0 {
        Err(format!(
            "SetThreadExecutionState(0x{:08x}) failed (returned 0)",
            flags.0
        ))
    } else {
        Ok(())
    }
}

/// Windows wake lock backend backed by a single dedicated non-RT owner thread.
///
/// `SetThreadExecutionState` is strictly per-thread on Windows: calling it from arbitrary
/// Tokio worker or FFI threads would leak or fail to clear execution-state flags. All Win32
/// calls are serialized onto one dedicated `lumina-wake-lock` thread that always clears
/// `ES_CONTINUOUS` before exiting on [`Drop`].
pub struct WindowsWakeLock {
    sender: Option<mpsc::Sender<WorkerCommand>>,
    handle: Option<JoinHandle<()>>,
    init_error: Option<String>,
}

impl WindowsWakeLock {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<WorkerCommand>();
        match thread::Builder::new()
            .name("lumina-wake-lock".to_string())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WorkerCommand::Apply { mode, reply } => {
                            let res = apply_execution_state(mode);
                            let _ = reply.send(res);
                        }
                        #[cfg(test)]
                        WorkerCommand::ThreadId(reply) => {
                            let _ = reply.send(thread::current().id());
                        }
                        WorkerCommand::Shutdown => {
                            break;
                        }
                    }
                }
                // Always clear any execution-state assertion on the owner thread before exit.
                if let Err(err) = apply_execution_state(WakeLockMode::None) {
                    tracing::warn!(
                        error = %err,
                        "failed to clear Win32 execution state on wake-lock worker exit"
                    );
                }
            }) {
            Ok(handle) => Self {
                sender: Some(tx),
                handle: Some(handle),
                init_error: None,
            },
            Err(err) => Self {
                sender: None,
                handle: None,
                init_error: Some(format!("failed to spawn lumina-wake-lock thread: {err}")),
            },
        }
    }

    #[cfg(test)]
    fn worker_thread_id(&self) -> Option<thread::ThreadId> {
        let sender = self.sender.as_ref()?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        sender.send(WorkerCommand::ThreadId(reply_tx)).ok()?;
        reply_rx.recv().ok()
    }
}

impl Default for WindowsWakeLock {
    fn default() -> Self {
        Self::new()
    }
}

impl WakeLockBackend for WindowsWakeLock {
    fn apply_mode(&mut self, mode: WakeLockMode) -> Result<(), String> {
        if let Some(err) = &self.init_error {
            return if mode == WakeLockMode::None {
                Ok(())
            } else {
                Err(err.clone())
            };
        }
        let sender = self
            .sender
            .as_ref()
            .ok_or_else(|| "wake lock worker channel is closed".to_string())?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        sender
            .send(WorkerCommand::Apply {
                mode,
                reply: reply_tx,
            })
            .map_err(|_| "wake lock worker thread has exited".to_string())?;
        reply_rx
            .recv()
            .map_err(|_| "wake lock worker thread terminated before replying".to_string())?
    }
}

impl Drop for WindowsWakeLock {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(WorkerCommand::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_execution_state_flags_exact_bitmasks() {
        assert_eq!(execution_state_flags(WakeLockMode::None), ES_CONTINUOUS);
        assert_eq!(execution_state_flags(WakeLockMode::None).0, 0x8000_0000);

        assert_eq!(
            execution_state_flags(WakeLockMode::System),
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        );
        assert_eq!(execution_state_flags(WakeLockMode::System).0, 0x8000_0001);

        assert_eq!(
            execution_state_flags(WakeLockMode::Display),
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
        );
        assert_eq!(execution_state_flags(WakeLockMode::Display).0, 0x8000_0003);
    }

    #[test]
    fn test_windows_wake_lock_uses_single_dedicated_thread_and_drops_cleanly() {
        let mut backend = WindowsWakeLock::new();
        let caller_tid = thread::current().id();
        let worker_tid_1 = backend
            .worker_thread_id()
            .expect("worker thread must be running");
        assert_ne!(
            worker_tid_1, caller_tid,
            "SetThreadExecutionState must run on a dedicated worker thread, not the caller thread"
        );

        assert!(backend.apply_mode(WakeLockMode::System).is_ok());
        assert!(backend.apply_mode(WakeLockMode::Display).is_ok());
        assert!(backend.apply_mode(WakeLockMode::None).is_ok());

        let worker_tid_2 = backend
            .worker_thread_id()
            .expect("worker thread must stay alive across transitions");
        assert_eq!(worker_tid_1, worker_tid_2);

        // Dropping shuts down the worker thread after resetting ES_CONTINUOUS.
        drop(backend);
    }
}
