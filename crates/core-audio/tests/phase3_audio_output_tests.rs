use std::time::{Duration, Instant};

use core_audio::backend::{DeviceEvent, DeviceEventDebouncer};
use core_audio::device_manager::AudioFormatManager;
use core_audio::error::DecoderError;
use core_audio::pcm::{AudioDecoder, DecodedTrackMetadata, SymphoniaDecoder};
use core_audio::verification::{
    AudioVerificationEngine, VerificationConfig, WireFormatStamp, WireSampleFormat,
};
use core_types::{
    AudioCodec, AudioDeviceCapabilities, ChannelLayout, DeviceTransportKind, Endianness,
    Interleaving, NormalizedLoudness, OutputBackendKind, OutputMode, PlaybackEnginePolicy,
    SampleFormatKind, StreamKey, StreamSourceSpec, UnifiedAudioFormat, VerificationStatus,
};

#[test]
fn test_wire_format_stamp_pack_unpack_and_match() {
    let stamp_48 = WireFormatStamp::pack(48_000, 2, 1, 16, 0);
    assert_eq!(stamp_48.sample_rate(), 48_000);
    assert_eq!(stamp_48.channels(), 2);
    assert_eq!(stamp_48.wire_tag(), 1);
    assert_eq!(stamp_48.valid_bits(), 16);
    assert_eq!(stamp_48.flags(), 0);
    assert!(stamp_48.matches(WireFormatStamp::pack(48_000, 2, 1, 16, 0)));

    // Any single field change must break equality.
    assert!(!stamp_48.matches(WireFormatStamp::pack(44_100, 2, 1, 16, 0)));
    assert!(!stamp_48.matches(WireFormatStamp::pack(48_000, 6, 1, 16, 0)));
    assert!(!stamp_48.matches(WireFormatStamp::pack(48_000, 2, 3, 16, 0)));
    assert!(!stamp_48.matches(WireFormatStamp::pack(48_000, 2, 1, 24, 0)));
    assert!(!stamp_48.matches(WireFormatStamp::pack(
        48_000,
        2,
        1,
        16,
        WireFormatStamp::FLAG_DOP
    )));

    // Uninitialized zero stamp must never match.
    assert!(!WireFormatStamp(0).matches(WireFormatStamp(0)));

    // High sample rates including DSD512 (22.5792 MHz) and DoP / Native DSD flags round-trip losslessly.
    let dop_stamp = WireFormatStamp::from_wire(
        176_400,
        2,
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: true,
        },
    );
    assert_eq!(dop_stamp.sample_rate(), 176_400);
    assert_eq!(dop_stamp.channels(), 2);
    assert_eq!(dop_stamp.valid_bits(), 24);
    assert_eq!(dop_stamp.flags(), WireFormatStamp::FLAG_DOP);

    let dsd512_stamp =
        WireFormatStamp::from_wire(22_579_200, 2, WireSampleFormat::NativeDsd { channels: 2 });
    assert_eq!(dsd512_stamp.sample_rate(), 22_579_200);
    assert_eq!(dsd512_stamp.channels(), 2);
    assert_eq!(dsd512_stamp.valid_bits(), 1);
    assert_eq!(dsd512_stamp.flags(), WireFormatStamp::FLAG_NATIVE_DSD);
    assert!(!dop_stamp.matches(dsd512_stamp));
}

#[test]
fn test_lossy_48khz_exclusive_negotiation_on_integer_only_dac_and_lossless_strictness() {
    let integer_only_dac = AudioDeviceCapabilities {
        device_id: "usb-dac-int-only".into(),
        name: "USB Audio 2.0 DAC (Int-Only)".into(),
        backend: OutputBackendKind::WindowsWasapiExclusive,
        transport: DeviceTransportKind::UsbDac,
        is_default: true,
        is_exclusive: true,
        supported_sample_rates: vec![44_100, 48_000, 96_000, 192_000],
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

    let ytm_opus_48k = UnifiedAudioFormat {
        codec: AudioCodec::Opus,
        sample_rate: 48_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Float32,
        container_bits: 32,
        valid_bits: 32,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };

    // 1. Lossy Opus 48 kHz Float32 on integer-only Exclusive DAC selects 24-in-32 Exclusive @ 48 kHz!
    let strict_policy = PlaybackEnginePolicy {
        strict_bit_perfect: true,
        allow_shared_fallback: false,
        ..Default::default()
    };
    let neg_opus = AudioFormatManager::negotiate(&ytm_opus_48k, &integer_only_dac, &strict_policy)
        .expect("Lossy 48 kHz Opus must negotiate to integer Exclusive container at exact 48 kHz");
    assert_eq!(neg_opus.output_mode, OutputMode::WasapiExclusive);
    assert_eq!(neg_opus.wire_format, WireSampleFormat::Int24In32MsbLe);
    assert_eq!(neg_opus.target_sample_rate, 48_000);
    assert!(!neg_opus.requires_resampling);
    assert!(
        !neg_opus.is_bit_perfect_candidate,
        "Lossy Opus must never claim bit-perfect candidate"
    );

    // 2. 16-bit-only Exclusive DAC selects Int16Le for lossy Opus 48 kHz.
    let mut dac_16_only = integer_only_dac.clone();
    dac_16_only.supported_bit_depths = vec![16];
    dac_16_only.supported_container_bits = vec![16];
    let neg_16 =
        AudioFormatManager::negotiate(&ytm_opus_48k, &dac_16_only, &strict_policy).unwrap();
    assert_eq!(neg_16.output_mode, OutputMode::WasapiExclusive);
    assert_eq!(neg_16.wire_format, WireSampleFormat::Int16Le);
    assert_eq!(neg_16.target_sample_rate, 48_000);
    assert!(!neg_16.is_bit_perfect_candidate);

    // 3. Lossless Float32 WAV on integer-only Exclusive DAC stays STRICT (rejected in Strict Mode,
    //    degrades to Shared when fallback is permitted).
    let lossless_f32_wav = UnifiedAudioFormat {
        codec: AudioCodec::Wav,
        sample_rate: 48_000,
        channels: 2,
        channel_layout: ChannelLayout::Stereo,
        sample_format: SampleFormatKind::Float32,
        container_bits: 32,
        valid_bits: 32,
        endianness: Endianness::Little,
        interleaving: Interleaving::Interleaved,
        dsd_rate: None,
    };
    assert!(
        AudioFormatManager::negotiate(&lossless_f32_wav, &integer_only_dac, &strict_policy)
            .is_err(),
        "Lossless Float32 WAV must remain strict on integer-only Exclusive DAC"
    );
    let fallback_policy = PlaybackEnginePolicy {
        strict_bit_perfect: false,
        allow_shared_fallback: true,
        ..Default::default()
    };
    let neg_wav_shared =
        AudioFormatManager::negotiate(&lossless_f32_wav, &integer_only_dac, &fallback_policy)
            .unwrap();
    assert_eq!(neg_wav_shared.output_mode, OutputMode::WasapiShared);

    // 4. Verification engine must never report BitPerfect for a lossy codec even in Exclusive mode.
    let ver = AudioVerificationEngine::new(VerificationConfig {
        source_format: ytm_opus_48k,
        output_mode: OutputMode::WasapiExclusive,
        transport: DeviceTransportKind::UsbDac,
        target_rate_hz: 48_000,
        target_channels: 2,
        target_valid_bits: 32,
        target_container_bits: 32,
        buffer_size_frames: 480,
        dsp_active: false,
        software_volume_unity: true,
        resampled: false,
        exclusive_unavailable_reason: None,
    });
    let chunk = core_audio::pcm::AudioChunk::PcmF32 {
        samples: vec![0.25, -0.25, 0.5, -0.5],
        channels: 2,
        sample_rate: 48_000,
    };
    let wire = core_audio::verification::pack_chunk_to_wire_bytes(
        &chunk,
        WireSampleFormat::Float32Le,
        None,
    );
    ver.record_decoder_output(&chunk);
    ver.record_processed_output(&chunk);
    ver.record_backend_input_wire(&wire, WireSampleFormat::Float32Le, 2, 48_000);
    let snap = ver.snapshot("WindowsWasapiExclusive", "USB Audio 2.0 DAC");
    assert_eq!(snap.verification.status, VerificationStatus::NotBitPerfect);
}

#[test]
fn test_device_event_debouncer_windows_coalescing_and_immediate_urgent() {
    let mut debouncer = DeviceEventDebouncer::new();
    let t0 = Instant::now();

    // Urgent events fire immediately (0ms).
    assert_eq!(
        debouncer.push(DeviceEvent::DeviceRemoved("dac-1".into()), t0),
        Some(DeviceEvent::DeviceRemoved("dac-1".into()))
    );
    assert_eq!(
        debouncer.push(DeviceEvent::SystemSuspend, t0),
        Some(DeviceEvent::SystemSuspend)
    );

    // DefaultRenderChanged coalesces bursts over 250ms and keeps the latest endpoint.
    assert_eq!(
        debouncer.push(DeviceEvent::DefaultRenderChanged("ep-a".into()), t0),
        None
    );
    assert_eq!(
        debouncer.push(
            DeviceEvent::DefaultRenderChanged("ep-b".into()),
            t0 + Duration::from_millis(100),
        ),
        None
    );
    assert!(
        debouncer
            .poll_due(t0 + Duration::from_millis(349))
            .is_empty()
    );
    assert_eq!(
        debouncer.poll_due(t0 + Duration::from_millis(350)),
        vec![DeviceEvent::DefaultRenderChanged("ep-b".into())]
    );

    // DeviceAdded coalesces over 500ms; DeviceRemoved cancels pending add for same endpoint.
    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        debouncer.push(DeviceEvent::DeviceAdded("usb-1".into()), t1),
        None
    );
    assert_eq!(
        debouncer.push(
            DeviceEvent::DeviceRemoved("usb-1".into()),
            t1 + Duration::from_millis(200),
        ),
        Some(DeviceEvent::DeviceRemoved("usb-1".into()))
    );
    assert!(debouncer.poll_due(t1 + Duration::from_secs(1)).is_empty());

    // Replug succeeds after 500ms settle window.
    let t2 = t0 + Duration::from_secs(3);
    assert_eq!(
        debouncer.push(DeviceEvent::DeviceAdded("usb-1".into()), t2),
        None
    );
    assert!(
        debouncer
            .poll_due(t2 + Duration::from_millis(499))
            .is_empty()
    );
    assert_eq!(
        debouncer.poll_due(t2 + Duration::from_millis(500)),
        vec![DeviceEvent::DeviceAdded("usb-1".into())]
    );

    // SystemResume coalesces PBT_APMRESUMEAUTOMATIC + PBT_APMRESUMESUSPEND over 800ms.
    let t3 = t0 + Duration::from_secs(5);
    assert_eq!(debouncer.push(DeviceEvent::SystemResume, t3), None);
    assert_eq!(
        debouncer.push(DeviceEvent::SystemResume, t3 + Duration::from_millis(40)),
        None
    );
    assert!(
        debouncer
            .poll_due(t3 + Duration::from_millis(839))
            .is_empty()
    );
    assert_eq!(
        debouncer.poll_due(t3 + Duration::from_millis(840)),
        vec![DeviceEvent::SystemResume]
    );

    // Deterministic ordering when all 3 pending kinds expire simultaneously.
    let t4 = t0 + Duration::from_secs(10);
    assert_eq!(
        debouncer.push(DeviceEvent::DefaultRenderChanged("ep-z".into()), t4),
        None
    );
    assert_eq!(
        debouncer.push(DeviceEvent::DeviceAdded("dac-z".into()), t4),
        None
    );
    assert_eq!(debouncer.push(DeviceEvent::SystemResume, t4), None);
    assert_eq!(
        debouncer.poll_due(t4 + Duration::from_secs(2)),
        vec![
            DeviceEvent::SystemResume,
            DeviceEvent::DeviceAdded("dac-z".into()),
            DeviceEvent::DefaultRenderChanged("ep-z".into()),
        ]
    );
}

fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn build_flac_with_vorbis_comments(comments: &[&str]) -> Vec<u8> {
    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");

    // STREAMINFO block (not last: 0x00, len = 34): 44.1kHz, 2ch, 16-bit, 192 samples.
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&192u16.to_be_bytes());
    si[2..4].copy_from_slice(&192u16.to_be_bytes());
    let sr = 44_100u64;
    let packed = (sr << 44) | (1u64 << 41) | (15u64 << 36) | 192u64;
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    flac.push(0x00);
    flac.extend_from_slice(&34u32.to_be_bytes()[1..4]);
    flac.extend_from_slice(&si);

    // VORBIS_COMMENT block (type 4, last metadata block: 0x84).
    let mut vc = Vec::new();
    let vendor = b"LuminaTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    flac.push(0x84);
    flac.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..4]);
    flac.extend_from_slice(&vc);

    // Single minimal CONSTANT silence FLAC frame (blocksize = 192, 44.1kHz, 2ch, 16-bit).
    let mut frame = vec![
        0xFF, 0xF8, 0x19, // blocksize=192 (1), sample_rate=44.1kHz (9)
        0x18, // channels=2 (1), sample_size=16-bit (4 << 1 = 8)
        0x00, // frame number 0
    ];
    frame.push(crc8_flac(&frame));
    // 2 CONSTANT subframes: header 0x00 + 2 bytes sample (0) = 3 bytes * 2 = 6 bytes
    frame.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    let c16 = crc16_flac(&frame);
    frame.extend_from_slice(&c16.to_be_bytes());
    flac.extend_from_slice(&frame);
    flac
}

#[test]
fn test_decoded_track_metadata_replaygain_peak_and_r128_parsing() {
    let flac = build_flac_with_vorbis_comments(&[
        "TITLE=Loudness Test",
        "REPLAYGAIN_TRACK_GAIN=-7.50 dB",
        "REPLAYGAIN_TRACK_PEAK=0.988214",
        "REPLAYGAIN_ALBUM_GAIN=-6.25 dB",
        "REPLAYGAIN_ALBUM_PEAK=0.995000",
        "R128_TRACK_GAIN=-2304",
        "R128_ALBUM_GAIN=-3072",
    ]);

    let mut decoder = SymphoniaDecoder::from_bytes(flac, Some("flac"))
        .expect("FLAC with VorbisComment must open");
    let meta = decoder
        .metadata()
        .expect("metadata must be present")
        .clone();

    assert_eq!(meta.title.as_deref(), Some("Loudness Test"));
    assert_eq!(meta.replaygain_track_db, Some(-7.5));
    assert_eq!(meta.replaygain_album_db, Some(-6.25));
    assert!((meta.replaygain_track_peak.unwrap() - 0.988214).abs() < 1e-5);
    assert!((meta.replaygain_album_peak.unwrap() - 0.995).abs() < 1e-5);
    assert_eq!(meta.r128_track_gain, Some(-2304));
    assert_eq!(meta.r128_album_gain, Some(-3072));

    // ReplayGain 2.0 (-18 LUFS) -> -14 LUFS (+4.0 dB shift) with peak preserved.
    let track_norm = meta.track_normalized_loudness().unwrap();
    assert!((track_norm.gain_db - (-3.5)).abs() < 1e-5);
    assert!((track_norm.peak - 0.988214).abs() < 1e-5);

    let album_norm = meta.album_normalized_loudness().unwrap();
    assert!((album_norm.gain_db - (-2.25)).abs() < 1e-5);
    assert!((album_norm.peak - 0.995).abs() < 1e-5);

    // R128-only metadata (-23 LUFS Q7.8 -> -14 LUFS, +9.0 dB shift).
    let r128_only = DecodedTrackMetadata {
        r128_track_gain: Some(-2304), // -9.0 dB + 9.0 dB = 0.0 dB
        r128_album_gain: Some(-3072), // -12.0 dB + 9.0 dB = -3.0 dB
        ..Default::default()
    };
    assert_eq!(
        r128_only.track_normalized_loudness(),
        Some(NormalizedLoudness {
            gain_db: 0.0,
            peak: 1.0,
        })
    );
    assert_eq!(
        r128_only.album_normalized_loudness(),
        Some(NormalizedLoudness {
            gain_db: -3.0,
            peak: 1.0,
        })
    );

    // Default idle memory hook returns 0 for in-memory decoders.
    assert_eq!(decoder.reclaim_idle_memory(), 0);

    // Verify new DecoderError variants construct cleanly.
    let auth_err = DecoderError::StreamAuthRequired {
        provider_id: "tidal".into(),
        status: 401,
    };
    assert!(auth_err.to_string().contains("tidal"));
    let fmt_err = DecoderError::StreamFormatChanged(Box::new(StreamSourceSpec::LocalFile {
        key: StreamKey::new("local", "a.flac", "native"),
        path: "a.flac".into(),
        loudness: None,
        album_loudness: None,
    }));
    assert!(fmt_err.to_string().contains("format changed"));
}

#[test]
fn test_symphonia_decoder_propagates_typed_bridge_errors_and_reclaims_idle_memory() {
    use async_trait::async_trait;
    use core_audio::streaming::{BlockingStreamBridge, ByteStreamSource, StreamError};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio_util::sync::CancellationToken;

    struct ScriptedStreamSource {
        data: Vec<u8>,
        fail_after_probe: AtomicBool,
        reclaimed_bytes: AtomicUsize,
        error_kind: std::sync::Mutex<Option<StreamError>>,
        cancel: CancellationToken,
    }

    #[async_trait]
    impl ByteStreamSource for ScriptedStreamSource {
        async fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, StreamError> {
            if self.fail_after_probe.load(Ordering::Acquire)
                && let Some(err) = self.error_kind.lock().unwrap().clone()
            {
                return Err(err);
            }
            let start = offset as usize;
            if start >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - start).min(buf.len());
            buf[..n].copy_from_slice(&self.data[start..start + n]);
            Ok(n)
        }

        fn len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }

        fn cancel(&self) {
            self.cancel.cancel();
        }

        fn cancellation_token(&self) -> CancellationToken {
            self.cancel.clone()
        }

        fn hint_extension(&self) -> Option<&str> {
            Some("flac")
        }

        fn mime_type(&self) -> Option<&str> {
            Some("audio/flac")
        }

        fn reclaim_idle_memory(&self) -> usize {
            self.reclaimed_bytes.swap(0, Ordering::AcqRel)
        }
    }

    let flac = build_flac_with_vorbis_comments(&["TITLE=Bridge Test"]);
    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("tidal", "track-1", "LOSSLESS"),
        url: "https://example.invalid/track-1.flac".into(),
        headers: Default::default(),
        content_length: Some(flac.len() as u64),
        bitrate_bps: None,
        mime_type: Some("audio/flac".into()),
        hint_extension: Some("flac".into()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    // 1. Verify reclaim_idle_memory forwards cleanly through BlockingStreamBridge.
    let src_ok = Arc::new(ScriptedStreamSource {
        data: flac.clone(),
        fail_after_probe: AtomicBool::new(false),
        reclaimed_bytes: AtomicUsize::new(131_072),
        error_kind: std::sync::Mutex::new(None),
        cancel: CancellationToken::new(),
    });
    let bridge_ok = BlockingStreamBridge::new(Arc::clone(&src_ok) as Arc<dyn ByteStreamSource>)
        .expect("bridge must start");
    let mut dec_ok = SymphoniaDecoder::from_blocking_bridge(bridge_ok, &spec)
        .expect("FLAC over bridge must open");
    assert_eq!(dec_ok.reclaim_idle_memory(), 131_072);
    assert_eq!(dec_ok.reclaim_idle_memory(), 0);

    // 2. Verify StreamError::AuthRequired maps to DecoderError::StreamAuthRequired on open.
    let src_auth = Arc::new(ScriptedStreamSource {
        data: flac.clone(),
        fail_after_probe: AtomicBool::new(true),
        reclaimed_bytes: AtomicUsize::new(0),
        error_kind: std::sync::Mutex::new(Some(StreamError::AuthRequired {
            provider_id: "tidal".into(),
            status: 401,
        })),
        cancel: CancellationToken::new(),
    });
    let bridge_auth =
        BlockingStreamBridge::new(Arc::clone(&src_auth) as Arc<dyn ByteStreamSource>).unwrap();
    let err_auth = match SymphoniaDecoder::from_blocking_bridge(bridge_auth, &spec) {
        Ok(_) => panic!("AuthRequired must fail open"),
        Err(e) => e,
    };
    assert!(
        matches!(
            err_auth,
            DecoderError::StreamAuthRequired { ref provider_id, status: 401 } if provider_id == "tidal"
        ),
        "Expected StreamAuthRequired(tidal, 401), got {err_auth:?}"
    );

    // 3. Verify StreamError::FormatChanged maps to DecoderError::StreamFormatChanged on open.
    let replacement = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "vid-1", "140"),
        url: "https://example.invalid/vid-1.m4a".into(),
        headers: Default::default(),
        content_length: Some(999_999),
        bitrate_bps: Some(128_000),
        mime_type: Some("audio/mp4".into()),
        hint_extension: Some("m4a".into()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let src_fmt = Arc::new(ScriptedStreamSource {
        data: flac,
        fail_after_probe: AtomicBool::new(true),
        reclaimed_bytes: AtomicUsize::new(0),
        error_kind: std::sync::Mutex::new(Some(StreamError::FormatChanged(Box::new(
            replacement.clone(),
        )))),
        cancel: CancellationToken::new(),
    });
    let bridge_fmt =
        BlockingStreamBridge::new(Arc::clone(&src_fmt) as Arc<dyn ByteStreamSource>).unwrap();
    let err_fmt = match SymphoniaDecoder::from_blocking_bridge(bridge_fmt, &spec) {
        Ok(_) => panic!("FormatChanged must fail open"),
        Err(e) => e,
    };
    assert!(
        matches!(err_fmt, DecoderError::StreamFormatChanged(ref s) if **s == replacement),
        "Expected StreamFormatChanged(replacement), got {err_fmt:?}"
    );
}

#[cfg(target_os = "windows")]
mod windows_phase3_output_tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use std::thread;
    use std::time::{Duration, Instant};

    use core_audio::backend::DeviceEvent;
    use core_audio::backend::asio_win::{
        ASIO_ST_FLOAT32_LSB, ASIO_ST_INT32_LSB, AsioCallbackSignals, AsioCallbackWatchdog,
        AsioRenderCore, read_asio_msg_sample_rate_hz, simulate_asio_sample_rate_changed,
    };
    use core_audio::backend::device_watcher_win::{
        DeviceWatcher, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
        map_power_event,
    };
    use core_audio::backend::wasapi_win::{
        WasapiExclusiveOpenSpec, WasapiRenderControl, WasapiStreamOps, Win32Event,
        join_handle_bounded, run_wasapi_render_loop,
    };
    use core_audio::buffer::SpscRingBuffer;
    use core_audio::verification::{
        AudioVerificationEngine, VerificationConfig, WireFormatStamp, WireSampleFormat,
    };
    use core_types::{
        AudioFormat, ChannelLayout, DeviceTransportKind, OutputMode, UnifiedAudioFormat,
    };
    use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_INVALIDATED;
    use windows::core::HRESULT;

    fn make_ver() -> AudioVerificationEngine {
        AudioVerificationEngine::new(VerificationConfig {
            source_format: UnifiedAudioFormat::from_audio_format(&AudioFormat::cd_quality()),
            output_mode: OutputMode::WasapiExclusive,
            transport: DeviceTransportKind::Virtual,
            target_rate_hz: 48_000,
            target_channels: 2,
            target_valid_bits: 16,
            target_container_bits: 16,
            buffer_size_frames: 32,
            dsp_active: false,
            software_volume_unity: true,
            resampled: false,
            exclusive_unavailable_reason: None,
        })
    }

    #[derive(Default)]
    struct FakeWasapiState {
        start_calls: u32,
        padding_probes: u32,
        rendered_buffers: Vec<Vec<u8>>,
        sticky_padding: u32,
        sticky_clock_pos: Option<u64>,
        fail_padding_hr: Option<HRESULT>,
        clock_positions: VecDeque<(u64, u64)>,
    }

    struct FakeWasapiOps {
        buf_event: Arc<Win32Event>,
        buffer_bytes: usize,
        staging: Vec<u8>,
        state: Arc<Mutex<FakeWasapiState>>,
    }

    impl FakeWasapiOps {
        fn new(
            buf_event: Arc<Win32Event>,
            buffer_bytes: usize,
            state: Arc<Mutex<FakeWasapiState>>,
        ) -> Self {
            Self {
                buf_event,
                buffer_bytes,
                staging: vec![0u8; buffer_bytes],
                state,
            }
        }
    }

    impl WasapiStreamOps for FakeWasapiOps {
        fn start(&mut self) -> Result<(), HRESULT> {
            self.state.lock().unwrap().start_calls += 1;
            Ok(())
        }

        fn stop(&mut self) -> Result<(), HRESULT> {
            Ok(())
        }

        fn reset(&mut self) -> Result<(), HRESULT> {
            Ok(())
        }

        fn reset_buf_event(&mut self) {
            self.buf_event.reset();
        }

        fn current_padding(&mut self) -> Result<u32, HRESULT> {
            let mut st = self.state.lock().unwrap();
            st.padding_probes += 1;
            if let Some(hr) = st.fail_padding_hr.take() {
                return Err(hr);
            }
            Ok(st.sticky_padding)
        }

        fn get_buffer(&mut self, _num_frames: u32) -> Result<*mut u8, HRESULT> {
            Ok(self.staging.as_mut_ptr())
        }

        fn release_buffer(&mut self, num_frames_written: u32, _flags: u32) -> Result<(), HRESULT> {
            if num_frames_written > 0 {
                self.state
                    .lock()
                    .unwrap()
                    .rendered_buffers
                    .push(self.staging[..self.buffer_bytes].to_vec());
            }
            Ok(())
        }

        fn clock_frequency(&mut self) -> Option<u64> {
            Some(48_000)
        }

        fn clock_position(&mut self) -> Result<(u64, u64), HRESULT> {
            let mut st = self.state.lock().unwrap();
            if let Some(p) = st.clock_positions.pop_front() {
                Ok(p)
            } else if let Some(pos) = st.sticky_clock_pos {
                Ok((pos, 1_000_000))
            } else {
                Err(HRESULT(-1))
            }
        }
    }

    #[test]
    fn test_wasapi_rt_format_mismatch_outputs_silence_and_sets_flag() {
        let buf_event = Arc::new(Win32Event::new_auto_reset().unwrap());
        let expected_stamp = WireFormatStamp::from_wire(48_000, 2, WireSampleFormat::Int16Le).raw();
        let mismatched_stamp =
            WireFormatStamp::from_wire(96_000, 2, WireSampleFormat::Int24In32MsbLe).raw();

        let device_lost = Arc::new(AtomicBool::new(false));
        let format_mismatch = Arc::new(AtomicBool::new(false));
        let published_stamp = Arc::new(AtomicU64::new(expected_stamp));

        let ctrl = Arc::new(
            WasapiRenderControl::new(
                Arc::clone(&buf_event),
                Arc::new(Win32Event::new_manual_reset().unwrap()),
                Arc::new(Win32Event::new_auto_reset().unwrap()),
                48_000,
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicI32::new(2)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(RwLock::new(None)),
                1,
                Arc::new(AtomicU64::new(1)),
            )
            .with_phase3_guards(
                Arc::clone(&device_lost),
                Arc::clone(&format_mismatch),
                Arc::clone(&published_stamp),
                expected_stamp,
            ),
        );

        let spec = WasapiExclusiveOpenSpec {
            device_id: None,
            sample_rate: 48_000,
            channels: 2,
            layout: ChannelLayout::Stereo,
            wire_format: WireSampleFormat::Int16Le,
            is_dop: false,
            buffer_frames_hint: 16,
        };
        let period_bytes = 16 * 2 * 2; // 64 bytes
        let (mut prod, mut cons) = SpscRingBuffer::<u8>::new(1024);
        // Push matching 0x55 bytes for initial prime.
        prod.push_slice(&vec![0x55u8; period_bytes]);

        let fake_state = Arc::new(Mutex::new(FakeWasapiState::default()));
        let mut ops = FakeWasapiOps::new(
            Arc::clone(&buf_event),
            period_bytes,
            Arc::clone(&fake_state),
        );
        let ctrl_th = Arc::clone(&ctrl);

        let th = thread::spawn(move || {
            let ver = make_ver();
            run_wasapi_render_loop(&mut ops, &spec, 16, &mut cons, &ver, &ctrl_th);
        });

        let t0 = Instant::now();
        while fake_state.lock().unwrap().rendered_buffers.is_empty()
            && t0.elapsed() < Duration::from_millis(500)
        {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            fake_state.lock().unwrap().rendered_buffers[0]
                .iter()
                .all(|&b| b == 0x55)
        );
        assert!(!format_mismatch.load(Ordering::Acquire));

        // Now publish mismatched 96 kHz format stamp and push 0x77 bytes.
        published_stamp.store(mismatched_stamp, Ordering::Release);
        prod.push_slice(&vec![0x77u8; period_bytes]);
        buf_event.signal();

        let t1 = Instant::now();
        while fake_state.lock().unwrap().rendered_buffers.len() < 2
            && t1.elapsed() < Duration::from_millis(500)
        {
            thread::sleep(Duration::from_millis(2));
        }

        assert!(
            format_mismatch.load(Ordering::Acquire),
            "WASAPI RT loop must set format_mismatch_flag on WireFormatStamp mismatch"
        );
        assert!(
            fake_state.lock().unwrap().rendered_buffers[1]
                .iter()
                .all(|&b| b == 0x00),
            "WASAPI RT loop must emit zero-filled silence instead of mismatched PCM"
        );
        // Ring buffer mismatched bytes must remain untouched (never popped!).
        assert_eq!(ctrl.frames_rendered.load(Ordering::Acquire), 16);

        ctrl.stopped.store(true, Ordering::SeqCst);
        ctrl.stop_event.signal();
        th.join().unwrap();
    }

    #[test]
    fn test_wasapi_stall_watchdog_padding_error_clock_freeze_and_bounded_join() {
        let spec = WasapiExclusiveOpenSpec {
            device_id: None,
            sample_rate: 48_000,
            channels: 2,
            layout: ChannelLayout::Stereo,
            wire_format: WireSampleFormat::Int16Le,
            is_dop: false,
            buffer_frames_hint: 16,
        };
        let period_bytes = 64;

        // Case 1: Padding probe fails with AUDCLNT_E_DEVICE_INVALIDATED after 10 timeouts.
        {
            let buf_event = Arc::new(Win32Event::new_auto_reset().unwrap());
            let device_lost = Arc::new(AtomicBool::new(false));
            let state_code = Arc::new(AtomicI32::new(2));
            let last_error = Arc::new(RwLock::new(None));
            let ctrl = Arc::new(
                WasapiRenderControl::new(
                    Arc::clone(&buf_event),
                    Arc::new(Win32Event::new_manual_reset().unwrap()),
                    Arc::new(Win32Event::new_auto_reset().unwrap()),
                    48_000,
                    Arc::new(AtomicU64::new(0)),
                    Arc::new(AtomicU64::new(0)),
                    Arc::clone(&state_code),
                    Arc::new(AtomicBool::new(false)),
                    Arc::clone(&last_error),
                    1,
                    Arc::new(AtomicU64::new(1)),
                )
                .with_phase3_guards(
                    Arc::clone(&device_lost),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(AtomicU64::new(0)),
                    0,
                )
                .with_wait_timeout_ms(10),
            );
            let (_prod, mut cons) = SpscRingBuffer::<u8>::new(512);
            let fake_state = Arc::new(Mutex::new(FakeWasapiState {
                fail_padding_hr: Some(AUDCLNT_E_DEVICE_INVALIDATED),
                ..Default::default()
            }));
            let mut ops = FakeWasapiOps::new(
                Arc::clone(&buf_event),
                period_bytes,
                Arc::clone(&fake_state),
            );
            let spec_c = spec.clone();
            let ctrl_c = Arc::clone(&ctrl);

            let t0 = Instant::now();
            let th = thread::spawn(move || {
                let ver = make_ver();
                run_wasapi_render_loop(&mut ops, &spec_c, 16, &mut cons, &ver, &ctrl_c);
            });
            assert!(
                join_handle_bounded(th, Duration::from_millis(1500)),
                "WASAPI watchdog must exit cleanly on padding error"
            );
            assert!(t0.elapsed() < Duration::from_millis(1500));
            assert!(device_lost.load(Ordering::Acquire));
            assert_eq!(state_code.load(Ordering::Acquire), 4);
            assert!(last_error.read().unwrap().is_some());
        }

        // Case 2: No buf_event & padding/clock completely frozen -> "WASAPI hardware clock stalled".
        {
            let buf_event = Arc::new(Win32Event::new_auto_reset().unwrap());
            let device_lost = Arc::new(AtomicBool::new(false));
            let state_code = Arc::new(AtomicI32::new(2));
            let last_error = Arc::new(RwLock::new(None));
            let ctrl = Arc::new(
                WasapiRenderControl::new(
                    Arc::clone(&buf_event),
                    Arc::new(Win32Event::new_manual_reset().unwrap()),
                    Arc::new(Win32Event::new_auto_reset().unwrap()),
                    48_000,
                    Arc::new(AtomicU64::new(0)),
                    Arc::new(AtomicU64::new(0)),
                    Arc::clone(&state_code),
                    Arc::new(AtomicBool::new(false)),
                    Arc::clone(&last_error),
                    1,
                    Arc::new(AtomicU64::new(1)),
                )
                .with_phase3_guards(
                    Arc::clone(&device_lost),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(AtomicU64::new(0)),
                    0,
                )
                .with_wait_timeout_ms(10),
            );
            let (_prod, mut cons) = SpscRingBuffer::<u8>::new(512);
            let fake_state = Arc::new(Mutex::new(FakeWasapiState {
                sticky_padding: 16,
                sticky_clock_pos: Some(1024),
                ..Default::default()
            }));
            let mut ops = FakeWasapiOps::new(
                Arc::clone(&buf_event),
                period_bytes,
                Arc::clone(&fake_state),
            );
            let spec_c = spec.clone();
            let ctrl_c = Arc::clone(&ctrl);

            let th = thread::spawn(move || {
                let ver = make_ver();
                run_wasapi_render_loop(&mut ops, &spec_c, 16, &mut cons, &ver, &ctrl_c);
            });
            assert!(
                join_handle_bounded(th, Duration::from_millis(2000)),
                "WASAPI clock-stall watchdog must exit cleanly"
            );
            assert!(device_lost.load(Ordering::Acquire));
            assert_eq!(state_code.load(Ordering::Acquire), 4);
            assert_eq!(
                last_error.read().unwrap().as_deref(),
                Some("WASAPI hardware clock stalled")
            );
            assert!(fake_state.lock().unwrap().padding_probes >= 10);
        }

        // Case 3: join_handle_bounded detaches a wedged thread without blocking beyond timeout.
        let wedged = thread::spawn(|| {
            thread::sleep(Duration::from_millis(400));
        });
        let t_join = Instant::now();
        assert!(!join_handle_bounded(wedged, Duration::from_millis(60)));
        assert!(t_join.elapsed() < Duration::from_millis(250));
    }

    #[test]
    fn test_asio_float32_int32_planar_conversion_no_bit_reinterpretation() {
        let buf_frames = 4usize;

        // 1. Int32Le (+0.5 / -0.5 full scale) -> ASIO_ST_FLOAT32_LSB must produce IEEE +/-0.5f32.
        {
            let (mut prod, cons) = SpscRingBuffer::<u8>::new(1024);
            let signals = Arc::new(AsioCallbackSignals::new(48_000));
            let mut core = AsioRenderCore::new(
                cons,
                make_ver(),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicI32::new(2)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(10)),
                10,
                signals,
                buf_frames,
                2,
                48_000,
                ASIO_ST_FLOAT32_LSB,
                WireSampleFormat::Int32Le,
            );
            let mut raw = Vec::new();
            for _ in 0..buf_frames {
                raw.extend_from_slice(&0x4000_0000i32.to_le_bytes()); // L = +0.5
                raw.extend_from_slice(&(-0x4000_0000i32).to_le_bytes()); // R = -0.5
            }
            prod.push_slice(&raw);

            let mut ch0 = vec![0u8; buf_frames * 4];
            let mut ch0_alt = vec![0u8; buf_frames * 4];
            let mut ch1 = vec![0u8; buf_frames * 4];
            let mut ch1_alt = vec![0u8; buf_frames * 4];
            let bufs = [
                [ch0.as_mut_ptr(), ch0_alt.as_mut_ptr()],
                [ch1.as_mut_ptr(), ch1_alt.as_mut_ptr()],
            ];
            assert!(core.process_buffer_switch(0, &bufs));

            for f in 0..buf_frames {
                let l = f32::from_le_bytes(ch0[f * 4..(f + 1) * 4].try_into().unwrap());
                let r = f32::from_le_bytes(ch1[f * 4..(f + 1) * 4].try_into().unwrap());
                assert!((l - 0.5).abs() < 1e-6, "Expected +0.5f32, got {l}");
                assert!((r - (-0.5)).abs() < 1e-6, "Expected -0.5f32, got {r}");
            }
        }

        // 2. Float32Le (+0.5f32 / -0.5f32) -> ASIO_ST_INT32_LSB must produce +/-0x4000_0000i32.
        {
            let (mut prod, cons) = SpscRingBuffer::<u8>::new(1024);
            let signals = Arc::new(AsioCallbackSignals::new(48_000));
            let mut core = AsioRenderCore::new(
                cons,
                make_ver(),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicI32::new(2)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(11)),
                11,
                signals,
                buf_frames,
                2,
                48_000,
                ASIO_ST_INT32_LSB,
                WireSampleFormat::Float32Le,
            );
            let mut raw = Vec::new();
            for _ in 0..buf_frames {
                raw.extend_from_slice(&0.5f32.to_le_bytes());
                raw.extend_from_slice(&(-0.5f32).to_le_bytes());
            }
            prod.push_slice(&raw);

            let mut ch0 = vec![0u8; buf_frames * 4];
            let mut ch0_alt = vec![0u8; buf_frames * 4];
            let mut ch1 = vec![0u8; buf_frames * 4];
            let mut ch1_alt = vec![0u8; buf_frames * 4];
            let bufs = [
                [ch0.as_mut_ptr(), ch0_alt.as_mut_ptr()],
                [ch1.as_mut_ptr(), ch1_alt.as_mut_ptr()],
            ];
            assert!(core.process_buffer_switch(0, &bufs));

            for f in 0..buf_frames {
                let l = i32::from_le_bytes(ch0[f * 4..(f + 1) * 4].try_into().unwrap());
                let r = i32::from_le_bytes(ch1[f * 4..(f + 1) * 4].try_into().unwrap());
                assert!(
                    (l - 0x4000_0000).abs() <= 1,
                    "Expected +0x40000000, got 0x{l:08X}"
                );
                assert!(
                    (r - (-0x4000_0000)).abs() <= 1,
                    "Expected -0x40000000, got 0x{r:08X}"
                );
            }
        }
    }

    #[test]
    fn test_asio_rt_format_mismatch_and_sample_rate_did_change_outputs_silence() {
        let buf_frames = 8usize;
        let expected_stamp = WireFormatStamp::from_wire(48_000, 2, WireSampleFormat::Int32Le).raw();
        let new_stamp = WireFormatStamp::from_wire(192_000, 2, WireSampleFormat::Int32Le).raw();

        // Case 1: WireFormatStamp mismatch guard.
        {
            let (mut prod, cons) = SpscRingBuffer::<u8>::new(2048);
            let format_mismatch = Arc::new(AtomicBool::new(false));
            let published_stamp = Arc::new(AtomicU64::new(expected_stamp));
            let signals = Arc::new(AsioCallbackSignals::new(48_000).with_phase3_guards(
                Arc::new(AtomicBool::new(false)),
                Arc::new(RwLock::new(None)),
                Arc::clone(&format_mismatch),
                Arc::clone(&published_stamp),
                expected_stamp,
            ));
            let mut core = AsioRenderCore::new(
                cons,
                make_ver(),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicI32::new(2)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(201)),
                201,
                Arc::clone(&signals),
                buf_frames,
                2,
                48_000,
                ASIO_ST_INT32_LSB,
                WireSampleFormat::Int32Le,
            );

            let mut ch0_b0 = vec![0xAAu8; buf_frames * 4];
            let mut ch0_b1 = vec![0xAAu8; buf_frames * 4];
            let mut ch1_b0 = vec![0xAAu8; buf_frames * 4];
            let mut ch1_b1 = vec![0xAAu8; buf_frames * 4];
            let bufs = [
                [ch0_b0.as_mut_ptr(), ch0_b1.as_mut_ptr()],
                [ch1_b0.as_mut_ptr(), ch1_b1.as_mut_ptr()],
            ];

            // Matching stamp renders audio cleanly.
            prod.push_slice(&vec![0x33u8; buf_frames * 2 * 4]);
            assert!(core.process_buffer_switch(0, &bufs));
            assert!(ch0_b0.iter().all(|&b| b == 0x33));
            assert!(!format_mismatch.load(Ordering::Acquire));

            // Publish 192 kHz stamp + push mismatched 0x77 bytes -> silence & mismatch flag!
            published_stamp.store(new_stamp, Ordering::Release);
            prod.push_slice(&vec![0x77u8; buf_frames * 2 * 4]);
            assert!(core.process_buffer_switch(1, &bufs));
            assert!(format_mismatch.load(Ordering::Acquire));
            assert!(ch0_b1.iter().all(|&b| b == 0x00));
            assert!(ch1_b1.iter().all(|&b| b == 0x00));
            // Mismatched bytes must NOT have been popped from ring buffer.
            assert_eq!(core.consumer.available_read(), buf_frames * 2 * 4);
        }

        // Case 2: External ASIO driver `sampleRateDidChange(96_000.0)` triggers immediate silence guard.
        {
            let (mut prod, cons) = SpscRingBuffer::<u8>::new(2048);
            let format_mismatch = Arc::new(AtomicBool::new(false));
            let published_stamp = Arc::new(AtomicU64::new(expected_stamp));
            let signals = Arc::new(AsioCallbackSignals::new(48_000).with_phase3_guards(
                Arc::new(AtomicBool::new(false)),
                Arc::new(RwLock::new(None)),
                Arc::clone(&format_mismatch),
                Arc::clone(&published_stamp),
                expected_stamp,
            ));
            let session_id = 9001u64;
            let mut core = AsioRenderCore::new(
                cons,
                make_ver(),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicI32::new(2)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(session_id)),
                session_id,
                Arc::clone(&signals),
                buf_frames,
                2,
                48_000,
                ASIO_ST_INT32_LSB,
                WireSampleFormat::Int32Le,
            );

            let mut ch0_b0 = vec![0xBBu8; buf_frames * 4];
            let mut ch0_b1 = vec![0xBBu8; buf_frames * 4];
            let mut ch1_b0 = vec![0xBBu8; buf_frames * 4];
            let mut ch1_b1 = vec![0xBBu8; buf_frames * 4];
            let bufs = [
                [ch0_b0.as_mut_ptr(), ch0_b1.as_mut_ptr()],
                [ch1_b0.as_mut_ptr(), ch1_b1.as_mut_ptr()],
            ];

            prod.push_slice(&vec![0x44u8; buf_frames * 2 * 4]);
            simulate_asio_sample_rate_changed(session_id, 96_000.0);
            assert_eq!(read_asio_msg_sample_rate_hz(), 96_000);

            assert!(core.process_buffer_switch(0, &bufs));
            assert!(format_mismatch.load(Ordering::Acquire));
            assert_eq!(
                signals.observed_driver_sample_rate.load(Ordering::Acquire),
                96_000
            );
            assert!(ch0_b0.iter().all(|&b| b == 0x00));
            assert!(ch1_b0.iter().all(|&b| b == 0x00));
        }
    }

    #[test]
    fn test_asio_callback_watchdog_detects_stall_and_ignores_pause() {
        let mut wd = AsioCallbackWatchdog::new(Duration::from_millis(150), 0);
        let t0 = Instant::now();

        // Active with progressing callback_count -> never trips.
        assert!(!wd.check(t0, true, 1));
        assert!(!wd.check(t0 + Duration::from_millis(100), true, 2));
        assert!(!wd.check(t0 + Duration::from_millis(200), true, 3));

        // Paused for a long time -> never trips.
        assert!(!wd.check(t0 + Duration::from_millis(250), false, 3));
        assert!(!wd.check(t0 + Duration::from_secs(5), false, 3));

        // Resume active at t0 + 6s with frozen count -> trips after 150ms.
        let t_resume = t0 + Duration::from_secs(6);
        assert!(!wd.check(t_resume, true, 3));
        assert!(!wd.check(t_resume + Duration::from_millis(149), true, 3));
        assert!(wd.check(t_resume + Duration::from_millis(150), true, 3));
    }

    #[test]
    fn test_device_watcher_power_mapping_and_live_start_drop() {
        assert_eq!(
            map_power_event(PBT_APMSUSPEND),
            Some(DeviceEvent::SystemSuspend)
        );
        assert_eq!(
            map_power_event(PBT_APMRESUMEAUTOMATIC),
            Some(DeviceEvent::SystemResume)
        );
        assert_eq!(
            map_power_event(PBT_APMRESUMESUSPEND),
            Some(DeviceEvent::SystemResume)
        );
        assert_eq!(map_power_event(0x9999), None);

        // Live Windows COM + PowerRegisterSuspendResumeNotification start and clean Drop.
        let watcher = DeviceWatcher::start(|_ev| {}).expect("DeviceWatcher must start on Windows");
        thread::sleep(Duration::from_millis(20));
        watcher.stop();
    }
}
