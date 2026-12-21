use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blowfish::Blowfish;
use bytes::Bytes;
use cbc::Encryptor;
use cipher::inout::InOutBuf;
use cipher::{BlockModeEncrypt, KeyIvInit};
use core_audio::network_monitor::{
    FingerprintProvider, NETWORK_EPOCH_RESET_PROVIDERS, NetworkFingerprint, NetworkMonitor,
    NetworkMonitorConfig, is_vpn_interface_name,
};
use core_audio::streaming::decrypting_stream::{DEEZER_BLOWFISH_IV, derive_deezer_blowfish_key};
use core_audio::streaming::{
    BlockingStreamBridge, ByteStreamSource, ChunkedStreamProxy, DEEZER_ALIGNED_CHUNK_SIZE,
    DEFAULT_DEEZER_BLOCK_SIZE, DEFAULT_DEEZER_STRIDE, DEFAULT_REFRESH_403_BACKOFFS,
    DecryptingByteStream, HttpRequestSpec, HttpResponseData, SegmentedStreamProxy, StreamError,
    StreamHttpConfig, StreamHttpTransport, StreamRefreshHandler, StreamRefreshOutcome,
    StreamRefreshRequest, current_network_epoch, drop_idle_http_connections, shared_http_client,
    shared_http_client_generation, subscribe_network_epoch,
};
use core_types::{ManifestFormat, StreamCipher, StreamKey, StreamSourceSpec};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, HeaderValue};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

/// Process-wide test barrier: normal tests acquire a shared `read()` lock so they run in parallel,
/// while tests asserting on global `network_epoch` or `active_in_flight_downloads() == 0` acquire
/// an exclusive `write()` lock for deterministic isolation.
static GLOBAL_NET_TEST_GUARD: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

fn deterministic_payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(37).wrapping_add(seed as usize)) & 0xFF) as u8)
        .collect()
}

fn encrypt_deezer_payload(plaintext: &[u8], track_id: &str) -> Vec<u8> {
    let key = derive_deezer_blowfish_key(track_id);
    let mut encrypted = plaintext.to_vec();
    for (idx, block) in encrypted.chunks_mut(DEFAULT_DEEZER_BLOCK_SIZE).enumerate() {
        if block.len() == DEFAULT_DEEZER_BLOCK_SIZE && idx % DEFAULT_DEEZER_STRIDE == 0 {
            let mut enc = Encryptor::<Blowfish>::new_from_slices(&key, &DEEZER_BLOWFISH_IV)
                .expect("blowfish init");
            let (blocks, _) = InOutBuf::from(block).into_chunks();
            enc.encrypt_blocks_inout(blocks);
        }
    }
    encrypted
}

fn ok_range_response(
    url: &str,
    body: &[u8],
    range: Option<(u64, u64)>,
    reported_total: Option<u64>,
    read_body: bool,
) -> HttpResponseData {
    let actual_total = body.len() as u64;
    let total = reported_total.unwrap_or(actual_total);
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));

    if let Some((start, end)) = range {
        let clamped_end = end.min(actual_total.saturating_sub(1));
        let slice = if start < actual_total {
            &body[start as usize..=clamped_end as usize]
        } else {
            &[]
        };
        headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{clamped_end}/{total}")).unwrap(),
        );
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&slice.len().to_string()).unwrap(),
        );
        HttpResponseData {
            status: 206,
            final_url: url.to_string(),
            headers,
            content_length: Some(slice.len() as u64),
            content_range_total: Some(total),
            body: if read_body {
                Bytes::copy_from_slice(slice)
            } else {
                Bytes::new()
            },
        }
    } else {
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&total.to_string()).unwrap(),
        );
        HttpResponseData {
            status: 200,
            final_url: url.to_string(),
            headers,
            content_length: Some(total),
            content_range_total: None,
            body: if read_body {
                Bytes::copy_from_slice(body)
            } else {
                Bytes::new()
            },
        }
    }
}

fn status_response(url: &str, status: u16) -> HttpResponseData {
    HttpResponseData {
        status,
        final_url: url.to_string(),
        headers: HeaderMap::new(),
        content_length: Some(0),
        content_range_total: None,
        body: Bytes::new(),
    }
}

type TransportFn =
    dyn Fn(HttpRequestSpec, bool) -> Result<HttpResponseData, StreamError> + Send + Sync;

struct FnTransport {
    func: Arc<TransportFn>,
}

impl FnTransport {
    fn new<F>(f: F) -> Arc<Self>
    where
        F: Fn(HttpRequestSpec, bool) -> Result<HttpResponseData, StreamError>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self { func: Arc::new(f) })
    }
}

#[async_trait]
impl StreamHttpTransport for FnTransport {
    async fn execute(
        &self,
        req: HttpRequestSpec,
        read_body: bool,
        _config: &StreamHttpConfig,
        cancel: &CancellationToken,
    ) -> Result<HttpResponseData, StreamError> {
        if cancel.is_cancelled() {
            return Err(StreamError::Cancelled);
        }
        (self.func)(req, read_body)
    }
}

type RefreshFn =
    dyn Fn(StreamRefreshRequest) -> Result<StreamRefreshOutcome, StreamError> + Send + Sync;

struct RecordingRefreshHandler {
    calls: Arc<Mutex<Vec<StreamRefreshRequest>>>,
    delay: Duration,
    func: Arc<RefreshFn>,
}

impl RecordingRefreshHandler {
    fn new<F>(f: F) -> Arc<Self>
    where
        F: Fn(StreamRefreshRequest) -> Result<StreamRefreshOutcome, StreamError>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            delay: Duration::ZERO,
            func: Arc::new(f),
        })
    }

    fn with_delay<F>(delay: Duration, f: F) -> Arc<Self>
    where
        F: Fn(StreamRefreshRequest) -> Result<StreamRefreshOutcome, StreamError>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            delay,
            func: Arc::new(f),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn recorded(&self) -> Vec<StreamRefreshRequest> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl StreamRefreshHandler for RecordingRefreshHandler {
    async fn refresh_after_403(
        &self,
        req: StreamRefreshRequest,
        cancel: &CancellationToken,
    ) -> Result<StreamRefreshOutcome, StreamError> {
        self.calls.lock().unwrap().push(req.clone());
        if !self.delay.is_zero() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(StreamError::Cancelled),
                _ = tokio::time::sleep(self.delay) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(StreamError::Cancelled);
        }
        (self.func)(req)
    }
}

fn build_dash_mpd(base_prefix: &str, seg_count: usize, codecs: &str, mime: &str) -> String {
    let mut seg_urls = String::new();
    for i in 0..seg_count {
        seg_urls.push_str(&format!(
            "          <SegmentURL media=\"{base_prefix}/seg_{i}.m4s\"/>\n"
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT{dur}S">
  <Period>
    <AdaptationSet mimeType="{mime}">
      <Representation id="flac-hires" bandwidth="1411000" mimeType="{mime}" codecs="{codecs}">
        <SegmentList timescale="1000" duration="4000">
          <Initialization sourceURL="{base_prefix}/init.mp4"/>
{seg_urls}        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        dur = seg_count * 4,
    )
}

// ---------------------------------------------------------------------------
// Test 1: HTTP 401 -> StreamError::AuthRequired (NEVER triggers 403 refresh)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_http_401_strict_auth_required_never_triggers_403_refresh() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let refresh = RecordingRefreshHandler::new(|_| {
        panic!("refresh_after_403 must NEVER be called for HTTP 401");
    });

    let transport_401 = FnTransport::new(|req, _| Ok(status_response(&req.url, 401)));

    // 1a. ChunkedStreamProxy with unknown content_length (probe_content_length path)
    let proxy_probe = ChunkedStreamProxy::with_transport(
        "https://cdn.example.com/track.flac",
        &BTreeMap::new(),
        None,
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
        transport_401.clone(),
    )
    .unwrap()
    .with_refresh_context(
        StreamKey::new("qobuz", "t-401-probe", "27"),
        refresh.clone(),
        false,
    );
    let mut buf = [0u8; 64];
    let err = proxy_probe.read_at(0, &mut buf).await.unwrap_err();
    assert_eq!(
        err,
        StreamError::AuthRequired {
            provider_id: "qobuz".to_string(),
            status: 401
        }
    );

    // 1b. ChunkedStreamProxy with known content_length (fetch_range_chunk path + BlockingStreamBridge)
    let proxy_fetch = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/track.flac",
            &BTreeMap::new(),
            Some(4096),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport_401.clone(),
        )
        .unwrap()
        .with_refresh_context(
            StreamKey::new("tidal", "t-401-fetch", "HI_RES_LOSSLESS"),
            refresh.clone(),
            false,
        ),
    );
    let mut bridge = BlockingStreamBridge::new(proxy_fetch).unwrap();
    let (io_kind, typed_err, second_take) = tokio::task::spawn_blocking(move || {
        let mut b = [0u8; 64];
        let io_err = bridge.read(&mut b).unwrap_err();
        let typed = bridge.take_last_stream_error();
        let second = bridge.take_last_stream_error();
        (io_err.kind(), typed, second)
    })
    .await
    .unwrap();
    assert_eq!(io_kind, ErrorKind::PermissionDenied);
    assert_eq!(
        typed_err,
        Some(StreamError::AuthRequired {
            provider_id: "tidal".to_string(),
            status: 401
        })
    );
    assert_eq!(second_take, None);

    // 1c. SegmentedStreamProxy during manifest open
    let seg_open_err = SegmentedStreamProxy::open_with_refresh(
        "https://cdn.example.com/manifest.mpd",
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
        transport_401.clone(),
        StreamHttpConfig::default(),
        CancellationToken::new(),
        Some(StreamKey::new("tidal", "t-401-mpd", "HI_RES")),
        Some(refresh.clone()),
        false,
        [Duration::from_millis(10), Duration::from_millis(20)],
        subscribe_network_epoch(),
    )
    .await
    .err()
    .expect("expected 401 open failure");
    assert_eq!(
        seg_open_err,
        StreamError::AuthRequired {
            provider_id: "tidal".to_string(),
            status: 401
        }
    );

    // 1d. SegmentedStreamProxy during segment fetch
    let mpd = build_dash_mpd("https://cdn.example.com/v1", 2, "flac", "audio/mp4");
    let seg_proxy = SegmentedStreamProxy::from_mpd_xml(
        &mpd,
        None,
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
    )
    .unwrap()
    .with_transport(transport_401)
    .with_refresh_context(
        StreamKey::new("tidal", "t-401-seg", "HI_RES"),
        refresh.clone(),
        false,
    );
    let err = seg_proxy.read_at(0, &mut buf).await.unwrap_err();
    assert_eq!(
        err,
        StreamError::AuthRequired {
            provider_id: "tidal".to_string(),
            status: 401
        }
    );

    assert_eq!(refresh.call_count(), 0);
}

// ---------------------------------------------------------------------------
// Test 2: ChunkedStreamProxy 403 & 410 in-place healing without error/EOF
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_chunked_403_and_410_inplace_self_healing_without_error_or_eof() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let payload = Arc::new(deterministic_payload(4096 * 4, 17));
    let total_len = payload.len() as u64;
    let seen_tokens = Arc::new(Mutex::new(Vec::<String>::new()));

    let p_clone = Arc::clone(&payload);
    let t_clone = Arc::clone(&seen_tokens);
    let transport = FnTransport::new(move |req, read_body| {
        if let Some(tok) = req
            .headers
            .get("x-stream-token")
            .and_then(|v| v.to_str().ok())
        {
            t_clone.lock().unwrap().push(tok.to_string());
        }
        let start = req.range.map(|(s, _)| s).unwrap_or(0);
        // v1 succeeds for chunk 0 (offset 0), then expires with 403 for offset >= 4096.
        if req.url.contains("/v1") && start >= 4096 {
            return Ok(status_response(&req.url, 403));
        }
        // v2 succeeds for chunk 1 (4096), then expires with 410 for offset >= 8192.
        if req.url.contains("/v2") && start >= 8192 {
            return Ok(status_response(&req.url, 410));
        }
        Ok(ok_range_response(
            &req.url, &p_clone, req.range, None, read_body,
        ))
    });

    let refresh = RecordingRefreshHandler::new(move |req| {
        let (next_url, next_token) = if req.failed_url.contains("/v1") {
            assert_eq!(req.status_code, 403);
            assert_eq!(req.attempt, 1);
            ("https://cdn.example.com/v2/audio.flac", "tok-v2")
        } else {
            assert_eq!(req.status_code, 410);
            assert_eq!(req.attempt, 1);
            ("https://cdn.example.com/v3/audio.flac", "tok-v3")
        };
        let mut hdrs = BTreeMap::new();
        hdrs.insert("x-stream-token".to_string(), next_token.to_string());
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: next_url.to_string(),
                headers: hdrs,
                content_length: Some(total_len),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });

    let mut init_headers = BTreeMap::new();
    init_headers.insert("x-stream-token".to_string(), "tok-v1".to_string());

    let proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/v1/audio.flac",
            &init_headers,
            Some(total_len),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport,
        )
        .unwrap()
        .with_chunk_size(4096)
        .with_initial_chunk_size(4096)
        .with_refresh_context(
            StreamKey::new("qobuz", "track-403-410", "27"),
            refresh.clone(),
            false,
        )
        .with_refresh_backoffs([Duration::from_millis(15), Duration::from_millis(30)]),
    );

    let proxy_ref = Arc::clone(&proxy);
    let mut bridge = BlockingStreamBridge::new(proxy).unwrap();
    let full = tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(total_len as usize);
        let mut tmp = [0u8; 1024];
        loop {
            let n = bridge
                .read(&mut tmp)
                .expect("continuous read without error");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(bridge.take_last_stream_error(), None);
        out
    })
    .await
    .unwrap();

    assert_eq!(full, *payload);
    assert_eq!(
        proxy_ref.current_url(),
        "https://cdn.example.com/v3/audio.flac"
    );
    assert_eq!(refresh.call_count(), 2);
    let toks = seen_tokens.lock().unwrap().clone();
    assert!(toks.iter().any(|t| t == "tok-v1"));
    assert!(toks.iter().any(|t| t == "tok-v2"));
    assert!(toks.iter().any(|t| t == "tok-v3"));
}

// ---------------------------------------------------------------------------
// Test 3: DecryptingByteStream wrapping ChunkedStreamProxy heals 403 bit-exact
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_decrypting_stream_403_inplace_healing_bit_exact() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let track_id = "987654321";
    let total = 6144 * 3 + 777;
    let plaintext = deterministic_payload(total, 53);
    let encrypted = Arc::new(encrypt_deezer_payload(&plaintext, track_id));

    let enc_clone = Arc::clone(&encrypted);
    let transport = FnTransport::new(move |req, read_body| {
        let start = req.range.map(|(s, _)| s).unwrap_or(0);
        if req.url.contains("/v1") && start >= 6144 {
            return Ok(status_response(&req.url, 403));
        }
        Ok(ok_range_response(
            &req.url, &enc_clone, req.range, None, read_body,
        ))
    });

    let refresh = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::EncryptedRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.deezer.example/v2/song.flac".to_string(),
                headers: BTreeMap::new(),
                content_length: Some(total as u64),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                cipher: StreamCipher::DeezerBlowfish {
                    track_id: track_id.to_string(),
                    block_size: 2048,
                    stride: 3,
                },
                loudness: None,
                album_loudness: None,
            },
        ))
    });

    let proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.deezer.example/v1/song.flac",
            &BTreeMap::new(),
            Some(total as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport,
        )
        .unwrap()
        .with_chunk_size(6144)
        .with_initial_chunk_size(6144)
        .with_range_alignment(6144)
        .with_expected_kind("encrypted_range")
        .with_refresh_context(
            StreamKey::new("deezer", track_id, "FLAC"),
            refresh.clone(),
            false,
        )
        .with_refresh_backoffs([Duration::from_millis(10), Duration::from_millis(20)]),
    );
    assert_eq!(DEEZER_ALIGNED_CHUNK_SIZE % 6144, 0);

    let decrypting = Arc::new(DecryptingByteStream::new(proxy, track_id).unwrap());
    let mut bridge = BlockingStreamBridge::new(decrypting).unwrap();

    let expected = plaintext.clone();
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(total);
        let mut chunk = [0u8; 1500];
        loop {
            let n = bridge
                .read(&mut chunk)
                .expect("decrypted read succeeds after 403");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(out, expected);

        // Seek back across the healing boundary and verify exact decrypted bytes
        bridge.seek(SeekFrom::Start(6144 + 500)).unwrap();
        let mut seek_buf = [0u8; 4096];
        let n = bridge.read(&mut seek_buf).unwrap();
        assert_eq!(n, 4096);
        assert_eq!(&seek_buf[..], &expected[6144 + 500..6144 + 500 + 4096]);
    })
    .await
    .unwrap();

    assert_eq!(refresh.call_count(), 1);
}

// ---------------------------------------------------------------------------
// Test 4: SegmentedStreamProxy 403/410 self-healing preserves window & init
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_segmented_dash_403_and_410_inplace_healing_preserves_window_and_init() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let init_bytes = Arc::new(deterministic_payload(512, 1));
    let segs: Arc<Vec<Vec<u8>>> = Arc::new(vec![
        deterministic_payload(1024, 10),
        deterministic_payload(1024, 20),
        deterministic_payload(1024, 30),
        deterministic_payload(1024, 40),
    ]);
    let init_fetches = Arc::new(AtomicUsize::new(0));

    let mpd_v1 = build_dash_mpd("https://dash.example.com/v1", 4, "flac", "audio/mp4");
    let mpd_v2 = build_dash_mpd("https://dash.example.com/v2", 4, "flac", "audio/mp4");
    let mpd_v3 = build_dash_mpd("https://dash.example.com/v3", 4, "flac", "audio/mp4");

    let ib = Arc::clone(&init_bytes);
    let sg = Arc::clone(&segs);
    let inf = Arc::clone(&init_fetches);
    let mpd_v1_c = mpd_v1.clone();
    let transport = FnTransport::new(move |req, read_body| {
        if req.url == "https://dash.example.com/v0/manifest.mpd" {
            return Ok(status_response(&req.url, 403));
        }
        if req.url == "https://dash.example.com/v1/manifest.mpd" {
            return Ok(ok_range_response(
                &req.url,
                mpd_v1_c.as_bytes(),
                None,
                None,
                read_body,
            ));
        }
        if req.url.ends_with("/init.mp4") {
            inf.fetch_add(1, Ordering::SeqCst);
            return Ok(ok_range_response(&req.url, &ib, None, None, read_body));
        }
        if req.url == "https://dash.example.com/v1/seg_1.m4s" {
            return Ok(status_response(&req.url, 403));
        }
        if req.url == "https://dash.example.com/v2/seg_2.m4s" {
            return Ok(status_response(&req.url, 410));
        }
        for i in 0..4 {
            if req.url.ends_with(&format!("/seg_{i}.m4s")) {
                return Ok(ok_range_response(&req.url, &sg[i], None, None, read_body));
            }
        }
        Ok(status_response(&req.url, 404))
    });

    let mpd_v2_c = mpd_v2.clone();
    let mpd_v3_c = mpd_v3.clone();
    let refresh = RecordingRefreshHandler::new(move |req| {
        let next_manifest = if req.failed_url.contains("/v0/") {
            "https://dash.example.com/v1/manifest.mpd".to_string()
        } else if req.failed_url.contains("/v1/") {
            mpd_v2_c.clone()
        } else {
            mpd_v3_c.clone()
        };
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::SegmentedManifest {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                manifest_url_or_xml: next_manifest,
                format: ManifestFormat::Dash,
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/mp4".to_string()),
                expire_at: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });

    let proxy = Arc::new(
        SegmentedStreamProxy::open_with_refresh(
            "https://dash.example.com/v0/manifest.mpd",
            &BTreeMap::new(),
            Some("mp4".to_string()),
            Some("audio/mp4".to_string()),
            transport,
            StreamHttpConfig::default(),
            CancellationToken::new(),
            Some(StreamKey::new("tidal", "dash-403-410", "HI_RES")),
            Some(refresh.clone()),
            false,
            [Duration::from_millis(10), Duration::from_millis(20)],
            subscribe_network_epoch(),
        )
        .await
        .expect("initial 403 on manifest.mpd should self-heal")
        .with_prefetch_ahead(0),
    );

    let mut expected = Vec::new();
    expected.extend_from_slice(&init_bytes);
    for s in segs.iter() {
        expected.extend_from_slice(s);
    }

    let mut bridge = BlockingStreamBridge::new(proxy).unwrap();
    let full = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 700];
        loop {
            let n = bridge
                .read(&mut buf)
                .expect("continuous DASH read succeeds");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(bridge.take_last_stream_error(), None);
        out
    })
    .await
    .unwrap();

    assert_eq!(full, expected);
    // 1 refresh for initial v0 manifest.mpd + 1 for v1 seg_1 (403) + 1 for v2 seg_2 (410)
    assert_eq!(refresh.call_count(), 3);
    // Init segment was pinned and NEVER re-fetched during segment healing
    assert_eq!(init_fetches.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// Test 5: Concurrent foreground 403s coalesce via local CAS into 1 refresh
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_concurrent_403_cas_coalescing_single_refresh_call() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let payload = Arc::new(deterministic_payload(4096 * 4, 91));
    let total_len = payload.len() as u64;

    let p_clone = Arc::clone(&payload);
    let transport = FnTransport::new(move |req, read_body| {
        if req.url.contains("/v1/") {
            return Ok(status_response(&req.url, 403));
        }
        Ok(ok_range_response(
            &req.url, &p_clone, req.range, None, read_body,
        ))
    });

    let refresh = RecordingRefreshHandler::with_delay(Duration::from_millis(45), move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.example.com/v2/concurrent.flac".to_string(),
                headers: BTreeMap::new(),
                content_length: Some(total_len),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });

    let proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/v1/concurrent.flac",
            &BTreeMap::new(),
            Some(total_len),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport,
        )
        .unwrap()
        .with_chunk_size(4096)
        .with_initial_chunk_size(4096)
        .with_refresh_context(
            StreamKey::new("qobuz", "cas-1", "27"),
            refresh.clone(),
            false,
        )
        .with_refresh_backoffs([Duration::from_millis(10), Duration::from_millis(20)]),
    );

    let mut handles = Vec::new();
    for chunk_idx in 0..4u64 {
        let p = Arc::clone(&proxy);
        let expected =
            payload[(chunk_idx as usize * 4096)..((chunk_idx as usize + 1) * 4096)].to_vec();
        handles.push(tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            let n = p.read_at(chunk_idx * 4096, &mut buf).await.unwrap();
            assert_eq!(n, 4096);
            assert_eq!(buf, expected);
        }));
    }
    for h in handles {
        h.await.unwrap();
    }

    assert_eq!(
        refresh.call_count(),
        1,
        "local CAS must coalesce 4 concurrent 403s into exactly 1 refresh_after_403 call"
    );
}

// ---------------------------------------------------------------------------
// Test 6: FormatChanged detection (MIME, content_length, Content-Range, MPD)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_format_changed_detection_and_bridge_typed_error() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    let payload = Arc::new(deterministic_payload(8192, 33));
    let total_len = payload.len() as u64;

    // 6a. MIME mismatch on refresh spec
    let transport_403 = FnTransport::new(|req, _| Ok(status_response(&req.url, 403)));
    let refresh_bad_mime = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.example.com/v2/track.m4a".to_string(),
                headers: BTreeMap::new(),
                content_length: Some(total_len),
                bitrate_bps: None,
                mime_type: Some("audio/mp4".to_string()),
                hint_extension: Some("m4a".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let proxy_mime = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/v1/track.flac",
            &BTreeMap::new(),
            Some(total_len),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport_403.clone(),
        )
        .unwrap()
        .with_refresh_context(
            StreamKey::new("qobuz", "fmt-mime", "27"),
            refresh_bad_mime,
            false,
        )
        .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]),
    );
    let mut bridge = BlockingStreamBridge::new(proxy_mime).unwrap();
    let (io_kind, typed) = tokio::task::spawn_blocking(move || {
        let mut b = [0u8; 64];
        let err = bridge.read(&mut b).unwrap_err();
        (err.kind(), bridge.take_last_stream_error())
    })
    .await
    .unwrap();
    assert_eq!(io_kind, ErrorKind::InvalidData);
    assert!(matches!(typed, Some(StreamError::FormatChanged(_))));

    // 6b. content_length mismatch in refreshed spec
    let refresh_bad_len = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.example.com/v2/track.flac".to_string(),
                headers: BTreeMap::new(),
                content_length: Some(total_len + 1024),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let proxy_len = ChunkedStreamProxy::with_transport(
        "https://cdn.example.com/v1/track.flac",
        &BTreeMap::new(),
        Some(total_len),
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
        transport_403,
    )
    .unwrap()
    .with_refresh_context(
        StreamKey::new("qobuz", "fmt-len", "27"),
        refresh_bad_len,
        false,
    )
    .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]);
    let mut buf = [0u8; 64];
    assert!(matches!(
        proxy_len.read_at(0, &mut buf).await,
        Err(StreamError::FormatChanged(_))
    ));

    // 6c. Post-resume HTTP Content-Range total mismatch (spec omitted content_length)
    let p_clone = Arc::clone(&payload);
    let transport_cr_mismatch = FnTransport::new(move |req, read_body| {
        if req.url.contains("/v1/") {
            return Ok(status_response(&req.url, 403));
        }
        Ok(ok_range_response(
            &req.url,
            &p_clone,
            req.range,
            Some(total_len + 4096),
            read_body,
        ))
    });
    let refresh_none_len = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.example.com/v2/track.flac".to_string(),
                headers: BTreeMap::new(),
                content_length: None,
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let proxy_cr = ChunkedStreamProxy::with_transport(
        "https://cdn.example.com/v1/track.flac",
        &BTreeMap::new(),
        Some(total_len),
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
        transport_cr_mismatch,
    )
    .unwrap()
    .with_refresh_context(
        StreamKey::new("youtube_music", "fmt-cr", "251"),
        refresh_none_len,
        true,
    )
    .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]);
    assert!(matches!(
        proxy_cr.read_at(0, &mut buf).await,
        Err(StreamError::FormatChanged(_))
    ));

    // 6d. SegmentedStreamProxy incompatible refreshed MPD (codec changed flac -> mp4a.40.2)
    let mpd_flac = build_dash_mpd("https://dash.example.com/v1", 3, "flac", "audio/mp4");
    let mpd_aac = build_dash_mpd("https://dash.example.com/v2", 3, "mp4a.40.2", "audio/mp4");
    let init_data = Arc::new(deterministic_payload(256, 7));
    let id_c = Arc::clone(&init_data);
    let seg_transport = FnTransport::new(move |req, read_body| {
        if req.url.ends_with("/init.mp4") {
            return Ok(ok_range_response(&req.url, &id_c, None, None, read_body));
        }
        Ok(status_response(&req.url, 403))
    });
    let seg_refresh = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::SegmentedManifest {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                manifest_url_or_xml: mpd_aac.clone(),
                format: ManifestFormat::Dash,
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/mp4".to_string()),
                expire_at: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let seg_proxy = SegmentedStreamProxy::from_mpd_xml(
        &mpd_flac,
        None,
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
    )
    .unwrap()
    .with_transport(seg_transport)
    .with_prefetch_ahead(0)
    .with_refresh_context(
        StreamKey::new("tidal", "fmt-mpd", "HI_RES"),
        seg_refresh,
        false,
    )
    .with_refresh_backoffs([Duration::from_millis(5), Duration::from_millis(10)]);
    let err = seg_proxy.read_at(256, &mut buf).await.unwrap_err();
    assert!(matches!(err, StreamError::FormatChanged(_)));
}

// ---------------------------------------------------------------------------
// Test 7: Retry cap = 2 with [300ms, 1000ms], cancel in backoff, bg prefetch
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_retry_cap_2_default_300ms_1000ms_backoff_and_cancel_and_bg_prefetch_isolation()
{
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    // 7a. Retry cap = 2 using real DEFAULT_REFRESH_403_BACKOFFS ([300ms, 1000ms])
    let always_403 = FnTransport::new(|req, _| Ok(status_response(&req.url, 403)));
    let counter = Arc::new(AtomicUsize::new(0));
    let c_clone = Arc::clone(&counter);
    let refresh_cap = RecordingRefreshHandler::new(move |req| {
        let n = c_clone.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: format!("https://cdn.example.com/v{}/track.flac", n + 1),
                headers: BTreeMap::new(),
                content_length: Some(4096),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    assert_eq!(
        DEFAULT_REFRESH_403_BACKOFFS,
        [Duration::from_millis(300), Duration::from_millis(1000)]
    );

    let proxy_cap = ChunkedStreamProxy::with_transport(
        "https://cdn.example.com/v1/track.flac",
        &BTreeMap::new(),
        Some(4096),
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
        always_403.clone(),
    )
    .unwrap()
    .with_refresh_context(
        StreamKey::new("qobuz", "cap-2", "27"),
        refresh_cap.clone(),
        false,
    );

    let started = Instant::now();
    let mut buf = [0u8; 64];
    let err = proxy_cap.read_at(0, &mut buf).await.unwrap_err();
    let elapsed = started.elapsed();

    assert_eq!(err, StreamError::HttpStatus(403));
    assert_eq!(refresh_cap.call_count(), 2);
    let attempts: Vec<u8> = refresh_cap.recorded().iter().map(|r| r.attempt).collect();
    assert_eq!(attempts, vec![1, 2]);
    assert!(
        elapsed >= Duration::from_millis(1200),
        "expected >= 1200ms total for 300ms + 1000ms backoffs, got {elapsed:?}"
    );

    // 7b. Cancellation aborts during backoff sleep immediately (< 250ms)
    let cancel_tok = CancellationToken::new();
    let proxy_cancel = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/v1/cancel.flac",
            &BTreeMap::new(),
            Some(4096),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            always_403,
        )
        .unwrap()
        .with_cancellation_token(cancel_tok.clone())
        .with_refresh_context(
            StreamKey::new("qobuz", "cancel-backoff", "27"),
            RecordingRefreshHandler::new(|_| panic!("should cancel before refresh")),
            false,
        ),
    );
    let tok_trigger = cancel_tok.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        tok_trigger.cancel();
    });
    let cancel_start = Instant::now();
    let err = proxy_cancel.read_at(0, &mut buf).await.unwrap_err();
    let cancel_elapsed = cancel_start.elapsed();
    assert_eq!(err, StreamError::Cancelled);
    assert!(
        cancel_elapsed < Duration::from_millis(250),
        "cancellation during 300ms backoff took too long: {cancel_elapsed:?}"
    );

    // 7c. Background read-ahead 403 must NOT invoke refresh_after_403; foreground read escalates & heals
    let payload = Arc::new(deterministic_payload(4096 * 3, 44));
    let bg_403_seen = Arc::new(AtomicBool::new(false));
    let p_c = Arc::clone(&payload);
    let bg_flag = Arc::clone(&bg_403_seen);
    let transport_bg = FnTransport::new(move |req, read_body| {
        let start = req.range.map(|(s, _)| s).unwrap_or(0);
        if req.url.contains("/v1/") && start >= 4096 {
            bg_flag.store(true, Ordering::SeqCst);
            return Ok(status_response(&req.url, 403));
        }
        Ok(ok_range_response(
            &req.url, &p_c, req.range, None, read_body,
        ))
    });
    let refresh_bg = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://cdn.example.com/v2/bg.flac".to_string(),
                headers: BTreeMap::new(),
                content_length: Some((4096 * 3) as u64),
                bitrate_bps: None,
                mime_type: Some("audio/flac".to_string()),
                hint_extension: Some("flac".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let proxy_bg = ChunkedStreamProxy::with_transport(
        "https://cdn.example.com/v1/bg.flac",
        &BTreeMap::new(),
        Some((4096 * 3) as u64),
        Some("flac".to_string()),
        Some("audio/flac".to_string()),
        transport_bg,
    )
    .unwrap()
    .with_chunk_size(4096)
    .with_initial_chunk_size(4096)
    .with_refresh_context(
        StreamKey::new("qobuz", "bg-403", "27"),
        refresh_bg.clone(),
        false,
    )
    .with_refresh_backoffs([Duration::from_millis(10), Duration::from_millis(20)]);

    // Sequential reads advancing past chunk 0 midpoint trigger background read-ahead for chunk 1 (4096..8191)
    let mut c0_a = vec![0u8; 2048];
    let mut c0_b = vec![0u8; 2048];
    proxy_bg.read_at(0, &mut c0_a).await.unwrap();
    proxy_bg.read_at(2048, &mut c0_b).await.unwrap();
    assert_eq!(c0_a, payload[0..2048]);
    assert_eq!(c0_b, payload[2048..4096]);

    // Give background prefetch time to hit 403 and abort silently
    for _ in 0..30 {
        if bg_403_seen.load(Ordering::SeqCst) && proxy_bg.active_downloads() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(bg_403_seen.load(Ordering::SeqCst));
    assert_eq!(
        refresh_bg.call_count(),
        0,
        "background prefetch 403 must never burn foreground refresh retries"
    );

    // Now foreground reads chunk 1 -> must escalate and self-heal with attempt == 1!
    let mut c1 = vec![0u8; 4096];
    proxy_bg.read_at(4096, &mut c1).await.unwrap();
    assert_eq!(c1, payload[4096..8192]);
    assert_eq!(refresh_bg.call_count(), 1);
    assert_eq!(refresh_bg.recorded()[0].attempt, 1);

    // 7d. SegmentedStreamProxy background prefetch 403 also never burns foreground retries
    let init_data = Arc::new(deterministic_payload(256, 5));
    let seg0 = Arc::new(deterministic_payload(512, 6));
    let seg1 = Arc::new(deterministic_payload(512, 7));
    let seg_bg_403 = Arc::new(AtomicBool::new(false));
    let mpd_v1 = build_dash_mpd("https://dash.example.com/bg1", 2, "flac", "audio/mp4");
    let mpd_v2 = build_dash_mpd("https://dash.example.com/bg2", 2, "flac", "audio/mp4");
    let id_c = Arc::clone(&init_data);
    let s0_c = Arc::clone(&seg0);
    let s1_c = Arc::clone(&seg1);
    let sbg_c = Arc::clone(&seg_bg_403);
    let seg_transport_bg = FnTransport::new(move |req, read_body| {
        if req.url.ends_with("/init.mp4") {
            return Ok(ok_range_response(&req.url, &id_c, None, None, read_body));
        }
        if req.url.ends_with("/seg_0.m4s") {
            return Ok(ok_range_response(&req.url, &s0_c, None, None, read_body));
        }
        if req.url == "https://dash.example.com/bg1/seg_1.m4s" {
            sbg_c.store(true, Ordering::SeqCst);
            return Ok(status_response(&req.url, 403));
        }
        if req.url == "https://dash.example.com/bg2/seg_1.m4s" {
            return Ok(ok_range_response(&req.url, &s1_c, None, None, read_body));
        }
        Ok(status_response(&req.url, 404))
    });
    let seg_refresh_bg = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::SegmentedManifest {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                manifest_url_or_xml: mpd_v2.clone(),
                format: ManifestFormat::Dash,
                headers: BTreeMap::new(),
                bitrate_bps: None,
                mime_type: Some("audio/mp4".to_string()),
                expire_at: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let seg_proxy_bg = SegmentedStreamProxy::from_mpd_xml(
        &mpd_v1,
        None,
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
    )
    .unwrap()
    .with_transport(seg_transport_bg)
    .with_prefetch_ahead(1)
    .with_refresh_context(
        StreamKey::new("tidal", "seg-bg-403", "HI_RES"),
        seg_refresh_bg.clone(),
        false,
    )
    .with_refresh_backoffs([Duration::from_millis(10), Duration::from_millis(20)]);

    let mut s0_out = vec![0u8; 512];
    seg_proxy_bg.read_at(256, &mut s0_out).await.unwrap();
    assert_eq!(s0_out, *seg0);
    for _ in 0..30 {
        if seg_bg_403.load(Ordering::SeqCst) && seg_proxy_bg.active_downloads() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seg_bg_403.load(Ordering::SeqCst));
    assert_eq!(seg_refresh_bg.call_count(), 0);

    let mut s1_out = vec![0u8; 512];
    seg_proxy_bg.read_at(256 + 512, &mut s1_out).await.unwrap();
    assert_eq!(s1_out, *seg1);
    assert_eq!(seg_refresh_bg.call_count(), 1);
    assert_eq!(seg_refresh_bg.recorded()[0].attempt, 1);
}

// ---------------------------------------------------------------------------
// Test 8: NetworkMonitor debounce, fingerprint diffing, and 4-step cascade
// ---------------------------------------------------------------------------

struct MockFingerprintProvider {
    current: Mutex<NetworkFingerprint>,
    snapshot_calls: AtomicUsize,
}

impl FingerprintProvider for MockFingerprintProvider {
    fn snapshot(&self) -> NetworkFingerprint {
        self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
        self.current.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn test_phase3_network_monitor_debounce_fingerprint_diff_and_4step_cascade() {
    let _guard = GLOBAL_NET_TEST_GUARD.write().await;

    assert!(is_vpn_interface_name("utun3"));
    assert!(is_vpn_interface_name("WireGuard Tunnel"));
    assert!(is_vpn_interface_name("Wintun Userspace Tunnel"));
    assert!(is_vpn_interface_name("ClashMeta"));
    assert!(!is_vpn_interface_name("Ethernet"));
    assert!(!is_vpn_interface_name("en0"));

    // Ensure shared HTTP client is initialized so generation advances measurably
    let _ = shared_http_client().unwrap();
    let gen_before = shared_http_client_generation();
    let epoch_before = current_network_epoch();
    let mut epoch_watch = subscribe_network_epoch();
    let _ = *epoch_watch.borrow_and_update();

    let initial_fp = NetworkFingerprint {
        default_route_if: Some("if-wifi-1".to_string()),
        primary_local_ip: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))),
        vpn_interfaces: BTreeSet::new(),
    };
    let provider = Arc::new(MockFingerprintProvider {
        current: Mutex::new(initial_fp.clone()),
        snapshot_calls: AtomicUsize::new(0),
    });

    let prune_events = Arc::new(Mutex::new(Vec::<(Vec<String>, u64)>::new()));
    let listener_events = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
    let prune_c = Arc::clone(&prune_events);
    let listener_c = Arc::clone(&listener_events);

    let config = NetworkMonitorConfig {
        debounce: Duration::from_millis(80),
        on_l1_prune: Some(Arc::new(move |providers, epoch| {
            prune_c
                .lock()
                .unwrap()
                .push((providers.iter().map(|s| s.to_string()).collect(), epoch));
        })),
        on_epoch_changed: Some(Arc::new(move |epoch| {
            // Capture pool generation AT THE TIME Step 4 runs (must already be > gen_before)
            listener_c
                .lock()
                .unwrap()
                .push((epoch, shared_http_client_generation()));
        })),
        reset_http_pools: true,
    };

    let monitor = NetworkMonitor::start_with_provider(provider.clone(), config).unwrap();
    assert_eq!(monitor.current_fingerprint(), initial_fp);
    let snaps_after_init = provider.snapshot_calls.load(Ordering::SeqCst);
    assert_eq!(snaps_after_init, 1);

    // Burst 5 raw events with identical fingerprint (e.g. DHCP lease renewal noise)
    for _ in 0..5 {
        monitor.notify_raw_event();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(140)).await;

    // Debouncer collapsed the burst into 1 snapshot and suppressed the no-op cascade
    assert_eq!(provider.snapshot_calls.load(Ordering::SeqCst), 2);
    assert_eq!(current_network_epoch(), epoch_before);
    assert!(prune_events.lock().unwrap().is_empty());
    assert!(listener_events.lock().unwrap().is_empty());
    assert_eq!(shared_http_client_generation(), gen_before);

    // Real VPN connect: fingerprint changes -> 4-step cascade fires once
    let mut vpn_set = BTreeSet::new();
    vpn_set.insert("utun3".to_string());
    let next_fp = NetworkFingerprint {
        default_route_if: Some("if-wifi-1".to_string()),
        primary_local_ip: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))),
        vpn_interfaces: vpn_set,
    };
    *provider.current.lock().unwrap() = next_fp.clone();

    monitor.notify_raw_event();
    monitor.notify_raw_event();

    tokio::time::timeout(Duration::from_secs(2), epoch_watch.changed())
        .await
        .expect("epoch watch should notify after debounce")
        .unwrap();

    let new_epoch = *epoch_watch.borrow();
    assert_eq!(new_epoch, epoch_before + 1);
    assert_eq!(current_network_epoch(), new_epoch);
    assert_eq!(monitor.current_fingerprint(), next_fp);

    tokio::time::sleep(Duration::from_millis(20)).await;

    let prunes = prune_events.lock().unwrap().clone();
    assert_eq!(prunes.len(), 1);
    let expected_providers: Vec<String> = NETWORK_EPOCH_RESET_PROVIDERS
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(prunes[0], (expected_providers, new_epoch));

    let gen_after = shared_http_client_generation();
    assert!(gen_after > gen_before);

    let listeners = listener_events.lock().unwrap().clone();
    assert_eq!(listeners.len(), 1);
    assert_eq!(listeners[0].0, new_epoch);
    assert!(
        listeners[0].1 > gen_before,
        "Step 3 HTTP pool reset must complete BEFORE Step 4 wakes active streams/listeners"
    );

    monitor.stop();
}

// ---------------------------------------------------------------------------
// Test 9: Half-open TCP socket recovery on network_epoch advance
// ---------------------------------------------------------------------------

struct StallFirstRequestTransport {
    attempts: AtomicUsize,
    first_started: Notify,
    second_returns_403_on_v1: bool,
    payload: Arc<Vec<u8>>,
}

#[async_trait]
impl StreamHttpTransport for StallFirstRequestTransport {
    async fn execute(
        &self,
        req: HttpRequestSpec,
        read_body: bool,
        _config: &StreamHttpConfig,
        cancel: &CancellationToken,
    ) -> Result<HttpResponseData, StreamError> {
        let call = self.attempts.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            self.first_started.notify_one();
            // Simulate a dead half-open TCP socket hanging forever until dropped or cancelled
            cancel.cancelled().await;
            return Err(StreamError::Cancelled);
        }
        if self.second_returns_403_on_v1 && req.url.contains("/v1/") {
            return Ok(status_response(&req.url, 403));
        }
        Ok(ok_range_response(
            &req.url,
            &self.payload,
            req.range,
            None,
            read_body,
        ))
    }
}

#[tokio::test]
async fn test_phase3_half_open_tcp_socket_recovery_on_network_epoch_advance() {
    let _shared = GLOBAL_NET_TEST_GUARD.read().await;
    // 9a. ChunkedStreamProxy: stalled socket aborted on epoch advance -> fresh retry hits 403 -> heals!
    let payload = Arc::new(deterministic_payload(4096, 61));
    let transport = Arc::new(StallFirstRequestTransport {
        attempts: AtomicUsize::new(0),
        first_started: Notify::new(),
        second_returns_403_on_v1: true,
        payload: Arc::clone(&payload),
    });
    let refresh = RecordingRefreshHandler::new(move |req| {
        Ok(StreamRefreshOutcome::Refreshed(
            StreamSourceSpec::DirectRange {
                key: StreamKey::new(&req.provider_id, &req.track_id, &req.quality_key),
                url: "https://ytm.example.com/v2/audio.webm".to_string(),
                headers: BTreeMap::new(),
                content_length: Some(4096),
                bitrate_bps: None,
                mime_type: Some("audio/webm".to_string()),
                hint_extension: Some("webm".to_string()),
                expire_at: None,
                init_range_end: None,
                index_range_start: None,
                index_range_end: None,
                loudness: None,
                album_loudness: None,
            },
        ))
    });
    let (epoch_tx, epoch_rx) = watch::channel(1u64);
    let proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://ytm.example.com/v1/audio.webm",
            &BTreeMap::new(),
            Some(4096),
            Some("webm".to_string()),
            Some("audio/webm".to_string()),
            transport.clone(),
        )
        .unwrap()
        .with_refresh_context(
            StreamKey::new("youtube_music", "ytm-halfopen", "251"),
            refresh.clone(),
            true,
        )
        .with_refresh_backoffs([Duration::from_millis(10), Duration::from_millis(20)])
        .with_network_epoch_rx(epoch_rx),
    );
    assert!(proxy.needs_network_epoch_reset());

    let t_wait = Arc::clone(&transport);
    tokio::spawn(async move {
        t_wait.first_started.notified().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = epoch_tx.send(2);
    });

    let started = Instant::now();
    let mut out = vec![0u8; 4096];
    let n = proxy.read_at(0, &mut out).await.unwrap();
    let elapsed = started.elapsed();

    assert_eq!(n, 4096);
    assert_eq!(out, *payload);
    assert_eq!(refresh.call_count(), 1);
    assert!(
        elapsed < Duration::from_secs(1),
        "half-open socket should recover immediately on epoch advance, took {elapsed:?}"
    );

    // 9b. SegmentedStreamProxy: stalled segment request aborted on epoch advance -> retries & succeeds
    let seg_payload = Arc::new(deterministic_payload(1024, 77));
    let seg_transport = Arc::new(StallFirstRequestTransport {
        attempts: AtomicUsize::new(0),
        first_started: Notify::new(),
        second_returns_403_on_v1: false,
        payload: Arc::clone(&seg_payload),
    });
    let mpd = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="flac" bandwidth="1000000" mimeType="audio/mp4" codecs="flac">
        <SegmentList timescale="1000" duration="4000">
          <SegmentURL media="https://dash.example.com/v1/seg_0.m4s"/>
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
    let (seg_epoch_tx, seg_epoch_rx) = watch::channel(1u64);
    let seg_proxy = SegmentedStreamProxy::from_mpd_xml(
        mpd,
        None,
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
    )
    .unwrap()
    .with_transport(seg_transport.clone())
    .with_prefetch_ahead(0)
    .with_network_epoch_rx(seg_epoch_rx);

    let st_wait = Arc::clone(&seg_transport);
    tokio::spawn(async move {
        st_wait.first_started.notified().await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = seg_epoch_tx.send(2);
    });

    let started = Instant::now();
    let mut seg_out = vec![0u8; 1024];
    let n = seg_proxy.read_at(0, &mut seg_out).await.unwrap();
    assert_eq!(n, 1024);
    assert_eq!(seg_out, *seg_payload);
    assert!(started.elapsed() < Duration::from_secs(1));
}

// ---------------------------------------------------------------------------
// Test 10: Idle memory & HTTP connection reclamation across all stream wrappers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_phase3_reclaim_idle_memory_chunked_segmented_decrypting_and_bridge() {
    let _guard = GLOBAL_NET_TEST_GUARD.write().await;

    // 10a. ChunkedStreamProxy retains only active span covering last_read_end
    let payload = Arc::new(deterministic_payload(4096 * 4, 19));
    let fetches = Arc::new(AtomicUsize::new(0));
    let p_c = Arc::clone(&payload);
    let f_c = Arc::clone(&fetches);
    let transport = FnTransport::new(move |req, read_body| {
        f_c.fetch_add(1, Ordering::SeqCst);
        Ok(ok_range_response(
            &req.url, &p_c, req.range, None, read_body,
        ))
    });

    let chunked = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/idle.flac",
            &BTreeMap::new(),
            Some(payload.len() as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            transport,
        )
        .unwrap()
        .with_chunk_size(4096)
        .with_initial_chunk_size(4096),
    );

    let mut tmp = vec![0u8; 4096];
    chunked.read_at(0, &mut tmp).await.unwrap();
    chunked.read_at(4096, &mut tmp).await.unwrap();
    // Read first 1024 bytes of chunk 2 (below midpoint 2048) so last_read_end stays inside
    // chunk 2 (8192..12288) without racing a chunk 3 background prefetch against reclaim.
    chunked.read_at(8192, &mut tmp[..1024]).await.unwrap();
    for _ in 0..40 {
        if chunked.active_downloads() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(chunked.cached_bytes() >= 4096 * 3);

    let freed = chunked.reclaim_idle_memory();
    assert!(
        freed >= 4096 * 2,
        "expected >= 8192 bytes freed, got {freed}"
    );
    assert_eq!(chunked.cached_bytes(), 4096);

    // Verify active chunk (8192..12288) is still cached with zero extra fetches
    let fetches_before = fetches.load(Ordering::SeqCst);
    let mut active_slice = [0u8; 512];
    chunked
        .read_at(8192 + 100, &mut active_slice)
        .await
        .unwrap();
    assert_eq!(&active_slice[..], &payload[8192 + 100..8192 + 612]);
    assert_eq!(fetches.load(Ordering::SeqCst), fetches_before);

    // 10b. DecryptingByteStream + BlockingStreamBridge forward reclaim_idle_memory
    let track_id = "11223344";
    let enc_payload = Arc::new(encrypt_deezer_payload(
        &deterministic_payload(6144 * 3, 23),
        track_id,
    ));
    let ep_c = Arc::clone(&enc_payload);
    let enc_transport = FnTransport::new(move |req, read_body| {
        Ok(ok_range_response(
            &req.url, &ep_c, req.range, None, read_body,
        ))
    });
    let enc_proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.deezer.example/idle.flac",
            &BTreeMap::new(),
            Some(enc_payload.len() as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            enc_transport,
        )
        .unwrap()
        .with_chunk_size(6144)
        .with_initial_chunk_size(6144)
        .with_range_alignment(6144),
    );
    let dec = Arc::new(DecryptingByteStream::new(enc_proxy, track_id).unwrap());
    let mut bridge = BlockingStreamBridge::new(dec).unwrap();
    let freed_via_bridge = tokio::task::spawn_blocking(move || {
        let mut buf = vec![0u8; 6144 * 2 + 100];
        let mut off = 0;
        while off < buf.len() {
            let n = bridge.read(&mut buf[off..]).unwrap();
            off += n;
        }
        bridge.reclaim_idle_memory()
    })
    .await
    .unwrap();
    assert!(freed_via_bridge >= 6144);

    // 10c. SegmentedStreamProxy retains window_start_seg & pinned init_bytes
    let init_data = Arc::new(deterministic_payload(512, 2));
    let segs: Arc<Vec<Vec<u8>>> = Arc::new(vec![
        deterministic_payload(1024, 3),
        deterministic_payload(1024, 4),
        deterministic_payload(1024, 5),
    ]);
    let mpd = build_dash_mpd("https://dash.example.com/idle", 3, "flac", "audio/mp4");
    let id_c = Arc::clone(&init_data);
    let sg_c = Arc::clone(&segs);
    let init_hits = Arc::new(AtomicUsize::new(0));
    let ih_c = Arc::clone(&init_hits);
    let seg_transport = FnTransport::new(move |req, read_body| {
        if req.url.ends_with("/init.mp4") {
            ih_c.fetch_add(1, Ordering::SeqCst);
            return Ok(ok_range_response(&req.url, &id_c, None, None, read_body));
        }
        for i in 0..3 {
            if req.url.ends_with(&format!("/seg_{i}.m4s")) {
                return Ok(ok_range_response(&req.url, &sg_c[i], None, None, read_body));
            }
        }
        Ok(status_response(&req.url, 404))
    });
    let seg_proxy = SegmentedStreamProxy::from_mpd_xml(
        &mpd,
        None,
        &BTreeMap::new(),
        Some("mp4".to_string()),
        Some("audio/mp4".to_string()),
    )
    .unwrap()
    .with_transport(seg_transport)
    .with_prefetch_ahead(0);

    let mut seg_buf = vec![0u8; 1024];
    seg_proxy.read_at(0, &mut seg_buf[..512]).await.unwrap(); // init
    seg_proxy.read_at(512, &mut seg_buf).await.unwrap(); // seg0
    seg_proxy.read_at(512 + 1024, &mut seg_buf).await.unwrap(); // seg1
    seg_proxy.read_at(512 + 2048, &mut seg_buf).await.unwrap(); // seg2
    assert_eq!(seg_proxy.cached_segment_bytes(), 3072);

    let seg_freed = seg_proxy.reclaim_idle_memory();
    assert_eq!(seg_freed, 2048);
    assert_eq!(seg_proxy.cached_segment_bytes(), 1024);

    // Init stays pinned (no extra fetch)
    seg_proxy.read_at(0, &mut seg_buf[..512]).await.unwrap();
    assert_eq!(init_hits.load(Ordering::SeqCst), 1);

    // 10d. Idle HTTP connection pool reclamation
    let _ = shared_http_client().unwrap();
    let gen_before = shared_http_client_generation();
    assert!(drop_idle_http_connections());
    assert!(shared_http_client_generation() > gen_before);
}

// ---------------------------------------------------------------------------
// Test 11: Windows live OS NetworkMonitor smoke test
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
#[test]
fn test_phase3_windows_network_monitor_system_smoke() {
    let monitor = NetworkMonitor::start_system(NetworkMonitorConfig {
        debounce: Duration::from_millis(100),
        on_l1_prune: None,
        on_epoch_changed: None,
        reset_http_pools: false,
    })
    .expect("Windows NetworkMonitor::start_system should succeed");

    let _fp = monitor.current_fingerprint();
    monitor.stop();
    drop(monitor);
}
