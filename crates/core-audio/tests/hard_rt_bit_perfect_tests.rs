//! Wave 3 Hard Real-Time & Bit-Perfect acceptance and stress tests.
//!
//! Covers:
//! 1. 50+ rapid sample-rate & format switches (44.1..192 kHz, PCM <-> DoP <-> Native DSD)
//!    on `MockAudioBackend` + `OutputDeviceFsm` (including injected open failures & recovery)
//!    and on `AudioPlayer::new_headless()` (verifying control-thread coalescing & FSM state).
//! 2. High-frequency concurrent `SpscRingBuffer` stress under backpressure and forced underruns,
//!    exact `RtTelemetry::xrun_count()`, `UnderrunGuard` PCM/DSD/DoP silence + Strict Bit-Perfect
//!    preservation, and generation-counter seek/track-switch flushes with zero stale output.
//! 3. Bit-Perfect zero-modification end-to-end verification (16-bit PCM, 24-in-32 PCM, 32-bit PCM,
//!    DoP across odd-byte chunk boundaries via `WirePacker`, Native DSD DSF LSB-first & DSDIFF
//!    MSB-first) through `DspPipeline` (bypass) -> `WirePacker` -> `SpscRingBuffer` ->
//!    `MockAudioBackend` (inline `render_once` and live `start_render_thread`), plus
//!    `AudioPlayer::set_strict_bit_perfect(true)` & `AudioFormatManager::negotiate` enforcement.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use core_audio::backend::device_fsm::{OutputDeviceFsm, OutputDeviceState};
use core_audio::backend::mock::MockAudioBackend;
use core_audio::backend::{PullAudioBackend, PullStreamConfig};
use core_audio::decoder::dsd::DopFramer;
use core_audio::decoder::pcm::AudioChunk;
use core_audio::dsp::{DspPipeline, FilterType, ParametricBand, ReplayGainConfig, ReplayGainMode};
use core_audio::pipeline::ring_buffer::{SpscRingBuffer, UnderrunGuard};
use core_audio::pipeline::rt_telemetry::RtTelemetry;
use core_audio::verification::{WirePacker, WireSampleFormat};
use core_audio::{AudioFormatManager, AudioPlayer, PlaybackLifecycleState};
use core_types::{
    AudioCodec, AudioDeviceCapabilities, ChannelLayout, DeviceTransportKind, DsdOutputMode,
    DsdRate, Endianness, Interleaving, OutputBackendKind, OutputMode, PlaybackEnginePolicy,
    SampleFormatKind, StreamKey, StreamSourceSpec, UnifiedAudioFormat,
};
use tokio_util::sync::CancellationToken;

fn write_sine_wav(path: &Path, sample_rate: u32, duration_ms: u32) {
    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let num_frames = ((sample_rate as u64 * duration_ms as u64) / 1000).max(1) as usize;
    let data_bytes = (num_frames * channels as usize * 2) as u32;
    let byte_rate = sample_rate * channels as u32 * 2;
    let block_align = channels * 2;
    let riff_size = 36 + data_bytes;

    let mut wav = Vec::with_capacity((44 + data_bytes) as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    let freq = 440.0f64;
    for i in 0..num_frames {
        let t = i as f64 / sample_rate as f64;
        let v = (2.0 * std::f64::consts::PI * freq * t).sin();
        let s = (v * 16_000.0) as i16;
        let le = s.to_le_bytes();
        wav.extend_from_slice(&le);
        wav.extend_from_slice(&le);
    }
    std::fs::write(path, wav).expect("write test wav");
}

fn push_all_blocking(producer: &mut core_audio::Producer<u8>, data: &[u8]) {
    let mut off = 0;
    while off < data.len() {
        let n = producer.push_slice(&data[off..]);
        if n == 0 {
            thread::yield_now();
        } else {
            off += n;
        }
    }
}

// ============================================================================
// 1. 50+ Rapid Sample-Rate & Format Switches Stress Tests
// ============================================================================

#[test]
fn test_50_plus_rapid_rate_and_format_switches_mock_backend_fsm() {
    let guard_delay = Duration::from_millis(1);
    let mut backend = MockAudioBackend::new("Hard-RT Stress DAC")
        .with_guard_delay(guard_delay)
        .with_capture_capacity(64 * 1024);

    assert_eq!(backend.state(), OutputDeviceState::Idle);
    assert_eq!(backend.handle_drop_count(), 0);
    assert_eq!(backend.reconfigure_count(), 0);
    assert_eq!(backend.guard_delay_sleeps(), 0);

    // 9 distinct PCM / DoP / Native DSD hardware configurations covering 44.1..192 kHz + DSD64/128.
    let configs: Vec<PullStreamConfig> = vec![
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 44_100,
            channels: 2,
            wire_format: WireSampleFormat::Int16Le,
            buffer_frames: 128,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 48_000,
            channels: 2,
            wire_format: WireSampleFormat::Int24In32MsbLe,
            buffer_frames: 128,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 88_200,
            channels: 2,
            wire_format: WireSampleFormat::Int24In32MsbLe,
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 96_000,
            channels: 2,
            wire_format: WireSampleFormat::Int32Le,
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 176_400,
            channels: 2,
            wire_format: WireSampleFormat::Dop24In32MsbLe {
                channels: 2,
                is_lsb_first: false,
            },
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 192_000,
            channels: 2,
            wire_format: WireSampleFormat::Int24In32MsbLe,
            buffer_frames: 512,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 2_822_400,
            channels: 2,
            wire_format: WireSampleFormat::NativeDsd { channels: 2 },
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 352_800,
            channels: 2,
            wire_format: WireSampleFormat::Dop24In32MsbLe {
                channels: 2,
                is_lsb_first: true,
            },
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
        PullStreamConfig {
            device_id: Some("mock-rt-dac-0".into()),
            sample_rate: 5_644_800,
            channels: 2,
            wire_format: WireSampleFormat::NativeDsd { channels: 2 },
            buffer_frames: 256,
            strict_bit_perfect: true,
        },
    ];

    const TOTAL_SWITCHES: usize = 54;
    let fault_steps = [18usize, 37usize];
    let mut expected_reconfigures = 0u64;
    let mut expected_drops = 0u64;
    let mut has_active_handle = false;

    for step in 0..TOTAL_SWITCHES {
        let cfg = configs[step % configs.len()].clone();
        let bpf = cfg.wire_format.bytes_per_sample() * cfg.channels as usize;
        let (mut prod, cons) = SpscRingBuffer::<u8>::new((bpf * 512).max(4096));

        let inject_fault = fault_steps.contains(&step);
        if inject_fault {
            backend.inject_open_failure(1);
        }

        // If an active handle existed before this call, reconfigure MUST drop it & sleep guard delay.
        if has_active_handle {
            expected_drops += 1;
        }

        let res = if step == 0 {
            backend.open_stream(cfg.clone(), cons)
        } else {
            backend.reconfigure(cfg.clone(), cons)
        };

        if inject_fault {
            assert!(
                res.is_err(),
                "step {step}: injected open failure must return Err"
            );
            assert_eq!(
                backend.state(),
                OutputDeviceState::Faulted,
                "step {step}: failed strict reconfigure must transition cleanly to Faulted"
            );
            has_active_handle = false;
            assert!(
                backend.telemetry().last_error().is_some(),
                "step {step}: fault should record lock-free RT telemetry error"
            );
            backend.telemetry().clear_error();
        } else {
            res.unwrap_or_else(|e| panic!("step {step}: unexpected reconfigure failure: {e}"));
            assert_eq!(backend.state(), OutputDeviceState::Running);
            assert_eq!(backend.active_config(), Some(&cfg));
            expected_reconfigures += 1;
            has_active_handle = true;

            // Push 64 valid wire frames and pull one deterministic RT period.
            let frames = 64usize;
            let payload = vec![0x5Au8; frames * bpf];
            assert_eq!(prod.push_slice(&payload), payload.len());
            let prev_frames = backend.telemetry().frames_played();
            let rendered = backend.render_once(frames).expect("render_once");
            assert_eq!(rendered, frames);
            assert_eq!(
                backend.telemetry().frames_played(),
                prev_frames + frames as u64
            );
        }

        assert_eq!(
            backend.handle_drop_count(),
            expected_drops,
            "step {step}: handle_drop_count mismatch"
        );
        assert_eq!(
            backend.guard_delay_sleeps(),
            expected_drops,
            "step {step}: guard_delay_sleeps mismatch"
        );
    }

    // Final release must drop the last active handle and wait the post-release guard delay.
    if has_active_handle {
        expected_drops += 1;
    }
    backend.stop_and_release().expect("final stop_and_release");

    assert_eq!(backend.state(), OutputDeviceState::Idle);
    assert_eq!(backend.reconfigure_count(), expected_reconfigures);
    assert_eq!(backend.handle_drop_count(), expected_drops);
    assert_eq!(backend.guard_delay_sleeps(), expected_drops);
    assert!(
        backend
            .last_guard_delay_elapsed()
            .is_some_and(|d| d >= Duration::from_micros(500)),
        "guard delay must actually elapse on exclusive release: {:?}",
        backend.last_guard_delay_elapsed()
    );

    // Every single recorded FSM transition must be strictly valid.
    let history = backend.state_history();
    assert!(
        history.len() > TOTAL_SWITCHES * 3,
        "expected full FSM history across {TOTAL_SWITCHES} switches, got {}",
        history.len()
    );
    for w in history.windows(2) {
        assert!(
            OutputDeviceFsm::can_transition(w[0], w[1]),
            "Illegal OutputDeviceFsm transition recorded: {:?} -> {:?}",
            w[0],
            w[1]
        );
    }
    assert!(
        history.contains(&OutputDeviceState::Faulted),
        "history must include Faulted recovery transitions"
    );
}

#[test]
fn test_50_plus_rapid_mixed_rate_skips_audio_player_coalescing() {
    let tmp_dir =
        std::env::temp_dir().join(format!("lumina_wave3_55_skips_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);

    let wav_44k = tmp_dir.join("rate_44100.wav");
    let wav_48k = tmp_dir.join("rate_48000.wav");
    let wav_96k = tmp_dir.join("rate_96000.wav");
    write_sine_wav(&wav_44k, 44_100, 600);
    write_sine_wav(&wav_48k, 48_000, 600);
    write_sine_wav(&wav_96k, 96_000, 800);

    let player = AudioPlayer::new_headless();
    assert_eq!(player.device_fsm_state(), OutputDeviceState::Idle);

    const TOTAL_SKIPS: usize = 55;
    let mut handles = Vec::with_capacity(TOTAL_SKIPS);
    let mut last_epoch = player.playback_epoch();
    let burst_start = Instant::now();

    for i in 1..=TOTAL_SKIPS {
        let t_click = Instant::now();
        let cancel = CancellationToken::new();
        let caller_epoch = 1_000 + i as u64;
        let play_ep = player
            .begin_skip_transition_with_epoch(caller_epoch, cancel.clone())
            .expect("monotonic caller_epoch must be accepted");
        assert!(
            t_click.elapsed() < Duration::from_millis(25),
            "skip #{i} blocked control path for {:?}",
            t_click.elapsed()
        );

        let cur_epoch = player.playback_epoch();
        assert!(
            cur_epoch > last_epoch,
            "playback_epoch must advance monotonically ({cur_epoch} <= {last_epoch})"
        );
        last_epoch = cur_epoch;

        let wav_path = if i == TOTAL_SKIPS {
            wav_96k.clone()
        } else {
            match i % 3 {
                0 => wav_44k.clone(),
                1 => wav_48k.clone(),
                _ => wav_96k.clone(),
            }
        };
        let p = player.clone();
        handles.push(thread::spawn(move || {
            let spec = StreamSourceSpec::LocalFile {
                key: StreamKey::new("local", format!("wave3-skip-{i}"), "native"),
                path: wav_path.to_string_lossy().to_string(),
                loudness: None,
                album_loudness: None,
            };
            if cancel.is_cancelled() {
                return;
            }
            if let Ok(dec) = core_audio::open_decoder_for_source_spec(&spec, cancel.clone()) {
                let _ = p.start_opened_source_spec_with_metadata(
                    &spec,
                    dec,
                    "Local Wave3",
                    play_ep,
                    cancel,
                    None,
                );
            }
        }));
    }

    assert!(
        burst_start.elapsed() < Duration::from_secs(3),
        "55 rapid skip triggers took {:?}",
        burst_start.elapsed()
    );

    for h in handles {
        h.join().expect("skip opener thread must not panic");
    }

    // Wait briefly for the settled track (#55, 96 kHz) to enter Playing / Running FSM state.
    let settle_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < settle_deadline {
        if player.state_code() == PlaybackLifecycleState::Playing as i32
            && player.device_fsm_state() == OutputDeviceState::Running
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        player.device_fsm_state(),
        OutputDeviceState::Running,
        "settled player must reach OutputDeviceState::Running"
    );
    assert_eq!(
        player.output_info().output.sample_rate_hz,
        96_000,
        "final track #55 must converge on 96 kHz"
    );
    assert!(
        player.output_reopen_count() < TOTAL_SKIPS as u64,
        "control-thread coalescing must avoid reopening hardware on every skip (reopens={})",
        player.output_reopen_count()
    );

    player.stop();
    let idle_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < idle_deadline && player.device_fsm_state() != OutputDeviceState::Idle {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.device_fsm_state(), OutputDeviceState::Idle);

    player.shutdown();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

// ============================================================================
// 2. RingBuffer Stress (Backpressure + Forced Underruns + Generation Flush)
// ============================================================================

#[test]
fn test_spsc_concurrent_stress_backpressure_and_forced_underrun_xruns() {
    const BPF: usize = 8; // Stereo Int32Le (2 ch * 4 bytes)
    const RING_BYTES: usize = 4096; // 512 frames -> forces heavy wraparound & backpressure
    const PHASE1_FRAMES: u32 = 80_000;
    const PHASE2_FRAMES: u32 = 4_000;

    let (mut producer, mut consumer) = SpscRingBuffer::<u8>::new(RING_BYTES);
    let telemetry = Arc::new(RtTelemetry::new());
    let done = Arc::new(AtomicBool::new(false));
    let expected_xruns = Arc::new(AtomicU64::new(0));

    let p_done = Arc::clone(&done);
    let prod_handle = thread::spawn(move || {
        // Phase 1: full-speed backpressure blast.
        let mut chunk = [0u8; 64 * BPF];
        let mut seq = 0u32;
        while seq < PHASE1_FRAMES {
            let count = (PHASE1_FRAMES - seq).min(64) as usize;
            for f in 0..count {
                let v = seq + f as u32;
                let off = f * BPF;
                chunk[off..off + 4].copy_from_slice(&v.to_le_bytes());
                chunk[off + 4..off + 8].copy_from_slice(&(!v).to_le_bytes());
            }
            push_all_blocking(&mut producer, &chunk[..count * BPF]);
            seq += count as u32;
        }

        // Phase 2: deliberately paced writes to trigger forced underruns on the consumer.
        let mut seq2 = PHASE1_FRAMES;
        let end2 = PHASE1_FRAMES + PHASE2_FRAMES;
        while seq2 < end2 {
            let count = (end2 - seq2).min(32) as usize;
            for f in 0..count {
                let v = seq2 + f as u32;
                let off = f * BPF;
                chunk[off..off + 4].copy_from_slice(&v.to_le_bytes());
                chunk[off + 4..off + 8].copy_from_slice(&(!v).to_le_bytes());
            }
            push_all_blocking(&mut producer, &chunk[..count * BPF]);
            seq2 += count as u32;
            if seq2.is_multiple_of(512) {
                thread::sleep(Duration::from_millis(2));
            }
        }
        p_done.store(true, Ordering::Release);
    });

    let c_tel = Arc::clone(&telemetry);
    let c_done = Arc::clone(&done);
    let c_xruns = Arc::clone(&expected_xruns);
    let cons_handle = thread::spawn(move || {
        let mut period_buf = [0u8; 128 * BPF];
        let mut next_expected = 0u32;
        let total_expected = PHASE1_FRAMES + PHASE2_FRAMES;
        let mut dop_phase = false;
        let mut local_xruns = 0u64;

        while next_expected < total_expected {
            let popped = consumer.pop_slice_aligned(&mut period_buf, BPF);
            let valid_frames = popped / BPF;

            // Validate every popped frame before underrun handling.
            for f in 0..valid_frames {
                let off = f * BPF;
                let l = u32::from_le_bytes(period_buf[off..off + 4].try_into().unwrap());
                let r = u32::from_le_bytes(period_buf[off + 4..off + 8].try_into().unwrap());
                assert_eq!(
                    l, next_expected,
                    "SPSC L corruption at frame {next_expected}"
                );
                assert_eq!(
                    r, !next_expected,
                    "SPSC R corruption at frame {next_expected}"
                );
                next_expected += 1;
            }
            c_tel.add_frames_rt(valid_frames as u64);

            if popped < period_buf.len() {
                // Only record forced underruns once producer entered Phase 2 (after Phase 1 drains).
                if next_expected >= PHASE1_FRAMES && !c_done.load(Ordering::Acquire) {
                    UnderrunGuard::handle_wire_underrun(
                        &mut period_buf,
                        popped,
                        WireSampleFormat::Int32Le,
                        2,
                        true,
                        &mut dop_phase,
                        Some(&c_tel),
                    );
                    // Trailing underrun bytes must be pure 0x00 PCM silence.
                    assert!(period_buf[popped..].iter().all(|&b| b == 0x00));
                    local_xruns += 1;
                }
                thread::yield_now();
            }
        }

        // Force 3 explicit full underruns after producer completes so xrun_count > 0 deterministically.
        for _ in 0..3 {
            let popped = consumer.pop_slice_aligned(&mut period_buf, BPF);
            assert_eq!(popped, 0);
            UnderrunGuard::handle_wire_underrun(
                &mut period_buf,
                0,
                WireSampleFormat::Int32Le,
                2,
                true,
                &mut dop_phase,
                Some(&c_tel),
            );
            assert!(period_buf.iter().all(|&b| b == 0x00));
            local_xruns += 1;
        }
        c_xruns.store(local_xruns, Ordering::Release);
    });

    prod_handle.join().expect("producer panicked");
    cons_handle.join().expect("consumer panicked");

    let recorded_xruns = expected_xruns.load(Ordering::Acquire);
    assert!(recorded_xruns >= 3, "must have observed forced underruns");
    assert_eq!(
        telemetry.xrun_count(),
        recorded_xruns,
        "RtTelemetry::xrun_count must match exact underrun events"
    );
    assert_eq!(
        telemetry.frames_played(),
        (PHASE1_FRAMES + PHASE2_FRAMES) as u64
    );
}

#[test]
fn test_underrun_guard_pcm_dsd_dop_silence_and_strict_bit_perfect_preservation() {
    let tel = RtTelemetry::new();
    let mut dop_phase = false;

    // (a) Partial Int16Le PCM underrun:
    //     - strict_bit_perfect = true  -> valid prefix 100% bit-identical, suffix = 0x00.
    //     - strict_bit_perfect = false -> valid prefix tail micro-faded toward 0, suffix = 0x00.
    let valid_frames = 32usize;
    let total_frames = 64usize;
    let bpf_i16 = 4usize; // stereo i16
    let valid_bytes = valid_frames * bpf_i16;
    let mut pcm_orig = vec![0xFFu8; total_frames * bpf_i16];
    for f in 0..valid_frames {
        let sample = 20_000i16.to_le_bytes();
        pcm_orig[f * 4..f * 4 + 2].copy_from_slice(&sample);
        pcm_orig[f * 4 + 2..f * 4 + 4].copy_from_slice(&(-20_000i16).to_le_bytes());
    }

    let mut pcm_strict = pcm_orig.clone();
    UnderrunGuard::handle_wire_underrun(
        &mut pcm_strict,
        valid_bytes,
        WireSampleFormat::Int16Le,
        2,
        true,
        &mut dop_phase,
        Some(&tel),
    );
    assert_eq!(
        &pcm_strict[..valid_bytes],
        &pcm_orig[..valid_bytes],
        "Strict Bit-Perfect MUST leave valid PCM prefix 100% bit-identical"
    );
    assert!(
        pcm_strict[valid_bytes..].iter().all(|&b| b == 0x00),
        "PCM underrun suffix must be 0x00 silence"
    );
    assert_eq!(tel.xrun_count(), 1);

    let mut pcm_normal = pcm_orig.clone();
    UnderrunGuard::handle_wire_underrun(
        &mut pcm_normal,
        valid_bytes,
        WireSampleFormat::Int16Le,
        2,
        false,
        &mut dop_phase,
        Some(&tel),
    );
    assert_ne!(
        &pcm_normal[..valid_bytes],
        &pcm_orig[..valid_bytes],
        "Non-Bit-Perfect partial PCM underrun must apply micro fade-out to valid tail"
    );
    let last_valid_l =
        i16::from_le_bytes([pcm_normal[valid_bytes - 4], pcm_normal[valid_bytes - 3]]);
    assert!(
        last_valid_l.abs() < 2_000,
        "Last faded PCM sample should approach silence, got {last_valid_l}"
    );
    assert!(pcm_normal[valid_bytes..].iter().all(|&b| b == 0x00));
    assert_eq!(tel.xrun_count(), 2);

    // (b) Native DSD partial underrun -> valid prefix untouched, suffix = 0x69 (even when !strict).
    let dsd_valid = 16usize;
    let dsd_orig: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(7) ^ 0xA5).collect();
    for strict in [true, false] {
        let mut buf = dsd_orig.clone();
        UnderrunGuard::handle_wire_underrun(
            &mut buf,
            dsd_valid,
            WireSampleFormat::NativeDsd { channels: 2 },
            2,
            strict,
            &mut dop_phase,
            Some(&tel),
        );
        assert_eq!(
            &buf[..dsd_valid],
            &dsd_orig[..dsd_valid],
            "Native DSD valid prefix must NEVER be modified (strict={strict})"
        );
        assert!(
            buf[dsd_valid..].iter().all(|&b| b == 0x69),
            "Native DSD underrun suffix must be 0x69"
        );
    }
    assert_eq!(tel.xrun_count(), 4);

    // (c) DoP partial underrun -> valid DoP frames untouched, suffix has alternating 0x05/0xFA + 0x69.
    let dop_fmt = WireSampleFormat::Dop24In32MsbLe {
        channels: 2,
        is_lsb_first: false,
    };
    let mut dop_buf = vec![0u8; 8 * 8]; // 8 stereo DoP frames (8 bytes each)
    // Valid frame 0: marker 0x05, valid frame 1: marker 0xFA -> next silence marker must be 0x05!
    let valid_dop_frames: [[u8; 8]; 2] = [
        [0x00, 0x11, 0x22, 0x05, 0x00, 0x33, 0x44, 0x05],
        [0x00, 0x55, 0x66, 0xFA, 0x00, 0x77, 0x88, 0xFA],
    ];
    dop_buf[0..8].copy_from_slice(&valid_dop_frames[0]);
    dop_buf[8..16].copy_from_slice(&valid_dop_frames[1]);
    let valid_dop_bytes = 16usize;

    UnderrunGuard::handle_wire_underrun(
        &mut dop_buf,
        valid_dop_bytes,
        dop_fmt,
        2,
        false, // Even when non-strict, DoP MUST NEVER be gain-scaled!
        &mut dop_phase,
        Some(&tel),
    );
    assert_eq!(&dop_buf[0..8], &valid_dop_frames[0]);
    assert_eq!(&dop_buf[8..16], &valid_dop_frames[1]);
    for (idx, frame) in dop_buf[16..].as_chunks::<8>().0.iter().enumerate() {
        let expected_marker = if idx % 2 == 0 { 0x05 } else { 0xFA };
        assert_eq!(
            frame,
            &[
                0x00,
                0x69,
                0x69,
                expected_marker,
                0x00,
                0x69,
                0x69,
                expected_marker
            ],
            "DoP silence frame {idx} mismatch"
        );
    }
    assert_eq!(tel.xrun_count(), 5);
}

#[test]
fn test_spsc_generation_flush_leaves_zero_stale_samples_in_consumer() {
    let (mut producer, mut consumer) = SpscRingBuffer::<u8>::new(2048);

    // Run 25 consecutive seek / track-switch generations, including double back-to-back flushes.
    for gen_idx in 1u8..=25 {
        let stale_tag = gen_idx.wrapping_mul(2).wrapping_add(1); // odd byte
        let fresh_tag = gen_idx.wrapping_mul(2); // even byte

        // Fill with stale pre-seek data.
        let stale_block = vec![stale_tag; 512];
        assert_eq!(producer.push_slice(&stale_block), 512);

        // Request seek/track-switch flush (double-flush on every 5th iteration).
        let req_ep = producer.request_flush();
        if gen_idx % 5 == 0 {
            let req_ep2 = producer.request_flush();
            assert_eq!(req_ep2, req_ep + 1);
        }

        // Producer syncs to new generation and writes fresh post-seek frames.
        producer.sync_epoch();
        let fresh_block = vec![fresh_tag; 256];
        assert_eq!(producer.push_slice(&fresh_block), 256);

        // Consumer performs RT-safe bounded flush ack and drains.
        assert!(consumer.try_flush_and_ack().is_some());
        let mut out = vec![0u8; 512];
        let popped = consumer.pop_slice_aligned(&mut out, 8);
        assert_eq!(
            popped, 256,
            "gen {gen_idx}: must receive exact post-flush fresh payload"
        );
        assert!(
            out[..popped].iter().all(|&b| b == fresh_tag),
            "gen {gen_idx}: stale sample leaked across generation flush!"
        );
        assert!(
            !out[..popped].contains(&stale_tag),
            "gen {gen_idx}: stale tag 0x{stale_tag:02X} must never appear in consumer output"
        );
    }
}

// ============================================================================
// 3. Bit-Perfect Zero-Modification Bypass End-to-End Tests
// ============================================================================

#[test]
fn test_bit_perfect_zero_modification_bypass_inline_and_threaded_mock_backend() {
    // Configure an aggressive DSP pipeline (+9 dB PEQ, Crossfeed, ReplayGain +6 dB)
    // and assert hard bypass leaves samples 100% untouched bit-for-bit.
    let mut dsp = DspPipeline::new(48_000.0, 2).expect("dsp init");
    dsp.set_peq_bands(vec![ParametricBand {
        filter_type: FilterType::Peaking,
        frequency_hz: 1000.0,
        gain_db: 9.0,
        q_factor: 1.0,
        enabled: true,
    }])
    .expect("peq");
    dsp.set_crossfeed_enabled(true);
    dsp.set_replay_gain(ReplayGainConfig {
        mode: ReplayGainMode::Track,
        preamp_db: 6.0,
        track_gain_db: Some(3.0),
        prevent_clipping: true,
        ..ReplayGainConfig::default()
    });
    assert!(dsp.is_dsp_active());
    dsp.set_bypass(true);
    assert!(dsp.is_bypassed());
    assert!(!dsp.is_dsp_active());

    let mut probe_f64 = vec![0.123456789012345, -0.987654321098765, 0.5, -0.25];
    let probe_orig = probe_f64.clone();
    dsp.process_interleaved(&mut probe_f64);
    assert_eq!(
        probe_f64.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        probe_orig.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        "DspPipeline hard bypass must be bit-identical"
    );

    let mut backend = MockAudioBackend::new("Bit-Perfect Verifier DAC")
        .with_guard_delay(Duration::ZERO)
        .with_capture_capacity(512 * 1024);

    // --- (1) 16-bit PCM (Int16Le) via inline render_once ---
    {
        let samples_i16: Vec<i16> = (0..512i32)
            .map(|i| {
                if i % 2 == 0 {
                    ((i * 113) % 32767) as i16
                } else {
                    (-((i * 197) % 32767)) as i16
                }
            })
            .collect();
        let expected_wire: Vec<u8> = samples_i16.iter().flat_map(|s| s.to_le_bytes()).collect();
        let chunk = AudioChunk::PcmI16 {
            samples: samples_i16,
            channels: 2,
            sample_rate: 44_100,
        };
        let mut packer = WirePacker::new();
        assert!(dsp.is_bypassed()); // Integer fast path skips DSP completely.
        let packed = packer.pack(&chunk, WireSampleFormat::Int16Le).to_vec();
        assert_eq!(packed, expected_wire);

        let (mut prod, cons) = SpscRingBuffer::<u8>::new(16_384);
        backend
            .open_stream(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate: 44_100,
                    channels: 2,
                    wire_format: WireSampleFormat::Int16Le,
                    buffer_frames: 128,
                    strict_bit_perfect: true,
                },
                cons,
            )
            .unwrap();
        assert_eq!(prod.push_slice(&packed), packed.len());
        assert_eq!(backend.render_once(256).unwrap(), 256);
        assert_eq!(
            backend.captured_wire_bytes(),
            expected_wire.as_slice(),
            "16-bit PCM wire bytes must be 100% bit-exact"
        );
    }

    // --- (2) 24-bit-in-32 PCM (Int24In32MsbLe) via BOTH inline & live threaded pull ---
    {
        let samples_i24: Vec<i32> = (0..512i32)
            .map(|i| {
                let raw = ((i * 31_337) % 8_000_000) - 4_000_000;
                if i % 2 == 0 { raw } else { -raw }
            })
            .collect();
        let expected_wire: Vec<u8> = samples_i24
            .iter()
            .flat_map(|&s| (s << 8).to_le_bytes())
            .collect();
        let chunk = AudioChunk::PcmI24In32 {
            samples: samples_i24,
            channels: 2,
            sample_rate: 96_000,
        };
        let mut packer = WirePacker::new();
        let packed = packer
            .pack(&chunk, WireSampleFormat::Int24In32MsbLe)
            .to_vec();
        assert_eq!(packed, expected_wire);

        // Live high-frequency RT pull thread check.
        let (mut prod, cons) = SpscRingBuffer::<u8>::new(32_768);
        backend
            .reconfigure(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate: 96_000,
                    channels: 2,
                    wire_format: WireSampleFormat::Int24In32MsbLe,
                    buffer_frames: 64,
                    strict_bit_perfect: true,
                },
                cons,
            )
            .unwrap();
        assert_eq!(prod.push_slice(&packed), packed.len());

        let base_frames = backend.telemetry().frames_played();
        backend
            .start_render_thread(Duration::from_micros(400))
            .expect("start mock RT thread");
        let deadline = Instant::now() + Duration::from_secs(2);
        while backend.telemetry().frames_played() < base_frames + 256 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        backend.stop_render_thread();

        let captured = backend.captured_wire_bytes();
        assert!(
            captured.len() >= expected_wire.len(),
            "threaded RT pull captured {} bytes, expected at least {}",
            captured.len(),
            expected_wire.len()
        );
        assert_eq!(
            &captured[..expected_wire.len()],
            expected_wire.as_slice(),
            "24-in-32 PCM via live RT pull thread must be 100% bit-exact"
        );
    }

    // --- (3) 32-bit PCM (Int32Le) ---
    {
        let samples_i32: Vec<i32> = vec![
            i32::MAX,
            i32::MIN + 1,
            0x1234_5678,
            -0x0FED_CBA9,
            0x7FFF_0001,
            -0x7FFF_0002,
            1,
            -1,
        ]
        .into_iter()
        .cycle()
        .take(256)
        .collect();
        let expected_wire: Vec<u8> = samples_i32.iter().flat_map(|s| s.to_le_bytes()).collect();
        let chunk = AudioChunk::PcmI32 {
            samples: samples_i32,
            channels: 2,
            sample_rate: 192_000,
        };
        let mut packer = WirePacker::new();
        let packed = packer.pack(&chunk, WireSampleFormat::Int32Le).to_vec();
        assert_eq!(packed, expected_wire);

        let (mut prod, cons) = SpscRingBuffer::<u8>::new(16_384);
        backend
            .reconfigure(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate: 192_000,
                    channels: 2,
                    wire_format: WireSampleFormat::Int32Le,
                    buffer_frames: 64,
                    strict_bit_perfect: true,
                },
                cons,
            )
            .unwrap();
        assert_eq!(prod.push_slice(&packed), packed.len());
        assert_eq!(backend.render_once(128).unwrap(), 128);
        assert_eq!(
            backend.captured_wire_bytes(),
            expected_wire.as_slice(),
            "32-bit PCM wire bytes must be 100% bit-exact"
        );
    }

    // --- (4) DoP across odd-byte chunk boundaries via WirePacker ---
    {
        // 20 bytes total (10 bytes per channel = 5 DoP stereo frames), split across odd per-channel
        // chunk sizes: 6 bytes (3 bytes/ch -> 1 frame + 1 pending byte/ch) + 14 bytes (7 bytes/ch).
        let full_dsd: Vec<u8> = (0..20u8)
            .map(|i| 0x10u8.wrapping_add(i.wrapping_mul(11)))
            .collect();
        let mut ref_framer = DopFramer::new();
        let mut expected_dop = Vec::new();
        ref_framer.pack_dsd_to_wire_le(&full_dsd, 2, false, &mut expected_dop);
        assert_eq!(expected_dop.len(), 5 * 2 * 4); // 5 frames * 2 ch * 4 bytes

        let chunk1 = AudioChunk::DsdBitstream {
            bytes: full_dsd[..6].to_vec(),
            channels: 2,
            sample_rate: 2_822_400,
            is_lsb_first: false,
        };
        let chunk2 = AudioChunk::DsdBitstream {
            bytes: full_dsd[6..].to_vec(),
            channels: 2,
            sample_rate: 2_822_400,
            is_lsb_first: false,
        };
        let dop_wire = WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        };

        let mut packer = WirePacker::new();
        let p1 = packer.pack(&chunk1, dop_wire).to_vec();
        assert_eq!(
            p1.len(),
            8,
            "first 3 bytes/ch chunk yields 1 complete DoP stereo frame"
        );
        assert_eq!(
            packer.pending_dop_bytes(),
            2,
            "must carry 1 pending byte per channel across boundary"
        );
        let p2 = packer.pack(&chunk2, dop_wire).to_vec();
        assert_eq!(packer.pending_dop_bytes(), 0);

        let (mut prod, cons) = SpscRingBuffer::<u8>::new(4096);
        backend
            .reconfigure(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate: 176_400,
                    channels: 2,
                    wire_format: dop_wire,
                    buffer_frames: 64,
                    strict_bit_perfect: true,
                },
                cons,
            )
            .unwrap();
        assert_eq!(prod.push_slice(&p1), p1.len());
        assert_eq!(prod.push_slice(&p2), p2.len());
        assert_eq!(backend.render_once(5).unwrap(), 5);
        assert_eq!(
            backend.captured_wire_bytes(),
            expected_dop.as_slice(),
            "DoP across odd-byte chunk boundaries must be 100% byte-for-byte identical"
        );
    }

    // --- (5) Native DSD: DSF (LSB-first) & DSDIFF (MSB-first) ---
    for (label, is_lsb_first, target_lsb_first) in [
        ("DSF LSB-first passthrough", true, Some(true)),
        ("DSF LSB-first -> MSB-first target", true, Some(false)),
        ("DSDIFF MSB-first passthrough", false, Some(false)),
        ("DSDIFF MSB-first -> LSB-first target", false, Some(true)),
    ] {
        let raw_dsd: Vec<u8> = (0..=255u8).map(|i| i.wrapping_mul(29) ^ 0x5A).collect();
        let expected_wire: Vec<u8> = if target_lsb_first == Some(is_lsb_first) {
            raw_dsd.clone()
        } else {
            raw_dsd.iter().map(|b| b.reverse_bits()).collect()
        };
        let chunk = AudioChunk::DsdBitstream {
            bytes: raw_dsd,
            channels: 2,
            sample_rate: 2_822_400,
            is_lsb_first,
        };
        let mut packer = WirePacker::new().with_native_dsd_target_lsb_first(target_lsb_first);
        let native_wire = WireSampleFormat::NativeDsd { channels: 2 };
        let packed = packer.pack(&chunk, native_wire).to_vec();
        assert_eq!(packed, expected_wire, "{label}: WirePacker mismatch");

        let (mut prod, cons) = SpscRingBuffer::<u8>::new(4096);
        backend
            .reconfigure(
                PullStreamConfig {
                    device_id: Some("mock-rt-dac-0".into()),
                    sample_rate: 2_822_400,
                    channels: 2,
                    wire_format: native_wire,
                    buffer_frames: 64,
                    strict_bit_perfect: true,
                },
                cons,
            )
            .unwrap();
        assert_eq!(prod.push_slice(&packed), packed.len());
        assert_eq!(backend.render_once(128).unwrap(), 128);
        assert_eq!(
            backend.captured_wire_bytes(),
            expected_wire.as_slice(),
            "{label}: captured Native DSD wire bytes must be 100% bit-exact"
        );
    }

    backend.stop_and_release().unwrap();
}

#[test]
fn test_strict_bit_perfect_enforces_no_shared_fallback_and_format_manager_rejection() {
    // (a) AudioPlayer::set_strict_bit_perfect(true) automatically locks allow_shared_fallback = false.
    let player = AudioPlayer::new_headless();
    assert!(!player.is_strict_bit_perfect());
    assert!(player.engine_policy().allow_shared_fallback);

    player.set_strict_bit_perfect(true).unwrap();
    assert!(player.is_strict_bit_perfect());
    assert!(
        !player.engine_policy().allow_shared_fallback,
        "set_strict_bit_perfect(true) MUST force allow_shared_fallback = false"
    );

    // Attempting to re-enable shared fallback while Strict Mode is active must stay blocked.
    player.set_allow_shared_fallback(true);
    assert!(
        !player.engine_policy().allow_shared_fallback,
        "allow_shared_fallback must remain false while strict_bit_perfect is true"
    );

    // Disabling Strict Mode restores the caller's saved fallback preference.
    player.set_strict_bit_perfect(false).unwrap();
    assert!(!player.is_strict_bit_perfect());
    assert!(player.engine_policy().allow_shared_fallback);
    player.shutdown();

    // (b) AudioFormatManager::negotiate rejects shared/resampled/DSD->PCM fallback in strict mode.
    let strict_policy = PlaybackEnginePolicy {
        strict_bit_perfect: true,
        allow_shared_fallback: true, // Even if caller left flag true, strict_bit_perfect wins!
        dsd_output_mode: DsdOutputMode::Auto,
        ..PlaybackEnginePolicy::default()
    };

    let shared_only_dac = AudioDeviceCapabilities {
        device_id: "shared-bt".into(),
        name: "Shared-Only Speaker".into(),
        backend: OutputBackendKind::WindowsWasapiShared,
        transport: DeviceTransportKind::Bluetooth,
        is_default: true,
        is_exclusive: false,
        supported_sample_rates: vec![48_000],
        supported_bit_depths: vec![16],
        supported_container_bits: vec![16, 32],
        supported_channels: vec![2],
        supported_output_modes: vec![OutputMode::WasapiShared],
        supports_native_dsd: false,
        supports_dop: false,
        supports_float32: true,
        max_dsd_rate: None,
        asio_available: false,
        asio_driver_name: None,
        exclusive_available: false,
        probe_note: None,
    };

    let pcm_96k = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 96_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        valid_bits: 24,
        container_bits: 32,
        sample_format: SampleFormatKind::Int24In32,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    // 1. Shared-only device rejected in strict mode.
    let err_shared = AudioFormatManager::negotiate(&pcm_96k, &shared_only_dac, &strict_policy)
        .expect_err("strict mode must reject shared-only fallback");
    assert!(!err_shared.is_empty());

    // 2. Exclusive device missing 96 kHz rejected (no silent resampling).
    let excl_48k_only = AudioDeviceCapabilities {
        device_id: "excl-48k".into(),
        name: "48kHz Exclusive DAC".into(),
        backend: OutputBackendKind::WindowsWasapiExclusive,
        transport: DeviceTransportKind::UsbDac,
        is_default: false,
        is_exclusive: true,
        supported_sample_rates: vec![44_100, 48_000],
        supported_bit_depths: vec![16, 24],
        supported_container_bits: vec![16, 32],
        supported_channels: vec![2],
        supported_output_modes: vec![OutputMode::WasapiExclusive],
        supports_native_dsd: false,
        supports_dop: false,
        supports_float32: false,
        max_dsd_rate: None,
        asio_available: false,
        asio_driver_name: None,
        exclusive_available: true,
        probe_note: None,
    };
    let err_resample = AudioFormatManager::negotiate(&pcm_96k, &excl_48k_only, &strict_policy)
        .expect_err("strict mode must reject unsupported sample rate instead of resampling");
    assert!(!err_resample.is_empty());

    // 3. DSD64 on PCM-only exclusive device rejected (no DSD->PCM fallback in strict mode).
    let dsd64 = UnifiedAudioFormat {
        codec: AudioCodec::Dsf,
        sample_rate: 2_822_400,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        valid_bits: 1,
        container_bits: 8,
        sample_format: SampleFormatKind::DsdU8,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: Some(DsdRate::Dsd64),
    };
    let err_dsd_auto = AudioFormatManager::negotiate(&dsd64, &excl_48k_only, &strict_policy)
        .expect_err("strict mode must reject DSD->PCM fallback under Auto");
    assert!(!err_dsd_auto.is_empty());

    let strict_dsd_to_pcm = PlaybackEnginePolicy {
        strict_bit_perfect: true,
        dsd_output_mode: DsdOutputMode::DsdToPcm,
        ..PlaybackEnginePolicy::default()
    };
    let err_dsd_explicit =
        AudioFormatManager::negotiate(&dsd64, &excl_48k_only, &strict_dsd_to_pcm)
            .expect_err("strict mode must reject explicit DsdToPcm");
    assert!(!err_dsd_explicit.is_empty());
}
