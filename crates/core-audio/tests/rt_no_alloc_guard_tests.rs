//! Separate integration test binary installing a custom `#[global_allocator]` to prove
//! **0 heap allocations, 0 deallocations, and 0 reallocations** inside real-time audio callback
//! hot paths (`MockAudioBackend::render_once`, `Consumer::{pop_slice_aligned, try_flush_and_ack,
//! try_clear}`, `UnderrunGuard`, `RtTelemetry`, `try_global_tap().feed_wire`, `AudioFadeControl`,
//! `LinearFadeState`, fade/crossfade helpers, and `render_cpal_output_chunked`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use core_audio::backend::cpal_shared::render_cpal_output_chunked;
use core_audio::backend::mock::MockAudioBackend;
use core_audio::backend::{PullAudioBackend, PullStreamConfig};
use core_audio::pipeline::fade::{
    AudioFadeControl, FadeDirection, LinearFadeState, apply_fade_ramp_to_wire_bytes_guarded,
    crossfade_wire_bytes_guarded, fade_out_f32_tail_guarded, fade_out_wire_tail_guarded,
};
use core_audio::pipeline::ring_buffer::{SpscRingBuffer, UnderrunGuard};
use core_audio::pipeline::rt_telemetry::{RtErrorCode, RtTelemetry};
use core_audio::verification::WireSampleFormat;
use core_audio::visualizer::{init_global_tap, try_global_tap};

thread_local! {
    static IN_RT_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

static RT_ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static RT_DEALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static RT_REALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Serializes tests in this binary so global RT allocation counters measure one test at a time.
static TEST_SERIALIZER: Mutex<()> = Mutex::new(());

struct RtNoAllocGuard;

unsafe impl GlobalAlloc for RtNoAllocGuard {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = IN_RT_CALLBACK.try_with(|flag| {
            if flag.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = IN_RT_CALLBACK.try_with(|flag| {
            if flag.get() {
                RT_DEALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        });
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = IN_RT_CALLBACK.try_with(|flag| {
            if flag.get() {
                RT_REALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: RtNoAllocGuard = RtNoAllocGuard;

struct RtScopeGuard;

impl RtScopeGuard {
    fn enter() -> Self {
        RT_ALLOC_COUNT.store(0, Ordering::SeqCst);
        RT_DEALLOC_COUNT.store(0, Ordering::SeqCst);
        RT_REALLOC_COUNT.store(0, Ordering::SeqCst);
        IN_RT_CALLBACK.with(|f| f.set(true));
        Self
    }

    fn counts(&self) -> (usize, usize, usize) {
        (
            RT_ALLOC_COUNT.load(Ordering::SeqCst),
            RT_DEALLOC_COUNT.load(Ordering::SeqCst),
            RT_REALLOC_COUNT.load(Ordering::SeqCst),
        )
    }
}

impl Drop for RtScopeGuard {
    fn drop(&mut self) {
        IN_RT_CALLBACK.with(|f| f.set(false));
    }
}

#[test]
fn test_allocator_guard_sanity_detects_heap_alloc_and_dealloc() {
    let _serial = TEST_SERIALIZER.lock().unwrap();

    let (allocs, deallocs, _) = {
        let guard = RtScopeGuard::enter();
        {
            let mut v: Vec<u8> = Vec::with_capacity(256);
            v.push(42);
            std::hint::black_box(&v);
        }
        guard.counts()
    };

    assert!(
        allocs >= 1 && deallocs >= 1,
        "RtNoAllocGuard must observe Vec alloc/dealloc (got allocs={allocs}, deallocs={deallocs})"
    );
}

#[test]
fn test_zero_alloc_in_mock_rt_render_steady_state_underrun_and_flush() {
    let _serial = TEST_SERIALIZER.lock().unwrap();

    // Pre-initialize visualizer tap & enable it strictly OFF-RT.
    let tap = init_global_tap();
    tap.set_enabled(true);
    assert!(try_global_tap().is_some());

    // Exercise PCM (strict + non-strict), DoP, and Native DSD formats.
    let cases = [
        (
            "PCM Int24In32MsbLe non-strict",
            48_000u32,
            WireSampleFormat::Int24In32MsbLe,
            false,
        ),
        (
            "PCM Int24In32MsbLe strict",
            96_000u32,
            WireSampleFormat::Int24In32MsbLe,
            true,
        ),
        (
            "DoP24In32MsbLe strict",
            176_400u32,
            WireSampleFormat::Dop24In32MsbLe {
                channels: 2,
                is_lsb_first: false,
            },
            true,
        ),
        (
            "NativeDsd strict",
            2_822_400u32,
            WireSampleFormat::NativeDsd { channels: 2 },
            true,
        ),
    ];

    for (label, sample_rate, wire_format, strict_bit_perfect) in cases {
        let bpf = wire_format.bytes_per_sample() * 2;
        let (mut producer, consumer) = SpscRingBuffer::<u8>::new(65_536);
        let mut backend = MockAudioBackend::new("No-Alloc RT DAC")
            .with_guard_delay(Duration::ZERO)
            .with_capture_capacity(256 * 1024);

        backend
            .open_stream(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate,
                    channels: 2,
                    wire_format,
                    buffer_frames: 128,
                    strict_bit_perfect,
                },
                consumer,
            )
            .expect("open_stream off-RT");

        // Pre-fill ring buffer off-RT with 4.5 periods so we hit steady-state, partial underrun,
        // and full underrun inside the RT guard!
        let steady_bytes = vec![0x3Cu8; (128 * 4 + 40) * bpf];
        assert_eq!(producer.push_slice(&steady_bytes), steady_bytes.len());

        // --- RT Phase A: 4 full steady-state periods + 1 partial underrun + 2 full underruns ---
        let (allocs_a, deallocs_a, reallocs_a) = {
            let guard = RtScopeGuard::enter();
            for _ in 0..7 {
                let rendered = backend.render_once(128).expect("render_once RT");
                std::hint::black_box(rendered);
            }
            guard.counts()
        };
        assert_eq!(
            (allocs_a, deallocs_a, reallocs_a),
            (0, 0, 0),
            "{label} Phase A (steady + partial/full underrun) MUST perform 0 heap ops"
        );
        assert!(
            backend.telemetry().xrun_count() >= 3,
            "{label}: expected >= 3 xruns from partial + full underruns"
        );

        // --- Off-RT: queue stale data, request generation flush, sync producer & push fresh ---
        let stale = vec![0xAAu8; 256 * bpf];
        assert_eq!(producer.push_slice(&stale), stale.len());
        let _ = producer.request_flush();
        producer.sync_epoch();
        let fresh = vec![0x55u8; 256 * bpf];
        assert_eq!(producer.push_slice(&fresh), fresh.len());

        // --- RT Phase B: consumer observes generation flush & renders fresh frames ---
        let (allocs_b, deallocs_b, reallocs_b) = {
            let guard = RtScopeGuard::enter();
            for _ in 0..3 {
                let rendered = backend.render_once(128).expect("render_once post-flush RT");
                std::hint::black_box(rendered);
            }
            guard.counts()
        };
        assert_eq!(
            (allocs_b, deallocs_b, reallocs_b),
            (0, 0, 0),
            "{label} Phase B (generation flush + fresh pull) MUST perform 0 heap ops"
        );

        backend.stop_and_release().expect("stop_and_release off-RT");
    }
}

#[test]
fn test_zero_alloc_in_ring_buffer_telemetry_fade_and_cpal_chunk_rt_primitives() {
    let _serial = TEST_SERIALIZER.lock().unwrap();

    // Off-RT setup of all RT primitives and pre-allocated buffers.
    let tap = init_global_tap();
    tap.set_enabled(true);

    let (mut producer, mut consumer) = SpscRingBuffer::<u8>::new(16_384);
    let telemetry = RtTelemetry::new();
    let fade_ctrl = AudioFadeControl::new_for_mode(false, false, false);
    let mut fade_state = LinearFadeState::new_for_mode(48_000, false, false, false);

    let mut wire_buf = [0x22u8; 512];
    let mut wire_a = [0x11u8; 512];
    let wire_b = [0x44u8; 512];
    let mut wire_out = [0x00u8; 512];
    let mut xfade_pos_normal = 0usize;
    let mut xfade_pos_strict = 0usize;
    let mut f32_buf = [0.25f32; 512];
    let mut cpal_out = [0.0f32; 1024];
    let mut dop_phase = false;

    // Seed ring buffer off-RT, then request flush and push fresh data.
    let seed = [0x77u8; 1024];
    assert_eq!(producer.push_slice(&seed), 1024);
    let _ = producer.request_flush();
    producer.sync_epoch();
    assert_eq!(producer.push_slice(&seed), 1024);

    let (allocs, deallocs, reallocs) = {
        let guard = RtScopeGuard::enter();

        // 1. SPSC RT flush, aligned pop, and bounded clear.
        let flushed = consumer.try_flush_and_ack();
        std::hint::black_box(flushed);
        let popped = consumer.pop_slice_aligned(&mut wire_buf, 8);
        std::hint::black_box(popped);
        let cleared = consumer.try_clear();
        std::hint::black_box(cleared);

        // 2. UnderrunGuard across PCM, DoP, Native DSD, and f32.
        UnderrunGuard::handle_wire_underrun(
            &mut wire_buf,
            128,
            WireSampleFormat::Int24In32MsbLe,
            2,
            false,
            &mut dop_phase,
            Some(&telemetry),
        );
        UnderrunGuard::handle_wire_underrun(
            &mut wire_buf,
            128,
            WireSampleFormat::Int24In32MsbLe,
            2,
            true,
            &mut dop_phase,
            Some(&telemetry),
        );
        UnderrunGuard::handle_wire_underrun(
            &mut wire_buf,
            64,
            WireSampleFormat::Dop24In32MsbLe {
                channels: 2,
                is_lsb_first: false,
            },
            2,
            true,
            &mut dop_phase,
            Some(&telemetry),
        );
        UnderrunGuard::handle_wire_underrun(
            &mut wire_buf,
            64,
            WireSampleFormat::NativeDsd { channels: 2 },
            2,
            true,
            &mut dop_phase,
            Some(&telemetry),
        );
        UnderrunGuard::handle_f32_underrun(&mut f32_buf, 128, 2, false, Some(&telemetry));

        // 3. RtTelemetry RT methods.
        telemetry.add_frames_rt(256);
        telemetry.record_xrun_rt();
        telemetry.set_peaks_rt(0.8, 0.75);
        telemetry.record_error_rt(RtErrorCode::BufferGetFailed, -1);
        std::hint::black_box(telemetry.generation());

        // 4. Visualizer try_global_tap().feed_wire RT path.
        if let Some(rt_tap) = try_global_tap() {
            rt_tap.feed_wire(&wire_a, WireSampleFormat::Int16Le, 2, 48_000);
        }

        // 5. AudioFadeControl + LinearFadeState + guarded wire/f32 fade & crossfade helpers.
        fade_ctrl.mark_audible();
        std::hint::black_box(fade_ctrl.target());
        std::hint::black_box(fade_ctrl.is_fade_out_done());
        fade_ctrl.mark_fade_out_done();
        apply_fade_ramp_to_wire_bytes_guarded(
            &mut wire_a,
            WireSampleFormat::Int16Le,
            2,
            &mut fade_state,
            FadeDirection::Up,
            false,
        );
        apply_fade_ramp_to_wire_bytes_guarded(
            &mut wire_a,
            WireSampleFormat::Int16Le,
            2,
            &mut fade_state,
            FadeDirection::Down,
            true,
        );
        fade_out_wire_tail_guarded(&mut wire_a, WireSampleFormat::Int16Le, 2, 32, false);
        fade_out_f32_tail_guarded(&mut f32_buf, 2, 32, false);
        let n1 = crossfade_wire_bytes_guarded(
            &wire_a,
            &wire_b,
            &mut wire_out,
            WireSampleFormat::Int16Le,
            2,
            &mut xfade_pos_normal,
            64,
            false,
        );
        std::hint::black_box(n1);
        let n2 = crossfade_wire_bytes_guarded(
            &wire_a,
            &wire_b,
            &mut wire_out,
            WireSampleFormat::Int16Le,
            2,
            &mut xfade_pos_strict,
            64,
            true,
        );
        std::hint::black_box(n2);

        // 6. Reduced-stack cpal chunked render helper.
        render_cpal_output_chunked(&mut cpal_out, 2, |scratch: &mut [f32]| {
            for (i, s) in scratch.iter_mut().enumerate() {
                *s = ((i & 15) as f32) * 0.01;
            }
            true
        });

        guard.counts()
    };

    assert_eq!(
        (allocs, deallocs, reallocs),
        (0, 0, 0),
        "All RT primitives MUST perform 0 heap allocs/deallocs/reallocs (got allocs={allocs}, deallocs={deallocs}, reallocs={reallocs})"
    );
    assert!(telemetry.frames_played() >= 256);
    assert!(telemetry.xrun_count() >= 6);
    assert_eq!(
        telemetry.last_error(),
        Some((RtErrorCode::BufferGetFailed, -1))
    );
}
