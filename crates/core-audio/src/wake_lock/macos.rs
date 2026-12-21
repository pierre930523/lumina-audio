use super::{WakeLockBackend, WakeLockMode};
use std::ffi::c_void;

type CFStringRef = *const c_void;
type CFTypeRef = *const c_void;
type IOPMAssertionID = u32;
type IOPMAssertionLevel = u32;
type IOReturn = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_IOPM_ASSERTION_LEVEL_ON: IOPMAssertionLevel = 255;
const K_IO_RETURN_SUCCESS: IOReturn = 0;

const K_ASSERTION_TYPE_SYSTEM: &str = "PreventUserIdleSystemSleep";
const K_ASSERTION_TYPE_DISPLAY: &str = "PreventUserIdleDisplaySleep";
const K_ASSERTION_REASON_SYSTEM: &str = "Lumina Audio playback active";
const K_ASSERTION_REASON_DISPLAY: &str = "Lumina Audio immersive playback active";

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;

    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: IOPMAssertionLevel,
        assertion_name: CFStringRef,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;

    fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
}

/// RAII wrapper around an owned `CFStringRef` created with `CFStringCreateWithBytes`.
struct CfStringGuard(CFStringRef);

impl CfStringGuard {
    fn from_utf8(value: &str) -> Result<Self, String> {
        let len = isize::try_from(value.len())
            .map_err(|_| "CFString byte length overflow".to_string())?;
        // SAFETY: `value.as_ptr()` is valid for `len` bytes of UTF-8. Passing null uses the default allocator.
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                value.as_ptr(),
                len,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        if ptr.is_null() {
            Err("CFStringCreateWithBytes returned null".to_string())
        } else {
            Ok(Self(ptr))
        }
    }

    fn as_ptr(&self) -> CFStringRef {
        self.0
    }
}

impl Drop for CfStringGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `CFStringCreateWithBytes` and is owned solely by `self`.
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

/// Maps a [`WakeLockMode`] to the macOS IOKit assertion type and human-readable reason.
pub(crate) fn assertion_spec(mode: WakeLockMode) -> Option<(&'static str, &'static str)> {
    match mode {
        WakeLockMode::None => None,
        WakeLockMode::System => Some((K_ASSERTION_TYPE_SYSTEM, K_ASSERTION_REASON_SYSTEM)),
        WakeLockMode::Display => Some((K_ASSERTION_TYPE_DISPLAY, K_ASSERTION_REASON_DISPLAY)),
    }
}

/// macOS IOKit power-management wake lock backend (`IOPMAssertionCreateWithName` / `IOPMAssertionRelease`).
#[derive(Debug, Default)]
pub struct MacOsWakeLock {
    assertion_id: Option<IOPMAssertionID>,
}

impl MacOsWakeLock {
    pub fn new() -> Self {
        Self { assertion_id: None }
    }

    fn release_active(&mut self) -> Result<(), String> {
        if let Some(id) = self.assertion_id.take() {
            // SAFETY: `id` was obtained from `IOPMAssertionCreateWithName` and has not yet been released.
            let ret = unsafe { IOPMAssertionRelease(id) };
            if ret != K_IO_RETURN_SUCCESS {
                return Err(format!(
                    "IOPMAssertionRelease({id}) failed: IOReturn({ret})"
                ));
            }
        }
        Ok(())
    }
}

impl WakeLockBackend for MacOsWakeLock {
    fn apply_mode(&mut self, mode: WakeLockMode) -> Result<(), String> {
        let Some((assertion_type, reason)) = assertion_spec(mode) else {
            return self.release_active();
        };

        let cf_type = CfStringGuard::from_utf8(assertion_type)?;
        let cf_reason = CfStringGuard::from_utf8(reason)?;
        let mut new_id: IOPMAssertionID = 0;

        // SAFETY: Both CFString pointers remain valid for the duration of this call and `new_id` is a valid out-pointer.
        let ret = unsafe {
            IOPMAssertionCreateWithName(
                cf_type.as_ptr(),
                K_IOPM_ASSERTION_LEVEL_ON,
                cf_reason.as_ptr(),
                &mut new_id,
            )
        };
        if ret != K_IO_RETURN_SUCCESS {
            return Err(format!(
                "IOPMAssertionCreateWithName({assertion_type}) failed: IOReturn({ret})"
            ));
        }

        // Acquire-before-release avoids any unprotected gap when switching System <-> Display.
        if let Some(old_id) = self.assertion_id.replace(new_id) {
            // SAFETY: `old_id` was previously returned by `IOPMAssertionCreateWithName`.
            let rel = unsafe { IOPMAssertionRelease(old_id) };
            if rel != K_IO_RETURN_SUCCESS {
                tracing::warn!(
                    io_return = rel,
                    assertion_id = old_id,
                    "failed to release previous macOS IOPMAssertion during mode switch"
                );
            }
        }

        Ok(())
    }
}

impl Drop for MacOsWakeLock {
    fn drop(&mut self) {
        if let Err(err) = self.release_active() {
            tracing::warn!(error = %err, "failed to release macOS IOPMAssertion on drop");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_macos_assertion_spec_mapping() {
        assert_eq!(assertion_spec(WakeLockMode::None), None);
        assert_eq!(
            assertion_spec(WakeLockMode::System).map(|(ty, _)| ty),
            Some("PreventUserIdleSystemSleep")
        );
        assert_eq!(
            assertion_spec(WakeLockMode::Display).map(|(ty, _)| ty),
            Some("PreventUserIdleDisplaySleep")
        );
    }
}
