use super::{WakeLockBackend, WakeLockContext, WakeLockController, WakeLockMode};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct MockWakeLockBackend {
    calls: Arc<Mutex<Vec<WakeLockMode>>>,
    fail_next: Arc<Mutex<Option<String>>>,
}

impl MockWakeLockBackend {
    fn new() -> (Self, Arc<Mutex<Vec<WakeLockMode>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let backend = Self {
            calls: Arc::clone(&calls),
            fail_next: Arc::new(Mutex::new(None)),
        };
        (backend, calls)
    }

    fn set_fail_next(&self, msg: impl Into<String>) {
        *self.fail_next.lock().unwrap() = Some(msg.into());
    }
}

impl WakeLockBackend for MockWakeLockBackend {
    fn apply_mode(&mut self, mode: WakeLockMode) -> Result<(), String> {
        if let Some(err) = self.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        self.calls.lock().unwrap().push(mode);
        Ok(())
    }
}

fn base_playing_context() -> WakeLockContext {
    WakeLockContext {
        is_playing: true,
        prevent_sleep_enabled: true,
        keep_display_awake_enabled: true,
        window_focused: true,
        immersive_or_fullscreen: false,
        hidden_to_tray_or_closing: false,
    }
}

#[test]
fn test_wake_lock_mode_i32_conversion() {
    assert_eq!(WakeLockMode::default(), WakeLockMode::None);
    assert_eq!(WakeLockMode::None.as_i32(), 0);
    assert_eq!(WakeLockMode::System.as_i32(), 1);
    assert_eq!(WakeLockMode::Display.as_i32(), 2);

    assert_eq!(WakeLockMode::from_i32(0), Some(WakeLockMode::None));
    assert_eq!(WakeLockMode::from_i32(1), Some(WakeLockMode::System));
    assert_eq!(WakeLockMode::from_i32(2), Some(WakeLockMode::Display));

    for invalid in [-1, 3, 42, i32::MIN, i32::MAX] {
        assert_eq!(WakeLockMode::from_i32(invalid), None);
    }
}

#[test]
fn test_full_state_transition_matrix() {
    let (backend, calls) = MockWakeLockBackend::new();
    let mut ctrl = WakeLockController::new(backend);
    assert_eq!(ctrl.current_mode(), WakeLockMode::None);

    // 1. Idle -> Playing => System
    let mut ctx = base_playing_context();
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));
    assert_eq!(ctrl.current_mode(), WakeLockMode::System);

    // 2. Playing + Focused + Fullscreen/NowPlaying => Display
    ctx.immersive_or_fullscreen = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    // 3. Blur (window unfocused) => System
    ctx.window_focused = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));

    // 4. Focus regain => Display
    ctx.window_focused = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    // 5. Exit fullscreen / collapse NowPlaying => System
    ctx.immersive_or_fullscreen = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));

    // 6. Pause => None
    ctx.is_playing = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    // 7. Resume into fullscreen => Display
    ctx.is_playing = true;
    ctx.immersive_or_fullscreen = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    // 8. Stop => None
    ctx.is_playing = false;
    ctx.immersive_or_fullscreen = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    // 9. Play + Fullscreen, then Minimize to tray => None
    ctx.is_playing = true;
    ctx.immersive_or_fullscreen = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    ctx.hidden_to_tray_or_closing = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    // 10. Restore from tray (non-fullscreen) => System, then Closing => None
    ctx.hidden_to_tray_or_closing = false;
    ctx.immersive_or_fullscreen = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));

    ctx.hidden_to_tray_or_closing = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            WakeLockMode::System,
            WakeLockMode::Display,
            WakeLockMode::System,
            WakeLockMode::Display,
            WakeLockMode::System,
            WakeLockMode::None,
            WakeLockMode::Display,
            WakeLockMode::None,
            WakeLockMode::Display,
            WakeLockMode::None,
            WakeLockMode::System,
            WakeLockMode::None,
        ]
    );
}

#[test]
fn test_preference_toggles() {
    let (backend, calls) = MockWakeLockBackend::new();
    let mut ctrl = WakeLockController::new(backend);

    // PreventSleepDisabled while playing (non-fullscreen) => None
    let mut ctx = base_playing_context();
    ctx.prevent_sleep_enabled = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));
    assert!(calls.lock().unwrap().is_empty());

    // PreventSleepDisabled + KeepDisplayAwake enabled + Focused + Fullscreen => Display
    ctx.immersive_or_fullscreen = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    // DisplayKeepAwakeDisabled while PreventSleepDisabled => None
    ctx.keep_display_awake_enabled = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    // DisplayKeepAwakeDisabled while PreventSleepEnabled + Focused + Fullscreen => System
    ctx.prevent_sleep_enabled = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));

    // Re-enabling DisplayKeepAwake upgrades immediately to Display
    ctx.keep_display_awake_enabled = true;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::Display));

    // Disabling DisplayKeepAwake downgrades back to System
    ctx.keep_display_awake_enabled = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));

    // Disabling PreventSleep releases to None
    ctx.prevent_sleep_enabled = false;
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::None));

    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            WakeLockMode::Display,
            WakeLockMode::None,
            WakeLockMode::System,
            WakeLockMode::Display,
            WakeLockMode::System,
            WakeLockMode::None,
        ]
    );
}

#[test]
fn test_deduplication_skips_identical_transitions() {
    let (backend, calls) = MockWakeLockBackend::new();
    let mut ctrl = WakeLockController::new(backend);

    // Default None -> None is a no-op
    assert_eq!(ctrl.set_mode(WakeLockMode::None), Ok(WakeLockMode::None));
    assert_eq!(
        ctrl.apply_context(WakeLockContext::default()),
        Ok(WakeLockMode::None)
    );
    assert!(calls.lock().unwrap().is_empty());

    // Repeated System emissions only invoke backend once
    let ctx = base_playing_context();
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));
    assert_eq!(ctrl.apply_context(ctx), Ok(WakeLockMode::System));
    assert_eq!(
        ctrl.set_mode(WakeLockMode::System),
        Ok(WakeLockMode::System)
    );
    assert_eq!(*calls.lock().unwrap(), vec![WakeLockMode::System]);

    // Explicit release is idempotent
    ctrl.release();
    ctrl.release();
    assert_eq!(
        *calls.lock().unwrap(),
        vec![WakeLockMode::System, WakeLockMode::None]
    );
}

#[test]
fn test_backend_error_preserves_current_mode_for_retry() {
    let (backend, calls) = MockWakeLockBackend::new();
    backend.set_fail_next("transient os error");
    let mut ctrl = WakeLockController::new(backend);

    let err = ctrl.set_mode(WakeLockMode::System).unwrap_err();
    assert!(err.contains("transient os error"));
    assert_eq!(ctrl.current_mode(), WakeLockMode::None);
    assert!(calls.lock().unwrap().is_empty());

    // Retry succeeds because current_mode remained None
    assert_eq!(
        ctrl.set_mode(WakeLockMode::System),
        Ok(WakeLockMode::System)
    );
    assert_eq!(*calls.lock().unwrap(), vec![WakeLockMode::System]);
}

#[test]
fn test_drop_auto_releases_active_wake_lock() {
    let (backend, calls) = MockWakeLockBackend::new();
    {
        let mut ctrl = WakeLockController::new(backend);
        assert_eq!(
            ctrl.set_mode(WakeLockMode::Display),
            Ok(WakeLockMode::Display)
        );
    }
    assert_eq!(
        *calls.lock().unwrap(),
        vec![WakeLockMode::Display, WakeLockMode::None]
    );

    // Dropping a controller already at None does not emit a redundant backend call
    let (backend_idle, calls_idle) = MockWakeLockBackend::new();
    {
        let ctrl = WakeLockController::new(backend_idle);
        assert_eq!(ctrl.current_mode(), WakeLockMode::None);
    }
    assert!(calls_idle.lock().unwrap().is_empty());
}
