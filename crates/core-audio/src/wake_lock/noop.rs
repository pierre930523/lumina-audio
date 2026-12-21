use super::{WakeLockBackend, WakeLockMode};

/// No-op wake lock backend for platforms without a native sleep-prevention backend.
#[derive(Debug, Default)]
pub struct NoopWakeLock;

impl NoopWakeLock {
    pub fn new() -> Self {
        Self
    }
}

impl WakeLockBackend for NoopWakeLock {
    fn apply_mode(&mut self, _mode: WakeLockMode) -> Result<(), String> {
        Ok(())
    }
}
