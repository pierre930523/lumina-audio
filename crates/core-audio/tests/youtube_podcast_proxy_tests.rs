use std::collections::{BTreeMap, HashMap};
use std::f32::consts::PI;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use core_audio::pcm::decoder::{build_probe_hint, extension_from_mime_type};
use core_audio::pcm::{AudioChunk, AudioDecoder, SymphoniaDecoder};
use core_audio::player::open_decoder_for_source_spec_with_refresh;
use core_audio::streaming::{
    BlockingStreamBridge, ByteStreamSource, ChunkedStreamProxy, DEFAULT_STREAM_USER_AGENT,
    StreamError, StreamRefreshHandler, StreamRefreshOutcome, StreamRefreshRequest,
};
use core_audio::{CoreAudioError, DecoderError};
use core_types::{AudioCodec, StreamKey, StreamSourceSpec};
use opus2::{Application, Channels as OpusChannels, Encoder as OpusEncoder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// EBML / WebM (Matroska) synthetic container builder with real libopus Opus
// ---------------------------------------------------------------------------

fn ebml_vint_size(val: u64) -> Vec<u8> {
    if val < 0x7F {
        vec![(val as u8) | 0x80]
    } else if val < 0x3FFF {
        let v = (val as u16) | 0x4000;
        v.to_be_bytes().to_vec()
    } else if val < 0x1F_FFFF {
        let v = (val as u32) | 0x20_0000;
        vec![
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        ]
    } else {
        let v = (val as u32) | 0x1000_0000;
        v.to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 4 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint(id: &[u8], val: u64) -> Vec<u8> {
    let bytes = if val == 0 {
        vec![0u8]
    } else {
        let be = val.to_be_bytes();
        let first_nz = be.iter().position(|&b| b != 0).unwrap_or(7);
        be[first_nz..].to_vec()
    };
    ebml_elem(id, &bytes)
}

fn ebml_f64(id: &[u8], val: f64) -> Vec<u8> {
    ebml_elem(id, &val.to_be_bytes())
}

fn ebml_str(id: &[u8], s: &str) -> Vec<u8> {
    ebml_elem(id, s.as_bytes())
}

fn make_opus_head(channels: u8, pre_skip: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // RFC 7845 version
    head.push(channels);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family 0
    head
}

/// Builds a real YouTube `itag 251`-style WebM/Opus stream containing `clusters_sec` 1-second
/// clusters of 48 kHz stereo Opus audio (`SeekHead` + `Info` + `Tracks` + `Cues` + `Cluster`s).
fn build_webm_opus_bytes(clusters_sec: usize, first_cue_offset_ms: u64) -> Vec<u8> {
    let mut encoder = OpusEncoder::new(48_000, OpusChannels::Stereo, Application::Audio).unwrap();
    let frame_size = 960usize; // 20 ms at 48 kHz
    let frames_per_cluster = 50usize; // 50 * 20 ms = 1000 ms
    let freqs = [440.0f32, 880.0f32, 1320.0f32, 660.0f32];

    let mut cluster_blobs: Vec<(u64, Vec<u8>)> = Vec::with_capacity(clusters_sec);
    let mut sample_cursor = 0usize;
    for c_idx in 0..clusters_sec {
        let cluster_ts_ms = if c_idx == 0 {
            first_cue_offset_ms
        } else {
            (c_idx as u64) * 1000
        };
        let freq = freqs[c_idx % freqs.len()];
        let mut cluster_body = Vec::new();
        cluster_body.extend_from_slice(&ebml_uint(&[0xE7], cluster_ts_ms)); // Timestamp

        for f_idx in 0..frames_per_cluster {
            let mut pcm = Vec::with_capacity(frame_size * 2);
            for i in 0..frame_size {
                let t = (sample_cursor + i) as f32 / 48_000.0;
                let s = (2.0 * PI * freq * t).sin() * 0.35;
                pcm.push(s);
                pcm.push(s);
            }
            sample_cursor += frame_size;

            let mut encoded = vec![0u8; 4000];
            let len = encoder.encode_float(&pcm, &mut encoded).unwrap();
            encoded.truncate(len);

            let rel_ts = ((f_idx * 20) as i16).to_be_bytes();
            let mut simple_block = Vec::with_capacity(4 + encoded.len());
            simple_block.push(0x81); // track_number = 1 (VINT)
            simple_block.extend_from_slice(&rel_ts);
            simple_block.push(0x80); // keyframe, no lacing
            simple_block.extend_from_slice(&encoded);
            cluster_body.extend_from_slice(&ebml_elem(&[0xA3], &simple_block));
        }
        cluster_blobs.push((
            cluster_ts_ms,
            ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body),
        ));
    }

    // EBML header (doc_type = "webm")
    let mut ebml_body = Vec::new();
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x86], 1));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF7], 1));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF2], 4));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0xF3], 8));
    ebml_body.extend_from_slice(&ebml_str(&[0x42, 0x82], "webm"));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x87], 4));
    ebml_body.extend_from_slice(&ebml_uint(&[0x42, 0x85], 2));
    let ebml_hdr = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &ebml_body);

    // Info
    let total_dur_ms = (clusters_sec as f64) * 1000.0;
    let mut info_body = Vec::new();
    info_body.extend_from_slice(&ebml_uint(&[0x2A, 0xD7, 0xB1], 1_000_000)); // 1 ms
    info_body.extend_from_slice(&ebml_f64(&[0x44, 0x89], total_dur_ms));
    let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info_body);

    // Tracks (A_OPUS + OpusHead + CodecDelay + SeekPreRoll)
    let opus_head = make_opus_head(2, 312);
    let mut audio_body = Vec::new();
    audio_body.extend_from_slice(&ebml_f64(&[0xB5], 48_000.0));
    audio_body.extend_from_slice(&ebml_uint(&[0x9F], 2));
    let audio_elem = ebml_elem(&[0xE1], &audio_body);

    let mut track_entry = Vec::new();
    track_entry.extend_from_slice(&ebml_uint(&[0xD7], 1)); // TrackNumber = 1
    track_entry.extend_from_slice(&ebml_uint(&[0x73, 0xC5], 1001)); // TrackUid
    track_entry.extend_from_slice(&ebml_uint(&[0x83], 2)); // TrackType = Audio
    track_entry.extend_from_slice(&ebml_str(&[0x86], "A_OPUS"));
    track_entry.extend_from_slice(&ebml_elem(&[0x63, 0xA2], &opus_head));
    track_entry.extend_from_slice(&ebml_uint(&[0x56, 0xAA], 6_500_000)); // CodecDelay
    track_entry.extend_from_slice(&ebml_uint(&[0x56, 0xBB], 80_000_000)); // SeekPreRoll
    track_entry.extend_from_slice(&audio_elem);
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track_entry));

    // Fixed-point compute SeekHead + Cues offsets relative to Segment data start.
    let build_cues = |first_cluster_pos: u64| -> Vec<u8> {
        let mut cues_body = Vec::new();
        let mut off = first_cluster_pos;
        for (ts_ms, blob) in &cluster_blobs {
            let mut track_pos = Vec::new();
            track_pos.extend_from_slice(&ebml_uint(&[0xF7], 1)); // CueTrack
            track_pos.extend_from_slice(&ebml_uint(&[0xF1], off)); // CueClusterPosition
            let mut cue_pt = Vec::new();
            cue_pt.extend_from_slice(&ebml_uint(&[0xB3], *ts_ms)); // CueTime
            cue_pt.extend_from_slice(&ebml_elem(&[0xB7], &track_pos));
            cues_body.extend_from_slice(&ebml_elem(&[0xBB], &cue_pt));
            off += blob.len() as u64;
        }
        ebml_elem(&[0x1C, 0x53, 0xBB, 0x6B], &cues_body)
    };

    let build_seek_head = |info_pos: u64, tracks_pos: u64, cues_pos: u64| -> Vec<u8> {
        let make_seek = |id_val: u64, pos: u64| -> Vec<u8> {
            let mut s = Vec::new();
            s.extend_from_slice(&ebml_uint(&[0x53, 0xAB], id_val));
            s.extend_from_slice(&ebml_uint(&[0x53, 0xAC], pos));
            ebml_elem(&[0x4D, 0xBB], &s)
        };
        let mut body = Vec::new();
        body.extend_from_slice(&make_seek(0x1549_A966, info_pos));
        body.extend_from_slice(&make_seek(0x1654_AE6B, tracks_pos));
        body.extend_from_slice(&make_seek(0x1C53_BB6B, cues_pos));
        ebml_elem(&[0x11, 0x4D, 0x9B, 0x74], &body)
    };

    // Converge SeekHead & Cues byte lengths (2 passes is exact).
    let mut seek_head_len = build_seek_head(100, 200, 300).len() as u64;
    let mut cues = build_cues(500);
    let mut seek_head = Vec::new();
    for _ in 0..4 {
        let info_pos = seek_head_len;
        let tracks_pos = info_pos + info.len() as u64;
        let cues_pos = tracks_pos + tracks.len() as u64;
        seek_head = build_seek_head(info_pos, tracks_pos, cues_pos);
        seek_head_len = seek_head.len() as u64;
        let first_cluster_pos = cues_pos + cues.len() as u64;
        cues = build_cues(first_cluster_pos);
    }

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&seek_head);
    seg_body.extend_from_slice(&info);
    seg_body.extend_from_slice(&tracks);
    seg_body.extend_from_slice(&cues);
    for (_, blob) in &cluster_blobs {
        seg_body.extend_from_slice(blob);
    }

    let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body);
    let mut webm = Vec::with_capacity(ebml_hdr.len() + segment.len());
    webm.extend_from_slice(&ebml_hdr);
    webm.extend_from_slice(&segment);
    webm
}

// ---------------------------------------------------------------------------
// ISO BMFF / M4A (AAC-LC) synthetic container builder (YouTube itag 140-like)
// ---------------------------------------------------------------------------

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(4 + payload.len());
    inner.push(version);
    inner.push(((flags >> 16) & 0xFF) as u8);
    inner.push(((flags >> 8) & 0xFF) as u8);
    inner.push((flags & 0xFF) as u8);
    inner.extend_from_slice(payload);
    mp4_box(fourcc, &inner)
}

/// Builds a valid ISO MP4 / M4A container with AAC-LC 44.1 kHz stereo frames (`num_packets` * 1024 samples).
fn build_m4a_aac_bytes(num_packets: usize) -> Vec<u8> {
    let sample_rate: u32 = 44_100;
    let frame_length: u32 = 1024;
    let total_frames: u32 = frame_length * (num_packets as u32);
    // Valid 46-bit AAC-LC stereo CPE frame (common_window=1, max_sfb=0, global_gain=0, END).
    let aac_frame: [u8; 6] = [0x21, 0x00, 0x00, 0x00, 0x00, 0x1C];

    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(b"M4A ");
    ftyp_payload.extend_from_slice(&0u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"M4A ");
    ftyp_payload.extend_from_slice(b"mp42");
    ftyp_payload.extend_from_slice(b"isom");
    let ftyp = mp4_box(b"ftyp", &ftyp_payload);

    // ESDS descriptor for AAC-LC, 44.1 kHz, Stereo (AudioSpecificConfig = [0x12, 0x10])
    let esds_payload: Vec<u8> = vec![
        0x03, 0x19, // ES_DescrTag, len=25
        0x00, 0x01, // ES_ID = 1
        0x00, // flags
        0x04, 0x11, // DecoderConfigDescrTag, len=17
        0x40, // objectTypeIndication = Audio ISO/IEC 14496-3 (MPEG-4 Audio)
        0x15, // streamType = audio (5 << 2 | 1)
        0x00, 0x00, 0x00, // bufferSizeDB
        0x00, 0x01, 0xF4, 0x00, // maxBitrate (128000)
        0x00, 0x01, 0xF4, 0x00, // avgBitrate (128000)
        0x05, 0x02, // DecSpecificInfoTag, len=2
        0x12, 0x10, // AudioSpecificConfig: AAC-LC (2), 44100 Hz (4), 2ch (2)
        0x06, 0x01, 0x02, // SLConfigDescrTag
    ];
    let esds = mp4_full_box(b"esds", 0, 0, &esds_payload);

    let mut mp4a_payload = Vec::new();
    mp4a_payload.extend_from_slice(&[0u8; 6]); // reserved
    mp4a_payload.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    mp4a_payload.extend_from_slice(&[0u8; 8]); // version/revision/vendor
    mp4a_payload.extend_from_slice(&2u16.to_be_bytes()); // channels = 2
    mp4a_payload.extend_from_slice(&16u16.to_be_bytes()); // sample_size = 16
    mp4a_payload.extend_from_slice(&0u32.to_be_bytes()); // compression_id + packet_size
    mp4a_payload.extend_from_slice(&(sample_rate << 16).to_be_bytes()); // 16.16 fixed point
    mp4a_payload.extend_from_slice(&esds);
    let mp4a = mp4_box(b"mp4a", &mp4a_payload);

    let mut stsd_payload = Vec::new();
    stsd_payload.extend_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&mp4a);
    let stsd = mp4_full_box(b"stsd", 0, 0, &stsd_payload);

    let mut stts_payload = Vec::new();
    stts_payload.extend_from_slice(&1u32.to_be_bytes());
    stts_payload.extend_from_slice(&(num_packets as u32).to_be_bytes());
    stts_payload.extend_from_slice(&frame_length.to_be_bytes());
    let stts = mp4_full_box(b"stts", 0, 0, &stts_payload);

    let mut stsc_payload = Vec::new();
    stsc_payload.extend_from_slice(&1u32.to_be_bytes());
    stsc_payload.extend_from_slice(&1u32.to_be_bytes());
    stsc_payload.extend_from_slice(&(num_packets as u32).to_be_bytes());
    stsc_payload.extend_from_slice(&1u32.to_be_bytes());
    let stsc = mp4_full_box(b"stsc", 0, 0, &stsc_payload);

    let mut stsz_payload = Vec::new();
    stsz_payload.extend_from_slice(&(aac_frame.len() as u32).to_be_bytes());
    stsz_payload.extend_from_slice(&(num_packets as u32).to_be_bytes());
    let stsz = mp4_full_box(b"stsz", 0, 0, &stsz_payload);

    let make_moov = |chunk_offset: u32| -> Vec<u8> {
        let mut stco_payload = Vec::new();
        stco_payload.extend_from_slice(&1u32.to_be_bytes());
        stco_payload.extend_from_slice(&chunk_offset.to_be_bytes());
        let stco = mp4_full_box(b"stco", 0, 0, &stco_payload);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&stsd);
        stbl_payload.extend_from_slice(&stts);
        stbl_payload.extend_from_slice(&stsc);
        stbl_payload.extend_from_slice(&stsz);
        stbl_payload.extend_from_slice(&stco);
        let stbl = mp4_box(b"stbl", &stbl_payload);

        let smhd = mp4_full_box(b"smhd", 0, 0, &[0u8; 4]);
        let url_box = mp4_full_box(b"url ", 0, 1, &[]);
        let mut dref_payload = Vec::new();
        dref_payload.extend_from_slice(&1u32.to_be_bytes());
        dref_payload.extend_from_slice(&url_box);
        let dinf = mp4_box(b"dinf", &mp4_full_box(b"dref", 0, 0, &dref_payload));

        let mut minf_payload = Vec::new();
        minf_payload.extend_from_slice(&smhd);
        minf_payload.extend_from_slice(&dinf);
        minf_payload.extend_from_slice(&stbl);
        let minf = mp4_box(b"minf", &minf_payload);

        let mut mdhd_payload = Vec::new();
        mdhd_payload.extend_from_slice(&0u32.to_be_bytes());
        mdhd_payload.extend_from_slice(&0u32.to_be_bytes());
        mdhd_payload.extend_from_slice(&sample_rate.to_be_bytes());
        mdhd_payload.extend_from_slice(&total_frames.to_be_bytes());
        mdhd_payload.extend_from_slice(&0x55C4u16.to_be_bytes());
        mdhd_payload.extend_from_slice(&0u16.to_be_bytes());
        let mdhd = mp4_full_box(b"mdhd", 0, 0, &mdhd_payload);

        let mut hdlr_payload = Vec::new();
        hdlr_payload.extend_from_slice(&0u32.to_be_bytes());
        hdlr_payload.extend_from_slice(b"soun");
        hdlr_payload.extend_from_slice(&[0u8; 12]);
        hdlr_payload.extend_from_slice(b"SoundHandler\0");
        let hdlr = mp4_full_box(b"hdlr", 0, 0, &hdlr_payload);

        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&mdhd);
        mdia_payload.extend_from_slice(&hdlr);
        mdia_payload.extend_from_slice(&minf);
        let mdia = mp4_box(b"mdia", &mdia_payload);

        let mut tkhd_payload = Vec::new();
        tkhd_payload.extend_from_slice(&0u32.to_be_bytes());
        tkhd_payload.extend_from_slice(&0u32.to_be_bytes());
        tkhd_payload.extend_from_slice(&1u32.to_be_bytes());
        tkhd_payload.extend_from_slice(&0u32.to_be_bytes());
        tkhd_payload.extend_from_slice(&total_frames.to_be_bytes());
        tkhd_payload.extend_from_slice(&[0u8; 8]);
        tkhd_payload.extend_from_slice(&0u16.to_be_bytes());
        tkhd_payload.extend_from_slice(&0u16.to_be_bytes());
        tkhd_payload.extend_from_slice(&0x0100u16.to_be_bytes());
        tkhd_payload.extend_from_slice(&0u16.to_be_bytes());
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            tkhd_payload.extend_from_slice(&v.to_be_bytes());
        }
        tkhd_payload.extend_from_slice(&0u32.to_be_bytes());
        tkhd_payload.extend_from_slice(&0u32.to_be_bytes());
        let tkhd = mp4_full_box(b"tkhd", 0, 3, &tkhd_payload);

        let mut trak_payload = Vec::new();
        trak_payload.extend_from_slice(&tkhd);
        trak_payload.extend_from_slice(&mdia);
        let trak = mp4_box(b"trak", &trak_payload);

        let mut mvhd_payload = Vec::new();
        mvhd_payload.extend_from_slice(&0u32.to_be_bytes());
        mvhd_payload.extend_from_slice(&0u32.to_be_bytes());
        mvhd_payload.extend_from_slice(&sample_rate.to_be_bytes());
        mvhd_payload.extend_from_slice(&total_frames.to_be_bytes());
        mvhd_payload.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd_payload.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd_payload.extend_from_slice(&[0u8; 10]);
        for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            mvhd_payload.extend_from_slice(&v.to_be_bytes());
        }
        mvhd_payload.extend_from_slice(&[0u8; 24]);
        mvhd_payload.extend_from_slice(&2u32.to_be_bytes());
        let mvhd = mp4_full_box(b"mvhd", 0, 0, &mvhd_payload);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        mp4_box(b"moov", &moov_payload)
    };

    let moov_probe = make_moov(0);
    let mdat_data_offset = (ftyp.len() + moov_probe.len() + 8) as u32;
    let moov = make_moov(mdat_data_offset);

    let mut mdat_payload = Vec::with_capacity(aac_frame.len() * num_packets);
    for _ in 0..num_packets {
        mdat_payload.extend_from_slice(&aac_frame);
    }
    let mdat = mp4_box(b"mdat", &mdat_payload);

    let mut out = Vec::with_capacity(ftyp.len() + moov.len() + mdat.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&moov);
    out.extend_from_slice(&mdat);
    out
}

// ---------------------------------------------------------------------------
// Minimal HTTP Range + Redirect test server helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

fn parse_raw_http_request(raw: &str) -> RecordedHttpRequest {
    let mut lines = raw.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    RecordedHttpRequest {
        method,
        path,
        headers,
    }
}

fn serve_range_bytes(
    method: &str,
    headers: &HashMap<String, String>,
    payload: &[u8],
    content_type: &str,
) -> Vec<u8> {
    let total = payload.len();
    if method == "HEAD" {
        return format!(
            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {content_type}\r\nContent-Length: {total}\r\n\r\n"
        )
        .into_bytes();
    }
    if let Some(range) = headers.get("range")
        && let Some(spec) = range.strip_prefix("bytes=")
        && let Some((s_str, e_str)) = spec.split_once('-')
    {
        let start = s_str
            .parse::<usize>()
            .unwrap_or(0)
            .min(total.saturating_sub(1));
        let end = if e_str.is_empty() {
            total.saturating_sub(1)
        } else {
            e_str
                .parse::<usize>()
                .unwrap_or(total.saturating_sub(1))
                .min(total.saturating_sub(1))
        };
        let slice = &payload[start..=end];
        let mut resp = format!(
            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Type: {content_type}\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\n\r\n",
            slice.len()
        )
        .into_bytes();
        resp.extend_from_slice(slice);
        return resp;
    }
    let mut resp = format!(
        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Type: {content_type}\r\nContent-Length: {total}\r\n\r\n"
    )
    .into_bytes();
    resp.extend_from_slice(payload);
    resp
}

async fn spawn_http_server<F>(
    handler: F,
) -> (
    std::net::SocketAddr,
    Arc<Mutex<Vec<RecordedHttpRequest>>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(&RecordedHttpRequest) -> Vec<u8> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let recorded_conn = Arc::clone(&recorded_srv);
            let handler_conn = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut req_buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 1024];
                loop {
                    req_buf.clear();
                    let header_end = loop {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                        match socket.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req_buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let raw = String::from_utf8_lossy(&req_buf[..header_end]).into_owned();
                    let parsed = parse_raw_http_request(&raw);
                    recorded_conn.lock().unwrap().push(parsed.clone());
                    let resp = handler_conn(&parsed);
                    if socket.write_all(&resp).await.is_err() || socket.flush().await.is_err() {
                        return;
                    }
                }
            });
        }
    });

    (addr, recorded, handle)
}

struct ScriptedRefreshHandler<F> {
    calls: Arc<Mutex<Vec<StreamRefreshRequest>>>,
    func: F,
}

impl<F> ScriptedRefreshHandler<F>
where
    F: Fn(StreamRefreshRequest) -> Result<StreamRefreshOutcome, StreamError>
        + Send
        + Sync
        + 'static,
{
    fn new(func: F) -> (Arc<Self>, Arc<Mutex<Vec<StreamRefreshRequest>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        (
            Arc::new(Self {
                calls: Arc::clone(&calls),
                func,
            }),
            calls,
        )
    }
}

#[async_trait]
impl<F> StreamRefreshHandler for ScriptedRefreshHandler<F>
where
    F: Fn(StreamRefreshRequest) -> Result<StreamRefreshOutcome, StreamError>
        + Send
        + Sync
        + 'static,
{
    async fn refresh_after_403(
        &self,
        req: StreamRefreshRequest,
        cancel: &CancellationToken,
    ) -> Result<StreamRefreshOutcome, StreamError> {
        if cancel.is_cancelled() {
            return Err(StreamError::Cancelled);
        }
        self.calls.lock().unwrap().push(req.clone());
        (self.func)(req)
    }
}

#[allow(clippy::too_many_arguments)]
fn direct_spec(
    provider_id: &str,
    track_id: &str,
    quality_key: &str,
    url: String,
    headers: BTreeMap<String, String>,
    content_length: Option<u64>,
    mime_type: Option<&str>,
    hint_extension: Option<&str>,
) -> StreamSourceSpec {
    StreamSourceSpec::DirectRange {
        key: StreamKey::new(provider_id, track_id, quality_key),
        url,
        headers,
        content_length,
        bitrate_bps: Some(160_000),
        mime_type: mime_type.map(str::to_string),
        hint_extension: hint_extension.map(str::to_string),
        expire_at: None,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    }
}

// ---------------------------------------------------------------------------
// (d) Hint populated from StreamSourceSpec.mime_type (mime + derived extension)
// ---------------------------------------------------------------------------

#[test]
fn test_hint_populated_from_mime_type_and_extension() {
    let cases = [
        ("audio/mp4; codecs=\"mp4a.40.2\"", "audio/mp4", "m4a"),
        ("audio/x-m4a", "audio/x-m4a", "m4a"),
        ("audio/webm; codecs=\"opus\"", "audio/webm", "webm"),
        ("audio/mpeg", "audio/mpeg", "mp3"),
        ("audio/ogg; codecs=\"opus\"", "audio/ogg", "ogg"),
        ("audio/flac", "audio/flac", "flac"),
        ("audio/aac", "audio/aac", "aac"),
        ("audio/wav", "audio/wav", "wav"),
    ];

    for (raw_mime, expected_base_mime, expected_ext) in cases {
        assert_eq!(
            extension_from_mime_type(raw_mime),
            Some(expected_ext),
            "extension_from_mime_type({raw_mime})"
        );
        let hint = build_probe_hint(None, Some(raw_mime));
        let dbg = format!("{hint:?}");
        assert!(
            dbg.contains(&format!("extension: Some(\"{expected_ext}\")")),
            "Hint missing derived extension '{expected_ext}' for '{raw_mime}': {dbg}"
        );
        assert!(
            dbg.contains(&format!("mime_type: Some(\"{expected_base_mime}\")")),
            "Hint missing normalized mime '{expected_base_mime}' for '{raw_mime}': {dbg}"
        );
    }

    // Explicit extension is preserved while MIME parameters are still normalized.
    let explicit = build_probe_hint(Some(".MKV"), Some("audio/webm; codecs=\"opus\""));
    let dbg = format!("{explicit:?}");
    assert!(dbg.contains("extension: Some(\"mkv\")"), "got {dbg}");
    assert!(dbg.contains("mime_type: Some(\"audio/webm\")"), "got {dbg}");
}

// ---------------------------------------------------------------------------
// (e) Opus/WebM (itag 251) and M4A/AAC (itag 140) decoding & seeking
// ---------------------------------------------------------------------------

#[test]
fn test_webm_opus_and_m4a_aac_decode_and_seek() {
    // 1. WebM/Opus (itag 251-like) with 3 clusters (3.0s) and mime_type only (no hint_extension)
    let webm = build_webm_opus_bytes(3, 0);
    let mut dec = SymphoniaDecoder::try_new(
        std::io::Cursor::new(webm),
        None,
        Some("audio/webm; codecs=\"opus\""),
    )
    .expect("WebM/Opus must probe & open via MkvReader + OpusSymphoniaDecoder");
    assert_eq!(dec.format().codec, AudioCodec::Opus);
    assert_eq!(dec.format().sample_rate_hz, 48_000);
    assert_eq!(dec.format().channels, 2);
    assert!(
        dec.duration()
            .is_some_and(|d| d >= Duration::from_millis(2900)),
        "Expected ~3s WebM duration, got {:?}",
        dec.duration()
    );

    // Decode first few chunks and verify real audible PCM energy
    let mut initial_frames = 0usize;
    let mut energy_sum = 0.0f64;
    let mut sample_count = 0usize;
    for _ in 0..10 {
        let chunk = dec.next_chunk().unwrap().expect("expected opus chunk");
        assert_eq!(chunk.sample_rate(), 48_000);
        assert_eq!(chunk.channels(), 2);
        initial_frames += chunk.frames();
        if let AudioChunk::PcmF32 { samples, .. } = chunk {
            for &s in &samples {
                energy_sum += (s as f64) * (s as f64);
                sample_count += 1;
            }
        }
    }
    assert!(initial_frames > 4000);
    let rms = (energy_sum / (sample_count.max(1) as f64)).sqrt();
    assert!(rms > 0.05, "Expected audible Opus RMS > 0.05, got {rms}");

    // Forward seek to 2.1s, then backward seek to 1.05s, then seek back to 0.0s
    let fwd = dec.seek_with_outcome(Duration::from_millis(2100)).unwrap();
    assert!(
        fwd.actual_ms >= 2000 && fwd.actual_ms <= 2200,
        "fwd={fwd:?}"
    );
    assert!(dec.next_chunk().unwrap().is_some());

    let bwd = dec.seek_with_outcome(Duration::from_millis(1050)).unwrap();
    assert!(
        bwd.actual_ms >= 1000 && bwd.actual_ms <= 1150,
        "bwd={bwd:?}"
    );
    assert!(dec.next_chunk().unwrap().is_some());

    let zero = dec.seek_with_outcome(Duration::ZERO).unwrap();
    assert_eq!(zero.actual_ms, 0);
    assert!(dec.next_chunk().unwrap().is_some());

    // 1b. WebM/Opus with non-zero first CueTime (7ms CodecDelay) -> seek(0) must still succeed!
    let webm_offset_cue = build_webm_opus_bytes(2, 7);
    let mut dec_cue = SymphoniaDecoder::try_new(
        std::io::Cursor::new(webm_offset_cue),
        None,
        Some("audio/webm; codecs=\"opus\""),
    )
    .expect("WebM/Opus with first CueTime=7ms must open");
    dec_cue.seek(Duration::from_millis(1100)).unwrap();
    assert!(dec_cue.next_chunk().unwrap().is_some());
    dec_cue
        .seek(Duration::ZERO)
        .expect("seek(0) on WebM with CueTime=7ms must recover cleanly");
    assert!(dec_cue.next_chunk().unwrap().is_some());

    // 2. M4A/AAC-LC (itag 140-like) with 90 packets (~2.09s at 44.1 kHz) and mime_type only
    let m4a = build_m4a_aac_bytes(90);
    let mut dec_aac = SymphoniaDecoder::try_new(
        std::io::Cursor::new(m4a),
        None,
        Some("audio/mp4; codecs=\"mp4a.40.2\""),
    )
    .expect("M4A/AAC-LC must probe & open via IsoMp4Reader + AacDecoder");
    assert_eq!(dec_aac.format().codec, AudioCodec::Aac);
    assert_eq!(dec_aac.format().sample_rate_hz, 44_100);
    assert_eq!(dec_aac.format().channels, 2);

    let first_aac = dec_aac.next_chunk().unwrap().expect("expected AAC chunk");
    assert_eq!(first_aac.sample_rate(), 44_100);
    assert_eq!(first_aac.channels(), 2);
    assert_eq!(first_aac.frames(), 1024);

    // Forward seek to 1.0s, backward seek to 0.25s, decode cleanly
    let aac_fwd = dec_aac
        .seek_with_outcome(Duration::from_millis(1000))
        .unwrap();
    assert!(
        aac_fwd.actual_ms >= 950 && aac_fwd.actual_ms <= 1050,
        "aac_fwd={aac_fwd:?}"
    );
    assert!(dec_aac.next_chunk().unwrap().is_some());

    let aac_bwd = dec_aac
        .seek_with_outcome(Duration::from_millis(250))
        .unwrap();
    assert!(
        aac_bwd.actual_ms >= 200 && aac_bwd.actual_ms <= 300,
        "aac_bwd={aac_bwd:?}"
    );
    assert!(dec_aac.next_chunk().unwrap().is_some());
}

// ---------------------------------------------------------------------------
// (a) http_headers passthrough on initial & range requests + redirects + default UA
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_chunked_proxy_headers_passthrough_default_ua_and_cross_origin_redirect() {
    // Payload > 128 KiB so initial chunk 0 and chunk 1 trigger distinct Range requests.
    let payload: Arc<Vec<u8>> =
        Arc::new((0..200_000).map(|i| ((i * 19 + 3) & 0xFF) as u8).collect());

    // Origin B: final CDN server hosting the audio bytes
    let payload_b = Arc::clone(&payload);
    let (addr_b, log_b, handle_b) = spawn_http_server(move |req| {
        serve_range_bytes(&req.method, &req.headers, &payload_b, "audio/mpeg")
    })
    .await;

    // Origin A: redirector (both cross-origin -> Origin B and same-origin -> Origin A)
    let payload_a = Arc::clone(&payload);
    let (addr_a, log_a, handle_a) = spawn_http_server(move |req| match req.path.as_str() {
        "/cross-origin-rss" => format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{addr_b}/cdn/episode.mp3\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes(),
        "/same-origin-yt" => "HTTP/1.1 302 Found\r\nLocation: /same-origin-final\r\nContent-Length: 0\r\n\r\n"
            .as_bytes()
            .to_vec(),
        "/same-origin-final" => {
            serve_range_bytes(&req.method, &req.headers, &payload_a, "audio/webm")
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    })
    .await;

    // 1. Same-origin redirect: ALL custom headers (User-Agent, Origin, Referer, Authorization, Cookie)
    //    are preserved on initial request, across redirect, and on subsequent Range requests.
    let mut yt_headers = BTreeMap::new();
    yt_headers.insert("User-Agent".to_string(), "LuminaYTM/2.0".to_string());
    yt_headers.insert(
        "Origin".to_string(),
        "https://music.youtube.com".to_string(),
    );
    yt_headers.insert(
        "Referer".to_string(),
        "https://music.youtube.com/".to_string(),
    );
    yt_headers.insert("Authorization".to_string(), "Bearer tok-same".to_string());
    yt_headers.insert("Cookie".to_string(), "SAPISID=secret".to_string());

    let proxy_same = ChunkedStreamProxy::new(
        format!("http://{addr_a}/same-origin-yt"),
        &yt_headers,
        Some(payload.len() as u64),
        Some("webm".to_string()),
        Some("audio/webm".to_string()),
    )
    .unwrap()
    .with_initial_chunk_size(64 * 1024)
    .with_chunk_size(64 * 1024);

    let mut buf0 = [0u8; 64];
    assert_eq!(proxy_same.read_at(0, &mut buf0).await.unwrap(), 64);
    assert_eq!(&buf0[..], &payload[..64]);

    let mut buf1 = [0u8; 64];
    assert_eq!(proxy_same.read_at(140_000, &mut buf1).await.unwrap(), 64);
    assert_eq!(&buf1[..], &payload[140_000..140_064]);

    {
        let seen_a = log_a.lock().unwrap();
        let final_reqs: Vec<_> = seen_a
            .iter()
            .filter(|r| r.path == "/same-origin-final")
            .collect();
        assert!(
            final_reqs.len() >= 2,
            "Expected initial + range chunk requests on /same-origin-final, got {}",
            final_reqs.len()
        );
        for r in &final_reqs {
            assert_eq!(
                r.headers.get("user-agent").map(String::as_str),
                Some("LuminaYTM/2.0")
            );
            assert_eq!(
                r.headers.get("origin").map(String::as_str),
                Some("https://music.youtube.com")
            );
            assert_eq!(
                r.headers.get("referer").map(String::as_str),
                Some("https://music.youtube.com/")
            );
            assert_eq!(
                r.headers.get("authorization").map(String::as_str),
                Some("Bearer tok-same")
            );
            assert_eq!(
                r.headers.get("cookie").map(String::as_str),
                Some("SAPISID=secret")
            );
            assert!(r.headers.contains_key("range"));
        }
    }

    // 2. Cross-origin redirect (Origin A -> Origin B): preserves User-Agent & Range across hop and
    //    subsequent Range fetches, while stripping sensitive auth/YouTube headers on unrelated Origin B.
    let mut rss_with_auth = yt_headers.clone();
    rss_with_auth.insert("X-Goog-AuthUser".to_string(), "0".to_string());
    let proxy_cross = ChunkedStreamProxy::new(
        format!("http://{addr_a}/cross-origin-rss"),
        &rss_with_auth,
        None, // also tests HEAD/GET probe across cross-origin redirect!
        Some("mp3".to_string()),
        Some("audio/mpeg".to_string()),
    )
    .unwrap()
    .with_initial_chunk_size(64 * 1024)
    .with_chunk_size(64 * 1024);

    assert_eq!(proxy_cross.read_at(0, &mut buf0).await.unwrap(), 64);
    assert_eq!(&buf0[..], &payload[..64]);
    assert_eq!(proxy_cross.read_at(140_000, &mut buf1).await.unwrap(), 64);
    assert_eq!(&buf1[..], &payload[140_000..140_064]);

    {
        let seen_b = log_b.lock().unwrap();
        assert!(
            seen_b.len() >= 3,
            "Expected probe + chunk 0 + chunk 1 on Origin B, got {}",
            seen_b.len()
        );
        for r in seen_b.iter() {
            assert_eq!(
                r.headers.get("user-agent").map(String::as_str),
                Some("LuminaYTM/2.0")
            );
            assert!(
                !r.headers.contains_key("authorization"),
                "Authorization must NOT leak cross-origin: {:?}",
                r.headers
            );
            assert!(
                !r.headers.contains_key("cookie"),
                "Cookie must NOT leak cross-origin: {:?}",
                r.headers
            );
            assert!(
                !r.headers.contains_key("x-goog-authuser"),
                "YouTube X-Goog-* header must NOT leak cross-origin: {:?}",
                r.headers
            );
            assert!(
                !r.headers.contains_key("origin"),
                "YouTube Origin must NOT leak cross-origin: {:?}",
                r.headers
            );
            assert!(
                !r.headers.contains_key("referer"),
                "YouTube Referer must NOT leak cross-origin: {:?}",
                r.headers
            );
        }
    }

    // 3. Empty caller headers -> standard browser User-Agent fallback is automatically sent.
    log_b.lock().unwrap().clear();
    let proxy_default_ua = ChunkedStreamProxy::new(
        format!("http://{addr_b}/cdn/episode.mp3"),
        &BTreeMap::new(),
        Some(payload.len() as u64),
        Some("mp3".to_string()),
        Some("audio/mpeg".to_string()),
    )
    .unwrap();
    assert_eq!(proxy_default_ua.read_at(0, &mut buf0).await.unwrap(), 64);
    {
        let seen_b = log_b.lock().unwrap();
        assert_eq!(seen_b.len(), 1);
        assert_eq!(
            seen_b[0].headers.get("user-agent").map(String::as_str),
            Some(DEFAULT_STREAM_USER_AGENT)
        );
    }

    handle_a.abort();
    handle_b.abort();
}

// ---------------------------------------------------------------------------
// (b) Expired URL returning HTTP 403 at offset=0 heals in-place (up to 2 retries)
//     before Symphonia probe(), then decodes & seeks cleanly!
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_offset_zero_403_heals_in_place_up_to_two_retries_then_probes_decodes_and_seeks() {
    let webm = Arc::new(build_webm_opus_bytes(3, 0));
    let m4a = Arc::new(build_m4a_aac_bytes(90));

    let webm_srv = Arc::clone(&webm);
    let m4a_srv = Arc::clone(&m4a);
    let (addr, log, srv_handle) = spawn_http_server(move |req| match req.path.as_str() {
        "/expired-1" | "/expired-2" | "/expired-unknown-len" | "/expired-format-switch" => {
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()
        }
        "/fresh-opus" => serve_range_bytes(&req.method, &req.headers, &webm_srv, "audio/webm"),
        "/fresh-m4a" => serve_range_bytes(&req.method, &req.headers, &m4a_srv, "audio/mp4"),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    })
    .await;

    // Case 1: content_length = Some(...) (the exact YouTube Podcast bug trigger!),
    //         expired-1 -> 403 -> refresh #1 -> expired-2 -> 403 -> refresh #2 -> fresh-opus -> 206 OK!
    let mut initial_headers = BTreeMap::new();
    initial_headers.insert("User-Agent".to_string(), "OldUA/1.0".to_string());
    let spec_known_len = direct_spec(
        "youtube_music",
        "pod_vid_001",
        "251",
        format!("http://{addr}/expired-1"),
        initial_headers,
        Some(webm.len() as u64),
        Some("audio/webm; codecs=\"opus\""),
        None,
    );

    let webm_len = webm.len() as u64;
    let attempt_counter = Arc::new(AtomicUsize::new(0));
    let cnt_c = Arc::clone(&attempt_counter);
    let (refresh_2tries, calls_2tries) = ScriptedRefreshHandler::new(move |req| {
        assert_eq!(req.provider_id, "youtube_music");
        assert_eq!(req.status_code, 403);
        assert!(
            req.is_initial_probe,
            "offset=0 pre-probe refresh must set is_initial_probe=true"
        );
        let n = cnt_c.fetch_add(1, Ordering::SeqCst) + 1;
        let next_url = if n == 1 {
            format!("http://{addr}/expired-2")
        } else {
            format!("http://{addr}/fresh-opus")
        };
        let mut hdrs = BTreeMap::new();
        hdrs.insert("User-Agent".to_string(), format!("FreshUA/{n}.0"));
        hdrs.insert(
            "Origin".to_string(),
            "https://music.youtube.com".to_string(),
        );
        Ok(StreamRefreshOutcome::Refreshed(direct_spec(
            &req.provider_id,
            &req.track_id,
            &req.quality_key,
            next_url,
            hdrs,
            Some(webm_len),
            Some("audio/webm; codecs=\"opus\""),
            Some("webm"),
        )))
    });

    let proxy = Arc::new(
        ChunkedStreamProxy::new(
            format!("http://{addr}/expired-1"),
            &BTreeMap::new(),
            Some(webm_len),
            None,
            Some("audio/webm; codecs=\"opus\"".to_string()),
        )
        .unwrap()
        .with_refresh_context(
            StreamKey::new("youtube_music", "pod_vid_001", "251"),
            refresh_2tries.clone(),
            true,
        )
        .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]),
    );
    let bridge = BlockingStreamBridge::new(proxy).unwrap();
    let spec_c = spec_known_len.clone();
    let mut dec = tokio::task::spawn_blocking(move || {
        SymphoniaDecoder::from_blocking_bridge(bridge, &spec_c)
    })
    .await
    .unwrap()
    .expect("offset=0 403 must heal in 2 retries before Symphonia probe() succeeds");

    assert_eq!(calls_2tries.lock().unwrap().len(), 2);
    assert_eq!(dec.format().codec, AudioCodec::Opus);
    assert_eq!(dec.format().sample_rate_hz, 48_000);

    // Confirm refreshed headers reached /fresh-opus
    {
        let seen = log.lock().unwrap();
        let fresh_req = seen
            .iter()
            .find(|r| r.path == "/fresh-opus")
            .expect("expected request to /fresh-opus");
        assert_eq!(
            fresh_req.headers.get("user-agent").map(String::as_str),
            Some("FreshUA/2.0")
        );
        assert_eq!(
            fresh_req.headers.get("origin").map(String::as_str),
            Some("https://music.youtube.com")
        );
    }

    // Decode + forward seek + backward seek cleanly on the healed stream
    let (frames_decoded, post_seek_ok) = tokio::task::spawn_blocking(move || {
        let mut total = 0usize;
        for _ in 0..5 {
            total += dec.next_chunk().unwrap().unwrap().frames();
        }
        dec.seek(Duration::from_millis(2050)).unwrap();
        let after_fwd = dec.next_chunk().unwrap().is_some();
        dec.seek(Duration::from_millis(1020)).unwrap();
        let after_bwd = dec.next_chunk().unwrap().is_some();
        (total, after_fwd && after_bwd)
    })
    .await
    .unwrap();
    assert!(frames_decoded > 2000);
    assert!(post_seek_ok);

    // Case 2: content_length = None -> HEAD + GET Range 0-0 hit 403 -> heals in-place!
    let (refresh_unknown_len, calls_unknown) = ScriptedRefreshHandler::new(move |req| {
        assert!(req.is_initial_probe);
        Ok(StreamRefreshOutcome::Refreshed(direct_spec(
            &req.provider_id,
            &req.track_id,
            &req.quality_key,
            format!("http://{addr}/fresh-opus"),
            BTreeMap::new(),
            Some(webm_len),
            Some("audio/webm; codecs=\"opus\""),
            Some("webm"),
        )))
    });
    let spec_unknown = direct_spec(
        "youtube_music",
        "pod_vid_002",
        "251",
        format!("http://{addr}/expired-unknown-len"),
        BTreeMap::new(),
        None,
        Some("audio/webm; codecs=\"opus\""),
        None,
    );
    let mut dec_unknown = tokio::task::spawn_blocking(move || {
        open_decoder_for_source_spec_with_refresh(
            &spec_unknown,
            CancellationToken::new(),
            Some(refresh_unknown_len),
        )
    })
    .await
    .unwrap()
    .expect("unknown content_length 403 at offset=0 must heal and open");
    assert_eq!(calls_unknown.lock().unwrap().len(), 1);
    assert_eq!(dec_unknown.format().codec, AudioCodec::Opus);
    let has_chunk =
        tokio::task::spawn_blocking(move || dec_unknown.next_chunk().unwrap().is_some())
            .await
            .unwrap();
    assert!(has_chunk);

    // Case 3: Initial offset=0 403 refresh switches format (WebM/Opus -> M4A/AAC fallback) ->
    //         open_decoder_for_source_spec_with_refresh adopts refreshed spec seamlessly!
    let m4a_len = m4a.len() as u64;
    let (refresh_fallback_m4a, calls_m4a) = ScriptedRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(direct_spec(
            &req.provider_id,
            &req.track_id,
            "140",
            format!("http://{addr}/fresh-m4a"),
            BTreeMap::new(),
            Some(m4a_len),
            Some("audio/mp4; codecs=\"mp4a.40.2\""),
            Some("m4a"),
        )))
    });
    let spec_switch = direct_spec(
        "youtube_music",
        "pod_vid_003",
        "251",
        format!("http://{addr}/expired-format-switch"),
        BTreeMap::new(),
        Some(webm_len),
        Some("audio/webm; codecs=\"opus\""),
        Some("webm"),
    );
    let mut dec_m4a = tokio::task::spawn_blocking(move || {
        open_decoder_for_source_spec_with_refresh(
            &spec_switch,
            CancellationToken::new(),
            Some(refresh_fallback_m4a),
        )
    })
    .await
    .unwrap()
    .expect("offset=0 format switch WebM->M4A must be adopted seamlessly during open");
    assert_eq!(calls_m4a.lock().unwrap().len(), 1);
    assert_eq!(dec_m4a.format().codec, AudioCodec::Aac);
    assert_eq!(dec_m4a.format().sample_rate_hz, 44_100);
    let m4a_ok = tokio::task::spawn_blocking(move || {
        let c1 = dec_m4a.next_chunk().unwrap().is_some();
        dec_m4a.seek(Duration::from_millis(800)).unwrap();
        let c2 = dec_m4a.next_chunk().unwrap().is_some();
        c1 && c2
    })
    .await
    .unwrap();
    assert!(m4a_ok);

    srv_handle.abort();
}

// ---------------------------------------------------------------------------
// (c) Unrecoverable HTTP 403 / 401 / network error surfaces clear error
//     (NEVER `no suitable format reader found`)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_unrecoverable_403_401_and_network_errors_never_mask_as_probe_unsupported() {
    let (addr, _log, srv_handle) = spawn_http_server(|req| match req.path.as_str() {
        "/always-403" => b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec(),
        "/always-401" => b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    })
    .await;

    // 1. Unrecoverable HTTP 403 with content_length = Some(...) and NO refresh handler
    let spec_403 = direct_spec(
        "youtube_music",
        "unrec_403",
        "251",
        format!("http://{addr}/always-403"),
        BTreeMap::new(),
        Some(1_048_576),
        Some("audio/webm; codecs=\"opus\""),
        Some("webm"),
    );
    let err_403 = tokio::task::spawn_blocking(move || {
        open_decoder_for_source_spec_with_refresh(&spec_403, CancellationToken::new(), None)
    })
    .await
    .unwrap()
    .err()
    .expect("unrecoverable 403 must fail");
    let msg_403 = err_403.to_string();
    assert!(
        matches!(
            err_403,
            CoreAudioError::Decoder(DecoderError::Io(ref io)) if io.kind() == ErrorKind::PermissionDenied
        ),
        "Expected DecoderError::Io(PermissionDenied), got {err_403:?}"
    );
    assert!(
        msg_403.contains("HTTP 403"),
        "Expected 'HTTP 403', got: {msg_403}"
    );
    assert!(
        !msg_403.contains("no suitable format reader found"),
        "Must NOT surface misleading Symphonia probe error: {msg_403}"
    );
    assert!(
        !msg_403.contains("Format probe failed"),
        "Must NOT wrap HTTP 403 as Format probe failed: {msg_403}"
    );

    // 2. Unrecoverable HTTP 403 after exhausting max 2 refresh retries
    let (refresh_still_403, calls_still_403) = ScriptedRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(direct_spec(
            &req.provider_id,
            &req.track_id,
            &req.quality_key,
            format!("http://{addr}/always-403"),
            BTreeMap::new(),
            Some(1_048_576),
            Some("audio/webm; codecs=\"opus\""),
            Some("webm"),
        )))
    });
    let proxy_exhausted = Arc::new(
        ChunkedStreamProxy::new(
            format!("http://{addr}/always-403"),
            &BTreeMap::new(),
            Some(1_048_576),
            Some("webm".to_string()),
            Some("audio/webm; codecs=\"opus\"".to_string()),
        )
        .unwrap()
        .with_refresh_context(
            StreamKey::new("youtube_music", "exhausted_403", "251"),
            refresh_still_403,
            true,
        )
        .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]),
    );
    let bridge_exhausted = BlockingStreamBridge::new(proxy_exhausted).unwrap();
    let spec_ex = direct_spec(
        "youtube_music",
        "exhausted_403",
        "251",
        format!("http://{addr}/always-403"),
        BTreeMap::new(),
        Some(1_048_576),
        Some("audio/webm; codecs=\"opus\""),
        Some("webm"),
    );
    let err_exhausted = tokio::task::spawn_blocking(move || {
        SymphoniaDecoder::from_blocking_bridge(bridge_exhausted, &spec_ex)
    })
    .await
    .unwrap()
    .err()
    .expect("exhausted 403 must fail");
    assert_eq!(calls_still_403.lock().unwrap().len(), 2);
    let msg_ex = err_exhausted.to_string();
    assert!(msg_ex.contains("HTTP 403"), "got: {msg_ex}");
    assert!(
        !msg_ex.contains("no suitable format reader found"),
        "got: {msg_ex}"
    );

    // 3. HTTP 401 surfaces DecoderError::StreamAuthRequired (never calls refresh, never probe error)
    let (refresh_panic, _) = ScriptedRefreshHandler::new(|_| {
        panic!("HTTP 401 must never trigger 403 refresh callback");
    });
    let spec_401 = direct_spec(
        "tidal",
        "unrec_401",
        "LOSSLESS",
        format!("http://{addr}/always-401"),
        BTreeMap::new(),
        Some(1_048_576),
        Some("audio/flac"),
        Some("flac"),
    );
    let err_401 = tokio::task::spawn_blocking(move || {
        open_decoder_for_source_spec_with_refresh(
            &spec_401,
            CancellationToken::new(),
            Some(refresh_panic),
        )
    })
    .await
    .unwrap()
    .err()
    .expect("HTTP 401 must fail");
    assert!(
        matches!(
            err_401,
            CoreAudioError::Decoder(DecoderError::StreamAuthRequired { ref provider_id, status: 401 })
                if provider_id == "tidal"
        ),
        "Expected StreamAuthRequired(tidal, 401), got {err_401:?}"
    );

    // 4. Connection refused (network error) surfaces clear network error, never probe error
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let spec_net = direct_spec(
        "podcast_rss",
        "ep-offline",
        "default",
        format!("http://{closed_addr}/offline.mp3"),
        BTreeMap::new(),
        Some(65_536),
        Some("audio/mpeg"),
        Some("mp3"),
    );
    let err_net = tokio::task::spawn_blocking(move || {
        open_decoder_for_source_spec_with_refresh(&spec_net, CancellationToken::new(), None)
    })
    .await
    .unwrap()
    .err()
    .expect("connection refused must fail");
    let msg_net = err_net.to_string();
    assert!(
        matches!(err_net, CoreAudioError::Decoder(DecoderError::Io(_))),
        "Expected DecoderError::Io, got {err_net:?}"
    );
    assert!(
        msg_net.to_ascii_lowercase().contains("network")
            || msg_net.to_ascii_lowercase().contains("http"),
        "Expected clear network/HTTP error message, got: {msg_net}"
    );
    assert!(
        !msg_net.contains("no suitable format reader found"),
        "Network error must NOT surface as probe error: {msg_net}"
    );

    srv_handle.abort();
}
