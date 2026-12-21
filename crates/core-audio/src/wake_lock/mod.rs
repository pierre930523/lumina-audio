//! Non-real-time OS wake lock controller ("prevent system sleep while playing" and
//! "keep display awake in fullscreen / now-playing").
//!
//! # Real-Time Audio Safety
//! This module MUST ONLY be invoked from non-RT control/UI/FFI threads. Never call any
//! wake lock method or OS power-management API inside `core-audio` hardware audio callbacks.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod noop;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
pub use macos::MacOsWakeLock as PlatformWakeLock;
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub use noop::NoopWakeLock as PlatformWakeLock;
#[cfg(target_os = "windows")]
pub use windows::WindowsWakeLock as PlatformWakeLock;

/// Requested OS power-management wake lock mode.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WakeLockMode {
    /// No sleep prevention active; the OS may sleep the display and system normally.
    #[default]
    None = 0,
    /// Prevent automatic system sleep while allowing the display to dim or turn off.
    System = 1,
    /// Prevent both automatic system sleep and display sleep.
    Display = 2,
}

impl WakeLockMode {
    /// Converts a raw C-ABI integer into a [`WakeLockMode`], returning `None` if out of range.
    pub const fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::System),
            2 => Some(Self::Display),
            _ => None,
        }
    }

    /// Returns the C-ABI integer discriminant (`0`, `1`, or `2`).
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

/// Snapshot of playback, user-preference, and window lifecycle state used to derive
/// the desired [`WakeLockMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WakeLockContext {
    pub is_playing: bool,
    pub prevent_sleep_enabled: bool,
    pub keep_display_awake_enabled: bool,
    pub window_focused: bool,
    pub immersive_or_fullscreen: bool,
    pub hidden_to_tray_or_closing: bool,
}

impl WakeLockContext {
    /// Pure policy function mapping the current playback/window context to the desired mode.
    pub const fn desired_mode(&self) -> WakeLockMode {
        if !self.is_playing || self.hidden_to_tray_or_closing {
            WakeLockMode::None
        } else if self.keep_display_awake_enabled
            && self.window_focused
            && self.immersive_or_fullscreen
        {
            WakeLockMode::Display
        } else if self.prevent_sleep_enabled {
            WakeLockMode::System
        } else {
            WakeLockMode::None
        }
    }
}

/// Platform abstraction for applying OS-level sleep/display assertions.
pub trait WakeLockBackend: Send {
    fn apply_mode(&mut self, mode: WakeLockMode) -> Result<(), String>;
}

/// Stateful, idempotent wake lock controller that automatically releases on [`Drop`].
pub struct WakeLockController<B: WakeLockBackend> {
    backend: B,
    current_mode: WakeLockMode,
}

impl<B: WakeLockBackend> WakeLockController<B> {
    /// Creates a new controller starting in [`WakeLockMode::None`].
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            current_mode: WakeLockMode::None,
        }
    }

    /// Returns the currently active [`WakeLockMode`].
    pub const fn current_mode(&self) -> WakeLockMode {
        self.current_mode
    }

    /// Transitions to `mode`, skipping the backend call when already in that mode.
    pub fn set_mode(&mut self, mode: WakeLockMode) -> Result<WakeLockMode, String> {
        if mode == self.current_mode {
            return Ok(self.current_mode);
        }
        self.backend.apply_mode(mode)?;
        self.current_mode = mode;
        Ok(self.current_mode)
    }

    /// Derives [`WakeLockContext::desired_mode`] and applies it idempotently.
    pub fn apply_context(&mut self, ctx: WakeLockContext) -> Result<WakeLockMode, String> {
        self.set_mode(ctx.desired_mode())
    }

    /// Immediately releases any held wake lock by transitioning back to [`WakeLockMode::None`].
    pub fn release(&mut self) {
        if let Err(err) = self.set_mode(WakeLockMode::None) {
            tracing::warn!(error = %err, "failed to release wake lock");
        }
    }
}

impl<B: WakeLockBackend> Drop for WakeLockController<B> {
    fn drop(&mut self) {
        self.release();
    }
}
