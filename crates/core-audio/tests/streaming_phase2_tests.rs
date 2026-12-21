use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_audio::pcm::{AudioChunk, AudioDecoder, SymphoniaDecoder};
use core_audio::player::{
    AudioFadeControl, FadeDirection, FadeTarget, LinearFadeState, MICRO_FADE_MS,
    STARTUP_WATERMARK_MS, apply_fade_ramp_to_wire_bytes,
};
use core_audio::streaming::{
    BlockingStreamBridge, ByteStreamSource, ChunkedStreamProxy, DEFAULT_CHUNK_SIZE,
    DEFAULT_INITIAL_CHUNK_SIZE, ReqwestStreamTransport, SegmentedStreamProxy, StreamHttpConfig,
    active_in_flight_downloads, streaming_runtime,
};
use core_audio::verification::{
    AudioVerificationEngine, VerificationConfig, WireSampleFormat, pack_chunk_to_wire_bytes,
};
use core_audio::{AudioPlayer, PlaybackLifecycleState};
use core_types::{
    AudioFormat, DeviceTransportKind, ManifestFormat, OutputMode, StreamKey, StreamSourceSpec,
    UnifiedAudioFormat,
};
use opus2::{Application, Channels as OpusChannels, Encoder as OpusEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

static PHASE2_TEST_GUARD: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Gated Local Mock HTTP Range / DASH Server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedReq {
    method: String,
    path: String,
    range: Option<(u64, u64)>,
}

#[derive(Clone)]
struct GatedRoute {
    body: Vec<u8>,
    content_type: &'static str,
    /// When set, any GET whose range start >= `gate_from_offset` waits until `release_flag` is true.
    gate_from_offset: Option<u64>,
    release_flag: Option<Arc<AtomicBool>>,
}

impl GatedRoute {
    fn plain(body: Vec<u8>, content_type: &'static str) -> Self {
        Self {
            body,
            content_type,
            gate_from_offset: None,
            release_flag: None,
        }
    }
}

struct MockPhase2Server {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<RecordedReq>>>,
    stop: Arc<AtomicBool>,
}

impl MockPhase2Server {
    fn start(routes: HashMap<String, GatedRoute>) -> Self {
        let rt = streaming_runtime().expect("streaming runtime");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let routes = Arc::new(routes);
        let reqs_srv = Arc::clone(&requests);
        let stop_srv = Arc::clone(&stop);

        let addr = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                loop {
                    if stop_srv.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(Ok((mut sock, _))) =
                        tokio::time::timeout(Duration::from_millis(50), listener.accept()).await
                    else {
                        continue;
                    };
                    let routes = Arc::clone(&routes);
                    let reqs = Arc::clone(&reqs_srv);
                    let stop_conn = Arc::clone(&stop_srv);
                    tokio::spawn(async move {
                        let mut buf = Vec::with_capacity(4096);
                        let mut tmp = [0u8; 1024];
                        loop {
                            if stop_conn.load(Ordering::Relaxed) {
                                break;
                            }
                            buf.clear();
                            let header_end = loop {
                                if let Some(pos) =
                                    buf.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    break Some(pos + 4);
                                }
                                if buf.len() >= 32 * 1024 {
                                    break None;
                                }
                                match sock.read(&mut tmp).await {
                                    Ok(0) | Err(_) => break None,
                                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                                }
                            };
                            let Some(end) = header_end else {
                                break;
                            };

                            let req_str = String::from_utf8_lossy(&buf[..end]);
                            let first_line = req_str.lines().next().unwrap_or("");
                            let mut parts = first_line.split_whitespace();
                            let method = parts.next().unwrap_or("GET").to_string();
                            let path = parts.next().unwrap_or("/").to_string();
                            let mut range_hdr = None;
                            for line in req_str.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("range")
                                {
                                    range_hdr = Some(v.trim().to_string());
                                }
                            }
                            let parsed_range = range_hdr.as_deref().and_then(parse_range);

                            if let Ok(mut guard) = reqs.lock() {
                                guard.push(RecordedReq {
                                    method: method.clone(),
                                    path: path.clone(),
                                    range: parsed_range,
                                });
                            }

                            let Some(route) = routes.get(&path) else {
                                let _ = sock
                                    .write_all(
                                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                                    )
                                    .await;
                                let _ = sock.flush().await;
                                continue;
                            };

                            let total_len = route.body.len() as u64;
                            if method == "HEAD" {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {total_len}\r\n\r\n",
                                    route.content_type
                                );
                                if sock.write_all(hdr.as_bytes()).await.is_err() {
                                    break;
                                }
                                let _ = sock.flush().await;
                                continue;
                            }

                            if let (Some(gate_off), Some(flag)) =
                                (route.gate_from_offset, route.release_flag.as_ref())
                            {
                                let req_start = parsed_range.map(|(s, _)| s).unwrap_or(0);
                                if req_start >= gate_off {
                                    while !flag.load(Ordering::Acquire)
                                        && !stop_conn.load(Ordering::Relaxed)
                                    {
                                        tokio::time::sleep(Duration::from_millis(5)).await;
                                    }
                                }
                            }

                            if let Some((start, end_req)) = parsed_range {
                                if start >= total_len || end_req >= total_len || end_req < start {
                                    let resp = format!(
                                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\n\r\n"
                                    );
                                    let _ = sock.write_all(resp.as_bytes()).await;
                                    let _ = sock.flush().await;
                                    continue;
                                }
                                let slice = &route.body[start as usize..=end_req as usize];
                                let hdr = format!(
                                    "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Range: bytes {start}-{end_req}/{total_len}\r\nContent-Length: {}\r\n\r\n",
                                    route.content_type,
                                    slice.len()
                                );
                                if sock.write_all(hdr.as_bytes()).await.is_err()
                                    || sock.write_all(slice).await.is_err()
                                {
                                    break;
                                }
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {total_len}\r\n\r\n",
                                    route.content_type
                                );
                                if sock.write_all(hdr.as_bytes()).await.is_err()
                                    || sock.write_all(&route.body).await.is_err()
                                {
                                    break;
                                }
                            }
                            let _ = sock.flush().await;
                        }
                    });
                }
            });
            addr
        });

        Self {
            addr,
            requests,
            stop,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn get_requests_for(&self, path: &str) -> Vec<RecordedReq> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == path && r.method == "GET")
            .cloned()
            .collect()
    }
}

impl Drop for MockPhase2Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn parse_range(val: &str) -> Option<(u64, u64)> {
    let spec = val.strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    Some((s.parse().ok()?, e.parse().ok()?))
}

// ---------------------------------------------------------------------------
// Pure-Rust Audio Fixture Builders
// ---------------------------------------------------------------------------

fn build_wav_pcm(sample_rate: u32, channels: u16, bits: u16, num_frames: usize) -> Vec<u8> {
    let bps = (bits / 8) as usize;
    let block_align = (channels as usize) * bps;
    let byte_rate = (sample_rate as usize) * block_align;
    let data_len = num_frames * block_align;

    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(byte_rate as u32).to_le_bytes());
    out.extend_from_slice(&(block_align as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());

    for f in 0..num_frames {
        let t = (f as f64) / (sample_rate as f64);
        let v = (2.0 * PI * 440.0 * t).sin();
        for _ in 0..channels {
            if bits == 16 {
                let s = (v * 20_000.0).round() as i16;
                out.extend_from_slice(&s.to_le_bytes());
            } else if bits == 24 {
                let s = (v * 4_000_000.0).round() as i32;
                let le = s.to_le_bytes();
                out.extend_from_slice(&le[0..3]);
            } else {
                let s = (v * 1_000_000_000.0).round() as i32;
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
    out
}

fn chunk_rms_f64(chunk: &AudioChunk) -> f64 {
    let samples = chunk.to_f64_interleaved();
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / (samples.len() as f64)).sqrt()
}

// --- WebM/Opus fixture with step transition from silence to tone mid-cluster ---

fn encode_ebml_vint_size(val: u64) -> Vec<u8> {
    if val < 0x7F {
        vec![0x80 | (val as u8)]
    } else if val < 0x3FFF {
        (0x4000 | (val as u16)).to_be_bytes().to_vec()
    } else if val < 0x1F_FFFF {
        (0x20_0000 | (val as u32)).to_be_bytes()[1..].to_vec()
    } else if val < 0x0FFF_FFFF {
        (0x1000_0000 | (val as u32)).to_be_bytes().to_vec()
    } else {
        (0x0100_0000_0000_0000u64 | val).to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 8 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&encode_ebml_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint_min(val: u64) -> Vec<u8> {
    if val == 0 {
        return vec![0];
    }
    let bytes = val.to_be_bytes();
    let first_nz = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    bytes[first_nz..].to_vec()
}

fn ebml_elem_u64(id: &[u8], val: u64) -> Vec<u8> {
    ebml_elem(id, &ebml_uint_min(val))
}

fn ebml_elem_u32_fixed4(id: &[u8], val: u32) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

fn ebml_elem_f64(id: &[u8], val: f64) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

fn build_opus_head(pre_skip: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(2);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

/// Builds a 2-cluster (18s) WebM/Opus stream where Cluster 0 (`0..9000 ms`) has silence for
/// packets `0..75` (`0..4500 ms`) and a loud 1000 Hz stereo sine for packets `75..150` (`4500..9000 ms`).
fn build_step_marker_webm_opus() -> Vec<u8> {
    let mut encoder = OpusEncoder::new(48_000, OpusChannels::Stereo, Application::Audio).unwrap();
    let frame_samples = 2880usize; // 60 ms @ 48 kHz
    let silent_pcm = vec![0.0f32; frame_samples * 2];
    let mut tone_pcm = vec![0.0f32; frame_samples * 2];
    for i in 0..frame_samples {
        let t = (i as f64) / 48_000.0;
        let s = (2.0 * PI * 1000.0 * t).sin() as f32 * 0.65;
        tone_pcm[i * 2] = s;
        tone_pcm[i * 2 + 1] = s;
    }

    let mut scratch = vec![0u8; 4096];
    let mut silent_packets = Vec::with_capacity(4);
    for _ in 0..4 {
        let n = encoder.encode_float(&silent_pcm, &mut scratch).unwrap();
        silent_packets.push(scratch[..n].to_vec());
    }
    // Warm up Opus encoder on steady-state 1000 Hz sine before capturing tone packets.
    for _ in 0..4 {
        let _ = encoder.encode_float(&tone_pcm, &mut scratch).unwrap();
    }
    let mut tone_packets = Vec::with_capacity(8);
    for _ in 0..8 {
        let n = encoder.encode_float(&tone_pcm, &mut scratch).unwrap();
        tone_packets.push(scratch[..n].to_vec());
    }

    let frames_per_cluster = 150usize; // 9,000 ms/cluster
    let cluster_count = 2usize; // 18,000 ms total
    let duration_ms = (cluster_count * frames_per_cluster * 60) as f64;

    let mut info_payload = Vec::new();
    info_payload.extend_from_slice(&ebml_elem_u64(&[0x2A, 0xD7, 0xB1], 1_000_000));
    info_payload.extend_from_slice(&ebml_elem_f64(&[0x44, 0x89], duration_ms));
    let info_elem = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_payload);

    let mut audio_payload = Vec::new();
    audio_payload.extend_from_slice(&ebml_elem_f64(&[0xB5], 48_000.0));
    audio_payload.extend_from_slice(&ebml_elem_u64(&[0x9F], 2));
    let audio_elem = ebml_elem(&[0xE1], &audio_payload);

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_elem_u64(&[0xD7], 1));
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x73, 0xC5], 1));
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x83], 2));
    track_entry.extend_from_slice(&ebml_elem(&[0x86], b"A_OPUS"));
    track_entry.extend_from_slice(&ebml_elem(&[0x63, 0xA2], &build_opus_head(312)));
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x56, 0xAA], 6_500_000));
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x56, 0xBB], 80_000_000));
    track_entry.extend_from_slice(&audio_elem);
    let tracks_elem = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

    let build_seek_head = |info_off: u32, tracks_off: u32, cues_off: u32| -> Vec<u8> {
        let mut sh_payload = Vec::new();
        for (target_id, offset) in [
            ([0x15u8, 0x49, 0xA9, 0x66], info_off),
            ([0x16u8, 0x54, 0xAE, 0x6B], tracks_off),
            ([0x1Cu8, 0x53, 0xBB, 0x6B], cues_off),
        ] {
            let mut seek = Vec::new();
            seek.extend_from_slice(&ebml_elem(&[0x53, 0xAB], &target_id));
            seek.extend_from_slice(&ebml_elem_u32_fixed4(&[0x53, 0xAC], offset));
            sh_payload.extend_from_slice(&ebml_elem(&[0x4D, 0xBB], &seek));
        }
        ebml_elem(&[0x11, 0x4D, 0x9B, 0x74], &sh_payload)
    };

    let seek_head_len = build_seek_head(0, 0, 0).len() as u32;
    let info_off = seek_head_len;
    let tracks_off = info_off + (info_elem.len() as u32);
    let clusters_start_off = tracks_off + (tracks_elem.len() as u32);

    let mut clusters_bytes = Vec::new();
    let mut cues_payload = Vec::new();
    for c_idx in 0..cluster_count {
        let cluster_rel_off = clusters_start_off as u64 + clusters_bytes.len() as u64;
        let cluster_ts_ms = (c_idx * frames_per_cluster * 60) as u64;
        let mut cluster_payload = Vec::new();
        cluster_payload.extend_from_slice(&ebml_elem_u64(&[0xE7], cluster_ts_ms));
        for f_idx in 0..frames_per_cluster {
            let is_tone = c_idx > 0 || f_idx >= 75;
            let pkt = if is_tone {
                &tone_packets[f_idx % tone_packets.len()]
            } else {
                &silent_packets[f_idx % silent_packets.len()]
            };
            let rel_ms = (f_idx * 60) as i16;
            let mut block = Vec::with_capacity(4 + pkt.len());
            block.push(0x81);
            block.extend_from_slice(&rel_ms.to_be_bytes());
            block.push(0x80);
            block.extend_from_slice(pkt);
            cluster_payload.extend_from_slice(&ebml_elem(&[0xA3], &block));
        }
        clusters_bytes.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_payload));

        let mut cue_tp = Vec::new();
        cue_tp.extend_from_slice(&ebml_elem_u64(&[0xF7], 1));
        cue_tp.extend_from_slice(&ebml_elem_u64(&[0xF1], cluster_rel_off));
        let mut cue_pt = Vec::new();
        cue_pt.extend_from_slice(&ebml_elem_u64(&[0xB3], cluster_ts_ms));
        cue_pt.extend_from_slice(&ebml_elem(&[0xB7], &cue_tp));
        cues_payload.extend_from_slice(&ebml_elem(&[0xBB], &cue_pt));
    }

    let cues_elem = ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &cues_payload);
    let cues_off = clusters_start_off + (clusters_bytes.len() as u32);
    let seek_head_elem = build_seek_head(info_off, tracks_off, cues_off);

    let mut ebml_hdr_payload = Vec::new();
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0x86], 1));
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0xF7], 1));
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0xF2], 4));
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0xF3], 8));
    ebml_hdr_payload.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"webm"));
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0x87], 2));
    ebml_hdr_payload.extend_from_slice(&ebml_elem_u64(&[0x42, 0x85], 2));
    let ebml_hdr = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_hdr_payload);

    let segment_payload_len = seek_head_elem.len()
        + info_elem.len()
        + tracks_elem.len()
        + clusters_bytes.len()
        + cues_elem.len();
    let mut out = Vec::with_capacity(ebml_hdr.len() + 12 + segment_payload_len);
    out.extend_from_slice(&ebml_hdr);
    out.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
    out.extend_from_slice(&(0x0100_0000_0000_0000u64 | segment_payload_len as u64).to_be_bytes());
    out.extend_from_slice(&seek_head_elem);
    out.extend_from_slice(&info_elem);
    out.extend_from_slice(&tracks_elem);
    out.extend_from_slice(&clusters_bytes);
    out.extend_from_slice(&cues_elem);
    out
}

// --- DASH fMP4 FLAC fixture with cumulative non-zero tfdt and mid-segment step marker ---

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn push_flac_utf8(out: &mut Vec<u8>, v: u64) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x800 {
        out.push(0xC0 | ((v >> 6) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else {
        out.push(0xE0 | ((v >> 12) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    }
}

fn build_flac_streaminfo_48k_16(total_samples: u64) -> [u8; 34] {
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&4096u16.to_be_bytes());
    si[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed: u64 = ((48_000u64) << 44)
        | ((1u64 & 0x7) << 41)
        | ((15u64 & 0x1F) << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si
}

fn build_verbatim_flac_frame_48k_16(frame_idx: u64, amplitude: f64) -> Vec<u8> {
    let block_samples = 4096usize;
    let mut frame = Vec::with_capacity(32 + block_samples * 4);
    frame.push(0xFF);
    frame.push(0xF8);
    frame.push((12u8 << 4) | 10u8); // 4096 samples, 48 kHz
    frame.push((1u8 << 4) | (4u8 << 1)); // stereo, 16-bit
    push_flac_utf8(&mut frame, frame_idx);
    let hdr_crc = flac_crc8(&frame);
    frame.push(hdr_crc);

    let base_sample = (frame_idx as usize) * block_samples;
    for _ch in 0..2 {
        frame.push(0x02); // VERBATIM
        for i in 0..block_samples {
            let t = ((base_sample + i) as f64) / 48_000.0;
            let sample = ((2.0 * PI * 1000.0 * t).sin() * amplitude).round() as i16;
            frame.extend_from_slice(&sample.to_be_bytes());
        }
    }
    let crc16 = flac_crc16(&frame);
    frame.extend_from_slice(&crc16.to_be_bytes());
    frame
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_fullbox(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..4]);
    body.extend_from_slice(payload);
    mp4_box(fourcc, &body)
}

/// Builds a 3-segment FLAC-in-fMP4 DASH fixture (`16 * 4096 = 65,536` frames/segment = `1365.3 ms`)
/// with cumulative non-zero `tfdt` (`0`, `65_536`, `131_072`). Segment 1 has silence in its first
/// 8 frames (`1365..2048 ms`) and a loud 1000 Hz sine in frames 8..16 (`2048..2730 ms`).
fn build_step_marker_dash_fmp4() -> (Vec<u8>, Vec<Vec<u8>>, u64) {
    let sample_rate = 48_000u32;
    let segments_count = 3usize;
    let frames_per_segment = 16usize;
    let total_samples = (segments_count * frames_per_segment * 4096) as u64;
    let si = build_flac_streaminfo_48k_16(total_samples);

    let mut ftyp_p = Vec::new();
    ftyp_p.extend_from_slice(b"iso5");
    ftyp_p.extend_from_slice(&512u32.to_be_bytes());
    ftyp_p.extend_from_slice(b"iso6mp41");
    let ftyp = mp4_box(b"ftyp", &ftyp_p);

    let mut dfla_p = Vec::with_capacity(38);
    dfla_p.push(0x80);
    dfla_p.extend_from_slice(&34u32.to_be_bytes()[1..4]);
    dfla_p.extend_from_slice(&si);
    let dfla = mp4_fullbox(b"dfLa", 0, 0, &dfla_p);

    let mut flac_entry_p = Vec::with_capacity(28 + dfla.len());
    flac_entry_p.extend_from_slice(&[0u8; 6]);
    flac_entry_p.extend_from_slice(&1u16.to_be_bytes());
    flac_entry_p.extend_from_slice(&[0u8; 8]);
    flac_entry_p.extend_from_slice(&2u16.to_be_bytes());
    flac_entry_p.extend_from_slice(&16u16.to_be_bytes());
    flac_entry_p.extend_from_slice(&0u32.to_be_bytes());
    flac_entry_p.extend_from_slice(&(sample_rate << 16).to_be_bytes());
    flac_entry_p.extend_from_slice(&dfla);
    let flac_entry = mp4_box(b"fLaC", &flac_entry_p);

    let mut stsd_p = Vec::new();
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&flac_entry);
    let stsd = mp4_fullbox(b"stsd", 0, 0, &stsd_p);
    let stts = mp4_fullbox(b"stts", 0, 0, &0u32.to_be_bytes());
    let stsc = mp4_fullbox(b"stsc", 0, 0, &0u32.to_be_bytes());
    let stsz = mp4_fullbox(b"stsz", 0, 0, &[0u8; 8]);
    let stco = mp4_fullbox(b"stco", 0, 0, &0u32.to_be_bytes());
    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&stsd);
    stbl_p.extend_from_slice(&stts);
    stbl_p.extend_from_slice(&stsc);
    stbl_p.extend_from_slice(&stsz);
    stbl_p.extend_from_slice(&stco);
    let stbl = mp4_box(b"stbl", &stbl_p);

    let url_box = mp4_fullbox(b"url ", 0, 1, &[]);
    let mut dref_p = Vec::new();
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url_box);
    let dinf = mp4_box(b"dinf", &mp4_fullbox(b"dref", 0, 0, &dref_p));
    let smhd = mp4_fullbox(b"smhd", 0, 0, &[0u8; 4]);
    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&smhd);
    minf_p.extend_from_slice(&dinf);
    minf_p.extend_from_slice(&stbl);
    let minf = mp4_box(b"minf", &minf_p);

    let mut mdhd_p = Vec::new();
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&sample_rate.to_be_bytes());
    mdhd_p.extend_from_slice(&0u32.to_be_bytes());
    mdhd_p.extend_from_slice(&0x55C4_0000u32.to_be_bytes());
    let mdhd = mp4_fullbox(b"mdhd", 0, 0, &mdhd_p);

    let mut hdlr_p = Vec::new();
    hdlr_p.extend_from_slice(&0u32.to_be_bytes());
    hdlr_p.extend_from_slice(b"soun");
    hdlr_p.extend_from_slice(&[0u8; 12]);
    hdlr_p.extend_from_slice(b"SoundHandler\0");
    let hdlr = mp4_fullbox(b"hdlr", 0, 0, &hdlr_p);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd);
    mdia_p.extend_from_slice(&hdlr);
    mdia_p.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_p);

    let mut tkhd_p = Vec::new();
    tkhd_p.extend_from_slice(&[0u8; 8]);
    tkhd_p.extend_from_slice(&1u32.to_be_bytes());
    tkhd_p.extend_from_slice(&[0u8; 4]);
    tkhd_p.extend_from_slice(&0u32.to_be_bytes());
    tkhd_p.extend_from_slice(&[0u8; 8]);
    tkhd_p.extend_from_slice(&0u32.to_be_bytes());
    tkhd_p.extend_from_slice(&0x0100u16.to_be_bytes());
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd_p.extend_from_slice(&v.to_be_bytes());
    }
    tkhd_p.extend_from_slice(&[0u8; 8]);
    let tkhd = mp4_fullbox(b"tkhd", 0, 3, &tkhd_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_p);

    let mut mvhd_p = Vec::new();
    mvhd_p.extend_from_slice(&[0u8; 8]);
    mvhd_p.extend_from_slice(&1000u32.to_be_bytes());
    mvhd_p.extend_from_slice(&0u32.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes());
    mvhd_p.extend_from_slice(&[0u8; 10]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        mvhd_p.extend_from_slice(&v.to_be_bytes());
    }
    mvhd_p.extend_from_slice(&[0u8; 24]);
    mvhd_p.extend_from_slice(&2u32.to_be_bytes());
    let mvhd = mp4_fullbox(b"mvhd", 0, 0, &mvhd_p);

    let mut trex_p = Vec::new();
    trex_p.extend_from_slice(&1u32.to_be_bytes());
    trex_p.extend_from_slice(&1u32.to_be_bytes());
    trex_p.extend_from_slice(&[0u8; 12]);
    let mvex = mp4_box(b"mvex", &mp4_fullbox(b"trex", 0, 0, &trex_p));

    let mut moov_p = Vec::new();
    moov_p.extend_from_slice(&mvhd);
    moov_p.extend_from_slice(&trak);
    moov_p.extend_from_slice(&mvex);
    let moov = mp4_box(b"moov", &moov_p);

    let mut init = Vec::with_capacity(ftyp.len() + moov.len());
    init.extend_from_slice(&ftyp);
    init.extend_from_slice(&moov);

    let mut segments = Vec::with_capacity(segments_count);
    let mut global_frame_idx = 0u64;
    for seg_idx in 0..segments_count {
        let styp = mp4_box(b"styp", b"msdh\x00\x00\x00\x00msdhmsix");
        let base_decode_time = global_frame_idx * 4096;

        let mut seg_frames = Vec::with_capacity(frames_per_segment);
        let mut mdat_payload = Vec::new();
        for local_f in 0..frames_per_segment {
            let amp = if seg_idx == 1 && local_f < 8 {
                0.0
            } else {
                20_000.0
            };
            let f = build_verbatim_flac_frame_48k_16(global_frame_idx, amp);
            global_frame_idx += 1;
            mdat_payload.extend_from_slice(&f);
            seg_frames.push(f.len() as u32);
        }

        let build_moof = |data_offset: i32| -> Vec<u8> {
            let mfhd = mp4_fullbox(b"mfhd", 0, 0, &((seg_idx as u32) + 1).to_be_bytes());
            let tfhd = mp4_fullbox(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
            let tfdt = mp4_fullbox(b"tfdt", 1, 0, &base_decode_time.to_be_bytes());
            let mut trun_p = Vec::new();
            trun_p.extend_from_slice(&(seg_frames.len() as u32).to_be_bytes());
            trun_p.extend_from_slice(&data_offset.to_be_bytes());
            for sz in &seg_frames {
                trun_p.extend_from_slice(&4096u32.to_be_bytes());
                trun_p.extend_from_slice(&sz.to_be_bytes());
            }
            let trun = mp4_fullbox(b"trun", 0, 0x00_0301, &trun_p);
            let mut traf_p = Vec::new();
            traf_p.extend_from_slice(&tfhd);
            traf_p.extend_from_slice(&tfdt);
            traf_p.extend_from_slice(&trun);
            let traf = mp4_box(b"traf", &traf_p);
            let mut moof_p = Vec::new();
            moof_p.extend_from_slice(&mfhd);
            moof_p.extend_from_slice(&traf);
            mp4_box(b"moof", &moof_p)
        };

        let dummy_len = build_moof(0).len();
        let moof = build_moof((dummy_len + 8) as i32);
        let mdat = mp4_box(b"mdat", &mdat_payload);

        let mut seg = Vec::with_capacity(styp.len() + moof.len() + mdat.len());
        seg.extend_from_slice(&styp);
        seg.extend_from_slice(&moof);
        seg.extend_from_slice(&mdat);
        segments.push(seg);
    }

    let duration_ms = (total_samples * 1000) / (sample_rate as u64);
    (init, segments, duration_ms)
}

// ---------------------------------------------------------------------------
// Phase 2 Acceptance Tests
// ---------------------------------------------------------------------------

#[test]
fn test_phase2_watermark_split_low_latency_release_and_background_fill() {
    let _guard = PHASE2_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    // 8s @ 192 kHz 24-bit stereo WAV = 1,152,000 B/s.
    // The 128 KiB initial HTTP Range chunk holds ~113 ms of PCM (< 200 ms watermark!).
    let wav_192k = build_wav_pcm(192_000, 2, 24, 192_000 * 8);
    let total_len = wav_192k.len() as u64;
    let short_wav = build_wav_pcm(48_000, 2, 16, 48_000 * 60 / 1000); // 60 ms (< 200 ms)

    let release_chunk2 = Arc::new(AtomicBool::new(false));
    let mut routes = HashMap::new();
    routes.insert(
        "/hires.wav".to_string(),
        GatedRoute {
            body: wav_192k,
            content_type: "audio/wav",
            gate_from_offset: Some(DEFAULT_INITIAL_CHUNK_SIZE as u64),
            release_flag: Some(Arc::clone(&release_chunk2)),
        },
    );
    routes.insert(
        "/short.wav".to_string(),
        GatedRoute::plain(short_wav, "audio/wav"),
    );
    let srv = MockPhase2Server::start(routes);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "p2-wm-192k", "27"),
        url: srv.url("/hires.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(9_216_000),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: Some(total_len),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let player = AudioPlayer::new_headless();
    player
        .play_source_spec(spec, 1, CancellationToken::new())
        .expect("Hi-res WAV stream should open immediately on 128 KiB initial chunk");

    // Wait for chunk 0 (~113 ms) to be decoded into the ring buffer while chunk 1 is held.
    let wait_buf = Instant::now();
    while player.buffered_ms() < 80 && wait_buf.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let buffered_while_gated = player.buffered_ms();
    assert!(
        (80..STARTUP_WATERMARK_MS).contains(&buffered_while_gated),
        "Expected ~113 ms buffered below 200 ms watermark, got {buffered_while_gated} ms"
    );

    // Output MUST stay gated at 0 rendered frames while buffered_ms < 200 ms!
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        player.nonzero_output_frames(),
        0,
        "Output must remain gated until ring buffer accumulates {STARTUP_WATERMARK_MS} ms"
    );

    // Release subsequent 512 KiB chunks: output must release promptly at ~200 ms!
    let release_t0 = Instant::now();
    release_chunk2.store(true, Ordering::SeqCst);
    while player.nonzero_output_frames() == 0 && release_t0.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        player.nonzero_output_frames() > 0,
        "Audio output must release promptly once 200 ms watermark is met"
    );

    // Background decoding must keep filling the ring buffer well past 200 ms toward the 10-15s target.
    let fill_t0 = Instant::now();
    while player.buffered_ms() < 4_000 && fill_t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        player.buffered_ms() >= 4_000,
        "Background decoder must fill anti-jitter ring buffer well beyond 200 ms (got {} ms)",
        player.buffered_ms()
    );

    // Verify adaptive Range sizing: initial GET <= 128 KiB, subsequent sequential GET == 512 KiB.
    let gets = srv.get_requests_for("/hires.wav");
    assert!(gets.len() >= 2, "Expected at least 2 Range GETs");
    let (s0, e0) = gets[0].range.expect("first GET must have Range");
    assert_eq!(s0, 0);
    assert_eq!((e0 - s0 + 1) as usize, DEFAULT_INITIAL_CHUNK_SIZE);
    let has_512k = gets
        .iter()
        .skip(1)
        .filter_map(|r| r.range)
        .any(|(s, e)| (e - s + 1) as usize == DEFAULT_CHUNK_SIZE);
    assert!(
        has_512k,
        "Subsequent sequential reads must scale up to 512 KiB ({DEFAULT_CHUNK_SIZE} B)"
    );

    // Verify short track (< 200 ms) releases immediately via EOF bypass and finishes cleanly.
    let short_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "p2-short-60ms", "6"),
        url: srv.url("/short.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    player
        .play_source_spec(short_spec, 2, CancellationToken::new())
        .expect("Short 60 ms WAV must open");
    let eof_t0 = Instant::now();
    while player.state_code() != PlaybackLifecycleState::Ended as i32
        && eof_t0.elapsed() < Duration::from_secs(1)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.state_code(), PlaybackLifecycleState::Ended as i32);
    assert!(
        player.nonzero_output_frames() > 0,
        "Short <200ms track must bypass watermark on EOF and render audio"
    );

    player.stop();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase2_micro_crossfade_ramps_dsd_bypass_and_player_transitions() {
    let _guard = PHASE2_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Verify LinearFadeState 10 ms monotonic ramp at 48 kHz (480 frames).
    let expected_frames = ((48_000u64 * MICRO_FADE_MS) / 1000) as usize;
    assert_eq!(expected_frames, 480);

    let mut fade = LinearFadeState::new(48_000, true, true, false);
    assert_eq!(fade.gain(), 0.0);
    let mut prev = 0.0f32;
    for _ in 0..expected_frames {
        let g = fade.step_frame(FadeDirection::Up);
        assert!(g >= prev, "Fade-in must be monotonically non-decreasing");
        prev = g;
    }
    assert!(
        (fade.gain() - 1.0).abs() < 1e-4,
        "Must reach unity gain after {MICRO_FADE_MS} ms"
    );

    // Mid-ramp Pause -> rapid Resume continuity (zero sudden drop to 0.0).
    for _ in 0..(expected_frames / 2) {
        let _ = fade.step_frame(FadeDirection::Down);
    }
    let mid_gain = fade.gain();
    assert!(
        (0.45..=0.55).contains(&mid_gain),
        "Halfway fade-out gain should be ~0.5, got {mid_gain}"
    );
    let resume_next = fade.step_frame(FadeDirection::Up);
    assert!(
        resume_next > mid_gain,
        "Rapid Pause->Resume must ramp smoothly upward from current gain ({mid_gain} -> {resume_next})"
    );

    // 2. Verify apply_fade_ramp_to_wire_bytes on Int16Le, Int24PackedLe, Int24In32MsbLe, Int32Le, Float32Le, Float64Le.
    {
        let mut f16 = LinearFadeState::new(48_000, true, true, false);
        let mut wire = Vec::with_capacity(480 * 4);
        for _ in 0..480 {
            wire.extend_from_slice(&20_000i16.to_le_bytes());
            wire.extend_from_slice(&20_000i16.to_le_bytes());
        }
        apply_fade_ramp_to_wire_bytes(
            &mut wire,
            WireSampleFormat::Int16Le,
            2,
            &mut f16,
            FadeDirection::Up,
        );
        let first_s = i16::from_le_bytes([wire[0], wire[1]]);
        let mid_s = i16::from_le_bytes([wire[240 * 4], wire[240 * 4 + 1]]);
        let last_s = i16::from_le_bytes([wire[479 * 4], wire[479 * 4 + 1]]);
        assert!(first_s < 200 && mid_s > 9_000 && mid_s < 11_000 && last_s >= 19_900);
    }
    {
        let mut f32_state = LinearFadeState::new(48_000, true, true, false);
        let mut wire = Vec::with_capacity(480 * 8);
        for _ in 0..480 {
            wire.extend_from_slice(&1.0f32.to_le_bytes());
            wire.extend_from_slice(&1.0f32.to_le_bytes());
        }
        apply_fade_ramp_to_wire_bytes(
            &mut wire,
            WireSampleFormat::Float32Le,
            2,
            &mut f32_state,
            FadeDirection::Up,
        );
        let last_f = f32::from_le_bytes(wire[479 * 8..479 * 8 + 4].try_into().unwrap());
        assert!((last_f - 1.0).abs() < 1e-4);
        // Ramp back down to exact zero.
        apply_fade_ramp_to_wire_bytes(
            &mut wire,
            WireSampleFormat::Float32Le,
            2,
            &mut f32_state,
            FadeDirection::Down,
        );
        let end_f = f32::from_le_bytes(wire[479 * 8..479 * 8 + 4].try_into().unwrap());
        assert_eq!(end_f, 0.0);
    }

    // 3. Native DSD and DoP MUST be 100% bit-exact untouched by apply_fade_ramp_to_wire_bytes.
    for dsd_fmt in [
        WireSampleFormat::NativeDsd { channels: 2 },
        WireSampleFormat::Dop24In32MsbLe {
            channels: 2,
            is_lsb_first: false,
        },
    ] {
        let mut dsd_fade = LinearFadeState::new(48_000, true, true, false);
        let orig = vec![
            0x00, 0x69, 0xA5, 0x05, 0x00, 0x69, 0x5A, 0xFA, 0x00, 0x69, 0x33, 0x05, 0x00, 0x69,
            0xCC, 0xFA,
        ];
        let mut buf = orig.clone();
        apply_fade_ramp_to_wire_bytes(&mut buf, dsd_fmt, 2, &mut dsd_fade, FadeDirection::Up);
        assert_eq!(
            buf, orig,
            "{dsd_fmt:?} bytes must NEVER be modified by PCM fade ramp"
        );
    }

    // 4. Verify AudioFadeControl lock-free state transitions.
    let fc = AudioFadeControl::new(true, true, false);
    assert_eq!(fc.target(), FadeTarget::Playing);
    // Before audible output, pause/stop fade-out completes immediately (0 ms wait).
    fc.request_pause_fade_out();
    assert!(fc.is_fade_out_done());
    fc.request_play_fade_in();
    fc.mark_audible();
    fc.request_pause_fade_out();
    assert!(!fc.is_fade_out_done());
    fc.mark_fade_out_done();
    assert!(fc.is_fade_out_done());
    // Stop after already-faded-out pause completes immediately.
    fc.request_stop_fade_out();
    assert!(fc.is_fade_out_done());

    // 5. End-to-end headless AudioPlayer Pause -> Resume -> Seek -> Manual Switch lifecycle.
    let wav_a = build_wav_pcm(48_000, 2, 16, 48_000 * 2);
    let wav_b = build_wav_pcm(44_100, 2, 16, 44_100 * 2);
    let mut routes = HashMap::new();
    routes.insert("/a.wav".to_string(), GatedRoute::plain(wav_a, "audio/wav"));
    routes.insert("/b.wav".to_string(), GatedRoute::plain(wav_b, "audio/wav"));
    let srv = MockPhase2Server::start(routes);

    let spec_a = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "p2-fade-a", "6"),
        url: srv.url("/a.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };
    let spec_b = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "p2-fade-b", "6"),
        url: srv.url("/b.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let player = AudioPlayer::new_headless();
    player
        .play_source_spec(spec_a, 1, CancellationToken::new())
        .unwrap();
    let t0 = Instant::now();
    while player.nonzero_output_frames() < 1000 && t0.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(player.nonzero_output_frames() >= 1000);

    // Pause freezes position immediately while callback smoothly fades out.
    player.pause();
    let paused_pos = player.position_ms();
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(player.playback_state(), PlaybackLifecycleState::Paused);
    assert_eq!(player.position_ms(), paused_pos);

    // Resume + Seek + Manual track switch to Track B (different sample rate 44.1 kHz).
    player.resume();
    std::thread::sleep(Duration::from_millis(30));
    player.seek_ms(1_000);
    std::thread::sleep(Duration::from_millis(50));
    assert!(player.position_ms() >= 980);

    player
        .play_source_spec(spec_b, 2, CancellationToken::new())
        .expect("Manual track switch with micro-fade-out must succeed cleanly");
    let t1 = Instant::now();
    while player.nonzero_output_frames() < 1000 && t1.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(player.nonzero_output_frames() >= 1000);
    assert_eq!(player.output_info().source.sample_rate_hz, 44_100);

    player.stop();
    player.shutdown();
}

#[test]
fn test_phase2_seek_while_paused_prefills_watermark_and_resumes_instantly() {
    let _guard = PHASE2_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    let wav_bytes = build_wav_pcm(48_000, 2, 16, 48_000 * 5);
    let mut routes = HashMap::new();
    routes.insert(
        "/pause_seek.wav".to_string(),
        GatedRoute::plain(wav_bytes, "audio/wav"),
    );
    let srv = MockPhase2Server::start(routes);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "p2-pause-seek", "6"),
        url: srv.url("/pause_seek.wav"),
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        content_length: None,
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let player = AudioPlayer::new_headless();
    player
        .play_source_spec(spec, 1, CancellationToken::new())
        .unwrap();
    let t0 = Instant::now();
    while player.nonzero_output_frames() < 500 && t0.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(player.nonzero_output_frames() >= 500);

    // Pause, then seek to 2500 ms while paused.
    player.pause();
    std::thread::sleep(Duration::from_millis(30));
    player.seek_ms(2_500);
    assert_eq!(player.playback_state(), PlaybackLifecycleState::Paused);
    assert_eq!(player.position_ms(), 2_500);

    // Decode thread MUST prefill the 200 ms watermark while STILL paused!
    let prefill_t0 = Instant::now();
    while player.buffered_ms() < STARTUP_WATERMARK_MS
        && prefill_t0.elapsed() < Duration::from_secs(1)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.playback_state(), PlaybackLifecycleState::Paused);
    assert!(
        player.buffered_ms() >= STARTUP_WATERMARK_MS,
        "Expected paused seek to prefill >= {STARTUP_WATERMARK_MS} ms, got {} ms",
        player.buffered_ms()
    );
    assert_eq!(player.position_ms(), 2_500);

    // Resume must immediately consume prefilled post-seek frames and progress past 2500 ms.
    let frames_before = player.nonzero_output_frames();
    player.resume();
    let resume_t0 = Instant::now();
    while player.nonzero_output_frames() <= frames_before
        && resume_t0.elapsed() < Duration::from_millis(200)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        player.nonzero_output_frames() > frames_before,
        "Resume after paused-seek prefill must output audio promptly"
    );
    assert!(player.position_ms() >= 2_500);

    player.stop();
    player.shutdown();
}

#[test]
fn test_phase2_webm_opus_mid_cluster_seek_trims_leading_samples_and_preserves_preskip() {
    let _guard = PHASE2_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    let webm_bytes = build_step_marker_webm_opus();
    let total_len = webm_bytes.len() as u64;
    let mut routes = HashMap::new();
    routes.insert(
        "/step.webm".to_string(),
        GatedRoute::plain(webm_bytes, "audio/webm"),
    );
    let srv = MockPhase2Server::start(routes);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "p2-opus-trim", "251"),
        url: srv.url("/step.webm"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(128_000),
        mime_type: Some("audio/webm; codecs=\"opus\"".to_string()),
        hint_extension: Some("webm".to_string()),
        content_length: Some(total_len),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    };

    let proxy = Arc::new(
        ChunkedStreamProxy::new(
            srv.url("/step.webm"),
            &BTreeMap::new(),
            Some(total_len),
            Some("webm".to_string()),
            Some("audio/webm".to_string()),
        )
        .unwrap(),
    );
    let bridge = BlockingStreamBridge::new(proxy as Arc<dyn ByteStreamSource>).unwrap();
    let mut decoder = SymphoniaDecoder::from_blocking_bridge(bridge, &spec).unwrap();

    // Verify start of Cluster 0 (0 ms) is silent and Opus pre-skip (312 samples) was trimmed.
    let first = decoder.next_chunk().unwrap().expect("first chunk at 0 ms");
    assert!(
        chunk_rms_f64(&first) < 0.01,
        "Start of Cluster 0 must be silence (got RMS={})",
        chunk_rms_f64(&first)
    );
    assert_eq!(
        first.frames(),
        2880 - 312,
        "First Opus packet must strip exact 312-sample pre_skip"
    );

    // Seek to 4,600 ms (mid-way through 9s Cluster 0, 100 ms past the 4,500 ms silence->tone step).
    // Symphonia Matroska Accurate seek discards all leading packets before target_ts and resets
    // Opus decoder state cleanly; first chunks after seek must carry the 1000 Hz tone (not silence).
    let outcome = decoder
        .seek_with_outcome(Duration::from_millis(4_600))
        .unwrap();
    assert!(
        outcome.actual_ms >= 4_560 && outcome.actual_ms <= 4_660,
        "Expected WebM/Opus seek near 4600 ms, got {outcome:?}"
    );
    let after_seek = decoder
        .next_chunk()
        .unwrap()
        .expect("chunk immediately after 4600 ms seek");
    let chunk2 = decoder
        .next_chunk()
        .unwrap()
        .expect("second chunk after 4600 ms seek");
    let rms_after = chunk_rms_f64(&after_seek);
    let rms_chunk2 = chunk_rms_f64(&chunk2);
    assert!(
        rms_after > 0.15 && rms_chunk2 > 0.30,
        "Decoded chunks after 4600 ms mid-cluster seek must carry the 1000 Hz tone (outcome={outcome:?}, rms1={rms_after}, rms2={rms_chunk2}), not pre-target silence!"
    );

    // Seek back to 0 ms and verify Opus pre_skip & decoder flush work cleanly.
    decoder.seek(Duration::from_millis(0)).unwrap();
    let back_to_zero = decoder
        .next_chunk()
        .unwrap()
        .expect("chunk after seek to 0 ms");
    assert!(
        chunk_rms_f64(&back_to_zero) < 0.01,
        "After seeking back to 0 ms, silence must be restored (got RMS={})",
        chunk_rms_f64(&back_to_zero)
    );
    assert_eq!(back_to_zero.frames(), 2880 - 312);
}

#[test]
fn test_phase2_flac_mid_frame_seek_exact_sample_front_trim() {
    // 48 FLAC frames of 4096 samples @ 48 kHz = 4,096 ms total (85.33 ms/frame).
    // Frames 0..24 (0..2048 ms) are silence; frames 24..48 (2048..4096 ms) are loud 1000 Hz sine.
    let frame_count = 48usize;
    let total_samples = (frame_count as u64) * 4096;
    let si = build_flac_streaminfo_48k_16(total_samples);
    let mut frames = Vec::with_capacity(frame_count);
    let mut seek_offsets = Vec::with_capacity(frame_count);
    let mut cursor = 0u64;
    for idx in 0..frame_count {
        seek_offsets.push(((idx as u64) * 4096, cursor));
        let amp = if idx < 24 { 0.0 } else { 20_000.0 };
        let f = build_verbatim_flac_frame_48k_16(idx as u64, amp);
        cursor += f.len() as u64;
        frames.push(f);
    }

    let seektable_len = (frame_count * 18) as u32;
    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");
    flac.push(0x00);
    flac.extend_from_slice(&34u32.to_be_bytes()[1..4]);
    flac.extend_from_slice(&si);
    flac.push(0x83); // last metadata block: SEEKTABLE
    flac.extend_from_slice(&seektable_len.to_be_bytes()[1..4]);
    for (sample_no, off) in seek_offsets {
        flac.extend_from_slice(&sample_no.to_be_bytes());
        flac.extend_from_slice(&off.to_be_bytes());
        flac.extend_from_slice(&4096u16.to_be_bytes());
    }
    for f in frames {
        flac.extend_from_slice(&f);
    }

    let cursor_src = std::io::Cursor::new(flac);
    let mut decoder =
        SymphoniaDecoder::from_media_source(Box::new(cursor_src), Some("flac"), Some("audio/flac"))
            .unwrap();

    // Seek to 2,070 ms (target_ts = 99,360 samples = 22 ms / 1,056 samples into frame 24 at 98,304!).
    let outcome = decoder
        .seek_with_outcome(Duration::from_millis(2_070))
        .unwrap();
    assert_eq!(outcome.required_ts, 99_360);
    assert!(outcome.actual_ts <= outcome.required_ts);
    assert_eq!(outcome.trimmed_frames, 99_360 - outcome.actual_ts);

    let first = decoder.next_chunk().unwrap().expect("trimmed frame 24");
    assert_eq!(
        first.frames(),
        4096 - 1056,
        "Frame 24 (98304..102400) must be front-trimmed by exact 1056 samples to 3040 frames"
    );
    assert!(
        chunk_rms_f64(&first) > 0.30,
        "Trimmed first chunk at 2070 ms must be loud 1000 Hz tone (got RMS={})",
        chunk_rms_f64(&first)
    );
}

#[test]
fn test_phase2_dash_fmp4_nonzero_tfdt_mid_segment_seek_trims_leading_samples() {
    let _guard = PHASE2_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    let (init_mp4, segments, duration_ms) = build_step_marker_dash_fmp4();
    let seg_dur_ticks = 16u64 * 4096; // 65,536 samples @ 48 kHz = 1365.33 ms/seg
    let mpd = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT{:.3}S">
  <Period>
    <AdaptationSet mimeType="audio/mp4" codecs="fLaC">
      <Representation id="flac-hires" bandwidth="1411200">
        <SegmentTemplate timescale="48000" duration="{seg_dur_ticks}" initialization="init.mp4" media="seg-$Number$.m4s" startNumber="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        (duration_ms as f64) / 1000.0
    );

    let mut routes = HashMap::new();
    routes.insert(
        "/dash/manifest.mpd".to_string(),
        GatedRoute::plain(mpd.into_bytes(), "application/dash+xml"),
    );
    routes.insert(
        "/dash/init.mp4".to_string(),
        GatedRoute::plain(init_mp4, "audio/mp4"),
    );
    for (idx, seg) in segments.into_iter().enumerate() {
        routes.insert(
            format!("/dash/seg-{}.m4s", idx + 1),
            GatedRoute::plain(seg, "audio/mp4"),
        );
    }
    let srv = MockPhase2Server::start(routes);

    let rt = streaming_runtime().unwrap();
    let proxy = rt
        .block_on(async {
            let transport = Arc::new(ReqwestStreamTransport::shared().unwrap());
            SegmentedStreamProxy::open_with_transport(
                srv.url("/dash/manifest.mpd"),
                &BTreeMap::new(),
                None,
                Some("audio/mp4".to_string()),
                transport,
                StreamHttpConfig::default(),
                CancellationToken::new(),
            )
            .await
        })
        .expect("DASH fMP4 SegmentedStreamProxy should open");
    let dur_ms = proxy.manifest().duration_ms;

    let spec = StreamSourceSpec::SegmentedManifest {
        key: StreamKey::new("tidal", "p2-dash-tfdt", "HI_RES"),
        manifest_url_or_xml: srv.url("/dash/manifest.mpd"),
        format: ManifestFormat::Dash,
        headers: BTreeMap::new(),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("application/dash+xml".to_string()),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };

    let bridge = BlockingStreamBridge::new(Arc::new(proxy) as Arc<dyn ByteStreamSource>).unwrap();
    let mut decoder =
        SymphoniaDecoder::from_blocking_bridge_with_duration(bridge, &spec, dur_ms).unwrap();

    // Segment 1 starts at 1365 ms (tfdt = 65,536 ticks) with silence for frames 0..8 (1365..2048 ms)
    // and loud 1000 Hz tone for frames 8..16 (2048..2730 ms).
    // Seek to 2,100 ms: must land in Segment 1 and discard ~735 ms (35,280 frames) of leading silence!
    decoder.seek(Duration::from_millis(2_100)).unwrap();

    let first_after_seek = decoder
        .next_chunk()
        .unwrap()
        .expect("first chunk after mid-segment DASH seek");
    let rms = chunk_rms_f64(&first_after_seek);
    assert!(
        rms > 0.25,
        "First chunk after 2100 ms DASH fMP4 seek (non-zero tfdt) must be 1000 Hz tone (RMS={rms}), not leading segment silence!"
    );

    // Verify remaining decoded frames from 2,100 ms to EOF (4,096 ms) match expected sample count closely.
    let mut remaining_frames = first_after_seek.frames() as u64;
    while let Some(c) = decoder.next_chunk().unwrap() {
        remaining_frames += c.frames() as u64;
    }
    let total_samples = 3u64 * 16 * 4096;
    let target_sample = (2_100u64 * 48_000) / 1000;
    let expected_remaining = total_samples - target_sample;
    let diff = remaining_frames.abs_diff(expected_remaining);
    assert!(
        diff <= 96,
        "Remaining decoded frames after 2100 ms DASH seek ({remaining_frames}) should match exact expected ({expected_remaining}) within 2ms (diff={diff})"
    );
}

#[test]
fn test_phase2_rt_verification_tap_lock_free_bit_exact_sha256() {
    let ver = AudioVerificationEngine::new(VerificationConfig {
        source_format: UnifiedAudioFormat::from_audio_format(
            &AudioFormat::pcm(core_types::AudioCodec::Flac, 48_000, 16, 2).unwrap(),
        ),
        output_mode: OutputMode::WasapiExclusive,
        transport: DeviceTransportKind::UsbDac,
        target_rate_hz: 48_000,
        target_channels: 2,
        target_valid_bits: 16,
        target_container_bits: 16,
        buffer_size_frames: 512,
        dsp_active: false,
        software_volume_unity: true,
        resampled: false,
        exclusive_unavailable_reason: None,
    });

    let mut tap = ver.attach_rt_tap(WireSampleFormat::Int16Le, 2, 48_000, 64 * 1024);

    let pushed_chunks = Arc::new(AtomicUsize::new(0));
    for chunk_idx in 0..3 {
        let samples: Vec<i16> = (0..512)
            .map(|i| (((chunk_idx * 512 + i) * 73) % 30_000) as i16 - 15_000)
            .collect();
        let chunk = AudioChunk::PcmI16 {
            samples,
            channels: 2,
            sample_rate: 48_000,
        };
        ver.record_decoder_output(&chunk);
        ver.record_processed_output(&chunk);
        let wire = pack_chunk_to_wire_bytes(&chunk, WireSampleFormat::Int16Le, None);
        tap.push_wire(&wire);
        pushed_chunks.fetch_add(1, Ordering::Relaxed);
    }

    let snap = ver.snapshot("WASAPI Exclusive", "Mock USB DAC");
    assert!(snap.verification.sample_hash_match);
    assert_eq!(
        snap.verification.status,
        core_types::VerificationStatus::BitPerfect
    );
    assert_eq!(
        snap.verification.decoder_sha256,
        snap.verification.backend_input_sha256
    );
    assert_eq!(snap.verification.frames_verified, 3 * 256);

    // Reset (simulating seek) must flush RT tap cleanly and match post-seek chunks bit-for-bit.
    ver.reset_streams();
    let post_chunk = AudioChunk::PcmI16 {
        samples: (0..256).map(|i| (i as i16).wrapping_mul(131)).collect(),
        channels: 2,
        sample_rate: 48_000,
    };
    ver.record_decoder_output(&post_chunk);
    ver.record_processed_output(&post_chunk);
    let post_wire = pack_chunk_to_wire_bytes(&post_chunk, WireSampleFormat::Int16Le, None);
    tap.push_wire(&post_wire);

    let snap2 = ver.snapshot("WASAPI Exclusive", "Mock USB DAC");
    assert!(snap2.verification.sample_hash_match);
    assert_eq!(
        snap2.verification.status,
        core_types::VerificationStatus::BitPerfect
    );
    assert_eq!(
        snap2.verification.decoder_sha256,
        snap2.verification.backend_input_sha256
    );
    assert_eq!(snap2.verification.frames_verified, 128);
    assert_eq!(pushed_chunks.load(Ordering::Relaxed), 3);
}
