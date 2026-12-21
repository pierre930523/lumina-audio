#[test]
fn test_streaming_sinc_resampler_continuity_44k_to_48k_and_48k_to_44k() {
    use crate::engine::StreamingSincResampler;
    use std::f64::consts::TAU;

    // 1. Upsampling 44.1 kHz -> 48 kHz across 1024-frame AAC-sized chunks
    {
        let in_rate = 44_100u32;
        let out_rate = 48_000u32;
        let ch = 2usize;
        let total_in_frames = in_rate as usize; // 1.0 s
        let f_l = 1_000.0f64;
        let f_r = 2_500.0f64;

        let mut resampler = StreamingSincResampler::new(in_rate, out_rate, ch);
        let mut out_all = Vec::new();
        let mut seam_indices = Vec::new();

        let mut cursor = 0usize;
        while cursor < total_in_frames {
            let n = 1024usize.min(total_in_frames - cursor);
            let mut chunk = Vec::with_capacity(n * ch);
            for i in 0..n {
                let t = (cursor + i) as f64 / in_rate as f64;
                chunk.push((TAU * f_l * t).sin() * 0.7);
                chunk.push((TAU * f_r * t).sin() * 0.5);
            }
            let produced = resampler.process(&chunk);
            if !out_all.is_empty() && !produced.is_empty() {
                seam_indices.push(out_all.len() / ch);
            }
            out_all.extend_from_slice(&produced);
            cursor += n;
        }
        out_all.extend_from_slice(&resampler.flush());

        let total_out_frames = out_all.len() / ch;
        assert!(
            (total_out_frames as i64 - out_rate as i64).abs() <= 1,
            "44.1k->48k frame count drift: got {total_out_frames}, expected ~{out_rate}"
        );
        assert!(out_all.iter().all(|s| s.is_finite()));

        // Verify analytical sine wave accuracy in steady state (excluding filter edges)
        let mut max_err = 0.0f64;
        for f in 100..(total_out_frames - 100) {
            let t = f as f64 / out_rate as f64;
            let exp_l = (TAU * f_l * t).sin() * 0.7;
            let exp_r = (TAU * f_r * t).sin() * 0.5;
            max_err = max_err
                .max((out_all[f * ch] - exp_l).abs())
                .max((out_all[f * ch + 1] - exp_r).abs());
        }
        assert!(
            max_err < 0.005,
            "44.1k->48k steady-state sinc error too high (boundary click or distortion): {max_err}"
        );

        // Specifically verify zero boundary spikes at every chunk seam
        for &seam in &seam_indices {
            if seam > 100 && seam + 2 < total_out_frames - 100 {
                for c in 0..ch {
                    let y_prev = out_all[(seam - 1) * ch + c];
                    let y_curr = out_all[seam * ch + c];
                    let y_next = out_all[(seam + 1) * ch + c];
                    let second_diff = (y_next - 2.0 * y_curr + y_prev).abs();
                    assert!(
                        second_diff < 0.08,
                        "Chunk seam discontinuity at frame {seam} ch {c}: second_diff={second_diff}"
                    );
                }
            }
        }
    }

    // 2. Downsampling 48 kHz -> 44.1 kHz across 960-frame Opus-sized chunks + alias rejection
    {
        let in_rate = 48_000u32;
        let out_rate = 44_100u32;
        let ch = 2usize;
        let total_in_frames = in_rate as usize; // 1.0 s
        let f_l = 1_000.0f64;
        let f_r = 23_000.0f64; // Above 44.1 kHz Nyquist (22.05 kHz): must be attenuated

        let mut resampler = StreamingSincResampler::new(in_rate, out_rate, ch);
        let mut out_all = Vec::new();
        let mut cursor = 0usize;
        while cursor < total_in_frames {
            let n = 960usize.min(total_in_frames - cursor);
            let mut chunk = Vec::with_capacity(n * ch);
            for i in 0..n {
                let t = (cursor + i) as f64 / in_rate as f64;
                chunk.push((TAU * f_l * t).sin() * 0.7);
                chunk.push((TAU * f_r * t).sin() * 0.7);
            }
            out_all.extend_from_slice(&resampler.process(&chunk));
            cursor += n;
        }
        out_all.extend_from_slice(&resampler.flush());

        let total_out_frames = out_all.len() / ch;
        assert!(
            (total_out_frames as i64 - out_rate as i64).abs() <= 1,
            "48k->44.1k frame count drift: got {total_out_frames}, expected ~{out_rate}"
        );
        assert!(out_all.iter().all(|s| s.is_finite()));

        let mut max_err_l = 0.0f64;
        let mut sum_sq_r = 0.0f64;
        let mut count = 0usize;
        for f in 100..(total_out_frames - 100) {
            let t = f as f64 / out_rate as f64;
            let exp_l = (TAU * f_l * t).sin() * 0.7;
            max_err_l = max_err_l.max((out_all[f * ch] - exp_l).abs());
            let r = out_all[f * ch + 1];
            sum_sq_r += r * r;
            count += 1;
        }
        let rms_r = (sum_sq_r / count as f64).sqrt();
        assert!(
            max_err_l < 0.005,
            "48k->44.1k passband error too high: {max_err_l}"
        );
        assert!(
            rms_r < 0.05,
            "48k->44.1k failed to attenuate ultrasonic 23 kHz aliasing tone: rms={rms_r}"
        );
    }

    // 3. Same-rate passthrough must be bit-exact and flush empty
    {
        let mut r = StreamingSincResampler::new(48_000, 48_000, 2);
        let input = vec![0.25, -0.5, 0.75, -0.125];
        assert_eq!(r.process(&input), input);
        assert!(r.flush().is_empty());
    }
}

#[test]
fn test_loudness_db_sign_cap_streaming_auto_apply_and_soft_limiter() {
    use crate::dsp::{DspPipeline, LookaheadLimiter};
    use crate::engine::{
        TrackReplayGainTags, compute_effective_replay_gain_db, to_internal_replay_gain,
    };
    use core_types::{
        NormalizedLoudness, ReplayGainConfig as SharedReplayGainConfig,
        ReplayGainMode as SharedReplayGainMode, StreamKey, StreamSourceSpec,
    };
    use std::collections::BTreeMap;

    // Positive YTM loudnessDb (+6.0) means track is louder than -14 LUFS -> MUST attenuate (-6.0 dB)
    let loud = NormalizedLoudness::from_ytm_loudness_db(6.0);
    assert!((loud.gain_db - (-6.0)).abs() < 1e-4);

    // Quiet YTM track (-8.0 loudnessDb -> +8.0 dB desired) MUST be capped at +6.0 dB
    let quiet = NormalizedLoudness::from_ytm_loudness_db(-8.0);
    assert!((quiet.gain_db - 6.0).abs() < 1e-4);

    // Direct sanitization and ReplayGain engine MUST also enforce the +6.0 dB cap
    let raw_overboost = NormalizedLoudness {
        gain_db: 18.0,
        peak: 1.0,
    };
    assert!((raw_overboost.sanitized().gain_db - 6.0).abs() < 1e-4);
    let rg_overboost = crate::dsp::ReplayGain::from_gain_db(18.0, 4.0);
    assert!(
        (rg_overboost.linear_gain() - 10_f64.powf(6.0 / 20.0)).abs() < 1e-4,
        "ReplayGain must clamp total gain to <= +6.0 dB"
    );

    // Automatic streaming loudness normalization when ReplayGainMode::Off
    let off_cfg = SharedReplayGainConfig {
        mode: SharedReplayGainMode::Off,
        preamp_db: 0.0,
        prevent_clipping: true,
    };

    let ytm_loud_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "vid-loud", "251"),
        url: "https://example.invalid/audio.webm".to_string(),
        headers: BTreeMap::new(),
        content_length: Some(1_000_000),
        bitrate_bps: Some(160_000),
        mime_type: Some("audio/webm; codecs=opus".to_string()),
        hint_extension: Some("webm".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: Some(loud),
        album_loudness: None,
    };
    let tags_loud = TrackReplayGainTags::from_source_spec(&ytm_loud_spec);
    let eff_loud = compute_effective_replay_gain_db(&off_cfg, &tags_loud)
        .expect("streaming track loudnessDb=+6 must auto-apply even when RG mode is Off");
    assert!(
        (eff_loud - (-6.0)).abs() < 1e-3,
        "expected -6.0 dB, got {eff_loud}"
    );

    let ytm_quiet_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "vid-quiet", "251"),
        url: "https://example.invalid/audio.webm".to_string(),
        headers: BTreeMap::new(),
        content_length: Some(1_000_000),
        bitrate_bps: Some(160_000),
        mime_type: Some("audio/webm; codecs=opus".to_string()),
        hint_extension: Some("webm".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: Some(quiet),
        album_loudness: None,
    };
    let tags_quiet = TrackReplayGainTags::from_source_spec(&ytm_quiet_spec);
    let eff_quiet = compute_effective_replay_gain_db(&off_cfg, &tags_quiet)
        .expect("quiet streaming track must auto-apply capped +6.0 dB boost");
    assert!(
        (eff_quiet - 6.0).abs() < 1e-3,
        "expected +6.0 dB capped boost (not zeroed by synthetic peak=1.0), got {eff_quiet}"
    );

    // Local files must stay untouched when ReplayGainMode::Off (preserves lossless/bit-perfect)
    let local_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("local", "loc-1", "flac"),
        path: "track.flac".to_string(),
        loudness: Some(loud),
        album_loudness: None,
    };
    let tags_local = TrackReplayGainTags::from_source_spec(&local_spec);
    assert!(compute_effective_replay_gain_db(&off_cfg, &tags_local).is_none());

    // End-to-end DSP + LookaheadLimiter + post-resample soft clip safety under +6 dB boost + NaN/Inf
    let mut dsp = DspPipeline::new(48_000.0, 2).unwrap();
    dsp.set_replay_gain(to_internal_replay_gain(&off_cfg, &tags_quiet));
    dsp.set_limiter_enabled(true);
    let mut buf = vec![0.9f64; 512];
    buf[10] = f64::NAN;
    buf[11] = f64::INFINITY;
    buf[12] = f64::NEG_INFINITY;
    dsp.process_interleaved(&mut buf);
    for &s in &buf {
        let finite = if s.is_finite() { s } else { 0.0 };
        let out = LookaheadLimiter::soft_clip(finite, 0.98).clamp(-1.0, 1.0) as f32;
        assert!(out.is_finite(), "output sample must never be NaN/Inf");
        assert!(
            (-1.0..=1.0).contains(&out),
            "output sample exceeded [-1.0, 1.0]: {out}"
        );
    }
}

#[test]
fn test_partial_underrun_fade_out_and_atomic_counter() {
    use crate::buffer::SpscRingBuffer;
    use crate::engine::dual_deck::{DualDeckPcmFeeder, PcmRenderOutcome, RtPcmInboxPayload};
    use crate::engine::{AudioFadeControl, PlayerInner};
    use crate::pipeline::fade::fade_out_wire_tail;
    use crate::verification::WireSampleFormat;
    use core_types::DeckState;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    // 1. DualDeckPcmFeeder partial underrun: smooth tail fade-out, atomic counter, re-arm gate
    let inner = Arc::new(PlayerInner::new(true));
    inner.stopped.store(false, Ordering::SeqCst);
    inner.paused.store(false, Ordering::SeqCst);
    inner.current_session_id.store(1, Ordering::SeqCst);
    inner.dual_deck.active_deck_idx.store(0, Ordering::SeqCst);
    inner.dual_deck.deck_states[0].store(DeckState::Playing as u8, Ordering::SeqCst);
    inner.dual_deck.deck_eof_flags[0].store(false, Ordering::SeqCst);

    let (mut prod, cons) = SpscRingBuffer::<f32>::new(4096);
    let ch = 2usize;
    let watermark_frames = 256usize;
    let payload = RtPcmInboxPayload {
        consumer: cons,
        ver_tap: None,
        watermark_samples: watermark_frames * ch,
        out_rate: 48_000,
        out_channels: ch as u16,
        deck_gen: 1,
        last_ring_epoch: 0,
    };
    let fade_ctrl = Arc::new(AudioFadeControl::new(false, false, false));
    let mut feeder = DualDeckPcmFeeder::new(
        Arc::clone(&inner.dual_deck),
        Arc::clone(&inner),
        Arc::new(std::sync::atomic::AtomicU64::new(1)),
        0,
        payload,
        &fade_ctrl,
    );
    feeder.fade.set_unity();

    // Push 300 stereo frames (> 256 watermark so gate releases) of constant +0.8
    let valid_frames = 300usize;
    let pushed = prod.push_slice(&vec![0.8f32; valid_frames * ch]);
    assert_eq!(pushed, valid_frames * ch);

    // Request 512 frames -> partial underrun (300 available, 212 missing, EOF=false)
    let mut out = vec![99.0f32; 512 * ch];
    let mut wire_scratch = vec![0u8; 512 * ch * 4];
    let outcome = feeder.render_f32(&mut out, &mut wire_scratch, &fade_ctrl, 1.0);
    assert_eq!(outcome, PcmRenderOutcome::Rendered);
    assert_eq!(
        inner.ring_buffer_underrun_count.load(Ordering::Relaxed),
        1,
        "partial underrun must increment atomic ring_buffer_underrun_count"
    );

    // Early frames (before 128-frame tail) preserve audio amplitude
    assert!(
        (out[10 * ch] - 0.8).abs() < 1e-4,
        "early frame should preserve amplitude, got {}",
        out[10 * ch]
    );
    // Tail frames ramp monotonically down to exact 0.0 on the final valid frame (299)
    let tail_start = valid_frames - 128;
    assert!(out[tail_start * ch] > 0.75);
    assert!(out[(tail_start + 64) * ch] < 0.45 && out[(tail_start + 64) * ch] > 0.35);
    assert_eq!(
        out[(valid_frames - 1) * ch],
        0.0,
        "final valid frame before silence must hit exact 0.0 (no click)"
    );
    assert_eq!(out[(valid_frames - 1) * ch + 1], 0.0);
    // Remainder of callback buffer must be zeroed (never stale data)
    assert!(out[valid_frames * ch..].iter().all(|&s| s == 0.0));
    // Buffering gate must be re-armed so a tiny trickle (50 frames < 256 watermark) stays silent
    let _ = prod.push_slice(&vec![0.5f32; 50 * ch]);
    let mut out2 = vec![1.0f32; 256 * ch];
    let outcome2 = feeder.render_f32(&mut out2, &mut wire_scratch, &fade_ctrl, 1.0);
    assert_eq!(outcome2, PcmRenderOutcome::Silent);
    assert!(out2.iter().all(|&s| s == 0.0));

    // 2. Wire-format tail fade-out (Int16Le + Float32Le NaN safety)
    let mut i16_bytes = Vec::new();
    for _ in 0..16 {
        i16_bytes.extend_from_slice(&20_000i16.to_le_bytes());
        i16_bytes.extend_from_slice(&(-20_000i16).to_le_bytes());
    }
    fade_out_wire_tail(&mut i16_bytes, WireSampleFormat::Int16Le, 2, 8);
    let first_l = i16::from_le_bytes([i16_bytes[0], i16_bytes[1]]);
    let last_l = i16::from_le_bytes([i16_bytes[60], i16_bytes[61]]);
    let last_r = i16::from_le_bytes([i16_bytes[62], i16_bytes[63]]);
    assert_eq!(first_l, 20_000, "frames before fade tail must be untouched");
    assert_eq!(last_l, 0, "final wire frame L must reach 0");
    assert_eq!(last_r, 0, "final wire frame R must reach 0");

    let mut f32_bytes = Vec::new();
    for i in 0..8 {
        let v = if i == 4 { f32::NAN } else { 0.8f32 };
        f32_bytes.extend_from_slice(&v.to_le_bytes());
    }
    fade_out_wire_tail(&mut f32_bytes, WireSampleFormat::Float32Le, 1, 8);
    for chunk in f32_bytes.as_chunks::<4>().0 {
        let v = f32::from_le_bytes(*chunk);
        assert!(v.is_finite());
    }
    let last_f = f32::from_le_bytes([f32_bytes[28], f32_bytes[29], f32_bytes[30], f32_bytes[31]]);
    assert_eq!(last_f, 0.0);
}
