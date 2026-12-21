use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use blowfish::Blowfish;
use cbc::Encryptor;
use cipher::{BlockModeEncrypt, KeyIvInit};
use core_audio::pcm::{AudioDecoder, SymphoniaDecoder};
use core_audio::streaming::decrypting_stream::{DEEZER_BLOWFISH_IV, derive_deezer_blowfish_key};
use core_audio::streaming::{
    BlockingStreamBridge, ByteStreamSource, ChunkedStreamProxy, DEEZER_ALIGNED_CHUNK_SIZE,
    DEFAULT_CHUNK_SIZE, DEFAULT_PREFETCH_AHEAD, DecryptingByteStream, SegmentedStreamProxy,
    active_in_flight_downloads, streaming_runtime,
};
use core_audio::{AudioPlayer, PlaybackLifecycleState};
use core_types::{AudioCodec, ManifestFormat, StreamCipher, StreamKey, StreamSourceSpec};
use opus2::{Application, Channels as OpusChannels, Encoder as OpusEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Process-wide test guard so assertions on `active_in_flight_downloads()` and headless player runs
/// are deterministic across tests in this integration suite.
static PHASE1_TEST_GUARD: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Lightweight Tokio Mock Range/DASH HTTP Server with slow/stall & tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    range: Option<(u64, u64)>,
}

#[derive(Clone)]
struct MockRoute {
    body: Vec<u8>,
    content_type: &'static str,
    chunk_delay: Duration,
    stall_forever_on_get: bool,
    reject_head_405: bool,
}

impl MockRoute {
    fn new(body: Vec<u8>, content_type: &'static str) -> Self {
        Self {
            body,
            content_type,
            chunk_delay: Duration::ZERO,
            stall_forever_on_get: false,
            reject_head_405: false,
        }
    }
}

struct MockRangeServer {
    addr: std::net::SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    range_416_count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl MockRangeServer {
    fn start(routes: HashMap<String, MockRoute>) -> Self {
        let rt = streaming_runtime().expect("streaming runtime");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let range_416_count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let routes = Arc::new(routes);
        let reqs_srv = Arc::clone(&requests);
        let r416_srv = Arc::clone(&range_416_count);
        let stop_srv = Arc::clone(&stop);

        let addr = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                loop {
                    if stop_srv.load(Ordering::Relaxed) {
                        break;
                    }
                    let accept_res =
                        tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
                    let Ok(Ok((mut sock, _))) = accept_res else {
                        continue;
                    };
                    let routes = Arc::clone(&routes);
                    let reqs = Arc::clone(&reqs_srv);
                    let r416 = Arc::clone(&r416_srv);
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
                                    Ok(0) | Err(_) => {
                                        break None;
                                    }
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
                            let mut range_hdr: Option<String> = None;
                            for line in req_str.lines().skip(1) {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("range")
                                {
                                    range_hdr = Some(v.trim().to_string());
                                }
                            }
                            let parsed_range = range_hdr.as_deref().and_then(parse_range_header);

                            if let Ok(mut guard) = reqs.lock() {
                                guard.push(RecordedRequest {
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
                                if route.reject_head_405 {
                                    let _ = sock
                                        .write_all(
                                            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n",
                                        )
                                        .await;
                                } else {
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {total_len}\r\n\r\n",
                                        route.content_type
                                    );
                                    let _ = sock.write_all(hdr.as_bytes()).await;
                                }
                                let _ = sock.flush().await;
                                continue;
                            }

                            if route.stall_forever_on_get {
                                // Hold connection open silently until peer cancels/closes or test shuts down.
                                let mut drain = [0u8; 64];
                                while !stop_conn.load(Ordering::Relaxed) {
                                    match tokio::time::timeout(
                                        Duration::from_millis(50),
                                        sock.read(&mut drain),
                                    )
                                    .await
                                    {
                                        Ok(Ok(0)) | Ok(Err(_)) => break,
                                        _ => {}
                                    }
                                }
                                break;
                            }

                            if !route.chunk_delay.is_zero() {
                                tokio::time::sleep(route.chunk_delay).await;
                            }

                            if let Some((start, end_req)) = parsed_range {
                                if start >= total_len || end_req >= total_len || end_req < start {
                                    r416.fetch_add(1, Ordering::SeqCst);
                                    let resp = format!(
                                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\n\r\n"
                                    );
                                    if sock.write_all(resp.as_bytes()).await.is_err() {
                                        break;
                                    }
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
            range_416_count,
            stop,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn requests_for(&self, path: &str) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == path)
            .cloned()
            .collect()
    }
}

impl Drop for MockRangeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn parse_range_header(val: &str) -> Option<(u64, u64)> {
    let spec = val.strip_prefix("bytes=")?;
    let (s, e) = spec.split_once('-')?;
    let start = s.parse::<u64>().ok()?;
    let end = e.parse::<u64>().ok()?;
    Some((start, end))
}

// ---------------------------------------------------------------------------
// Pure-Rust Binary Audio Fixture Generators (WebM/Opus, FLAC, fMP4, Deezer)
// ---------------------------------------------------------------------------

fn encode_ebml_vint_size(val: u64) -> Vec<u8> {
    if val < 0x7F {
        vec![0x80 | (val as u8)]
    } else if val < 0x3FFF {
        let v = 0x4000 | (val as u16);
        v.to_be_bytes().to_vec()
    } else if val < 0x1F_FFFF {
        let v = 0x20_0000 | (val as u32);
        v.to_be_bytes()[1..].to_vec()
    } else if val < 0x0FFF_FFFF {
        let v = 0x1000_0000 | (val as u32);
        v.to_be_bytes().to_vec()
    } else {
        let v = 0x0100_0000_0000_0000u64 | val;
        v.to_be_bytes().to_vec()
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

fn build_opus_head() -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(2); // channels
    head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0); // channel mapping 0
    head
}

/// Builds a seekable >10 minute (`621_000 ms`, `> 1.2 MiB`) WebM/Opus 48 kHz stereo container
/// with `SeekHead`, `Info`, `Tracks`, 69 `Cluster`s, and `Cues`.
fn build_long_webm_opus_bytes() -> Vec<u8> {
    // Encode 32 sequential 60 ms stereo Opus frames (2880 samples/frame @ 48 kHz) with rich
    // harmonic content so each packet spans ~200+ bytes and crosses 2+ 512 KiB chunks cleanly.
    let mut encoder = OpusEncoder::new(48_000, OpusChannels::Stereo, Application::Audio).unwrap();
    let frame_samples = 2880usize; // 60 ms
    let mut opus_packets = Vec::with_capacity(32);
    let mut pcm = vec![0.0f32; frame_samples * 2];
    let mut scratch = vec![0u8; 4096];
    for p_idx in 0..32usize {
        for i in 0..frame_samples {
            let t = ((p_idx * frame_samples + i) as f64) / 48_000.0;
            let l = (2.0 * std::f64::consts::PI * 220.0 * t).sin() * 0.4
                + (2.0 * std::f64::consts::PI * 660.0 * t).sin() * 0.25;
            let r = (2.0 * std::f64::consts::PI * 330.0 * t).sin() * 0.4
                + (2.0 * std::f64::consts::PI * 880.0 * t).sin() * 0.25;
            pcm[i * 2] = l as f32;
            pcm[i * 2 + 1] = r as f32;
        }
        let n = encoder.encode_float(&pcm, &mut scratch).unwrap();
        opus_packets.push(scratch[..n].to_vec());
    }

    let frames_per_cluster = 150usize; // 150 * 60 ms = 9,000 ms/cluster
    let cluster_count = 69usize; // 69 * 9,000 ms = 621,000 ms (> 10 min)
    let duration_ms = (cluster_count * frames_per_cluster * 60) as f64;

    let mut info_payload = Vec::new();
    info_payload.extend_from_slice(&ebml_elem_u64(&[0x2A, 0xD7, 0xB1], 1_000_000)); // TimestampScale = 1ms
    info_payload.extend_from_slice(&ebml_elem_f64(&[0x44, 0x89], duration_ms));
    let info_elem = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_payload);

    let mut audio_payload = Vec::new();
    audio_payload.extend_from_slice(&ebml_elem_f64(&[0xB5], 48_000.0));
    audio_payload.extend_from_slice(&ebml_elem_u64(&[0x9F], 2));
    let audio_elem = ebml_elem(&[0xE1], &audio_payload);

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_elem_u64(&[0xD7], 1)); // TrackNumber
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x73, 0xC5], 1)); // TrackUID
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x83], 2)); // TrackType = Audio
    track_entry.extend_from_slice(&ebml_elem(&[0x86], b"A_OPUS")); // CodecID
    track_entry.extend_from_slice(&ebml_elem(&[0x63, 0xA2], &build_opus_head())); // CodecPrivate
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x56, 0xAA], 6_500_000)); // CodecDelay
    track_entry.extend_from_slice(&ebml_elem_u64(&[0x56, 0xBB], 80_000_000)); // SeekPreRoll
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

    let mut clusters_bytes = Vec::with_capacity(cluster_count * 32 * 1024);
    let mut cues_payload = Vec::new();
    let mut pkt_cursor = 0usize;

    for c_idx in 0..cluster_count {
        let cluster_rel_off = clusters_start_off as u64 + clusters_bytes.len() as u64;
        let cluster_ts_ms = (c_idx * frames_per_cluster * 60) as u64;

        let mut cluster_payload = Vec::with_capacity(32 * 1024);
        cluster_payload.extend_from_slice(&ebml_elem_u64(&[0xE7], cluster_ts_ms));
        for f_idx in 0..frames_per_cluster {
            let pkt = &opus_packets[pkt_cursor % opus_packets.len()];
            pkt_cursor += 1;
            let rel_ms = (f_idx * 60) as i16;
            let mut block = Vec::with_capacity(4 + pkt.len());
            block.push(0x81); // track 1 VINT
            block.extend_from_slice(&rel_ms.to_be_bytes());
            block.push(0x80); // keyframe flag
            block.extend_from_slice(pkt);
            cluster_payload.extend_from_slice(&ebml_elem(&[0xA3], &block));
        }
        clusters_bytes.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_payload));

        let mut cue_tp = Vec::new();
        cue_tp.extend_from_slice(&ebml_elem_u64(&[0xF7], 1)); // CueTrack
        cue_tp.extend_from_slice(&ebml_elem_u64(&[0xF1], cluster_rel_off)); // CueClusterPosition
        let mut cue_pt = Vec::new();
        cue_pt.extend_from_slice(&ebml_elem_u64(&[0xB3], cluster_ts_ms)); // CueTime
        cue_pt.extend_from_slice(&ebml_elem(&[0xB7], &cue_tp));
        cues_payload.extend_from_slice(&ebml_elem(&[0xBB], &cue_pt));
    }

    let cues_elem = ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &cues_payload);
    let cues_off = clusters_start_off + (clusters_bytes.len() as u32);
    let seek_head_elem = build_seek_head(info_off, tracks_off, cues_off);
    assert_eq!(seek_head_elem.len() as u32, seek_head_len);

    // EBML Header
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
    out.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]); // Segment ID
    out.extend_from_slice(&(0x0100_0000_0000_0000u64 | segment_payload_len as u64).to_be_bytes());
    out.extend_from_slice(&seek_head_elem);
    out.extend_from_slice(&info_elem);
    out.extend_from_slice(&tracks_elem);
    out.extend_from_slice(&clusters_bytes);
    out.extend_from_slice(&cues_elem);
    out
}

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

fn build_flac_streaminfo(
    sample_rate: u32,
    channels: u8,
    bits_per_sample: u8,
    total_samples: u64,
) -> [u8; 34] {
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&4096u16.to_be_bytes());
    si[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed: u64 = ((sample_rate as u64) << 44)
        | (((channels as u64 - 1) & 0x7) << 41)
        | (((bits_per_sample as u64 - 1) & 0x1F) << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si
}

fn build_verbatim_flac_frame(
    frame_idx: u64,
    sample_rate: u32,
    bits_per_sample: u8,
    freq_hz: f64,
) -> Vec<u8> {
    let block_samples = 4096usize;
    let sr_code: u8 = match sample_rate {
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        _ => panic!("unsupported test sample rate {sample_rate}"),
    };
    let bps_code: u8 = match bits_per_sample {
        16 => 4,
        24 => 6,
        _ => panic!("unsupported test bits {bits_per_sample}"),
    };
    let mut frame = Vec::with_capacity(32 + block_samples * 2 * (bits_per_sample as usize / 8));
    frame.push(0xFF);
    frame.push(0xF8);
    frame.push((12u8 << 4) | sr_code); // 4096 samples + sr_code
    frame.push((1u8 << 4) | (bps_code << 1)); // stereo independent + bps_code
    push_flac_utf8(&mut frame, frame_idx);
    let hdr_crc = flac_crc8(&frame);
    frame.push(hdr_crc);

    let max_amp = if bits_per_sample == 24 {
        4_000_000.0
    } else {
        16_000.0
    };
    let base_sample = (frame_idx as usize) * block_samples;
    for ch in 0..2 {
        frame.push(0x02); // VERBATIM subframe, 0 wasted bits
        let ch_freq = if ch == 0 { freq_hz } else { freq_hz * 1.25 };
        for i in 0..block_samples {
            let t = ((base_sample + i) as f64) / (sample_rate as f64);
            let sample =
                ((2.0 * std::f64::consts::PI * ch_freq * t).sin() * max_amp).round() as i32;
            if bits_per_sample == 24 {
                let bytes = sample.to_be_bytes();
                frame.extend_from_slice(&bytes[1..4]);
            } else {
                frame.extend_from_slice(&(sample as i16).to_be_bytes());
            }
        }
    }
    let crc16 = flac_crc16(&frame);
    frame.extend_from_slice(&crc16.to_be_bytes());
    frame
}

fn build_seekable_flac_bytes(
    frame_count: usize,
    sample_rate: u32,
    bits_per_sample: u8,
    tail_mod_6144: Option<usize>,
) -> Vec<u8> {
    let total_samples = (frame_count as u64) * 4096;
    let mut frames = Vec::with_capacity(frame_count);
    let mut seek_offsets = Vec::with_capacity(frame_count);
    let mut cursor = 0u64;
    for idx in 0..frame_count {
        seek_offsets.push((idx as u64 * 4096, cursor));
        let frame = build_verbatim_flac_frame(idx as u64, sample_rate, bits_per_sample, 440.0);
        cursor += frame.len() as u64;
        frames.push(frame);
    }

    let si = build_flac_streaminfo(sample_rate, 2, bits_per_sample, total_samples);
    let seektable_len = (frame_count * 18) as u32;

    // Optional PADDING block so exact total length matches `tail_mod_6144` (testing <2048 tail block).
    let raw_frames_len: usize = frames.iter().map(Vec::len).sum();
    let header_len_no_pad = 4 + (4 + 34) + (4 + seektable_len as usize);
    let padding_payload_len = tail_mod_6144.map(|target_rem| {
        let base_total = header_len_no_pad + 4 + raw_frames_len;
        let cur_rem = base_total % 6144;
        (target_rem + 6144 - cur_rem) % 6144
    });

    let mut out = Vec::with_capacity(
        header_len_no_pad + 16 + padding_payload_len.unwrap_or(0) + raw_frames_len,
    );
    out.extend_from_slice(b"fLaC");

    // STREAMINFO (type 0, not last)
    out.push(0x00);
    out.extend_from_slice(&34u32.to_be_bytes()[1..4]);
    out.extend_from_slice(&si);

    // SEEKTABLE (type 3)
    let seek_last = if padding_payload_len.is_some() {
        0x00
    } else {
        0x80
    };
    out.push(seek_last | 0x03);
    out.extend_from_slice(&seektable_len.to_be_bytes()[1..4]);
    for (sample_num, off) in seek_offsets {
        out.extend_from_slice(&sample_num.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        out.extend_from_slice(&4096u16.to_be_bytes());
    }

    if let Some(pad_len) = padding_payload_len {
        out.push(0x80 | 0x01); // last PADDING block
        out.extend_from_slice(&(pad_len as u32).to_be_bytes()[1..4]);
        out.resize(out.len() + pad_len, 0);
    }

    for f in frames {
        out.extend_from_slice(&f);
    }
    out
}

fn deezer_encrypt_buffer(plain: &[u8], track_id: &str) -> Vec<u8> {
    let key = derive_deezer_blowfish_key(track_id);
    let mut out = plain.to_vec();
    for (idx, chunk) in out.chunks_mut(2048).enumerate() {
        if idx % 3 == 0 && chunk.len() == 2048 {
            let mut enc =
                Encryptor::<Blowfish>::new_from_slices(&key, &DEEZER_BLOWFISH_IV).unwrap();
            let blocks: &mut [cipher::Block<Blowfish>] = unsafe {
                std::slice::from_raw_parts_mut(
                    chunk.as_mut_ptr() as *mut cipher::Block<Blowfish>,
                    chunk.len() / 8,
                )
            };
            enc.encrypt_blocks(blocks);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Pure-Rust FLAC-in-fMP4 DASH Generator (init.mp4 + seg-i.m4s + manifest.mpd)
// ---------------------------------------------------------------------------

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

fn build_flac_fmp4_dash_assets(
    sample_rate: u32,
    bits_per_sample: u8,
    segments_count: usize,
    frames_per_segment: usize,
) -> (Vec<u8>, Vec<Vec<u8>>, u64) {
    let total_frames = segments_count * frames_per_segment;
    let total_samples = (total_frames as u64) * 4096;
    let si = build_flac_streaminfo(sample_rate, 2, bits_per_sample, total_samples);

    // ftyp
    let mut ftyp_p = Vec::new();
    ftyp_p.extend_from_slice(b"iso5");
    ftyp_p.extend_from_slice(&512u32.to_be_bytes());
    ftyp_p.extend_from_slice(b"iso6mp41");
    let ftyp = mp4_box(b"ftyp", &ftyp_p);

    // dfLa
    let mut dfla_p = Vec::with_capacity(38);
    dfla_p.push(0x80); // last block, type 0 STREAMINFO
    dfla_p.extend_from_slice(&34u32.to_be_bytes()[1..4]);
    dfla_p.extend_from_slice(&si);
    let dfla = mp4_fullbox(b"dfLa", 0, 0, &dfla_p);

    // fLaC sample entry (28 bytes audio entry + dfLa)
    let mut flac_entry_p = Vec::with_capacity(28 + dfla.len());
    flac_entry_p.extend_from_slice(&[0u8; 6]);
    flac_entry_p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    flac_entry_p.extend_from_slice(&[0u8; 8]); // reserved
    flac_entry_p.extend_from_slice(&2u16.to_be_bytes()); // channelcount
    flac_entry_p.extend_from_slice(&(bits_per_sample as u16).to_be_bytes()); // samplesize
    flac_entry_p.extend_from_slice(&0u32.to_be_bytes()); // pre_defined + reserved
    flac_entry_p.extend_from_slice(&((sample_rate.min(u16::MAX as u32)) << 16).to_be_bytes());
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
    mdhd_p.extend_from_slice(&0u32.to_be_bytes()); // creation
    mdhd_p.extend_from_slice(&0u32.to_be_bytes()); // mod
    mdhd_p.extend_from_slice(&sample_rate.to_be_bytes()); // timescale
    mdhd_p.extend_from_slice(&0u32.to_be_bytes()); // duration (fragmented = 0)
    mdhd_p.extend_from_slice(&0x55C4_0000u32.to_be_bytes()); // und + pre_defined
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
    tkhd_p.extend_from_slice(&[0u8; 8]); // times
    tkhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_id
    tkhd_p.extend_from_slice(&[0u8; 4]); // reserved
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // duration
    tkhd_p.extend_from_slice(&[0u8; 8]); // reserved
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // layer/alt
    tkhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd_p.extend_from_slice(&v.to_be_bytes());
    }
    tkhd_p.extend_from_slice(&[0u8; 8]); // width/height
    let tkhd = mp4_fullbox(b"tkhd", 0, 3, &tkhd_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_p);

    let mut mvhd_p = Vec::new();
    mvhd_p.extend_from_slice(&[0u8; 8]); // times
    mvhd_p.extend_from_slice(&1000u32.to_be_bytes()); // timescale
    mvhd_p.extend_from_slice(&0u32.to_be_bytes()); // duration
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // vol 1.0
    mvhd_p.extend_from_slice(&[0u8; 10]);
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        mvhd_p.extend_from_slice(&v.to_be_bytes());
    }
    mvhd_p.extend_from_slice(&[0u8; 24]);
    mvhd_p.extend_from_slice(&2u32.to_be_bytes()); // next_track_id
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
        for _ in 0..frames_per_segment {
            let f =
                build_verbatim_flac_frame(global_frame_idx, sample_rate, bits_per_sample, 440.0);
            global_frame_idx += 1;
            mdat_payload.extend_from_slice(&f);
            seg_frames.push(f.len() as u32);
        }

        let build_moof = |data_offset: i32| -> Vec<u8> {
            let mfhd = mp4_fullbox(b"mfhd", 0, 0, &((seg_idx as u32) + 1).to_be_bytes());
            let tfhd = mp4_fullbox(b"tfhd", 0, 0x02_0000, &1u32.to_be_bytes());
            let tfdt = mp4_fullbox(b"tfdt", 1, 0, &base_decode_time.to_be_bytes());
            // trun flags: 0x000001 data_offset | 0x000100 sample_duration | 0x000200 sample_size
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

        let dummy_moof_len = build_moof(0).len();
        let moof = build_moof((dummy_moof_len + 8) as i32);
        assert_eq!(moof.len(), dummy_moof_len);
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

fn wait_for_rendered_frames(player: &AudioPlayer, min_frames: u64, timeout: Duration) -> u64 {
    let start = Instant::now();
    while start.elapsed() < timeout {
        let frames = player.nonzero_output_frames();
        if frames >= min_frames {
            return frames;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    player.nonzero_output_frames()
}

// ---------------------------------------------------------------------------
// Acceptance Tests 1-6
// ---------------------------------------------------------------------------

#[test]
fn test_phase1_webm_opus_long_stream_chunked_range_and_seek() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let webm_bytes = build_long_webm_opus_bytes();
    let total_len = webm_bytes.len() as u64;
    assert!(
        total_len > DEFAULT_CHUNK_SIZE as u64 * 2,
        "Long WebM/Opus fixture must span > 2 chunks (got {total_len} bytes)"
    );

    let mut routes = HashMap::new();
    routes.insert(
        "/opus-long.webm".to_string(),
        MockRoute::new(webm_bytes, "audio/webm"),
    );
    let srv = MockRangeServer::start(routes);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("youtube_music", "ytm-long-opus", "opus_high"),
        url: srv.url("/opus-long.webm"),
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

    let player = AudioPlayer::new_headless();
    let cancel = CancellationToken::new();
    player
        .play_source_spec(spec, 1, cancel)
        .expect("WebM/Opus long stream should open and play");

    let info = player.output_info();
    assert_eq!(info.source.codec, "Opus");
    assert_eq!(info.source.sample_rate_hz, 48_000);
    assert_eq!(info.source.channels, 2);
    assert!(
        player.duration_ms() >= 600_000,
        "Expected > 10 min duration, got {} ms",
        player.duration_ms()
    );

    let rendered = wait_for_rendered_frames(&player, 2000, Duration::from_secs(3));
    assert!(
        rendered >= 2000,
        "Expected rendered Opus PCM frames, got {rendered}"
    );
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    // Random seeks across > 5 min and near 10 min
    for target_ms in [315_000u64, 594_000u64, 120_000u64] {
        player.seek_ms(target_ms);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
        let pos = player.position_ms();
        assert!(
            pos >= target_ms.saturating_sub(250),
            "Position {pos} ms should reflect seek near {target_ms} ms"
        );
    }

    let get_reqs: Vec<_> = srv
        .requests_for("/opus-long.webm")
        .into_iter()
        .filter(|r| r.method == "GET")
        .collect();
    assert!(!get_reqs.is_empty());
    for req in &get_reqs {
        let (s, e) = req
            .range
            .expect("ChunkedStreamProxy must issue byte Range requests");
        let chunk_span = (e - s + 1) as usize;
        assert!(chunk_span <= DEFAULT_CHUNK_SIZE);
        assert!(e < total_len);
    }
    assert_eq!(
        srv.range_416_count.load(Ordering::SeqCst),
        0,
        "Clamped last chunk must never trigger HTTP 416"
    );

    player.stop();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase1_qobuz_flac_direct_range_playback_and_seek() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let flac_bytes = build_seekable_flac_bytes(48, 44_100, 24, None);
    let short_flac = build_seekable_flac_bytes(4, 44_100, 16, None);
    let total_len = flac_bytes.len() as u64;
    assert!(total_len > DEFAULT_CHUNK_SIZE as u64);

    let mut routes = HashMap::new();
    routes.insert(
        "/qobuz.flac".to_string(),
        MockRoute::new(flac_bytes, "audio/flac"),
    );
    routes.insert(
        "/qobuz-short.flac".to_string(),
        MockRoute::new(short_flac, "audio/flac"),
    );
    let srv = MockRangeServer::start(routes);

    let spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-hires-1", "27"),
        url: srv.url("/qobuz.flac"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(2_116_800),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
        content_length: None, // Also exercises HEAD/Range length discovery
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
        .expect("Qobuz FLAC direct Range stream should play");

    let info = player.output_info();
    assert_eq!(info.source.codec, "FLAC");
    assert_eq!(info.source.sample_rate_hz, 44_100);
    assert_eq!(info.source.bit_depth, 24);

    let rendered = wait_for_rendered_frames(&player, 2000, Duration::from_secs(3));
    assert!(rendered >= 2000);

    player.seek_ms(2_200);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(player.position_ms() >= 2_000);

    // RerouteOutput must reopen SourceSpec stream cleanly instead of falling back to open_decoder_for_path
    player
        .select_output_device(None, None)
        .expect("RerouteOutput must succeed for SourceSpec HTTP stream");
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(player.position_ms() >= 1_800);

    // Post-EOF SeekMs must reopen SourceSpec stream cleanly instead of assuming LocalFile
    let short_spec = StreamSourceSpec::DirectRange {
        key: StreamKey::new("qobuz", "qb-short-eof", "6"),
        url: srv.url("/qobuz-short.flac"),
        headers: BTreeMap::new(),
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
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
        .expect("Short Qobuz FLAC should start");
    let eof_deadline = Instant::now() + Duration::from_secs(3);
    while player.state_code() != PlaybackLifecycleState::Ended as i32
        && Instant::now() < eof_deadline
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(player.state_code(), PlaybackLifecycleState::Ended as i32);
    player.seek_ms(100);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        player.state_code(),
        PlaybackLifecycleState::Playing as i32,
        "Post-EOF SeekMs must reopen SourceSpec stream into Playing"
    );
    assert_eq!(srv.range_416_count.load(Ordering::SeqCst), 0);

    player.stop();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase1_tidal_hires_dash_mpd_prefetch_drm_reject_and_timeline_seek() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let sample_rate = 96_000u32;
    let segments_count = 6usize;
    let frames_per_seg = 12usize; // 12 * 4096 = 49,152 samples (~512 ms/seg, ~3.07s total)
    let (init_mp4, segs, total_dur_ms) =
        build_flac_fmp4_dash_assets(sample_rate, 24, segments_count, frames_per_seg);

    let seg_dur_samples = (frames_per_seg * 4096) as u64;
    let mpd_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT{:.3}S">
  <Period>
    <AdaptationSet mimeType="audio/mp4" codecs="flac">
      <Representation id="hires" bandwidth="3000000" audioSamplingRate="{sample_rate}">
        <SegmentTemplate initialization="init.mp4" media="seg-$Number$.m4s" timescale="{sample_rate}" duration="{seg_dur_samples}" startNumber="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        total_dur_ms as f64 / 1000.0
    );

    let drm_mpd_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT3.0S">
  <Period>
    <AdaptationSet mimeType="audio/mp4" codecs="flac">
      <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>
      <Representation id="drm" bandwidth="3000000">
        <SegmentTemplate initialization="init.mp4" media="seg-$Number$.m4s" timescale="{sample_rate}" duration="{seg_dur_samples}" startNumber="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#
    );

    let mut routes = HashMap::new();
    routes.insert(
        "/tidal/manifest.mpd".to_string(),
        MockRoute::new(mpd_xml.into_bytes(), "application/dash+xml"),
    );
    routes.insert(
        "/tidal/drm.mpd".to_string(),
        MockRoute::new(drm_mpd_xml.into_bytes(), "application/dash+xml"),
    );
    routes.insert(
        "/tidal/init.mp4".to_string(),
        MockRoute::new(init_mp4, "audio/mp4"),
    );
    for (idx, seg) in segs.into_iter().enumerate() {
        routes.insert(
            format!("/tidal/seg-{}.m4s", idx + 1),
            MockRoute::new(seg, "audio/mp4"),
        );
    }
    let srv = MockRangeServer::start(routes);

    // 1. ContentProtection DRM manifest must be rejected explicitly.
    let drm_spec = StreamSourceSpec::SegmentedManifest {
        key: StreamKey::new("tidal", "tidal-drm", "HI_RES_LOSSLESS"),
        manifest_url_or_xml: srv.url("/tidal/drm.mpd"),
        format: ManifestFormat::Dash,
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("application/dash+xml".to_string()),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };
    let player = AudioPlayer::new_headless();
    let drm_err = player
        .play_source_spec(drm_spec, 1, CancellationToken::new())
        .expect_err("DRM ContentProtection MPD must be rejected");
    assert!(
        drm_err.to_string().to_ascii_lowercase().contains("drm")
            || drm_err
                .to_string()
                .to_ascii_lowercase()
                .contains("contentprotection")
    );

    // 2. Verify SegmentedStreamProxy prefetch window + full decoder continuous playback & seek.
    let mpd_url = srv.url("/tidal/manifest.mpd");
    let rt = streaming_runtime().unwrap();
    let proxy = Arc::new(rt.block_on(async {
        SegmentedStreamProxy::open(&mpd_url, &BTreeMap::new(), None, None)
            .await
            .unwrap()
    }));
    let dur_ms = proxy.manifest().duration_ms;
    let bridge =
        BlockingStreamBridge::new(Arc::clone(&proxy) as Arc<dyn ByteStreamSource>).unwrap();
    let dash_spec = StreamSourceSpec::SegmentedManifest {
        key: StreamKey::new("tidal", "tidal-hires", "HI_RES_LOSSLESS"),
        manifest_url_or_xml: mpd_url.clone(),
        format: ManifestFormat::Dash,
        headers: BTreeMap::new(),
        bitrate_bps: Some(3_000_000),
        mime_type: Some("application/dash+xml".to_string()),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };
    let mut dec = SymphoniaDecoder::from_blocking_bridge_with_duration(bridge, &dash_spec, dur_ms)
        .expect("Tidal HI_RES FLAC-in-fMP4 DASH must decode");
    assert_eq!(dec.format().codec, AudioCodec::Flac);
    assert_eq!(dec.format().sample_rate_hz, 96_000);
    assert_eq!(dec.format().bit_depth, 24);

    // Confirm bounded prefetch right after probe (must prefetch <= DEFAULT_PREFETCH_AHEAD + 1 segments, not seg-6).
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        srv.requests_for("/tidal/seg-6.m4s").is_empty(),
        "Bounded prefetch must not download tail segment 6 at start"
    );
    assert!(
        !srv.requests_for("/tidal/seg-2.m4s").is_empty()
            || !srv.requests_for("/tidal/seg-3.m4s").is_empty(),
        "SegmentedStreamProxy should prefetch ahead (up to {DEFAULT_PREFETCH_AHEAD} segments)"
    );

    // Decode all segments continuously
    let mut seq_frames = 0usize;
    while let Some(chunk) = dec.next_chunk().unwrap() {
        seq_frames += chunk.frames();
    }
    assert_eq!(seq_frames, segments_count * frames_per_seg * 4096);

    // Seek across segment boundary into segment 4 (~1700 ms)
    dec.seek(Duration::from_millis(1700)).unwrap();
    assert!(dec.base_timestamp_ms() >= 1500);
    let mut post_seek_frames = 0usize;
    while let Some(chunk) = dec.next_chunk().unwrap() {
        post_seek_frames += chunk.frames();
    }
    assert!(post_seek_frames > 0 && post_seek_frames < seq_frames);
    drop(dec);
    drop(proxy);

    // 3. Verify live AudioPlayer playback + timeline Seek across DASH segments.
    player
        .play_source_spec(dash_spec, 2, CancellationToken::new())
        .expect("AudioPlayer must play Tidal HI_RES DASH stream");
    let rendered = wait_for_rendered_frames(&player, 4000, Duration::from_secs(3));
    assert!(rendered >= 4000);

    player.seek_ms(1_650);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(player.position_ms() >= 1_500);

    player.stop();
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase1_deezer_bf_cbc_stripe_aligned_ranges_tail_block_and_seek() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let track_id = "deezer-test-998877";
    // Guarantee non-multiple-of-6144 length with a <2048 tail block (e.g. % 6144 == 137)
    let plain_flac = build_seekable_flac_bytes(44, 44_100, 16, Some(137));
    assert_eq!(plain_flac.len() % 6144, 137);
    assert!(plain_flac.len() > DEEZER_ALIGNED_CHUNK_SIZE);

    let enc_flac = deezer_encrypt_buffer(&plain_flac, track_id);
    let total_len = enc_flac.len() as u64;

    let mut routes = HashMap::new();
    routes.insert(
        "/deezer.bin".to_string(),
        MockRoute::new(enc_flac, "application/octet-stream"),
    );
    let srv = MockRangeServer::start(routes);

    let spec = StreamSourceSpec::EncryptedRange {
        key: StreamKey::new("deezer", track_id, "FLAC"),
        url: srv.url("/deezer.bin"),
        headers: BTreeMap::new(),
        cipher: StreamCipher::DeezerBlowfish {
            track_id: track_id.to_string(),
            block_size: 2048,
            stride: 3,
        },
        bitrate_bps: Some(1_411_200),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
        content_length: Some(total_len),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };

    // Play and seek via AudioPlayer, verifying wire alignment and clean <2048 tail decoding.
    let player = AudioPlayer::new_headless();
    player
        .play_source_spec(spec.clone(), 1, CancellationToken::new())
        .expect("Deezer BF_CBC_STRIPE stream should decrypt and play");
    assert_eq!(player.output_info().source.codec, "FLAC");
    assert_eq!(player.output_info().source.sample_rate_hz, 44_100);
    let rendered = wait_for_rendered_frames(&player, 2000, Duration::from_secs(3));
    assert!(rendered >= 2000);

    player.seek_ms(2_100);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);
    assert!(player.position_ms() >= 1_900);

    // Stop player and also decode the entire encrypted stream to EOF to prove
    // the unencrypted <2048 tail block decodes intact with zero decryption corruption.
    player.stop();
    std::thread::sleep(Duration::from_millis(50));

    let proxy = ChunkedStreamProxy::new(
        srv.url("/deezer.bin"),
        &BTreeMap::new(),
        Some(total_len),
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
    )
    .unwrap()
    .with_chunk_size(DEEZER_ALIGNED_CHUNK_SIZE);
    let dec_stream = DecryptingByteStream::new(Arc::new(proxy), track_id).unwrap();
    let bridge =
        BlockingStreamBridge::new(Arc::new(dec_stream) as Arc<dyn ByteStreamSource>).unwrap();
    let mut full_dec = SymphoniaDecoder::from_blocking_bridge(bridge, &spec).unwrap();
    let mut decoded_frames = 0usize;
    while let Some(chunk) = full_dec.next_chunk().unwrap() {
        decoded_frames += chunk.frames();
    }
    assert_eq!(decoded_frames, 44 * 4096);
    drop(full_dec);

    let get_reqs: Vec<_> = srv
        .requests_for("/deezer.bin")
        .into_iter()
        .filter(|r| r.method == "GET")
        .collect();
    assert!(!get_reqs.is_empty());
    for req in &get_reqs {
        let (s, e) = req.range.expect("Deezer must request byte ranges");
        assert_eq!(
            s % 6144,
            0,
            "Deezer wire Range start {s} must be 6144-byte aligned"
        );
        assert!(
            (e + 1) % 6144 == 0 || (e + 1) == total_len,
            "Deezer wire Range end {} must be 6144-byte aligned or EOF {}",
            e + 1,
            total_len
        );
    }
    assert_eq!(srv.range_416_count.load(Ordering::SeqCst), 0);

    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase1_external_backend_rejected_by_native_player_and_decoder() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let ext_spec = StreamSourceSpec::ExternalBackend {
        key: StreamKey::new("spotify", "sp-track-123", "very_high"),
        provider_id: "spotify".to_string(),
        track_uri: "spotify:track:123".to_string(),
        external_web_url: None,
        notice: None,
        preview_url: None,
    };

    let player = AudioPlayer::new_headless();
    let err = player
        .play_source_spec(ext_spec.clone(), 1, CancellationToken::new())
        .expect_err("ExternalBackend must be rejected by play_source_spec");
    assert!(err.to_string().contains("ExternalBackend"));

    let rt = streaming_runtime().unwrap();
    let async_err = rt
        .block_on(AudioPlayer::open_source_spec_async(
            ext_spec,
            CancellationToken::new(),
        ))
        .err()
        .expect("open_source_spec_async must reject ExternalBackend");
    assert!(async_err.to_string().contains("ExternalBackend"));
    assert_eq!(active_in_flight_downloads(), 0);
    player.shutdown();
}

#[test]
fn test_phase1_rapid_20x_cross_platform_skip_and_repeated_seek_stress() {
    let _guard = PHASE1_TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner());

    let webm_bytes = build_long_webm_opus_bytes();
    let qobuz_flac = build_seekable_flac_bytes(44, 44_100, 24, None);
    let dz_track_id = "dz-stress-42";
    let dz_plain = build_seekable_flac_bytes(44, 44_100, 16, Some(99));
    let dz_enc = deezer_encrypt_buffer(&dz_plain, dz_track_id);
    let (init_mp4, segs, dash_dur_ms) = build_flac_fmp4_dash_assets(48_000, 24, 5, 12);
    let seg_samples = 12u64 * 4096;
    let dash_mpd = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT{:.3}S">
  <Period>
    <AdaptationSet mimeType="audio/mp4" codecs="flac">
      <Representation id="hires" bandwidth="2000000" audioSamplingRate="48000">
        <SegmentTemplate initialization="init.mp4" media="seg-$Number$.m4s" timescale="48000" duration="{seg_samples}" startNumber="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        dash_dur_ms as f64 / 1000.0
    );

    let slow_len = qobuz_flac.len() as u64;
    let webm_len = webm_bytes.len() as u64;
    let qobuz_len = qobuz_flac.len() as u64;
    let dz_len = dz_enc.len() as u64;

    let mut routes = HashMap::new();
    let mut stalled = MockRoute::new(qobuz_flac.clone(), "audio/flac");
    stalled.stall_forever_on_get = true;
    routes.insert("/stalled.flac".to_string(), stalled);

    let mut delayed = MockRoute::new(qobuz_flac.clone(), "audio/flac");
    delayed.chunk_delay = Duration::from_millis(120);
    routes.insert("/slow.flac".to_string(), delayed);

    routes.insert(
        "/ytm.webm".to_string(),
        MockRoute::new(webm_bytes, "audio/webm"),
    );
    routes.insert(
        "/qobuz.flac".to_string(),
        MockRoute::new(qobuz_flac, "audio/flac"),
    );
    routes.insert(
        "/deezer.bin".to_string(),
        MockRoute::new(dz_enc, "application/octet-stream"),
    );
    routes.insert(
        "/dash/manifest.mpd".to_string(),
        MockRoute::new(dash_mpd.into_bytes(), "application/dash+xml"),
    );
    routes.insert(
        "/dash/init.mp4".to_string(),
        MockRoute::new(init_mp4, "audio/mp4"),
    );
    for (idx, seg) in segs.into_iter().enumerate() {
        routes.insert(
            format!("/dash/seg-{}.m4s", idx + 1),
            MockRoute::new(seg, "audio/mp4"),
        );
    }
    let srv = MockRangeServer::start(routes);

    let make_spec = |step: usize| -> StreamSourceSpec {
        match step % 5 {
            0 => StreamSourceSpec::DirectRange {
                key: StreamKey::new("qobuz", format!("qb-stall-{step}"), "27"),
                url: srv.url("/stalled.flac"),
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                content_length: Some(slow_len),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
            1 => StreamSourceSpec::DirectRange {
                key: StreamKey::new("youtube_music", format!("ytm-{step}"), "opus"),
                url: srv.url("/ytm.webm"),
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/webm; codecs=\"opus\"".to_string()),
                hint_extension: Some("webm".to_string()),
                content_length: Some(webm_len),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
            2 => StreamSourceSpec::SegmentedManifest {
                key: StreamKey::new("tidal", format!("tidal-{step}"), "HI_RES"),
                manifest_url_or_xml: srv.url("/dash/manifest.mpd"),
                format: ManifestFormat::Dash,
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("application/dash+xml".to_string()),
                expire_at: None,
                loudness: None,
                album_loudness: None,
            },
            3 => StreamSourceSpec::EncryptedRange {
                key: StreamKey::new("deezer", format!("dz-{step}"), "FLAC"),
                url: srv.url("/deezer.bin"),
                headers: BTreeMap::new(),
                cipher: StreamCipher::DeezerBlowfish {
                    track_id: dz_track_id.to_string(),
                    block_size: 2048,
                    stride: 3,
                },
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                content_length: Some(dz_len),
                expire_at: None,
                loudness: None,
                album_loudness: None,
            },
            _ => StreamSourceSpec::DirectRange {
                key: StreamKey::new("qobuz", format!("qb-slow-{step}"), "27"),
                url: srv.url("/slow.flac"),
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                content_length: Some(qobuz_len),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        }
    };

    let final_spec = StreamSourceSpec::SegmentedManifest {
        key: StreamKey::new("tidal", "final-winner-track", "HI_RES_LOSSLESS"),
        manifest_url_or_xml: srv.url("/dash/manifest.mpd"),
        format: ManifestFormat::Dash,
        headers: BTreeMap::new(),
        bitrate_bps: None,
        mime_type: Some("application/dash+xml".to_string()),
        expire_at: None,
        loudness: None,
        album_loudness: None,
    };

    let player = Arc::new(AudioPlayer::new_headless());
    let completed = Arc::new(AtomicUsize::new(0));
    let stale_rejected = Arc::new(AtomicU64::new(0));
    let latest_cancel: Arc<Mutex<Option<CancellationToken>>> = Arc::new(Mutex::new(None));

    // Fire 20 rapid cross-platform switches with concurrent overlapping background tasks.
    let mut handles = Vec::new();
    for i in 1..=20usize {
        let epoch = i as u64 * 10;
        let spec = if i == 20 {
            final_spec.clone()
        } else {
            make_spec(i)
        };
        let cancel = CancellationToken::new();
        {
            let mut guard = latest_cancel.lock().unwrap();
            if let Some(prev) = guard.replace(cancel.clone()) {
                prev.cancel();
            }
        }
        let p = Arc::clone(&player);
        let done_cnt = Arc::clone(&completed);
        let stale_cnt = Arc::clone(&stale_rejected);
        handles.push(std::thread::spawn(move || {
            let res = p.play_source_spec(spec, epoch, cancel.clone());
            if cancel.is_cancelled() || p.current_epoch() != epoch {
                stale_cnt.fetch_add(1, Ordering::Relaxed);
            }
            if res.is_ok() {
                done_cnt.fetch_add(1, Ordering::Relaxed);
            }
        }));
        if i < 20 {
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    // Attempt an out-of-order stale epoch (50 < 200): must be silently ignored.
    let stale_cancel = CancellationToken::new();
    assert!(player.begin_source_epoch(50, stale_cancel).is_none());

    for h in handles {
        h.join()
            .expect("rapid skip thread must not panic or deadlock");
    }

    let winning_spec = player
        .active_source_spec()
        .expect("final track active spec");
    assert_eq!(winning_spec.key().track_id, "final-winner-track");
    assert!(player.current_epoch() >= 200);
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    // Repeated seeks on settled DASH stream under load
    for pos in [400u64, 1500, 900, 2100] {
        player.seek_ms(pos);
        std::thread::sleep(Duration::from_millis(35));
    }
    let settled_frames = wait_for_rendered_frames(&player, 2000, Duration::from_secs(3));
    assert!(settled_frames >= 2000);
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    player.stop();
    let deadline = Instant::now() + Duration::from_secs(2);
    while active_in_flight_downloads() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(
        active_in_flight_downloads(),
        0,
        "All HTTP downloads must settle to 0 after cancel/stop"
    );
    player.shutdown();
}
