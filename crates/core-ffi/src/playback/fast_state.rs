use crate::engine::{EngineState, get_engine};
use crate::error::{LUMINA_ERR_NULL_POINTER, LUMINA_OK, catch_unwind_ffi, set_last_error};
use core_types::DeckState;
use std::os::raw::c_int;
use std::sync::atomic::Ordering;

/// Fixed 64-byte C-ABI struct returned by `lumina_playback_get_fast_state` for
/// high-frequency polling without JSON serialization or heap allocations.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LuminaPlaybackFastState {
    pub status: i32,
    pub is_seeking: u8,
    pub device_lost: u8,
    pub has_error: u8,
    pub standby_ready: u8,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playback_epoch: u64,
    pub seek_epoch: u64,
    pub swap_generation: u64,
    pub play_request_id: u64,
    pub loaded_request_id: u64,
}

pub(crate) fn build_fast_playback_state(engine: &EngineState) -> LuminaPlaybackFastState {
    let play_request_id = engine.play_request_id.load(Ordering::SeqCst);
    let loaded_request_id = engine.loaded_request_id.load(Ordering::SeqCst);
    let player_opt = engine.player_clone();

    let (
        mut state_code,
        mut position_ms,
        mut duration_ms,
        seek_epoch,
        is_seeking,
        device_lost,
        swap_generation,
        player_epoch,
        standby_ready,
    ) = if let Some(ref player) = player_opt {
        (
            player.state_code(),
            player.position_ms(),
            player.duration_ms(),
            player.seek_epoch(),
            player.is_seeking(),
            player.is_device_lost(),
            player.swap_generation(),
            player.playback_epoch(),
            player.deck_state(player.standby_deck()) == DeckState::StandbyReady,
        )
    } else {
        (
            engine.playback_state.load(Ordering::SeqCst),
            engine.position_ms.load(Ordering::Relaxed),
            engine.duration_ms.load(Ordering::Relaxed),
            0u64,
            false,
            false,
            0u64,
            0u64,
            false,
        )
    };

    let engine_state = engine.playback_state.load(Ordering::SeqCst);
    let has_real_stream = engine.has_real_stream.load(Ordering::SeqCst);
    if play_request_id > loaded_request_id {
        state_code = 5;
        position_ms = 0;
        duration_ms = engine.duration_ms.load(Ordering::Relaxed);
    } else if !has_real_stream && engine_state == 4 {
        state_code = 4;
        duration_ms = 0;
    } else if !has_real_stream && engine_state == 3 {
        state_code = 3;
    } else if !has_real_stream && engine_state == 1 {
        state_code = 1;
        position_ms = 0;
    }

    let playback_epoch = engine.current_playback_epoch().max(player_epoch);

    LuminaPlaybackFastState {
        status: state_code,
        is_seeking: u8::from(is_seeking),
        device_lost: u8::from(device_lost),
        has_error: u8::from(state_code == 4),
        standby_ready: u8::from(standby_ready),
        position_ms,
        duration_ms,
        playback_epoch,
        seek_epoch,
        swap_generation,
        play_request_id,
        loaded_request_id,
    }
}

/// Writes the current lightweight playback state snapshot into `out` without JSON
/// allocation. Returns `LUMINA_OK` (0) on success or `LUMINA_ERR_NULL_POINTER` if `out` is null.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_playback_get_fast_state(out: *mut LuminaPlaybackFastState) -> c_int {
    catch_unwind_ffi(
        LUMINA_ERR_NULL_POINTER,
        "lumina_playback_get_fast_state",
        || {
            if out.is_null() {
                set_last_error("out pointer must not be null");
                return Ok(LUMINA_ERR_NULL_POINTER);
            }
            let engine = get_engine();
            let snap = build_fast_playback_state(&engine);
            unsafe {
                *out = snap;
            }
            Ok(LUMINA_OK)
        },
    )
}
