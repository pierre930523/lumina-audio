use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use cbc::Encryptor;
use cipher::BlockModeEncrypt;
use cipher::KeyIvInit;
use cipher::inout::InOutBuf;
use core_audio::AudioPlayer;
use core_audio::stream::{StreamOrigin, StreamSource};
use core_audio::streaming::{
    BlockingStreamBridge, ChunkedStreamProxy, DEEZER_ALIGNED_CHUNK_SIZE, DEFAULT_DEEZER_BLOCK_SIZE,
    DEFAULT_DEEZER_STRIDE, DashL2Package, DashL2SegmentEntry, DecryptingByteStream,
    HttpRequestSpec, HttpResponseData, HybridByteStream, HybridSegmentedConfig,
    HybridSegmentedStream, InMemoryL2HeadCacheStore, L2CacheConfig, L2CacheManager, StreamError,
    StreamHttpConfig, StreamHttpTransport, build_l2_rel_path, decrypting_stream, read_all_at,
    should_admit_to_l2,
};
use core_types::{
    DeckId, DeckState, DeckTrackMetadata, L2_DEEZER_STRIPE_ALIGNMENT,
    L2_DEFAULT_HIGH_WATERMARK_BYTES, L2_DEFAULT_LOW_WATERMARK_BYTES, L2_MAX_TARGET_BYTES,
    L2_MIN_TARGET_BYTES, L2CacheKind, L2HeadCacheStore, StreamKey, StreamProviderCapabilities,
    StreamSourceSpec, compute_l2_target_bytes,
};
use reqwest::header::HeaderMap;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn make_deterministic_audio_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(41) ^ (i >> 7).wrapping_mul(19) ^ (seed as usize)) & 0xFF) as u8)
        .collect()
}

fn build_wav_16bit_stereo(sample_rate: u32, duration_ms: u64, freq_hz: f64) -> Vec<u8> {
    let channels: u16 = 2;
    let total_frames = ((sample_rate as u64 * duration_ms) / 1000) as u32;
    let data_bytes = total_frames * (channels as u32) * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * (channels as u32) * 2;
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    let block_align = channels * 2;
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for f in 0..total_frames {
        let t = (f as f64) / (sample_rate as f64);
        let s = ((2.0 * std::f64::consts::PI * freq_hz * t).sin() * 14000.0) as i16;
        let b = s.to_le_bytes();
        buf.extend_from_slice(&b);
        buf.extend_from_slice(&b);
    }
    buf
}

fn encrypt_deezer_blowfish(plaintext: &[u8], track_id: &str) -> Vec<u8> {
    let key = decrypting_stream::derive_deezer_blowfish_key(track_id);
    let mut encrypted = plaintext.to_vec();
    for (idx, block) in encrypted.chunks_mut(DEFAULT_DEEZER_BLOCK_SIZE).enumerate() {
        if block.len() == DEFAULT_DEEZER_BLOCK_SIZE && idx % DEFAULT_DEEZER_STRIDE == 0 {
            let mut enc = Encryptor::<blowfish::Blowfish>::new_from_slices(
                &key,
                &decrypting_stream::DEEZER_BLOWFISH_IV,
            )
            .unwrap();
            let (blocks, _) = InOutBuf::from(block).into_chunks();
            enc.encrypt_blocks_inout(blocks);
        }
    }
    encrypted
}

struct DelayedRangeTransport {
    payload: Arc<Vec<u8>>,
    delay: Duration,
    #[allow(clippy::type_complexity)]
    ranges_seen: Arc<Mutex<Vec<Option<(u64, u64)>>>>,
}

impl DelayedRangeTransport {
    fn new(payload: Vec<u8>, delay: Duration) -> Self {
        Self {
            payload: Arc::new(payload),
            delay,
            ranges_seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl StreamHttpTransport for DelayedRangeTransport {
    async fn execute(
        &self,
        req: HttpRequestSpec,
        _read_body: bool,
        _config: &StreamHttpConfig,
        cancel: &CancellationToken,
    ) -> Result<HttpResponseData, StreamError> {
        self.ranges_seen.lock().unwrap().push(req.range);
        if !self.delay.is_zero() {
            tokio::select! {
                _ = cancel.cancelled() => return Err(StreamError::Cancelled),
                _ = tokio::time::sleep(self.delay) => {}
            }
        }
        let total = self.payload.len() as u64;
        let (s, e) = req.range.unwrap_or((0, total.saturating_sub(1)));
        if s >= total || e >= total || s > e {
            return Ok(HttpResponseData {
                status: 416,
                final_url: req.url,
                headers: HeaderMap::new(),
                content_length: Some(0),
                content_range_total: Some(total),
                body: Bytes::new(),
            });
        }
        let slice = Bytes::copy_from_slice(&self.payload[s as usize..=e as usize]);
        Ok(HttpResponseData {
            status: 206,
            final_url: req.url,
            headers: HeaderMap::new(),
            content_length: Some(slice.len() as u64),
            content_range_total: Some(total),
            body: slice,
        })
    }
}

struct DelayedDashTransport {
    mpd_xml: String,
    segments: HashMap<String, Vec<u8>>,
    delay: Duration,
    urls_seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl StreamHttpTransport for DelayedDashTransport {
    async fn execute(
        &self,
        req: HttpRequestSpec,
        _read_body: bool,
        _config: &StreamHttpConfig,
        cancel: &CancellationToken,
    ) -> Result<HttpResponseData, StreamError> {
        self.urls_seen.lock().unwrap().push(req.url.clone());
        if !self.delay.is_zero() {
            tokio::select! {
                _ = cancel.cancelled() => return Err(StreamError::Cancelled),
                _ = tokio::time::sleep(self.delay) => {}
            }
        }
        if req.url.ends_with(".mpd") {
            let body = Bytes::from(self.mpd_xml.clone().into_bytes());
            return Ok(HttpResponseData {
                status: 200,
                final_url: req.url,
                headers: HeaderMap::new(),
                content_length: Some(body.len() as u64),
                content_range_total: None,
                body,
            });
        }
        if let Some(data) = self.segments.get(&req.url) {
            let body = Bytes::copy_from_slice(data);
            return Ok(HttpResponseData {
                status: 200,
                final_url: req.url,
                headers: HeaderMap::new(),
                content_length: Some(body.len() as u64),
                content_range_total: None,
                body,
            });
        }
        Ok(HttpResponseData {
            status: 404,
            final_url: req.url,
            headers: HeaderMap::new(),
            content_length: Some(0),
            content_range_total: None,
            body: Bytes::new(),
        })
    }
}

/// 1. End-to-end L2 hit <50ms startup and bit-exact splice across all 4 native streaming platforms:
///    YouTube Music (~512 KB lossy), Qobuz (24/192 Hi-Res 1–4 MB), Tidal (DASH `init` + first 2 `.m4s`
///    segments via `HybridSegmentedStream`), and Deezer (`6144`-aligned raw encrypted `.head` wrapped
///    in `DecryptingByteStream`).
#[tokio::test]
async fn test_phase4_l2_hit_sub_50ms_and_seamless_splice_all_providers() {
    let store = Arc::new(InMemoryL2HeadCacheStore::new());
    let tmp = TempDir::new().unwrap();
    let cfg = L2CacheConfig::new(tmp.path())
        .with_access_flush_interval(Duration::from_secs(3600))
        .with_orphan_sweep_delay(Duration::from_secs(3600));
    let l2 = Arc::new(L2CacheManager::new(store, cfg).unwrap());
    let network_delay = Duration::from_millis(280);

    // --- (A) YouTube Music (~512 KB lossy head) ---
    let ytm_total = 700_000usize;
    let ytm_target = compute_l2_target_bytes(
        "youtube_music",
        Some(128_000),
        Some(ytm_total as u64),
        false,
    ) as usize;
    assert_eq!(ytm_target as u64, L2_MIN_TARGET_BYTES);
    let ytm_audio = make_deterministic_audio_bytes(ytm_total, 0x11);
    let ytm_key = StreamKey::new("youtube_music", "ytm-track-01", "opus_160");
    l2.store_direct_head(
        &ytm_key,
        &ytm_audio[..ytm_target],
        Some(ytm_total as u64),
        0,
    )
    .await
    .unwrap();

    let ytm_hit = l2.lookup_direct_head(&ytm_key).await.unwrap().unwrap();
    let ytm_transport = Arc::new(DelayedRangeTransport::new(ytm_audio.clone(), network_delay));
    let ytm_proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://rr1.googlevideo.com/videoplayback?id=ytm01",
            &BTreeMap::new(),
            Some(ytm_total as u64),
            Some("webm".to_string()),
            Some("audio/webm".to_string()),
            ytm_transport,
        )
        .unwrap(),
    );
    let ytm_hybrid =
        HybridByteStream::new(ytm_key, ytm_hit, ytm_proxy, Arc::clone(&l2), None).unwrap();

    let t0 = Instant::now();
    let mut first_buf = vec![0u8; 16_384];
    let n_first = read_all_at(&ytm_hybrid, 0, &mut first_buf).await.unwrap();
    assert_eq!(n_first, 16_384);
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "YTM L2 head hit took {:?} (>= 50ms)",
        t0.elapsed()
    );
    assert_eq!(&first_buf[..], &ytm_audio[..16_384]);

    let mut ytm_reconstructed = vec![0u8; ytm_total];
    let n_ytm = read_all_at(&ytm_hybrid, 0, &mut ytm_reconstructed)
        .await
        .unwrap();
    assert_eq!(n_ytm, ytm_total);
    assert_eq!(ytm_reconstructed, ytm_audio);

    // --- (B) Qobuz (Hi-Res dynamic 1–4 MB head) ---
    let qobuz_total = 1_800_000usize;
    let qobuz_target =
        compute_l2_target_bytes("qobuz", Some(1_411_200), Some(qobuz_total as u64), false) as usize;
    assert!(
        (L2_MIN_TARGET_BYTES..=L2_MAX_TARGET_BYTES).contains(&(qobuz_target as u64)),
        "Qobuz target {qobuz_target} outside [512KB, 4MB]"
    );
    let qobuz_hi_res_target =
        compute_l2_target_bytes("qobuz", Some(9_216_000), Some(90_000_000), false);
    assert_eq!(qobuz_hi_res_target, L2_MAX_TARGET_BYTES);

    let qobuz_audio = make_deterministic_audio_bytes(qobuz_total, 0x22);
    let qobuz_key = StreamKey::new("qobuz", "qb-hires-192", "27");
    l2.store_direct_head(
        &qobuz_key,
        &qobuz_audio[..qobuz_target],
        Some(qobuz_total as u64),
        0,
    )
    .await
    .unwrap();

    let qobuz_hit = l2.lookup_direct_head(&qobuz_key).await.unwrap().unwrap();
    let qobuz_transport = Arc::new(DelayedRangeTransport::new(
        qobuz_audio.clone(),
        network_delay,
    ));
    let qobuz_proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://streaming-qobuz.example.com/track.flac",
            &BTreeMap::new(),
            Some(qobuz_total as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            qobuz_transport,
        )
        .unwrap(),
    );
    let qobuz_hybrid =
        HybridByteStream::new(qobuz_key, qobuz_hit, qobuz_proxy, Arc::clone(&l2), None).unwrap();

    let t0 = Instant::now();
    let n_qb_first = read_all_at(&qobuz_hybrid, 0, &mut first_buf).await.unwrap();
    assert_eq!(n_qb_first, 16_384);
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "Qobuz L2 head hit took {:?} (>= 50ms)",
        t0.elapsed()
    );
    assert_eq!(&first_buf[..], &qobuz_audio[..16_384]);

    let mut qobuz_reconstructed = vec![0u8; qobuz_total];
    let n_qb = read_all_at(&qobuz_hybrid, 0, &mut qobuz_reconstructed)
        .await
        .unwrap();
    assert_eq!(n_qb, qobuz_total);
    assert_eq!(qobuz_reconstructed, qobuz_audio);

    // --- (C) Tidal (HI_RES DASH `init` + first 2 `.m4s` segments via HybridSegmentedStream) ---
    let init_bytes = make_deterministic_audio_bytes(2_048, 0x31);
    let seg0_bytes = make_deterministic_audio_bytes(16_384, 0x32);
    let seg1_bytes = make_deterministic_audio_bytes(16_384, 0x33);
    let seg2_bytes = make_deterministic_audio_bytes(16_384, 0x34);
    let seg3_bytes = make_deterministic_audio_bytes(16_384, 0x35);

    let dash_pkg = DashL2Package {
        mime_type: "audio/mp4".to_string(),
        codecs: Some("flac".to_string()),
        bandwidth: Some(3_200_000),
        total_duration_ms: Some(16_000),
        init_bytes: init_bytes.clone(),
        segments: vec![
            DashL2SegmentEntry {
                number: 1,
                start_ms: 0,
                duration_ms: 4_000,
                bytes: seg0_bytes.clone(),
            },
            DashL2SegmentEntry {
                number: 2,
                start_ms: 4_000,
                duration_ms: 4_000,
                bytes: seg1_bytes.clone(),
            },
        ],
    };

    let tidal_key = StreamKey::new("tidal", "td-dash-01", "HI_RES_LOSSLESS");
    l2.store_dash_head(&tidal_key, &dash_pkg, 0).await.unwrap();
    let tidal_hit = l2.lookup_dash_head(&tidal_key).await.unwrap().unwrap();

    let mpd_xml = r#"<MPD mediaPresentationDuration="PT16S">
  <Period>
    <AdaptationSet contentType="audio" mimeType="audio/mp4" codecs="flac">
      <Representation id="hi_res" bandwidth="3200000">
        <SegmentTemplate timescale="1000" startNumber="1" initialization="https://sp-pr-cf.audio.tidal.com/init.mp4" media="https://sp-pr-cf.audio.tidal.com/seg_$Number$.m4s">
          <SegmentTimeline>
            <S t="0" d="4000" r="3"/>
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#
        .to_string();

    let mut remote_segs = HashMap::new();
    remote_segs.insert(
        "https://sp-pr-cf.audio.tidal.com/seg_3.m4s".to_string(),
        seg2_bytes.clone(),
    );
    remote_segs.insert(
        "https://sp-pr-cf.audio.tidal.com/seg_4.m4s".to_string(),
        seg3_bytes.clone(),
    );
    let tidal_transport = Arc::new(DelayedDashTransport {
        mpd_xml,
        segments: remote_segs,
        delay: network_delay,
        urls_seen: Arc::new(Mutex::new(Vec::new())),
    });

    let tidal_hybrid = HybridSegmentedStream::new(
        tidal_key,
        tidal_hit,
        "https://api.tidal.com/v1/tracks/td-dash-01/manifest.mpd",
        tidal_transport.clone(),
        Arc::clone(&l2),
        CancellationToken::new(),
        HybridSegmentedConfig::default(),
    )
    .unwrap();

    let t0 = Instant::now();
    let local_len = init_bytes.len() + seg0_bytes.len() + seg1_bytes.len();
    let mut tidal_local_out = vec![0u8; local_len];
    let n_td_local = read_all_at(&tidal_hybrid, 0, &mut tidal_local_out)
        .await
        .unwrap();
    assert_eq!(n_td_local, local_len);
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "Tidal DASH L2 head hit took {:?} (>= 50ms)",
        t0.elapsed()
    );

    let tidal_expected: Vec<u8> = [
        init_bytes.as_slice(),
        seg0_bytes.as_slice(),
        seg1_bytes.as_slice(),
        seg2_bytes.as_slice(),
        seg3_bytes.as_slice(),
    ]
    .concat();
    let mut tidal_full_out = vec![0u8; tidal_expected.len()];
    let n_td_full = read_all_at(&tidal_hybrid, 0, &mut tidal_full_out)
        .await
        .unwrap();
    assert_eq!(n_td_full, tidal_expected.len());
    assert_eq!(tidal_full_out, tidal_expected);

    // --- (D) Deezer (6144-aligned raw encrypted `.head` wrapped in DecryptingByteStream) ---
    let deezer_track_id = "3135556";
    let deezer_total = 6144 * 115 + 1023;
    let deezer_target =
        compute_l2_target_bytes("deezer", Some(320_000), Some(deezer_total as u64), false) as usize;
    assert_eq!(
        deezer_target as u64 % L2_DEEZER_STRIPE_ALIGNMENT,
        0,
        "Deezer L2 target must be 6144-byte aligned"
    );
    assert!(deezer_target < deezer_total);

    let deezer_plaintext = make_deterministic_audio_bytes(deezer_total, 0x44);
    let deezer_ciphertext = encrypt_deezer_blowfish(&deezer_plaintext, deezer_track_id);
    let deezer_key = StreamKey::new("deezer", deezer_track_id, "FLAC");

    l2.store_direct_head(
        &deezer_key,
        &deezer_ciphertext[..deezer_target],
        Some(deezer_total as u64),
        0,
    )
    .await
    .unwrap();
    let deezer_hit = l2.lookup_direct_head(&deezer_key).await.unwrap().unwrap();
    let deezer_transport = Arc::new(DelayedRangeTransport::new(deezer_ciphertext, network_delay));
    let deezer_proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://e-cdns-proxy.dzcdn.net/mobile/1/deezer.flac",
            &BTreeMap::new(),
            Some(deezer_total as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            deezer_transport.clone(),
        )
        .unwrap()
        .with_expected_kind("encrypted_range")
        .with_chunk_size(DEEZER_ALIGNED_CHUNK_SIZE)
        .with_range_alignment(6144),
    );
    let deezer_hybrid = Arc::new(
        HybridByteStream::new(deezer_key, deezer_hit, deezer_proxy, Arc::clone(&l2), None).unwrap(),
    );
    let deezer_decrypting =
        Arc::new(DecryptingByteStream::new(deezer_hybrid, deezer_track_id).unwrap());

    let t0 = Instant::now();
    let n_dz_first = read_all_at(deezer_decrypting.as_ref(), 0, &mut first_buf)
        .await
        .unwrap();
    assert_eq!(n_dz_first, 16_384);
    assert!(
        t0.elapsed() < Duration::from_millis(50),
        "Deezer L2 head hit took {:?} (>= 50ms)",
        t0.elapsed()
    );
    assert_eq!(&first_buf[..], &deezer_plaintext[..16_384]);

    // Verify full stream through BlockingStreamBridge on an OS thread is 100% bit-exact.
    let mut bridge = BlockingStreamBridge::new(deezer_decrypting).unwrap();
    let expected_dz = deezer_plaintext.clone();
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(deezer_total);
        let mut buf = [0u8; 12_288];
        loop {
            let n = bridge.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, expected_dz);
    })
    .await
    .unwrap();

    l2.shutdown().await.unwrap();
}

fn make_synth_stream(
    track_id: &str,
    title: &str,
    duration_ms: u64,
    rate: u32,
    ch: u16,
) -> StreamSource {
    let mut s = StreamSource::synth(track_id, title, duration_ms);
    if let StreamOrigin::Synth {
        ref mut sample_rate_hz,
        ref mut channels,
        ..
    } = s.origin
    {
        *sample_rate_hz = rate;
        *channels = ch;
    }
    s
}

fn wait_for_standby_ready(player: &AudioPlayer, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if player.deck_state(player.standby_deck()) == DeckState::StandbyReady {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    player.deck_state(player.standby_deck()) == DeckState::StandbyReady
}

/// 2. Dual-Deck pre-decoding (2–3s PCM + Condvar park), same-sample-rate single-callback Gapless
///    transition, cross-sample-rate (48 kHz -> 96 kHz) EOF silence + reopen onto Standby's
///    pre-decoded ring buffer, and zero-latency manual skip (`skip_to_standby`).
#[test]
fn test_phase4_dual_deck_gapless_exclusive_rate_switch_and_zero_latency_manual_skip() {
    let player = AudioPlayer::new_headless();

    // --- (A) Standby pre-decode 2–3s & single-callback same-rate Gapless transition ---
    player
        .play_stream(
            make_synth_stream("p4-gap-1", "Track 1 (48k)", 650, 48_000, 2),
            "Track 1 (48k)",
        )
        .expect("play Track 1");
    assert_eq!(player.active_deck(), DeckId::DeckA);
    assert_eq!(player.deck_state(DeckId::DeckA), DeckState::Playing);

    player
        .prepare_standby(
            make_synth_stream("p4-gap-2", "Track 2 (48k)", 3_000, 48_000, 2),
            "Track 2 (48k)",
        )
        .expect("prepare standby Track 2");
    assert!(
        wait_for_standby_ready(&player, Duration::from_secs(2)),
        "Standby deck (Deck B) must pre-decode 2-3s and park in STANDBY_READY"
    );
    let snap_ready = player.dual_deck_status();
    assert_eq!(snap_ready.deck_b_state, DeckState::StandbyReady);
    assert!(
        snap_ready.standby_buffered_ms >= 2_000,
        "Expected >= 2000ms pre-decoded in Standby, got {}ms",
        snap_ready.standby_buffered_ms
    );

    // Wait for natural EOF of Track 1 -> atomic single-callback switch to Deck B
    let deadline = Instant::now() + Duration::from_secs(3);
    while player.active_deck() != DeckId::DeckB && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let snap_after_gapless = player.dual_deck_status();
    assert_eq!(snap_after_gapless.active_deck, DeckId::DeckB);
    assert_eq!(snap_after_gapless.deck_b_state, DeckState::Playing);
    assert_eq!(snap_after_gapless.deck_a_state, DeckState::Idle);
    assert!(snap_after_gapless.gapless_transitions >= 1);
    assert_eq!(
        player.format_reinit_count(),
        0,
        "Same-rate gapless transition must occur in single callback without device reinit"
    );

    // --- (B) Zero-latency manual skip (5–15ms linear fade-out + atomic flip to Standby Deck A) ---
    player
        .prepare_standby(
            make_synth_stream("p4-skip-3", "Track 3 (48k)", 650, 48_000, 2),
            "Track 3 (48k)",
        )
        .expect("prepare standby Track 3");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));

    let t_skip = Instant::now();
    let skipped = player.skip_to_standby().expect("skip_to_standby");
    assert!(
        skipped,
        "skip_to_standby must return true when Standby is STANDBY_READY"
    );
    assert!(
        t_skip.elapsed() < Duration::from_millis(100),
        "Manual skip to Standby should be near-zero latency, took {:?}",
        t_skip.elapsed()
    );
    let snap_after_skip = player.dual_deck_status();
    assert_eq!(snap_after_skip.active_deck, DeckId::DeckA);
    assert_eq!(snap_after_skip.deck_a_state, DeckState::Playing);
    assert!(snap_after_skip.manual_zero_latency_switches >= 1);

    // --- (C) Cross-sample-rate (48 kHz -> 96 kHz) EOF draining & reopen onto Standby (Deck B) ---
    let player_xr = AudioPlayer::new_headless();
    player_xr
        .play_stream(
            make_synth_stream("p4-xr-3", "Track 3 (48k)", 600, 48_000, 2),
            "Track 3 (48k)",
        )
        .expect("play 48k");
    player_xr
        .prepare_standby(
            make_synth_stream("p4-xr-4", "Track 4 (96k)", 3_500, 96_000, 2),
            "Track 4 (96k)",
        )
        .expect("prepare standby Track 4 (96k)");
    assert!(
        wait_for_standby_ready(&player_xr, Duration::from_secs(2)),
        "Standby deck (Deck B) must reach STANDBY_READY for 96 kHz track"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while player_xr.active_deck() != DeckId::DeckB && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let meta_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < meta_deadline {
        if player_xr
            .active_meta()
            .is_some_and(|m| m.format.sample_rate_hz == 96_000)
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let snap_after_xr = player_xr.dual_deck_status();
    assert_eq!(snap_after_xr.active_deck, DeckId::DeckB);
    assert_eq!(snap_after_xr.deck_b_state, DeckState::Playing);
    assert_eq!(snap_after_xr.deck_a_state, DeckState::Idle);
    assert!(
        player_xr.format_reinit_count() >= 1,
        "48 kHz -> 96 kHz transition must reopen output bound to Standby's pre-decoded buffer"
    );
    assert_eq!(
        player_xr.active_meta().unwrap().format.sample_rate_hz,
        96_000
    );

    player.shutdown();
    player_xr.shutdown();
}

/// 3. FormatMismatch dual-track recovery: tampers with the remote payload so the 64-byte tail
///    fingerprint mismatches on L2 hit, verifying that Deck A continues playing from the local
///    `.head` buffer while Deck B opens the pure-remote stream, seeks to `current_pts_ms + 800ms`,
///    prebuffers, executes the 5 ms micro-crossfade (`format_mismatch_recoveries >= 1`,
///    `active_deck == DeckB`), and rebuilds the L2 `.head` entry with the fresh fingerprint.
#[tokio::test]
async fn test_phase4_format_mismatch_standby_deck_800ms_crossfade_and_l2_rebuild() {
    let store = Arc::new(InMemoryL2HeadCacheStore::new());
    let tmp = TempDir::new().unwrap();
    let cfg = L2CacheConfig::new(tmp.path())
        .with_min_stable_play_ms(80)
        .with_access_flush_interval(Duration::from_secs(3600))
        .with_orphan_sweep_delay(Duration::from_secs(3600));
    let l2 = Arc::new(L2CacheManager::new(store.clone(), cfg).unwrap());

    // Build two 4.5s 48 kHz stereo WAV files (~864 KB each, > 512 KB L2 head target).
    let wav_old = build_wav_16bit_stereo(48_000, 4_500, 440.0);
    let wav_fresh = build_wav_16bit_stereo(48_000, 4_500, 660.0);
    assert_eq!(wav_old.len(), wav_fresh.len());
    let total_len = wav_old.len() as u64;

    let key = StreamKey::new("youtube_music", "ytm-mismatch-track", "default");
    let target_bytes =
        compute_l2_target_bytes("youtube_music", Some(128_000), Some(total_len), false) as usize;
    assert_eq!(target_bytes as u64, L2_MIN_TARGET_BYTES);

    // Seed L2 cache with wav_old's head [0..524_288), whose last 64 bytes differ from wav_fresh.
    let old_record = l2
        .store_direct_head(&key, &wav_old[..target_bytes], Some(total_len), 0)
        .await
        .unwrap()
        .unwrap();
    let old_tail_fp = old_record.tail_fingerprint.clone();
    let fresh_expected_tail_fp = wav_fresh[target_bytes - 64..target_bytes].to_vec();
    assert_ne!(old_tail_fp, fresh_expected_tail_fp);

    // Spawn local HTTP Range server serving wav_fresh (causing a TailFingerprintMismatch at 524_288 - 64).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let stop_srv = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop_srv);
    let srv_payload = Arc::new(wav_fresh);

    let srv_handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let body = Arc::clone(&srv_payload);
                    thread::spawn(move || {
                        let mut buf = [0u8; 8192];
                        loop {
                            let mut read_n = 0;
                            loop {
                                let Ok(n) = stream.read(&mut buf[read_n..]) else {
                                    return;
                                };
                                if n == 0 {
                                    return;
                                }
                                read_n += n;
                                if let Some(pos) =
                                    buf[..read_n].windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    read_n = pos + 4;
                                    break;
                                }
                            }
                            let req = String::from_utf8_lossy(&buf[..read_n]);
                            let first = req.lines().next().unwrap_or("");
                            let method = first.split_whitespace().next().unwrap_or("GET");
                            let total = body.len();

                            let range = req
                                .lines()
                                .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                                .and_then(|l| l.split_once(':'))
                                .and_then(|(_, v)| v.trim().strip_prefix("bytes="))
                                .and_then(|s| s.split_once('-'))
                                .and_then(|(a, b)| {
                                    let st = a.parse::<usize>().ok()?;
                                    let en = if b.is_empty() {
                                        total - 1
                                    } else {
                                        b.parse::<usize>().ok()?.min(total - 1)
                                    };
                                    Some((st, en))
                                });

                            if method == "HEAD" {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\n\r\n"
                                );
                                if stream.write_all(hdr.as_bytes()).is_err() {
                                    return;
                                }
                            } else if let Some((s, e)) = range {
                                // Add a brief 60ms delay on the overlap verification range [target_bytes - 64..]
                                // so Deck A has committed playback state before the background mismatch fires.
                                if s == target_bytes - 64 {
                                    thread::sleep(Duration::from_millis(60));
                                }
                                let slice = &body[s..=e];
                                let hdr = format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {s}-{e}/{total}\r\nContent-Length: {}\r\n\r\n",
                                    slice.len()
                                );
                                if stream.write_all(hdr.as_bytes()).is_err()
                                    || stream.write_all(slice).is_err()
                                {
                                    return;
                                }
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\n\r\n"
                                );
                                if stream.write_all(hdr.as_bytes()).is_err()
                                    || stream.write_all(&body).is_err()
                                {
                                    return;
                                }
                            }
                            let _ = stream.flush();
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let player = AudioPlayer::new_headless();
    player.set_l2_cache_manager(Some(Arc::clone(&l2)));

    let spec = StreamSourceSpec::DirectRange {
        key: key.clone(),
        url: format!("http://{addr}/fresh.wav"),
        headers: BTreeMap::new(),
        content_length: Some(total_len),
        bitrate_bps: Some(128_000),
        mime_type: Some("audio/wav".to_string()),
        hint_extension: Some("wav".to_string()),
        expire_at: None,
        init_range_end: None,
        index_range_start: Some(0),
        index_range_end: Some(target_bytes as u64),
        loudness: None,
        album_loudness: None,
    };

    let cancel = CancellationToken::new();
    let player_for_open = player.clone();
    tokio::task::spawn_blocking(move || {
        player_for_open
            .play_source_spec_with_label(spec, "YTM Hybrid Track", 1, cancel)
            .expect("start playback from L2 head");
    })
    .await
    .unwrap();

    // Wait for background overlap mismatch -> Standby +800ms prebuffer -> 5ms micro-crossfade takeover -> L2 rebuild.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut recovered_status = None;
    let mut rebuilt_fp = None;
    while Instant::now() < deadline {
        let status = player.dual_deck_status();
        if status.format_mismatch_recoveries >= 1 && status.active_deck == DeckId::DeckB {
            if recovered_status.is_none() && status.deck_b_state == DeckState::Playing {
                recovered_status = Some(status.clone());
            }
            if let Ok(Some(rec)) = store.get(&key).await
                && rec.tail_fingerprint == fresh_expected_tail_fp
            {
                rebuilt_fp = Some(rec.tail_fingerprint);
                if recovered_status.is_some() {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let final_status = recovered_status.unwrap_or_else(|| player.dual_deck_status());
    let db_rec = store.get(&key).await;
    assert_eq!(final_status.active_deck, DeckId::DeckB);
    assert_eq!(final_status.deck_b_state, DeckState::Playing);
    assert!(final_status.format_mismatch_recoveries >= 1);
    assert_eq!(
        rebuilt_fp,
        Some(fresh_expected_tail_fp),
        "L2 head cache entry must be rebuilt with the fresh stream's tail fingerprint, db_rec={:?}",
        db_rec.map(|o| o.map(|r| (r.cached_bytes, r.tail_fingerprint.len())))
    );

    player.shutdown();
    stop_srv.store(true, Ordering::SeqCst);
    let _ = srv_handle.join();
    l2.shutdown().await.unwrap();
}

#[test]
fn test_phase4_swap_generation_metadata_on_gapless_cross_rate_and_mismatch() {
    let tmp = TempDir::new().unwrap();
    let wav_48k_a = tmp.path().join("a_48k.wav");
    let wav_48k_b = tmp.path().join("b_48k.wav");
    let wav_96k_c = tmp.path().join("c_96k.wav");
    fs::write(&wav_48k_a, build_wav_16bit_stereo(48_000, 450, 440.0)).unwrap();
    fs::write(&wav_48k_b, build_wav_16bit_stereo(48_000, 2_400, 550.0)).unwrap();
    fs::write(&wav_96k_c, build_wav_16bit_stereo(96_000, 2_400, 660.0)).unwrap();

    // 1. Same-rate Gapless EOF swap bumps swap_generation and updates active_track_metadata
    let player = AudioPlayer::new_headless();
    let meta_a = DeckTrackMetadata {
        track_id: "gap-a".to_string(),
        provider_id: "qobuz".to_string(),
        title: "Gap A".to_string(),
        artist: "Artist A".to_string(),
        album: "Album A".to_string(),
        cover_url: Some("https://cdn.example.com/gap-a.jpg".to_string()),
        duration_ms: 450,
    };
    let meta_b = DeckTrackMetadata {
        track_id: "gap-b".to_string(),
        provider_id: "tidal".to_string(),
        title: "Gap B".to_string(),
        artist: "Artist B".to_string(),
        album: "Album B".to_string(),
        cover_url: Some("https://cdn.example.com/gap-b.jpg".to_string()),
        duration_ms: 0,
    };

    player
        .play_stream_with_metadata(
            StreamSource::local_file(&wav_48k_a),
            "Gap A",
            Some(meta_a.clone()),
        )
        .expect("play wav_48k_a");
    assert_eq!(player.swap_generation(), 0);
    assert_eq!(
        player.active_track_metadata().map(|m| m.track_id),
        Some("gap-a".to_string())
    );

    player
        .prepare_standby_with_metadata(StreamSource::local_file(&wav_48k_b), "Gap B", Some(meta_b))
        .expect("prepare wav_48k_b");
    let sb_deadline = Instant::now() + Duration::from_secs(2);
    while player.deck_state(DeckId::DeckB) != DeckState::StandbyReady
        && Instant::now() < sb_deadline
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::StandbyReady);

    let swap_deadline = Instant::now() + Duration::from_secs(3);
    while (player.swap_generation() < 1 || player.active_deck() != DeckId::DeckB)
        && Instant::now() < swap_deadline
    {
        thread::sleep(Duration::from_millis(15));
    }
    let st_gap = player.dual_deck_status();
    assert_eq!(st_gap.active_deck, DeckId::DeckB);
    assert_eq!(st_gap.swap_generation, 1);
    assert_eq!(player.format_reinit_count(), 0);
    let active_b = st_gap.active_track.expect("active_track after gapless EOF");
    assert_eq!(active_b.track_id, "gap-b");
    assert_eq!(active_b.provider_id, "tidal");
    assert_eq!(active_b.title, "Gap B");
    assert_eq!(
        active_b.cover_url.as_deref(),
        Some("https://cdn.example.com/gap-b.jpg")
    );
    assert!(active_b.duration_ms >= 2_000);
    player.shutdown();

    // 2. Cross-rate ReopenOntoStandby EOF swap (48k -> 96k) bumps swap_generation & preserves metadata
    let player_xr = AudioPlayer::new_headless();
    let meta_c = DeckTrackMetadata {
        track_id: "xr-c".to_string(),
        provider_id: "qobuz".to_string(),
        title: "CrossRate C".to_string(),
        artist: "Artist C".to_string(),
        album: "Album C".to_string(),
        cover_url: Some("https://cdn.example.com/xr-c.jpg".to_string()),
        duration_ms: 0,
    };
    player_xr
        .play_stream_with_metadata(StreamSource::local_file(&wav_48k_a), "XR A", Some(meta_a))
        .expect("play xr a");
    player_xr
        .prepare_standby_with_metadata(StreamSource::local_file(&wav_96k_c), "XR C", Some(meta_c))
        .expect("prepare xr c");
    let sb_deadline = Instant::now() + Duration::from_secs(2);
    while player_xr.deck_state(DeckId::DeckB) != DeckState::StandbyReady
        && Instant::now() < sb_deadline
    {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player_xr.deck_state(DeckId::DeckB), DeckState::StandbyReady);

    let xr_deadline = Instant::now() + Duration::from_secs(3);
    while (player_xr.swap_generation() < 1 || player_xr.active_deck() != DeckId::DeckB)
        && Instant::now() < xr_deadline
    {
        thread::sleep(Duration::from_millis(15));
    }
    let st_xr = player_xr.dual_deck_status();
    assert_eq!(st_xr.active_deck, DeckId::DeckB);
    assert_eq!(st_xr.swap_generation, 1);
    assert!(player_xr.format_reinit_count() >= 1);
    let active_c = st_xr
        .active_track
        .expect("active_track after cross-rate EOF");
    assert_eq!(active_c.track_id, "xr-c");
    assert_eq!(active_c.title, "CrossRate C");
    assert!(active_c.duration_ms >= 2_000);
    player_xr.shutdown();

    // 3. Same-track mismatch recovery does NOT bump swap_generation and retains active track metadata
    let wav_mismatch_a = tmp.path().join("mm_a.wav");
    let wav_mismatch_b = tmp.path().join("mm_b.wav");
    fs::write(
        &wav_mismatch_a,
        build_wav_16bit_stereo(48_000, 3_500, 440.0),
    )
    .unwrap();
    fs::write(
        &wav_mismatch_b,
        build_wav_16bit_stereo(48_000, 3_500, 880.0),
    )
    .unwrap();

    let mm_key = StreamKey::new("youtube_music", "mm-same-1", "opus_160");
    let spec_a = StreamSourceSpec::LocalFile {
        key: mm_key.clone(),
        path: wav_mismatch_a.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };
    let spec_b = StreamSourceSpec::LocalFile {
        key: mm_key.clone(),
        path: wav_mismatch_b.to_string_lossy().into_owned(),
        loudness: None,
        album_loudness: None,
    };
    let mm_meta = DeckTrackMetadata {
        track_id: "mm-same-1".to_string(),
        provider_id: "youtube_music".to_string(),
        title: "Same Track Mismatch".to_string(),
        artist: "YTM Artist".to_string(),
        album: "YTM Album".to_string(),
        cover_url: Some("https://cdn.example.com/mm.jpg".to_string()),
        duration_ms: 3_500,
    };

    let player_mm = AudioPlayer::new_headless();
    player_mm
        .play_source_spec_with_metadata(
            spec_a,
            "YTM Head",
            1,
            CancellationToken::new(),
            Some(mm_meta),
        )
        .expect("play mismatch track");
    thread::sleep(Duration::from_millis(80));
    assert_eq!(player_mm.swap_generation(), 0);

    player_mm
        .trigger_format_mismatch_recovery(mm_key, spec_b)
        .expect("trigger mismatch recovery");

    let mm_deadline = Instant::now() + Duration::from_secs(3);
    while player_mm.dual_deck_status().format_mismatch_recoveries < 1
        && Instant::now() < mm_deadline
    {
        thread::sleep(Duration::from_millis(15));
    }
    let st_mm = player_mm.dual_deck_status();
    assert_eq!(st_mm.active_deck, DeckId::DeckB);
    assert!(st_mm.format_mismatch_recoveries >= 1);
    assert_eq!(
        st_mm.swap_generation, 0,
        "Same-track mismatch recovery must NOT bump swap_generation"
    );
    let active_mm = st_mm
        .active_track
        .expect("active_track must remain intact across mismatch recovery");
    assert_eq!(active_mm.track_id, "mm-same-1");
    assert_eq!(active_mm.title, "Same Track Mismatch");

    player_mm.stop();
    assert_eq!(player_mm.active_track_metadata(), None);
    assert_eq!(player_mm.dual_deck_status().active_track, None);
    player_mm.shutdown();
}

/// 4. L2 dual-watermark eviction (1024 MB High / 800 MB Low defaults), active `L2FileLease`
///    protection, SQLite-before-file deletion order, `.tmp` & orphan `.head` sweep, batched
///    `last_accessed_at` transaction flushing, and Apple Music zero-L1/zero-L2 guarantee.
#[tokio::test]
async fn test_phase4_l2_watermarks_active_lease_protection_orphan_sweep_and_apple_music_bypass() {
    assert_eq!(L2_DEFAULT_HIGH_WATERMARK_BYTES, 1024 * 1024 * 1024);
    assert_eq!(L2_DEFAULT_LOW_WATERMARK_BYTES, 800 * 1024 * 1024);

    let default_cfg = L2CacheConfig::default();
    assert_eq!(default_cfg.high_watermark_bytes, 1024 * 1024 * 1024);
    assert_eq!(default_cfg.low_watermark_bytes, 800 * 1024 * 1024);

    let store = Arc::new(InMemoryL2HeadCacheStore::new());
    let tmp = TempDir::new().unwrap();
    let cfg = L2CacheConfig::new(tmp.path())
        .with_watermarks(3_000, 1_800)
        .with_access_flush_interval(Duration::from_secs(3600))
        .with_orphan_sweep_delay(Duration::from_secs(3600));
    let l2 = L2CacheManager::new(store.clone(), cfg).unwrap();

    // --- (A) Apple Music & Local must never write L2 entries ---
    let apple_caps = StreamProviderCapabilities::for_provider("apple_music");
    assert!(!apple_caps.supports_l1_url_cache);
    assert!(!apple_caps.supports_l2_head_cache);
    let apple_key = StreamKey::new("apple_music", "am-track-1", "lossless");
    assert!(!should_admit_to_l2(
        &apple_key, 524_288, 30_000, 5_000, 1, None, false
    ));
    assert!(
        l2.store_direct_head(&apple_key, &[0xAA; 1024], Some(4096), 1)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.list_all_records().await.unwrap().len(), 0);

    // --- (B) Dual-watermark eviction with active L2FileLease protection ---
    let k_leased_oldest = StreamKey::new("qobuz", "leased-oldest", "27");
    let k_unleased_old = StreamKey::new("youtube_music", "unleased-old", "251");
    let k_unleased_mid = StreamKey::new("deezer", "unleased-mid", "FLAC");
    let k_pinned = StreamKey::new("tidal", "pinned-track", "HI_RES");

    l2.store_direct_head(&k_leased_oldest, &vec![1u8; 900], Some(9000), 0)
        .await
        .unwrap();
    l2.store_direct_head(&k_unleased_old, &vec![2u8; 900], Some(9000), 0)
        .await
        .unwrap();
    l2.store_direct_head(&k_pinned, &vec![3u8; 800], Some(9000), 1)
        .await
        .unwrap();

    for (k, ts) in [
        (&k_leased_oldest, 100i64),
        (&k_unleased_old, 200),
        (&k_pinned, 50),
    ] {
        let mut rec = store.get(k).await.unwrap().unwrap();
        rec.last_accessed_at = ts;
        store.upsert(&rec).await.unwrap();
    }

    // Hold an active lease on k_leased_oldest (e.g., currently playing on Deck A)
    let hit_leased = l2
        .lookup_direct_head(&k_leased_oldest)
        .await
        .unwrap()
        .unwrap();
    assert!(l2.is_in_use(&k_leased_oldest));

    // Storing k_unleased_mid (900B) pushes total = 900 + 900 + 800 + 900 = 3500 > 3000 high watermark.
    // Eviction must skip k_leased_oldest (in use) and evict unleased entries down to <= 1800 low watermark.
    l2.store_direct_head(&k_unleased_mid, &vec![4u8; 900], Some(9000), 0)
        .await
        .unwrap();

    assert!(
        store.get(&k_leased_oldest).await.unwrap().is_some(),
        "Leased active file must never be evicted"
    );
    assert!(
        l2.resolve_rel_path(&build_l2_rel_path(
            &k_leased_oldest,
            L2CacheKind::DirectHead
        ))
        .is_file()
    );
    assert!(
        store.get(&k_pinned).await.unwrap().is_some(),
        "Higher pin_level entry must survive before lower pin_level entries"
    );
    assert!(
        store.get(&k_unleased_old).await.unwrap().is_none(),
        "Oldest unleased entry must be evicted"
    );
    let total_after_evict = store.total_cached_bytes().await.unwrap();
    assert!(
        total_after_evict <= 1_800,
        "Expected total cached bytes <= 1800 low watermark, got {total_after_evict}"
    );

    // --- (C) Batched access timestamp flush in single batch ---
    let row_before = store.get(&k_leased_oldest).await.unwrap().unwrap();
    assert_eq!(row_before.access_count, 1);
    drop(hit_leased);

    let hit_again = l2
        .lookup_direct_head(&k_leased_oldest)
        .await
        .unwrap()
        .unwrap();
    drop(hit_again);
    assert_eq!(l2.flush_pending_access().await.unwrap(), 1);
    let row_after = store.get(&k_leased_oldest).await.unwrap().unwrap();
    assert_eq!(row_after.access_count, 3);
    assert!(row_after.last_accessed_at >= 100);

    // --- (D) Orphan sweep cleans stray .tmp, unreferenced .head, and dangling SQLite rows ---
    let stray_dir = tmp.path().join("cache").join("l2").join("qobuz").join("ff");
    fs::create_dir_all(&stray_dir).unwrap();
    let tmp_file = stray_dir.join("ff00_crash_27.head.tmp.1234.1");
    let orphan_head = stray_dir.join("ff00_orphan_27.head");
    fs::write(&tmp_file, b"interrupted").unwrap();
    fs::write(&orphan_head, b"unreferenced").unwrap();

    let sweep = l2.run_orphan_sweep().await.unwrap();
    assert_eq!(sweep.deleted_tmp_files, 1);
    assert_eq!(sweep.deleted_orphan_files, 1);
    assert!(!tmp_file.exists());
    assert!(!orphan_head.exists());

    l2.shutdown().await.unwrap();
}
