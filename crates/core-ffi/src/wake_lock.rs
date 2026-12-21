use crate::error::{LUMINA_ERR_GENERAL, LUMINA_OK, catch_unwind_ffi};
use core_audio::{PlatformWakeLock, WakeLockController, WakeLockMode};
use std::os::raw::c_int;
use std::sync::{Mutex, OnceLock};

static GLOBAL_WAKE_LOCK: OnceLock<Mutex<WakeLockController<PlatformWakeLock>>> = OnceLock::new();

fn global_wake_lock() -> &'static Mutex<WakeLockController<PlatformWakeLock>> {
    GLOBAL_WAKE_LOCK.get_or_init(|| Mutex::new(WakeLockController::new(PlatformWakeLock::new())))
}

/// Releases any active process-global wake lock without spawning a worker thread if unused.
pub(crate) fn release_global_wake_lock() {
    if let Some(lock) = GLOBAL_WAKE_LOCK.get() {
        let mut controller = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        controller.release();
    }
}

/// Sets the native OS wake lock mode (`0 = None`, `1 = System`, `2 = Display`).
///
/// Returns `LUMINA_OK` (`0`) on success, or `LUMINA_ERR_GENERAL` (`-1`) on invalid mode
/// or OS backend error.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_wake_lock_set_mode(mode: c_int) -> c_int {
    catch_unwind_ffi(LUMINA_ERR_GENERAL, "lumina_wake_lock_set_mode", || {
        let target = WakeLockMode::from_i32(mode).ok_or_else(|| {
            anyhow::anyhow!("invalid wake lock mode: {mode} (expected 0=None, 1=System, 2=Display)")
        })?;

        if target == WakeLockMode::None && GLOBAL_WAKE_LOCK.get().is_none() {
            return Ok(LUMINA_OK);
        }

        let mut controller = global_wake_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        controller
            .set_mode(target)
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        Ok(LUMINA_OK)
    })
}

/// Returns the current native OS wake lock mode (`0 = None`, `1 = System`, `2 = Display`).
#[unsafe(no_mangle)]
pub extern "C" fn lumina_wake_lock_get_mode() -> c_int {
    catch_unwind_ffi(
        WakeLockMode::None.as_i32(),
        "lumina_wake_lock_get_mode",
        || {
            let Some(lock) = GLOBAL_WAKE_LOCK.get() else {
                return Ok(WakeLockMode::None.as_i32());
            };
            let controller = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(controller.current_mode().as_i32())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::take_last_error;
    use crate::lumina_shutdown;

    #[test]
    fn test_ffi_wake_lock_set_get_and_invalid_modes() {
        let _guard = crate::streaming_bridge::TEST_BRIDGE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Ensure clean initial state.
        release_global_wake_lock();
        assert_eq!(lumina_wake_lock_get_mode(), 0);

        // Set System (1)
        assert_eq!(lumina_wake_lock_set_mode(1), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 1);

        // Idempotent System (1)
        assert_eq!(lumina_wake_lock_set_mode(1), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 1);

        // Upgrade to Display (2)
        assert_eq!(lumina_wake_lock_set_mode(2), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 2);

        // Invalid modes must fail without mutating current mode
        for invalid in [-1, 3, 99, i32::MIN, i32::MAX] {
            assert_eq!(lumina_wake_lock_set_mode(invalid), LUMINA_ERR_GENERAL);
            let err = take_last_error().expect("invalid mode must record last error");
            assert!(err.contains("invalid wake lock mode"));
            assert_eq!(lumina_wake_lock_get_mode(), 2);
        }

        // Downgrade to None (0)
        assert_eq!(lumina_wake_lock_set_mode(0), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 0);
    }

    #[test]
    fn test_ffi_wake_lock_release_and_shutdown_reset_to_none() {
        let _guard = crate::streaming_bridge::TEST_BRIDGE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Direct internal release resets active wake lock to 0
        assert_eq!(lumina_wake_lock_set_mode(1), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 1);
        release_global_wake_lock();
        assert_eq!(lumina_wake_lock_get_mode(), 0);

        // lumina_shutdown() also releases active Display wake lock back to 0
        assert_eq!(lumina_wake_lock_set_mode(2), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 2);
        assert_eq!(lumina_shutdown(), LUMINA_OK);
        assert_eq!(lumina_wake_lock_get_mode(), 0);
    }
}
