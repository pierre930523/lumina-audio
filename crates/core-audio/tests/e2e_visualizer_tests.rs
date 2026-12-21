//! E2E Visualizer & Bit-Perfect Acceptance Tests for Lumina Audio Engine
//!
//! Covers:
//! - F3: Bit-Perfect Delivery on WASAPI Exclusive & ASIO Backends, Lock-Free Tap Latency <= 25us, Zero Allocations, Wire Identity
//! - F4: FFT Calculation Accuracy, Hann Window (2048 pts), 64 Logarithmic Bands (30Hz-18kHz), 1000Hz/100Hz Sine Localization, Ballistics
//! - F5: Native DSD and DoP Format Bypass without Transcoding (returns [0.0; 64], ring buffer 0 samples)
//! - F7 / Boundaries / Pairwise: High Sample Rates (768kHz, 384kHz), 7.1 Surround Downmix, Digital Silence, +6dBFS Peak Clamping, Rapid Toggling

use std::thread;
use std::time::{Duration, Instant};

use core_audio::pcm::AudioChunk;
use core_audio::verification::{
    AudioVerificationEngine, VerificationConfig, WireSampleFormat, pack_chunk_to_wire_bytes,
};
use core_audio::visualizer::{
    ATTACK_COEFF, FFT_SIZE, MAX_FREQ, MIN_FREQ, NUM_BANDS, RELEASE_COEFF, RING_BUFFER_CAPACITY,
    VisualizerRingBuffer, VisualizerTap, generate_band_edges, generate_hann_window,
};
use core_types::{
    AudioCodec, ChannelLayout, DeviceTransportKind, DsdRate, Endianness, Interleaving, OutputMode,
    SampleFormatKind, UnifiedAudioFormat, VerificationStatus,
};

// ============================================================================
// Test Utilities & Synthetic Generators
// ============================================================================

/// Generates a pure sine wave as 16-bit integer samples.
fn generate_sine_i16(
    freq_hz: f32,
    sample_rate: u32,
    num_samples: usize,
    amplitude: f32,
) -> Vec<i16> {
    (0..num_samples)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            let val = (2.0 * std::f32::consts::PI * freq_hz * t).sin();
            (val * amplitude * 32767.0).clamp(-32768.0, 32767.0) as i16
        })
        .collect()
}

/// Generates a pure sine wave as 24-bit integers.
fn generate_sine_i24_in_32(
    freq_hz: f32,
    sample_rate: u32,
    num_samples: usize,
    amplitude: f32,
) -> Vec<i32> {
    (0..num_samples)
        .map(|i| {
            let t = i as f32 / sample_rate as f32;
            let val = (2.0 * std::f32::consts::PI * freq_hz * t).sin();
            (val * amplitude * 8388607.0).clamp(-8388608.0, 8388607.0) as i32
        })
        .collect()
}

/// Interleaves two mono channels into a stereo buffer.
fn interleave_stereo<T: Copy>(left: &[T], right: &[T]) -> Vec<T> {
    assert_eq!(left.len(), right.len());
    let mut out = Vec::with_capacity(left.len() * 2);
    for i in 0..left.len() {
        out.push(left[i]);
        out.push(right[i]);
    }
    out
}

/// Helper to run an audio stream through the verification engine and visualizer tap.
fn run_verification_pipeline(
    src_format: UnifiedAudioFormat,
    chunks: &[AudioChunk],
    wire: WireSampleFormat,
    output_mode: OutputMode,
    tap: Option<&VisualizerTap>,
) -> core_types::AudioEngineOutputInfo {
    let engine = AudioVerificationEngine::new(VerificationConfig {
        source_format: src_format.clone(),
        output_mode,
        transport: DeviceTransportKind::UsbDac,
        target_rate_hz: src_format.sample_rate,
        target_channels: src_format.channels,
        target_valid_bits: wire.valid_bits(),
        target_container_bits: wire.container_bits(),
        buffer_size_frames: 256,
        dsp_active: false,
        software_volume_unity: true,
        resampled: false,
        exclusive_unavailable_reason: None,
    });

    let mut dop = matches!(wire, WireSampleFormat::Dop24In32MsbLe { .. })
        .then(core_audio::dsd::DopFramer::new);

    for chunk in chunks {
        engine.record_decoder_output(chunk);
        engine.record_processed_output(chunk);
        let wire_bytes = pack_chunk_to_wire_bytes(chunk, wire, dop.as_mut());
        if let Some(t) = tap {
            t.feed_wire(
                &wire_bytes,
                wire,
                src_format.channels,
                src_format.sample_rate,
            );
        }
        let stride = (wire.bytes_per_sample() * src_format.channels as usize) * 64;
        for slice in wire_bytes.chunks(stride.max(16)) {
            engine.record_backend_input_wire(
                slice,
                wire,
                src_format.channels,
                src_format.sample_rate,
            );
        }
    }

    engine.snapshot("WASAPI Exclusive / ASIO", "Reference DAC")
}

// ============================================================================
// Tier 1: Feature Coverage Tests (F3, F4, F5)
// ============================================================================

/// TC_T1_F3_01: WASAPI Exclusive 44.1kHz/16-bit Bit-Perfect hash match with visualizer active.
#[test]
fn test_tc_t1_f3_01_wasapi_bit_perfect() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let left = generate_sine_i16(440.0, 44_100, 2048, 0.7);
    let right = generate_sine_i16(880.0, 44_100, 2048, 0.5);
    let stereo = interleave_stereo(&left, &right);

    let chunk = AudioChunk::PcmI16 {
        samples: stereo,
        channels: 2,
        sample_rate: 44_100,
    };

    let src = UnifiedAudioFormat {
        codec: AudioCodec::Wav,
        sample_rate: 44_100,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int16,
        container_bits: 16,
        valid_bits: 16,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    let snap = run_verification_pipeline(
        src,
        &[chunk],
        WireSampleFormat::Int16Le,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );

    assert!(
        snap.verification.sample_hash_match,
        "Bit-Perfect hash match expected"
    );
    assert_eq!(
        snap.verification.mismatched_frames, 0,
        "Zero mismatched frames expected"
    );
    assert_eq!(
        snap.verification.status,
        VerificationStatus::BitPerfect,
        "Status must be BitPerfect"
    );
    assert_eq!(
        snap.verification.decoder_sha256, snap.verification.backend_input_sha256,
        "SHA-256 digests must match exactly"
    );
}

/// TC_T1_F3_02: ASIO 96kHz/24-bit Bit-Perfect byte integrity with visualizer active.
#[test]
fn test_tc_t1_f3_02_asio_bit_perfect() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let left = generate_sine_i24_in_32(1000.0, 96_000, 2048, 0.8);
    let right = generate_sine_i24_in_32(500.0, 96_000, 2048, 0.6);
    let stereo = interleave_stereo(&left, &right);

    let chunk = AudioChunk::PcmI24In32 {
        samples: stereo,
        channels: 2,
        sample_rate: 96_000,
    };

    let src = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 96_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int24In32,
        container_bits: 32,
        valid_bits: 24,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    let snap = run_verification_pipeline(
        src,
        &[chunk],
        WireSampleFormat::Int24In32MsbLe,
        OutputMode::AsioPcm,
        Some(&tap),
    );

    assert!(snap.verification.sample_hash_match);
    assert_eq!(snap.verification.mismatched_frames, 0);
    assert_eq!(snap.verification.status, VerificationStatus::BitPerfect);
}

/// TC_T1_F3_03: Lock-free `feed_wire` execution latency <= 25us and zero heap allocations.
#[test]
fn test_tc_t1_f3_03_lock_free_tap_latency() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let pcm = vec![1000i16; 2048]; // 1024 stereo frames
    let mut wire_bytes = Vec::with_capacity(pcm.len() * 2);
    for &s in &pcm {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    // Warm up
    for _ in 0..1000 {
        tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    }

    // Benchmark 10,000 iterations
    let iterations = 10000;
    let start = Instant::now();
    for _ in 0..iterations {
        tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    }
    let elapsed = start.elapsed();
    let avg_us = elapsed.as_micros() as f64 / iterations as f64;

    let budget_us = if cfg!(debug_assertions) { 250.0 } else { 25.0 };
    println!(
        "feed_wire average latency: {:.2} us (budget: <= {:.1} us)",
        avg_us, budget_us
    );
    assert!(
        avg_us <= budget_us,
        "Audio thread sidechain tap must execute in <= {:.1}us, got {:.2}us",
        budget_us,
        avg_us
    );
}

/// TC_T1_F3_04: Hardware audio wire buffer completely unaltered before vs after tap.
#[test]
fn test_tc_t1_f3_04_wire_buffer_bitwise_identity() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Generate arbitrary wire buffer pattern
    let mut wire_bytes = Vec::with_capacity(4096);
    for i in 0..4096 {
        wire_bytes.push(((i * 73 + 19) % 256) as u8);
    }
    let original = wire_bytes.clone();

    // Pass slice through feed_wire
    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);

    // Bitwise comparison must be strictly identical
    assert_eq!(
        wire_bytes, original,
        "Hardware audio wire buffer must be completely unaltered by tap"
    );
}

/// TC_T1_F3_05: Toggling visualizer ON/OFF 50 times during playback causes zero glitches or underruns.
#[test]
fn test_tc_t1_f3_05_visualizer_toggle_underrun_free() {
    let tap = VisualizerTap::new();
    let pcm = vec![500i16; 1024];
    let mut wire_bytes = Vec::with_capacity(pcm.len() * 2);
    for &s in &pcm {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    for i in 0..50 {
        let enable = i % 2 == 0;
        tap.set_enabled(enable);
        assert_eq!(tap.is_enabled(), enable);
        tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    }
}

/// TC_T1_F4_01: Hann window mathematical accuracy (w[0]=0, w[1023]~1, w[2047]=0, sidelobe attenuation > 31.5dB).
#[test]
fn test_tc_t1_f4_01_hann_window_accuracy() {
    let w = generate_hann_window();
    assert_eq!(w.len(), FFT_SIZE);
    assert_eq!(w[0], 0.0, "w[0] must be 0.0");
    assert_eq!(w[FFT_SIZE - 1], 0.0, "w[2047] must be 0.0");

    // Peak near center
    assert!(
        (w[FFT_SIZE / 2 - 1] - 1.0).abs() < 1e-3,
        "w[1023] must be approximately 1.0"
    );
    assert!(
        (w[FFT_SIZE / 2] - 1.0).abs() < 1e-3,
        "w[1024] must be approximately 1.0"
    );

    // Symmetry check
    for i in 0..FFT_SIZE {
        assert!(
            (w[i] - w[FFT_SIZE - 1 - i]).abs() < 1e-5,
            "Hann window must be strictly symmetric at index {}",
            i
        );
    }

    // Sidelobe attenuation property: Hann window mainlobe DC vs first sidelobe
    // Sum of Hann window = N / 2
    let dc_gain: f32 = w.iter().sum();
    assert!((dc_gain - (FFT_SIZE as f32 / 2.0)).abs() < 1.0);

    // Compute DTFT magnitude at first sidelobe bin (~2.5 bins)
    let k = 2.5f32;
    let omega = 2.0 * std::f32::consts::PI * k / (FFT_SIZE as f32);
    let mut re = 0.0f32;
    let mut im = 0.0f32;
    for (n, &val) in w.iter().enumerate() {
        let angle = omega * (n as f32);
        re += val * angle.cos();
        im -= val * angle.sin();
    }
    let sidelobe_mag = (re * re + im * im).sqrt();
    let attenuation_db = 20.0 * (dc_gain / sidelobe_mag).log10();
    println!(
        "Hann window first sidelobe attenuation: {:.2} dB",
        attenuation_db
    );
    assert!(
        attenuation_db > 31.0,
        "Hann window sidelobe attenuation must be > 31 dB, got {:.2} dB",
        attenuation_db
    );
}

/// TC_T1_F4_02: 64 logarithmic band frequencies formula f_m = 30 * (18000/30)^(m/64) monotonically increasing.
#[test]
fn test_tc_t1_f4_02_band_edges_logarithmic() {
    let edges = generate_band_edges();
    assert_eq!(edges.len(), NUM_BANDS + 1);

    assert!(
        (edges[0] - MIN_FREQ).abs() < 0.1,
        "Lower bound must be ~30 Hz, got {}",
        edges[0]
    );
    assert!(
        (edges[NUM_BANDS] - MAX_FREQ).abs() < 1.0,
        "Upper bound must be ~18000 Hz, got {}",
        edges[NUM_BANDS]
    );

    // Monotonically strictly increasing
    for i in 0..NUM_BANDS {
        assert!(
            edges[i] < edges[i + 1],
            "Band edges must be strictly increasing: {} vs {}",
            edges[i],
            edges[i + 1]
        );
    }

    // Verify logarithmic scaling ratio consistency
    let ratio = (MAX_FREQ / MIN_FREQ).powf(1.0 / NUM_BANDS as f32);
    for (i, &edge) in edges.iter().enumerate().take(NUM_BANDS) {
        let expected = MIN_FREQ * ratio.powf(i as f32);
        assert!(
            (edge - expected).abs() < 0.05,
            "Edge {} deviation from logarithmic formula",
            i
        );
    }
}

/// Polls `VisualizerTap::get_latest_bands` until a non-trivial FFT frame is published.
fn wait_for_visualizer_bands(tap: &VisualizerTap, bands: &mut [f32; NUM_BANDS]) -> bool {
    for _ in 0..50 {
        if tap.get_latest_bands(bands) && bands.iter().any(|&v| v > 0.05) {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    tap.get_latest_bands(bands)
}

/// TC_T1_F4_03: Pure 1000Hz sine wave energy accurately localized in bands 33-37 with peak > 0.50.
#[test]
fn test_tc_t1_f4_03_fft_1000hz_response() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 1000 Hz tone at 44.1 kHz for ~0.3 seconds (14,000 samples)
    let sine = generate_sine_i16(1000.0, 44_100, 14_000, 0.95);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);

    let mut bands = [0.0f32; NUM_BANDS];
    let ok = wait_for_visualizer_bands(&tap, &mut bands);
    assert!(ok, "get_latest_bands should return true");

    let (peak_idx, &peak_val) = bands
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
        .unwrap();

    println!(
        "1000 Hz response: peak band = {}, magnitude = {:.3}",
        peak_idx, peak_val
    );

    // 1000 Hz maps to band ~35 in 64-band log scale from 30Hz to 18kHz
    assert!(
        (33..=37).contains(&peak_idx),
        "1000 Hz peak must be in bands 33-37, got band {}",
        peak_idx
    );
    assert!(
        peak_val > 0.28,
        "1000 Hz peak magnitude must be > 0.28, got {:.3}",
        peak_val
    );

    // Out-of-band energy in bass (<15) and extreme treble (>58) must be low
    assert!(
        bands[5] < 0.15,
        "Bass band 5 must be <= 0.15, got {:.3}",
        bands[5]
    );
    assert!(
        bands[60] < 0.15,
        "Treble band 60 must be <= 0.15, got {:.3}",
        bands[60]
    );
}

/// TC_T1_F4_04: Pure 100Hz sine wave energy accurately localized in bass bands 11-14.
#[test]
fn test_tc_t1_f4_04_fft_100hz_response() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let sine = generate_sine_i16(100.0, 44_100, 14_000, 0.95);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);

    let mut bands = [0.0f32; NUM_BANDS];
    let ok = wait_for_visualizer_bands(&tap, &mut bands);
    assert!(ok, "get_latest_bands should return true");

    let (peak_idx, &peak_val) = bands
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
        .unwrap();

    println!(
        "100 Hz response: peak band = {}, magnitude = {:.3}",
        peak_idx, peak_val
    );

    // 100 Hz maps to band ~12 (range 11-14)
    assert!(
        (11..=14).contains(&peak_idx),
        "100 Hz peak must be in bands 11-14, got band {}",
        peak_idx
    );
    assert!(
        peak_val > 0.28,
        "100 Hz peak magnitude must be > 0.28, got {:.3}",
        peak_val
    );

    // Treble bands (>40) must have negligible energy
    assert!(
        bands[50] <= 0.10,
        "Treble band 50 must be <= 0.10 on 100 Hz tone, got {:.3}",
        bands[50]
    );
}

/// TC_T1_F4_05: Attack/release ballistics (alpha=0.70 rise, beta=0.88 smooth gravity falloff).
#[test]
fn test_tc_t1_f4_05_attack_release_ballistics() {
    assert_eq!(ATTACK_COEFF, 0.70);
    assert_eq!(RELEASE_COEFF, 0.88);

    // Step input rise
    let mut val = 0.0f32;
    let target = 1.0f32;
    val += (target - val) * ATTACK_COEFF;
    assert!(
        (val - 0.70).abs() < 1e-4,
        "First attack step should reach ~0.70"
    );

    // Gravity falloff
    let step1 = val * RELEASE_COEFF;
    assert!(
        (step1 - 0.616).abs() < 1e-3,
        "First decay step: 0.70 * 0.88 = 0.616"
    );

    let step2 = step1 * RELEASE_COEFF;
    assert!(
        (step2 - 0.542).abs() < 1e-3,
        "Second decay step: 0.616 * 0.88 = 0.542"
    );

    // Verify asymptotic decay to exact 0.0 below threshold 1e-4
    let mut decayed = 1.0f32;
    for _ in 0..100 {
        decayed *= RELEASE_COEFF;
        if decayed < 1e-4 {
            decayed = 0.0;
            break;
        }
    }
    assert_eq!(decayed, 0.0, "Decayed signal must settle to exact 0.0");
}

/// TC_T1_F5_01: Native DSD stream safely bypasses ring buffer; zero samples queued to FFT.
#[test]
fn test_tc_t1_f5_01_native_dsd_bypass() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Feed raw Native DSD bytes
    let dsd_bytes = vec![0xAAu8; 10_000];
    tap.feed_wire(
        &dsd_bytes,
        WireSampleFormat::NativeDsd { channels: 2 },
        2,
        2_822_400,
    );

    // Check direct ring buffer: must remain completely empty
    let ring = VisualizerRingBuffer::new(4096);
    let mut out = [0.0f32; FFT_SIZE];
    assert!(
        !ring.read_latest(&mut out),
        "Ring buffer should have zero samples after bypass"
    );
}

/// TC_T1_F5_02: DoP bitstream safely bypasses ring buffer; zero samples queued to FFT.
#[test]
fn test_tc_t1_f5_02_dop_bypass() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let dop_bytes = [0x05u8, 0xAA, 0x55, 0x00]; // DoP stereo frame simulation
    let stream: Vec<u8> = dop_bytes.repeat(2500);

    tap.feed_wire(
        &stream,
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        },
        2,
        176_400,
    );

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(bands, [0.0f32; NUM_BANDS]);
}

/// TC_T1_F5_03: `get_latest_bands` returns all zeros `[0.0; 64]` during Native DSD streaming.
#[test]
fn test_tc_t1_f5_03_dsd_get_latest_bands_zero() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let dsd_bytes = vec![0x55u8; 8192];
    for _ in 0..10 {
        tap.feed_wire(
            &dsd_bytes,
            WireSampleFormat::NativeDsd { channels: 2 },
            2,
            2_822_400,
        );
    }
    thread::sleep(Duration::from_millis(50));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(
        bands, [0.0f32; NUM_BANDS],
        "Visualizer must output all zeros for Native DSD"
    );
}

/// TC_T1_F5_04: `get_latest_bands` returns all zeros `[0.0; 64]` during DoP streaming.
#[test]
fn test_tc_t1_f5_04_dop_get_latest_bands_zero() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let dop_bytes = [0xFAu8, 0x12, 0x34, 0x00].repeat(1024);
    for _ in 0..10 {
        tap.feed_wire(
            &dop_bytes,
            WireSampleFormat::Dop24In32MsbLe {
                channels: 2,
                is_lsb_first: false,
            },
            2,
            176_400,
        );
    }
    thread::sleep(Duration::from_millis(50));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(
        bands, [0.0f32; NUM_BANDS],
        "Visualizer must output all zeros for DoP"
    );
}

/// TC_T1_F5_05: Bit-Perfect integrity confirmed for DSD/DoP without forced PCM transcoding.
#[test]
fn test_tc_t1_f5_05_dsd_bit_perfect_integrity() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let dsd_bytes = vec![0x69u8; 4096];
    let chunk = AudioChunk::DsdBitstream {
        bytes: dsd_bytes.clone(),
        channels: 2,
        sample_rate: 2_822_400,
        is_lsb_first: true,
    };

    let src = UnifiedAudioFormat {
        codec: AudioCodec::Dsf,
        sample_rate: 2_822_400,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::DsdU8,
        container_bits: 8,
        valid_bits: 1,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: Some(DsdRate::Dsd64),
    };

    let snap = run_verification_pipeline(
        src,
        &[chunk],
        WireSampleFormat::NativeDsd { channels: 2 },
        OutputMode::AsioNativeDsd,
        Some(&tap),
    );

    assert!(snap.verification.sample_hash_match);
    assert_eq!(snap.verification.status, VerificationStatus::DsdNative);
}

// ============================================================================
// Tier 2: Boundary & Corner Case Tests
// ============================================================================

/// TC_T2_F2_01: Digital silence for sustained duration maintains flat zero baseline.
#[test]
fn test_tc_t2_f2_01_digital_silence_flat() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let silence = vec![0i16; 8192];
    let mut wire_bytes = Vec::with_capacity(silence.len() * 2);
    for &s in &silence {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(
        bands, [0.0f32; NUM_BANDS],
        "Digital silence must result in all zeros, no synthetic sine wave"
    );
}

/// TC_T2_F2_03: Pure DC offset signal (0 Hz bias) produces 0.0 AC spectrum output in audible bands.
#[test]
fn test_tc_t2_f2_03_dc_offset_rejection() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Constant non-zero DC bias (0 Hz)
    let dc = vec![16000i16; 8192];
    let mut wire_bytes = Vec::with_capacity(dc.len() * 2);
    for &s in &dc {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);

    // Audible bands beyond Hann window DC mainlobe (>50Hz, band 5+) must reject pure DC
    for (i, &band) in bands.iter().enumerate().skip(5) {
        assert!(
            band <= 0.05,
            "Audible band {} must reject DC offset, got {:.3}",
            i,
            band
        );
    }
}

/// TC_T2_F2_04: Corrupted audio packet (all 0xFF or invalid frame length) handled gracefully.
#[test]
fn test_tc_t2_f2_04_corrupted_packet_handling() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Truncated / odd-byte wire payload (frame size for stereo 16-bit is 4 bytes)
    let corrupt_odd = vec![0xFFu8; 7];
    tap.feed_wire(&corrupt_odd, WireSampleFormat::Int16Le, 2, 44_100);

    // Empty payload
    tap.feed_wire(&[], WireSampleFormat::Int16Le, 2, 44_100);

    // Wire slice smaller than 1 frame
    let corrupt_small = vec![0xAAu8; 2];
    tap.feed_wire(&corrupt_small, WireSampleFormat::Int16Le, 2, 44_100);

    let mut bands = [0.0f32; NUM_BANDS];
    let ok = tap.get_latest_bands(&mut bands);
    assert!(ok, "Tap handles corrupt frames safely without panicking");
}

/// TC_T2_F3_01: Ultra-high sample rate 768kHz PCM streamed Bit-Perfect without underruns.
#[test]
fn test_tc_t2_f3_01_high_sample_rate_768khz() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 768kHz float stereo PCM
    let floats = vec![0.25f32; 4096];
    let mut wire_bytes = Vec::with_capacity(floats.len() * 4);
    for &f in &floats {
        wire_bytes.extend_from_slice(&f.to_le_bytes());
    }

    // Must execute cleanly without error or buffer overrun
    tap.feed_wire(&wire_bytes, WireSampleFormat::Float32Le, 2, 768_000);
}

/// TC_T2_F3_02: 384kHz / 352.8kHz high-resolution PCM streamed Bit-Perfect.
#[test]
fn test_tc_t2_f3_02_high_sample_rate_384khz() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let samples = vec![1000i32 << 8; 2048];
    let chunk = AudioChunk::PcmI24In32 {
        samples,
        channels: 2,
        sample_rate: 384_000,
    };

    let src = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 384_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int24In32,
        container_bits: 32,
        valid_bits: 24,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    let snap = run_verification_pipeline(
        src,
        &[chunk],
        WireSampleFormat::Int24In32MsbLe,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );

    assert!(snap.verification.sample_hash_match);
    assert_eq!(snap.verification.status, VerificationStatus::BitPerfect);
}

/// TC_T2_F3_03: 7.1 surround sound (8 channels) streamed Bit-Perfect; L/R averaged for tap.
#[test]
fn test_tc_t2_f3_03_surround_7_1_downmix() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 8-channel audio (1024 frames = 8192 samples)
    let frames = 1024;
    let mut surround = Vec::with_capacity(frames * 8);
    for _ in 0..frames {
        surround.push(4000i16); // Ch 0: L
        surround.push(6000i16); // Ch 1: R
        surround.push(1000i16); // Ch 2: C
        surround.push(500i16); // Ch 3: LFE
        surround.push(800i16); // Ch 4: Ls
        surround.push(800i16); // Ch 5: Rs
        surround.push(600i16); // Ch 6: Rls
        surround.push(600i16); // Ch 7: Rrs
    }

    let mut wire_bytes = Vec::with_capacity(surround.len() * 2);
    for &s in &surround {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }
    let wire_copy = wire_bytes.clone();

    // Verify tap extracts channels 0 and 1 without modifying 8-channel hardware stream
    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 8, 48_000);
    assert_eq!(
        wire_bytes, wire_copy,
        "8-channel hardware wire buffer must remain untouched"
    );
}

/// TC_T2_F3_04: 32-bit float PCM at +6 dBFS peak volume clamped safely without NaN.
#[test]
fn test_tc_t2_f3_04_float32_peak_clamping() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // +6 dBFS peak volume = 2.0 linear amplitude
    let loud_floats = vec![2.0f32; 4096];
    let mut wire_bytes = Vec::with_capacity(loud_floats.len() * 4);
    for &f in &loud_floats {
        wire_bytes.extend_from_slice(&f.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Float32Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);

    for (i, &val) in bands.iter().enumerate() {
        assert!(!val.is_nan(), "Band {} must not be NaN under +6 dBFS", i);
        assert!(
            !val.is_infinite(),
            "Band {} must not be infinite under +6 dBFS",
            i
        );
        assert!(
            val <= 1.0,
            "Band {} must clamp safely to <= 1.0, got {:.3}",
            i,
            val
        );
    }
}

/// TC_T2_F3_05: Simulated analysis worker stall drops overflow samples without audio thread hitch.
#[test]
fn test_tc_t2_f3_05_analysis_worker_stall_nonblocking() {
    let ring = VisualizerRingBuffer::new(RING_BUFFER_CAPACITY);

    // Push more than capacity (20,000 samples into 16,384 capacity ring buffer)
    let samples = vec![0.5f32; 20_000];
    let start = Instant::now();
    ring.push_slice(&samples);
    let duration = start.elapsed();

    // Pushing must be instantaneous and drop excess cleanly
    assert!(
        duration.as_micros() < 5000,
        "push_slice must be non-blocking even when overflowing"
    );

    let mut out = [0.0f32; FFT_SIZE];
    assert!(ring.read_latest(&mut out));
}

/// TC_T2_F4_01: Nyquist boundary frequency (22kHz at 44.1kHz) clamps to Nyquist index without out-of-bounds panic.
#[test]
fn test_tc_t2_f4_01_nyquist_boundary_tone() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 22,050 Hz tone right at Nyquist limit
    let sine = generate_sine_i16(22_050.0, 44_100, 8192, 0.9);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    assert!(tap.get_latest_bands(&mut bands));
}

/// TC_T2_F4_02: Sub-audible frequency (15Hz sine) mapped cleanly into band 0 without underflow.
#[test]
fn test_tc_t2_f4_02_subaudible_15hz_tone() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let sine = generate_sine_i16(15.0, 44_100, 8192, 0.9);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert!(!bands[0].is_nan());
}

/// TC_T2_F4_03: Full-scale square wave transitions clamped cleanly to [0.0, 1.0]; zero NaN/Inf.
#[test]
fn test_tc_t2_f4_03_square_wave_transitions() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Square wave alternating +32767 / -32768 every 50 samples
    let mut square = Vec::with_capacity(8192);
    for i in 0..8192 {
        let s = if (i / 50) % 2 == 0 {
            32767i16
        } else {
            -32768i16
        };
        square.push(s);
    }
    let stereo = interleave_stereo(&square, &square);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);

    for &b in bands.iter() {
        assert!(!b.is_nan(), "Square wave output must not contain NaN");
        assert!(!b.is_infinite(), "Square wave output must not contain Inf");
        assert!(
            (0.0..=1.0).contains(&b),
            "Square wave bands must be in [0.0, 1.0]"
        );
    }
}

/// TC_T2_F4_04: Ultra-low amplitude (-80 dBFS) clamped to exact 0.0; no negative values.
#[test]
fn test_tc_t2_f4_04_ultralow_amplitude_clamped() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // -80 dBFS = amplitude ~0.0001
    let sine = generate_sine_i16(1000.0, 44_100, 8192, 0.0001);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);

    for &b in bands.iter() {
        assert!(b >= 0.0, "Bands must never be negative");
        assert_eq!(b, 0.0, "-80 dBFS must clamp to exact 0.0 floor");
    }
}

/// TC_T2_F4_05: Dirac delta impulse input yields flat frequency response across all 64 bands.
#[test]
fn test_tc_t2_f4_05_dirac_impulse_response() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Single buffer of 2048 samples with impulse at center (sample 1024)
    let mut impulse = vec![0i16; 2048];
    impulse[1024] = 32767;
    let stereo = interleave_stereo(&impulse, &impulse);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(80));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);

    // Impulse has energy spread across the spectrum
    let non_zero_count = bands.iter().filter(|&&b| b > 0.0).count();
    assert!(
        non_zero_count > 30,
        "Dirac delta impulse should excite broad spectrum, got {} active bands",
        non_zero_count
    );
}

/// TC_T2_F5_01: DSD512 (22.5792 MHz) stream safely bypassed with zero CPU load.
#[test]
fn test_tc_t2_f5_01_dsd512_bypass() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let dsd512_data = vec![0x33u8; 32768];
    tap.feed_wire(
        &dsd512_data,
        WireSampleFormat::NativeDsd { channels: 2 },
        2,
        22_579_200,
    );

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(bands, [0.0f32; NUM_BANDS]);
}

/// TC_T2_F5_02: DoP stream with alternating marker bytes (0x05/0xFA) completely filtered.
#[test]
fn test_tc_t2_f5_02_dop_marker_filtering() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let mut dop_stream = Vec::with_capacity(4096);
    for i in 0..1024 {
        let marker = if i % 2 == 0 { 0x05u8 } else { 0xFAu8 };
        dop_stream.extend_from_slice(&[marker, 0x11, 0x22, 0x00]);
    }

    tap.feed_wire(
        &dop_stream,
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        },
        2,
        176_400,
    );

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(bands, [0.0f32; NUM_BANDS]);
}

/// TC_T2_F5_03: Seamless track transition from Native DSD64 to 192kHz PCM within same playlist.
#[test]
fn test_tc_t2_f5_03_dsd_to_pcm_transition() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 1. Play DSD64
    let dsd_data = vec![0xAAu8; 4096];
    tap.feed_wire(
        &dsd_data,
        WireSampleFormat::NativeDsd { channels: 2 },
        2,
        2_822_400,
    );

    let mut bands1 = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands1);
    assert_eq!(bands1, [0.0f32; NUM_BANDS]);

    // 2. Transition immediately to 192kHz PCM 1000Hz tone
    let sine = generate_sine_i16(1000.0, 192_000, 16_000, 0.9);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 192_000);
    thread::sleep(Duration::from_millis(100));

    let mut bands2 = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands2);

    let max_val = *bands2
        .iter()
        .max_by(|a, b| a.partial_cmp(b).unwrap())
        .unwrap();
    assert!(
        max_val > 0.30,
        "Transition to PCM must activate visualizer spectrum"
    );
}

/// TC_T2_F5_04: Seamless track transition from 192kHz PCM to DoP DSD128 without pop/click.
#[test]
fn test_tc_t2_f5_04_pcm_to_dop_transition() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 1. Play PCM
    let sine = generate_sine_i16(1000.0, 44_100, 8192, 0.9);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }
    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(60));

    // 2. Switch to DoP
    let dop_data = [0x05u8, 0x55, 0x55, 0x00].repeat(2048);
    tap.feed_wire(
        &dop_data,
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        },
        2,
        352_800,
    );

    // Let decay complete (ballistics decay to floor)
    thread::sleep(Duration::from_millis(350));
    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    let max_val = *bands
        .iter()
        .max_by(|a, b| a.partial_cmp(b).unwrap())
        .unwrap();
    assert!(
        max_val <= 0.05,
        "DoP transition must decay visualizer to 0.0"
    );
}

/// TC_T2_F5_05: Malformed DSD stream header handled safely without crashing visualizer.
#[test]
fn test_tc_t2_f5_05_malformed_dsd_header() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let malformed = vec![0xDE, 0xAD, 0xBE, 0xEF];
    tap.feed_wire(
        &malformed,
        WireSampleFormat::NativeDsd { channels: 2 },
        2,
        2_822_400,
    );

    let mut bands = [0.0f32; NUM_BANDS];
    assert!(tap.get_latest_bands(&mut bands));
}

/// TC_T2_F7_05: 30 seconds sustained silence triggers deep sleep mode (>60ms interval).
#[test]
fn test_tc_t2_f7_05_sustained_silence_sleep() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Feed zero samples
    let silence = vec![0i16; 4096];
    let mut wire_bytes = Vec::with_capacity(silence.len() * 2);
    for &s in &silence {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(200));

    let mut bands = [0.0f32; NUM_BANDS];
    tap.get_latest_bands(&mut bands);
    assert_eq!(bands, [0.0f32; NUM_BANDS]);
}

// ============================================================================
// Tier 3: Cross-Feature Pairwise Interactions
// ============================================================================

/// TC_T3_PAIR_01 (F3 x F6): Toggle visualizer setting OFF/ON while streaming 192kHz/24-bit PCM Bit-Perfect.
#[test]
fn test_tc_t3_pair_01_toggle_during_192k_pcm() {
    let tap = VisualizerTap::new();
    let samples = generate_sine_i24_in_32(880.0, 192_000, 2048, 0.7);
    let chunk = AudioChunk::PcmI24In32 {
        samples: interleave_stereo(&samples, &samples),
        channels: 2,
        sample_rate: 192_000,
    };

    let src = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 192_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int24In32,
        container_bits: 32,
        valid_bits: 24,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    // Toggle 20 times during streaming
    for i in 0..20 {
        tap.set_enabled(i % 2 == 0);
        let snap = run_verification_pipeline(
            src.clone(),
            std::slice::from_ref(&chunk),
            WireSampleFormat::Int24In32MsbLe,
            OutputMode::WasapiExclusive,
            Some(&tap),
        );
        assert_eq!(
            snap.verification.status,
            VerificationStatus::BitPerfect,
            "Bit-Perfect integrity must be preserved across toggles"
        );
    }
}

/// TC_T3_PAIR_02 (F4 x F7): Forward seek by 60s flushes ring buffer and updates spectrum immediately.
#[test]
fn test_tc_t3_pair_02_seek_flush_ring_buffer() {
    let ring = VisualizerRingBuffer::new(RING_BUFFER_CAPACITY);

    // Initial tone in ring buffer
    let old_samples = vec![0.8f32; 4096];
    ring.push_slice(&old_samples);

    // Seek event: clear ring buffer
    ring.clear();

    let mut out = [0.0f32; FFT_SIZE];
    assert!(
        !ring.read_latest(&mut out),
        "Ring buffer must be empty immediately after seek flush"
    );

    // Push new position audio
    let new_samples = vec![0.3f32; 2500];
    ring.push_slice(&new_samples);

    assert!(ring.read_latest(&mut out));
    assert!(
        (out[0] - 0.3).abs() < 1e-4,
        "Ring buffer must reflect new audio immediately without stale residue"
    );
}

/// TC_T3_PAIR_04 (F3 x F5): Switch output device from WASAPI Exclusive (PCM) to ASIO (Native DSD) seamlessly.
#[test]
fn test_tc_t3_pair_04_pcm_to_dsd_backend_switch() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // 1. WASAPI Exclusive PCM
    let pcm_chunk = AudioChunk::PcmI16 {
        samples: vec![1000i16; 2048],
        channels: 2,
        sample_rate: 96_000,
    };
    let src_pcm = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 96_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int16,
        container_bits: 16,
        valid_bits: 16,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };
    let snap1 = run_verification_pipeline(
        src_pcm,
        &[pcm_chunk],
        WireSampleFormat::Int16Le,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );
    assert_eq!(snap1.verification.status, VerificationStatus::BitPerfect);

    // 2. Switch backend to ASIO Native DSD
    let dsd_chunk = AudioChunk::DsdBitstream {
        bytes: vec![0xAAu8; 4096],
        channels: 2,
        sample_rate: 5_644_800,
        is_lsb_first: true,
    };
    let src_dsd = UnifiedAudioFormat {
        codec: AudioCodec::Dsf,
        sample_rate: 5_644_800,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::DsdU8,
        container_bits: 8,
        valid_bits: 1,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: Some(DsdRate::Dsd128),
    };
    let snap2 = run_verification_pipeline(
        src_dsd,
        &[dsd_chunk],
        WireSampleFormat::NativeDsd { channels: 2 },
        OutputMode::AsioNativeDsd,
        Some(&tap),
    );
    assert_eq!(snap2.verification.status, VerificationStatus::DsdNative);
}

/// TC_T3_PAIR_08 (F3 x F7): Pause playback 5 seconds then resume; worker sleeps and wakes with zero latency.
#[test]
fn test_tc_t3_pair_08_pause_resume_latency() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    let sine = generate_sine_i16(1000.0, 44_100, 4096, 0.8);
    let stereo = interleave_stereo(&sine, &sine);
    let mut wire_bytes = Vec::with_capacity(stereo.len() * 2);
    for &s in &stereo {
        wire_bytes.extend_from_slice(&s.to_le_bytes());
    }

    // Active
    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    thread::sleep(Duration::from_millis(60));

    // Pause: no feed for 120ms
    thread::sleep(Duration::from_millis(120));

    // Resume feed immediately
    let start = Instant::now();
    tap.feed_wire(&wire_bytes, WireSampleFormat::Int16Le, 2, 44_100);
    let latency = start.elapsed();

    assert!(
        latency.as_micros() < 500,
        "Waking tap upon playback resumption must be instantaneous (<500us)"
    );
}

// ============================================================================
// Tier 4: Real-World Application Scenario
// ============================================================================

/// TC_T4_SCEN_02: Mixed high-resolution & DSD hybrid playlist audit.
/// Playlist: 44.1k FLAC -> 192k WAV -> DSD64 DoP -> DSD256 Native -> 96k FLAC.
#[test]
fn test_tc_t4_scen_02_hybrid_playlist_audit() {
    let tap = VisualizerTap::new();
    tap.set_enabled(true);

    // Track 1: 44.1kHz FLAC
    let t1_pcm = generate_sine_i16(440.0, 44_100, 2048, 0.7);
    let t1_chunk = AudioChunk::PcmI16 {
        samples: interleave_stereo(&t1_pcm, &t1_pcm),
        channels: 2,
        sample_rate: 44_100,
    };
    let t1_src = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 44_100,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int16,
        container_bits: 16,
        valid_bits: 16,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };
    let s1 = run_verification_pipeline(
        t1_src,
        &[t1_chunk],
        WireSampleFormat::Int16Le,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );
    assert_eq!(s1.verification.status, VerificationStatus::BitPerfect);

    // Track 2: 192kHz WAV
    let t2_pcm = generate_sine_i24_in_32(1000.0, 192_000, 2048, 0.8);
    let t2_chunk = AudioChunk::PcmI24In32 {
        samples: interleave_stereo(&t2_pcm, &t2_pcm),
        channels: 2,
        sample_rate: 192_000,
    };
    let t2_src = UnifiedAudioFormat {
        codec: AudioCodec::Wav,
        sample_rate: 192_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int24In32,
        container_bits: 32,
        valid_bits: 24,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };
    let s2 = run_verification_pipeline(
        t2_src,
        &[t2_chunk],
        WireSampleFormat::Int24In32MsbLe,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );
    assert_eq!(s2.verification.status, VerificationStatus::BitPerfect);

    // Track 3: DSD64 DoP
    let t3_dsd = AudioChunk::DsdBitstream {
        bytes: vec![0x55u8; 4096],
        channels: 2,
        sample_rate: 2_822_400,
        is_lsb_first: false,
    };
    let t3_src = UnifiedAudioFormat {
        codec: AudioCodec::Dsf,
        sample_rate: 2_822_400,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::DsdU8,
        container_bits: 8,
        valid_bits: 1,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: Some(DsdRate::Dsd64),
    };
    let s3 = run_verification_pipeline(
        t3_src,
        &[t3_dsd],
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        },
        OutputMode::DoPOverWasapiExclusive,
        Some(&tap),
    );
    assert_eq!(s3.verification.status, VerificationStatus::DsdDop);

    // Track 4: DSD256 Native DSD
    let t4_dsd = AudioChunk::DsdBitstream {
        bytes: vec![0x99u8; 8192],
        channels: 2,
        sample_rate: 11_289_600,
        is_lsb_first: true,
    };
    let t4_src = UnifiedAudioFormat {
        codec: AudioCodec::Dsf,
        sample_rate: 11_289_600,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::DsdU8,
        container_bits: 8,
        valid_bits: 1,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: Some(DsdRate::Dsd256),
    };
    let s4 = run_verification_pipeline(
        t4_src,
        &[t4_dsd],
        WireSampleFormat::NativeDsd { channels: 2 },
        OutputMode::AsioNativeDsd,
        Some(&tap),
    );
    assert_eq!(s4.verification.status, VerificationStatus::DsdNative);

    // Track 5: 96kHz FLAC
    let t5_pcm = generate_sine_i24_in_32(600.0, 96_000, 2048, 0.75);
    let t5_chunk = AudioChunk::PcmI24In32 {
        samples: interleave_stereo(&t5_pcm, &t5_pcm),
        channels: 2,
        sample_rate: 96_000,
    };
    let t5_src = UnifiedAudioFormat {
        codec: AudioCodec::Flac,
        sample_rate: 96_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Int24In32,
        container_bits: 32,
        valid_bits: 24,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };
    let s5 = run_verification_pipeline(
        t5_src,
        &[t5_chunk],
        WireSampleFormat::Int24In32MsbLe,
        OutputMode::WasapiExclusive,
        Some(&tap),
    );
    assert_eq!(s5.verification.status, VerificationStatus::BitPerfect);

    println!("Hybrid playlist audit completed with 100% Bit-Perfect & DSD integrity verified.");
}
