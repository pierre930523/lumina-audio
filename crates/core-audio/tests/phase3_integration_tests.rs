use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use core_audio::backend::DeviceEvent;
use core_audio::streaming::{
    StreamError, StreamRefreshHandler, StreamRefreshOutcome, StreamRefreshRequest,
};
use core_audio::{AudioPlayer, PlaybackLifecycleState};
use core_types::{
    DspPipelineConfig, NormalizedLoudness, OutputBackendKind, ReplayGainConfig, ReplayGainMode,
    SignalQuality, StreamKey, StreamSourceSpec, VerificationStatus,
};
use tokio_util::sync::CancellationToken;

fn temp_audio_path(tag: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("lumina_p3_int_{tag}_{nanos}.{ext}"))
}

fn build_wav_i16(rate: u32, ch: u16, frames: usize, amp: f64) -> Vec<u8> {
    let total_samples = frames * (ch as usize);
    let data_bytes = (total_samples * 2) as u32;
    let block_align = ch * 2;
    let byte_rate = rate * (block_align as u32);
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for f in 0..frames {
        let t = f as f64 / rate as f64;
        let s = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * amp * 32767.0) as i16;
        for _ in 0..ch {
            out.extend_from_slice(&s.to_le_bytes());
        }
    }
    out
}

fn build_wav_i24_packed(rate: u32, ch: u16, frames: usize) -> Vec<u8> {
    let total_samples = frames * (ch as usize);
    let data_bytes = (total_samples * 3) as u32;
    let block_align = ch * 3;
    let byte_rate = rate * (block_align as u32);
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for f in 0..frames {
        let l = ((((f as i64) * 32749) % 4_000_000) - 2_000_000) as i32 | 1;
        let r = (((-(f as i64) * 16381) % 4_000_000) + 1_500_000) as i32 & !1;
        out.extend_from_slice(&l.to_le_bytes()[0..3]);
        if ch >= 2 {
            out.extend_from_slice(&r.to_le_bytes()[0..3]);
        }
    }
    out
}

fn crc8_flac(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_flac(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn build_synthetic_flac_with_vorbis_rg(
    rate: u32,
    ch: u16,
    total_blocks: usize,
    comments: &[&str],
) -> Vec<u8> {
    let block_frames = 256usize;
    let total_frames = block_frames * total_blocks;
    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // STREAMINFO (not last -> 0x00, length 34)
    out.push(0x00);
    out.extend_from_slice(&[0x00, 0x00, 34]);
    out.extend_from_slice(&(block_frames as u16).to_be_bytes());
    out.extend_from_slice(&(block_frames as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&[0u8; 3]);
    let packed: u64 = ((rate as u64) << 44)
        | (((ch as u64 - 1) & 0x7) << 41)
        | ((15u64 & 0x1F) << 36)
        | ((total_frames as u64) & 0xF_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]);

    // VORBIS_COMMENT (last -> 0x84)
    let vendor = b"LuminaTest";
    let mut vc = Vec::new();
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    out.push(0x84);
    let vc_len = vc.len() as u32;
    out.extend_from_slice(&vc_len.to_be_bytes()[1..4]);
    out.extend_from_slice(&vc);

    for b in 0..total_blocks {
        let mut frame = Vec::new();
        frame.extend_from_slice(&[0xFF, 0xF8]);
        frame.push(0x80); // blocksize 256, rate from STREAMINFO
        frame.push(if ch == 2 { 0x10 } else { 0x00 });
        // UTF-8 coded frame number (keep total_blocks < 128)
        frame.push((b & 0x7F) as u8);
        frame.push(crc8_flac(&frame));
        for c in 0..(ch as usize) {
            frame.push(0x02); // VERBATIM subframe
            for f in 0..block_frames {
                let v = (((f as i32 + b as i32 * 13 + c as i32 * 7) % 1000) * 12) as i16;
                frame.extend_from_slice(&v.to_be_bytes());
            }
        }
        let crc16 = crc16_flac(&frame);
        frame.extend_from_slice(&crc16.to_be_bytes());
        out.extend_from_slice(&frame);
    }
    out
}

fn spawn_test_http_server(
    wav_44k: Vec<u8>,
    wav_48k: Vec<u8>,
    fail_403_after_offset: Option<usize>,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test HTTP server");
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let wav_44k = Arc::new(wav_44k);
    let wav_48k = Arc::new(wav_48k);

    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let b44 = Arc::clone(&wav_44k);
                    let b48 = Arc::clone(&wav_48k);
                    thread::spawn(move || {
                        let mut buf = [0u8; 8192];
                        loop {
                            let mut total_read = 0;
                            loop {
                                let Ok(n) = stream.read(&mut buf[total_read..]) else {
                                    return;
                                };
                                if n == 0 {
                                    return;
                                }
                                total_read += n;
                                if let Some(pos) =
                                    buf[..total_read].windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    total_read = pos + 4;
                                    break;
                                }
                                if total_read >= buf.len() {
                                    return;
                                }
                            }
                            let req = String::from_utf8_lossy(&buf[..total_read]);
                            let first_line = req.lines().next().unwrap_or("");
                            let mut parts = first_line.split_whitespace();
                            let method = parts.next().unwrap_or("GET");
                            let path = parts.next().unwrap_or("/");

                            if path == "/auth-401.wav" {
                                let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
                                if stream.write_all(resp.as_bytes()).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                                continue;
                            }

                            let (body, is_44k): (&[u8], bool) = if path == "/track-44k.wav" {
                                (b44.as_slice(), true)
                            } else if path == "/track-48k.wav" {
                                (b48.as_slice(), false)
                            } else {
                                let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                                if stream.write_all(resp.as_bytes()).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                                continue;
                            };

                            let range_hdr = req.lines().find_map(|l| {
                                let lower = l.to_ascii_lowercase();
                                if lower.starts_with("range:") {
                                    Some(l.split_once(':')?.1.trim().to_string())
                                } else {
                                    None
                                }
                            });

                            let total = body.len();
                            let (start, end, is_partial) = if let Some(rh) = range_hdr {
                                if let Some(spec) = rh.strip_prefix("bytes=") {
                                    let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                                    let s = s_str.parse::<usize>().unwrap_or(0);
                                    let e = if e_str.is_empty() {
                                        total.saturating_sub(1)
                                    } else {
                                        e_str.parse::<usize>().unwrap_or(total - 1).min(total - 1)
                                    };
                                    (s, e, true)
                                } else {
                                    (0, total.saturating_sub(1), false)
                                }
                            } else {
                                (0, total.saturating_sub(1), false)
                            };

                            if is_44k
                                && method == "GET"
                                && let Some(cutoff) = fail_403_after_offset
                                && start >= cutoff
                            {
                                let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n";
                                if stream.write_all(resp.as_bytes()).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                                continue;
                            }

                            if start >= total {
                                let resp = format!(
                                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n"
                                );
                                if stream.write_all(resp.as_bytes()).is_err() {
                                    return;
                                }
                                let _ = stream.flush();
                                continue;
                            }

                            let slice = &body[start..=end];
                            let hdr = if is_partial {
                                format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                )
                            } else {
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                )
                            };
                            if stream.write_all(hdr.as_bytes()).is_err() {
                                return;
                            }
                            if method != "HEAD" && stream.write_all(slice).is_err() {
                                return;
                            }
                            let _ = stream.flush();
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), stop, handle)
}

#[test]
fn test_phase3_cross_sample_rate_exclusive_switch_and_loudness_dsp_vs_strict() {
    let p_ytm_48 = temp_audio_path("ytm_48", "wav");
    let p_dz_44 = temp_audio_path("dz_44", "wav");
    let p_qb_96 = temp_audio_path("qb_96", "wav");
    let p_td_192 = temp_audio_path("td_192", "wav");
    let p_local_flac = temp_audio_path("local_rg", "flac");

    std::fs::write(&p_ytm_48, build_wav_i16(48_000, 2, 48_000, 0.7)).unwrap();
    std::fs::write(&p_dz_44, build_wav_i16(44_100, 2, 44_100, 0.7)).unwrap();
    std::fs::write(&p_qb_96, build_wav_i24_packed(96_000, 2, 96_000)).unwrap();
    std::fs::write(&p_td_192, build_wav_i24_packed(192_000, 2, 96_000)).unwrap();
    std::fs::write(
        &p_local_flac,
        build_synthetic_flac_with_vorbis_rg(
            44_100,
            2,
            80,
            &[
                "REPLAYGAIN_TRACK_GAIN=-8.00 dB",
                "REPLAYGAIN_TRACK_PEAK=0.80",
            ],
        ),
    )
    .unwrap();

    let player = AudioPlayer::new_headless();
    player
        .select_output_device(
            Some("virtual-exclusive-dac"),
            Some(OutputBackendKind::WindowsWasapiExclusive),
        )
        .unwrap();
    // Non-strict Exclusive with ReplayGain Track enabled (flat PEQ, no crossfeed)
    player
        .set_dsp_config(DspPipelineConfig {
            bypass: false,
            peq_bands: Vec::new(),
            crossfeed: Default::default(),
            replay_gain: ReplayGainConfig {
                mode: ReplayGainMode::Track,
                preamp_db: 0.0,
                prevent_clipping: true,
            },
        })
        .unwrap();

    // 1. YTM 48 kHz with loudnessDb=+6.0 -> -6.0 dB target gain
    let ytm_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("youtube_music", "ytm-1", "251"),
        path: p_ytm_48.to_string_lossy().into_owned(),
        loudness: Some(NormalizedLoudness::from_ytm_loudness_db(6.0)),
        album_loudness: None,
    };
    player
        .play_source_spec(ytm_spec, 1, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    let sp_ytm = player.current_signal_path();
    assert_eq!(sp_ytm.overall, SignalQuality::Enhanced);
    let dsp_node_ytm = sp_ytm
        .nodes
        .iter()
        .find(|n| n.stage == "64-bit DSP")
        .expect("DSP node must be active for YTM loudness normalization");
    assert!(
        dsp_node_ytm.detail.contains("ReplayGain (-6.0 dB)"),
        "Expected -6.0 dB in DSP node, got: {}",
        dsp_node_ytm.detail
    );
    let info_ytm = player.output_info();
    assert_eq!(info_ytm.output.sample_rate_hz, 48_000);
    assert_eq!(info_ytm.output.dsp_status, "Enabled");
    assert_eq!(
        info_ytm.verification.status,
        VerificationStatus::NotBitPerfect
    );

    // 2. Switch to Deezer 44.1 kHz with GAIN=-4.0 -> -3.0 dB target gain
    let dz_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("deezer", "dz-1", "FLAC"),
        path: p_dz_44.to_string_lossy().into_owned(),
        loudness: Some(NormalizedLoudness::from_deezer_gain(-4.0)),
        album_loudness: None,
    };
    player
        .play_source_spec(dz_spec, 2, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    let info_dz = player.output_info();
    assert_eq!(info_dz.output.sample_rate_hz, 44_100);
    let sp_dz = player.current_signal_path();
    assert!(
        sp_dz
            .nodes
            .iter()
            .any(|n| n.stage == "64-bit DSP" && n.detail.contains("ReplayGain (-3.0 dB)"))
    );

    // 3. Switch to Qobuz 96 kHz / 24-bit with ReplayGain -7.0 dB -> -3.0 dB at -14 LUFS
    let qb_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("qobuz", "qb-96", "27"),
        path: p_qb_96.to_string_lossy().into_owned(),
        loudness: Some(NormalizedLoudness::from_replay_gain(-7.0, Some(0.95))),
        album_loudness: None,
    };
    player
        .play_source_spec(qb_spec.clone(), 3, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    let info_qb = player.output_info();
    assert_eq!(info_qb.output.sample_rate_hz, 96_000);
    assert_eq!(info_qb.output.valid_bits, 24);
    assert_eq!(info_qb.output.dsp_status, "Enabled");

    // 4. Switch to Tidal HI_RES 192 kHz / 24-bit
    let td_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("tidal", "td-192", "HI_RES_LOSSLESS"),
        path: p_td_192.to_string_lossy().into_owned(),
        loudness: Some(NormalizedLoudness::from_replay_gain(-10.0, Some(0.9))),
        album_loudness: None,
    };
    player
        .play_source_spec(td_spec, 4, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    let info_td = player.output_info();
    assert_eq!(info_td.output.sample_rate_hz, 192_000);
    assert_eq!(info_td.output.valid_bits, 24);

    // 5. Local FLAC with container VorbisComment REPLAYGAIN_TRACK_GAIN=-8.0 dB (origin loudness=None)
    // Must automatically fall back to container metadata (-8.0 + 4.0 = -4.0 dB at -14 LUFS).
    let local_spec = StreamSourceSpec::LocalFile {
        key: StreamKey::new("local", "loc-1", "native"),
        path: p_local_flac.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };
    player
        .play_source_spec(local_spec, 5, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    let sp_local = player.current_signal_path();
    assert!(
        sp_local
            .nodes
            .iter()
            .any(|n| n.stage == "64-bit DSP" && n.detail.contains("ReplayGain (-4.0 dB)")),
        "Expected VorbisComment ReplayGain (-4.0 dB) fallback, got: {sp_local:?}"
    );

    // 6. Strict Bit-Perfect Mode MUST hard-bypass ReplayGain/DSP and preserve exact SHA-256!
    player.set_strict_bit_perfect(true).unwrap();
    player
        .play_source_spec(qb_spec, 6, CancellationToken::new())
        .unwrap();
    thread::sleep(Duration::from_millis(120));
    let strict_info = player.output_info();
    assert!(strict_info.output.strict_mode);
    assert_eq!(strict_info.output.dsp_status, "Bypassed");
    assert_eq!(strict_info.output.sample_rate_hz, 96_000);
    assert_eq!(strict_info.output.valid_bits, 24);
    assert!(
        strict_info.verification.sample_hash_match,
        "Strict mode must stay 100% bit-exact: {strict_info:?}"
    );
    assert_eq!(
        strict_info.verification.decoder_sha256,
        strict_info.verification.backend_input_sha256
    );
    assert_eq!(
        strict_info.verification.status,
        VerificationStatus::PcmUnmodified
    );

    player.stop();
    player.shutdown();
    for p in [p_ytm_48, p_dz_44, p_qb_96, p_td_192, p_local_flac] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn test_phase3_hotplug_sleep_wake_default_change_and_reroute_recovery() {
    let wav_path = temp_audio_path("hotplug", "wav");
    std::fs::write(&wav_path, build_wav_i16(48_000, 2, 48_000 * 5, 0.5)).unwrap();

    let player = AudioPlayer::new_headless();
    player
        .play_file(&wav_path, Some("Hotplug Test".into()))
        .unwrap();

    // Wait until playback has actually rendered frames
    for _ in 0..40 {
        if player.position_ms() >= 40 {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(player.position_ms() > 0);
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    // 1. DefaultRenderChanged (following System Default) -> seamless reroute, stays Playing
    player.handle_device_event(DeviceEvent::DefaultRenderChanged(
        "new-default-endpoint".to_string(),
    ));
    thread::sleep(Duration::from_millis(100));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(!player.is_device_lost());

    // 2. DeviceRemoved -> closes hardware safely, sets device_lost + DEVICE_LOST + safe Paused
    player.handle_device_event(DeviceEvent::DeviceRemoved(
        "virtual-exclusive-dac".to_string(),
    ));
    for _ in 0..40 {
        if player.is_device_lost() && player.state_code() == PlaybackLifecycleState::Paused as i32 {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(player.is_device_lost());
    assert_eq!(player.last_error_code().as_deref(), Some("DEVICE_LOST"));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Paused as i32);

    // 3. DeviceAdded + RerouteOutput recovery from device_lost
    player.handle_device_event(DeviceEvent::DeviceAdded(
        "virtual-exclusive-dac".to_string(),
    ));
    thread::sleep(Duration::from_millis(30));
    player
        .select_output_device(
            Some("virtual-exclusive-dac"),
            Some(OutputBackendKind::WindowsWasapiExclusive),
        )
        .unwrap();
    thread::sleep(Duration::from_millis(80));
    assert!(!player.is_device_lost());
    assert_eq!(player.last_error_code(), None);
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    // 4. SystemSuspend -> safe Paused with hardware closed; SystemResume -> auto-recovers Playing
    player.handle_device_event(DeviceEvent::SystemSuspend);
    for _ in 0..40 {
        if player.state_code() == PlaybackLifecycleState::Paused as i32 {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(player.state_code(), PlaybackLifecycleState::Paused as i32);

    let pos_before_resume = player.position_ms();
    player.handle_device_event(DeviceEvent::SystemResume);
    for _ in 0..40 {
        if player.state_code() == PlaybackLifecycleState::Playing as i32
            && player.position_ms() > pos_before_resume
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(player.position_ms() >= pos_before_resume);

    player.stop();
    player.shutdown();
    let _ = std::fs::remove_file(wav_path);
}

struct TestFormatChangeRefreshHandler {
    new_spec: StreamSourceSpec,
    refresh_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl StreamRefreshHandler for TestFormatChangeRefreshHandler {
    async fn refresh_after_403(
        &self,
        _req: StreamRefreshRequest,
        _cancel: &CancellationToken,
    ) -> Result<StreamRefreshOutcome, StreamError> {
        self.refresh_calls.fetch_add(1, Ordering::SeqCst);
        Ok(StreamRefreshOutcome::FormatChanged(
            self.new_spec.clone(),
            "Refreshed format changed from 44.1kHz to 48kHz".to_string(),
        ))
    }
}

#[test]
fn test_phase3_hot_reload_spec_on_format_change_auth_401_and_provider_cancel() {
    // Track A is 44.1 kHz (~4s -> ~705 KB), Track B is 48 kHz (~4s -> ~768 KB).
    // Server returns 403 once Range start >= 131072 (after initial 128 KiB chunk!) so Symphonia
    // opens Track A successfully, starts playing, and hits 403 -> FormatChanged -> HotReloadSpec!
    let wav_44k = build_wav_i16(44_100, 2, 44_100 * 4, 0.4);
    let wav_48k = build_wav_i16(48_000, 2, 48_000 * 4, 0.4);
    let len_44k = wav_44k.len() as u64;
    let len_48k = wav_48k.len() as u64;
    let (base_url, stop_srv, srv_handle) = spawn_test_http_server(wav_44k, wav_48k, Some(131_072));

    let spec_44k = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "hot-1", "44k"),
        url: format!("{base_url}/track-44k.wav"),
        headers: BTreeMap::new(),
        content_length: Some(len_44k),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let spec_48k = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "hot-1", "48k"),
        url: format!("{base_url}/track-48k.wav"),
        headers: BTreeMap::new(),
        content_length: Some(len_48k),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let player = AudioPlayer::new_headless();
    player
        .select_output_device(
            Some("virtual-exclusive-dac"),
            Some(OutputBackendKind::WindowsWasapiExclusive),
        )
        .unwrap();
    player.set_stream_refresh_handler(Some(Arc::new(TestFormatChangeRefreshHandler {
        new_spec: spec_48k.clone(),
        refresh_calls: Arc::clone(&refresh_calls),
    })));

    // 1. Play 44.1 kHz stream -> mid-stream 403 triggers FormatChanged -> HotReloadSpec -> 48 kHz
    player
        .play_source_spec(spec_44k, 1, CancellationToken::new())
        .unwrap();

    for _ in 0..80 {
        if player.format_reinit_count() >= 1 && player.output_info().output.sample_rate_hz == 48_000
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        refresh_calls.load(Ordering::SeqCst) >= 1,
        "Refresh handler must have been invoked on 403"
    );
    assert!(
        player.format_reinit_count() >= 1,
        "HotReloadSpec must reinitialize output pipeline (count={}, state={}, last_err={:?}, code={:?}, sr={}, refresh_calls={})",
        player.format_reinit_count(),
        player.state_code(),
        player.last_error(),
        player.last_error_code(),
        player.output_info().output.sample_rate_hz,
        refresh_calls.load(Ordering::SeqCst),
    );
    assert_eq!(player.output_info().output.sample_rate_hz, 48_000);
    assert_eq!(
        player
            .active_source_spec()
            .as_ref()
            .map(|s| s.key().quality_key.as_str()),
        Some("48k")
    );
    assert_ne!(player.state_code(), PlaybackLifecycleState::Error as i32);

    // 2. cancel_active_stream_for_provider isolates by provider_id
    assert!(!player.cancel_active_stream_for_provider("qobuz"));
    assert_ne!(player.state_code(), PlaybackLifecycleState::Error as i32);
    assert!(player.cancel_active_stream_for_provider("youtube_music"));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Error as i32);
    assert_eq!(player.last_error_code().as_deref(), Some("AUTH_REQUIRED"));
    assert_eq!(
        player.last_error_provider().as_deref(),
        Some("youtube_music")
    );

    // 3. HTTP 401 returns StreamAuthRequired immediately with zero refresh retries
    let calls_before_401 = refresh_calls.load(Ordering::SeqCst);
    let spec_401 = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-401", "27"),
        url: format!("{base_url}/auth-401.wav"),
        headers: BTreeMap::new(),
        content_length: None,
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let err = player
        .play_source_spec(spec_401, 2, CancellationToken::new())
        .expect_err("HTTP 401 must fail immediately");
    assert!(err.to_string().contains("401") || err.to_string().contains("qobuz"));
    assert_eq!(
        refresh_calls.load(Ordering::SeqCst),
        calls_before_401,
        "HTTP 401 must NOT invoke 403 refresh handler"
    );
    assert_eq!(player.state_code(), PlaybackLifecycleState::Error as i32);
    assert_eq!(player.last_error_code().as_deref(), Some("AUTH_REQUIRED"));
    assert_eq!(player.last_error_provider().as_deref(), Some("qobuz"));

    player.stop();
    player.shutdown();
    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
}

#[test]
fn test_phase3_idle_memory_reclamation_on_pause() {
    let wav_48k = build_wav_i16(48_000, 2, 48_000 * 3, 0.3);
    let len_48k = wav_48k.len() as u64;
    let (base_url, stop_srv, srv_handle) = spawn_test_http_server(Vec::new(), wav_48k, None);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "idle-1", "lossless"),
        url: format!("{base_url}/track-48k.wav"),
        headers: BTreeMap::new(),
        content_length: Some(len_48k),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let player = AudioPlayer::new_headless();
    player.set_idle_reclaim_threshold(Duration::from_millis(60));
    player
        .play_source_spec(spec, 1, CancellationToken::new())
        .unwrap();

    for _ in 0..40 {
        if player.position_ms() > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(player.idle_reclaim_count(), 0);

    player.pause();
    for _ in 0..40 {
        if player.idle_reclaim_count() >= 1 {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        player.idle_reclaim_count() >= 1,
        "Idle memory reclamation must trigger after paused threshold elapses"
    );

    // Resuming after idle memory reclaim must work cleanly without error
    player.resume();
    thread::sleep(Duration::from_millis(80));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    player.stop();
    player.shutdown();
    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
}
