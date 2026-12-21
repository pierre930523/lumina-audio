use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use core_audio::AudioPlayer;
use core_audio::player::DEFAULT_IDLE_RECLAIM_THRESHOLD;
use core_audio::stream::StreamSource;
use core_audio::streaming::{
    ByteStreamSource, ChunkedStreamProxy, HttpRequestSpec, HttpResponseData, StreamError,
    StreamHttpConfig, StreamHttpTransport,
};
use core_types::{DeckId, DeckState, PlaybackLifecycleState};
use reqwest::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, HeaderValue};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn deterministic_payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(37).wrapping_add(seed as usize)) & 0xFF) as u8)
        .collect()
}

fn ok_range_response(
    url: &str,
    body: &[u8],
    range: Option<(u64, u64)>,
    read_body: bool,
) -> HttpResponseData {
    let total = body.len() as u64;
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some((start, end)) = range {
        let clamped_end = end.min(total.saturating_sub(1));
        let slice = if start < total {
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

struct GatePrefetchTransport {
    payload: Arc<Vec<u8>>,
    gate_from_offset: u64,
    gate_enabled: AtomicBool,
    prefetch_entered: Notify,
    release_prefetch: Notify,
    fetches: AtomicUsize,
}

#[async_trait]
impl StreamHttpTransport for GatePrefetchTransport {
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
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if read_body
            && let Some((start, _)) = req.range
            && start >= self.gate_from_offset
            && self.gate_enabled.load(Ordering::Acquire)
        {
            self.prefetch_entered.notify_waiters();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(StreamError::Cancelled),
                _ = self.release_prefetch.notified() => {}
            }
        }
        Ok(ok_range_response(
            &req.url,
            &self.payload,
            req.range,
            read_body,
        ))
    }
}

fn wait_for_standby_ready(player: &AudioPlayer, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let sb = player.standby_deck();
        if player.deck_state(sb) == DeckState::StandbyReady {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    player.deck_state(player.standby_deck()) == DeckState::StandbyReady
}

#[test]
fn test_default_idle_reclaim_threshold_is_60s() {
    assert_eq!(DEFAULT_IDLE_RECLAIM_THRESHOLD, Duration::from_secs(60));
}

#[tokio::test]
async fn test_chunked_proxy_reclaim_cancels_inflight_prefetch_and_resumes_cleanly() {
    let payload = Arc::new(deterministic_payload(4096 * 6, 41));
    let transport = Arc::new(GatePrefetchTransport {
        payload: Arc::clone(&payload),
        gate_from_offset: 8192,
        gate_enabled: AtomicBool::new(true),
        prefetch_entered: Notify::new(),
        release_prefetch: Notify::new(),
        fetches: AtomicUsize::new(0),
    });

    let proxy = Arc::new(
        ChunkedStreamProxy::with_transport(
            "https://cdn.example.com/idle_prefetch.flac",
            &BTreeMap::new(),
            Some(payload.len() as u64),
            Some("flac".to_string()),
            Some("audio/flac".to_string()),
            Arc::clone(&transport) as Arc<dyn StreamHttpTransport>,
        )
        .unwrap()
        .with_chunk_size(4096)
        .with_initial_chunk_size(4096)
        .with_prefetch_ahead(2),
    );

    // Chunk 0 foreground fetch, then sequential read across midpoint of chunk 1 triggers prefetch at 8192.
    let mut buf = vec![0u8; 4096];
    proxy.read_at(0, &mut buf).await.unwrap();
    assert_eq!(&buf[..], &payload[0..4096]);

    let entered = transport.prefetch_entered.notified();
    proxy.read_at(4096, &mut buf).await.unwrap();
    assert_eq!(&buf[..], &payload[4096..8192]);
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .expect("background prefetch did not start");

    // Reclaim idle memory while prefetch is in-flight: must cancel prefetch and shrink cache to <= 4096.
    let freed = proxy.reclaim_idle_memory();
    assert!(freed >= 4096, "expected >= 4096 bytes freed, got {freed}");

    transport.gate_enabled.store(false, Ordering::Release);
    transport.release_prefetch.notify_waiters();
    for _ in 0..50 {
        if proxy.active_downloads() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(proxy.active_downloads(), 0);
    assert!(
        proxy.cached_bytes() <= 4096,
        "cancelled prefetch must not repopulate cache, got {}",
        proxy.cached_bytes()
    );

    // Resuming sequential reads must still read exact bytes and trigger fresh read-ahead.
    let mut tail = vec![0u8; 4096 * 4];
    let mut off = 0usize;
    while off < tail.len() {
        let n = proxy
            .read_at(8192 + off as u64, &mut tail[off..])
            .await
            .unwrap();
        assert!(n > 0);
        off += n;
    }
    assert_eq!(&tail[..], &payload[8192..8192 + 4096 * 4]);
}

#[test]
fn test_long_pause_releases_standby_buffers_and_resume_restores_gapless() {
    let player = AudioPlayer::new_headless();
    player.set_idle_reclaim_threshold(Duration::from_millis(120));

    player
        .play_stream(
            StreamSource::synth("idle-sb-a", "Idle Track A", 2_000),
            "Idle Track A",
        )
        .expect("play track A");
    player
        .prepare_standby(
            StreamSource::synth("idle-sb-b", "Idle Track B", 3_000),
            "Idle Track B",
        )
        .expect("prepare standby track B");
    assert!(
        wait_for_standby_ready(&player, Duration::from_secs(2)),
        "standby should reach StandbyReady before pause"
    );
    let threads_before = player.active_decode_thread_count();
    assert!(threads_before >= 2);

    player.pause();
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::StandbyReady);
    assert_eq!(player.idle_reclaim_count(), 0);

    let reclaim_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < reclaim_deadline {
        if player.idle_reclaim_count() >= 1
            && player.deck_state(DeckId::DeckB) == DeckState::Idle
            && player.active_decode_thread_count() < threads_before
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(player.idle_reclaim_count() >= 1);
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::Idle);
    assert_eq!(player.dual_deck_status().standby_buffered_ms, 0);
    assert!(
        player.active_decode_thread_count() < threads_before,
        "standby decode thread should exit on idle reclaim"
    );

    // Resuming playback must transparently restore Standby and complete seamless gapless switch.
    player.resume();
    assert_eq!(player.state_code(), PlaybackLifecycleState::Playing as i32);

    let restore_or_flip_deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_restored = false;
    while Instant::now() < restore_or_flip_deadline {
        if player.deck_state(DeckId::DeckB) == DeckState::StandbyReady
            || player.active_deck() == DeckId::DeckB
        {
            saw_restored = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_restored, "resume must restore standby deck");

    let flip_deadline = Instant::now() + Duration::from_secs(4);
    while player.active_deck() != DeckId::DeckB && Instant::now() < flip_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = player.dual_deck_status();
    assert_eq!(status.active_deck, DeckId::DeckB);
    assert_eq!(status.deck_b_state, DeckState::Playing);
    assert!(status.gapless_transitions >= 1);
    assert_eq!(player.format_reinit_count(), 0);

    player.stop();
    player.shutdown();
}

#[test]
fn test_stop_clears_deferred_standby_across_sessions() {
    let player = AudioPlayer::new_headless();
    player.set_idle_reclaim_threshold(Duration::from_millis(80));

    player
        .play_stream(
            StreamSource::synth("idle-stop-a", "Stop Track A", 3_000),
            "Stop Track A",
        )
        .expect("play A");
    player
        .prepare_standby(
            StreamSource::synth("idle-stop-b", "Stop Track B", 3_000),
            "Stop Track B",
        )
        .expect("prepare B");
    assert!(wait_for_standby_ready(&player, Duration::from_secs(2)));

    player.pause();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if player.idle_reclaim_count() >= 1 && player.deck_state(DeckId::DeckB) == DeckState::Idle {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(player.deck_state(DeckId::DeckB), DeckState::Idle);

    player.stop();
    player
        .play_stream(
            StreamSource::synth("idle-stop-c", "Stop Track C", 3_000),
            "Stop Track C",
        )
        .expect("play C");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(player.deck_state(player.standby_deck()), DeckState::Idle);

    player.stop();
    player.shutdown();
}
