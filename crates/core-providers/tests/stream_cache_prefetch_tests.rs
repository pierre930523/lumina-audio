use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use core_providers::prefetcher::{
    PlaybackProgressEvent, PrefetchConfig, QueueUpdateEvent, StreamPrefetcher,
};
use core_providers::stream_cache::{CoreDbStreamCacheStore, StreamCacheConfig, StreamUrlCache};
use core_providers::{MediaPlaylist, MediaProvider, ProviderError, ProviderHealth};
use core_types::{CanonicalAlbum, StreamKey, StreamSourceSpec, TrackSource};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn direct_spec(
    key: &StreamKey,
    url: impl Into<String>,
    expire_at: Option<u64>,
) -> StreamSourceSpec {
    StreamSourceSpec::DirectRange {
        key: key.clone(),
        url: url.into(),
        headers: BTreeMap::new(),
        content_length: Some(1_048_576),
        bitrate_bps: Some(320_000),
        mime_type: Some("audio/flac".to_string()),
        hint_extension: Some("flac".to_string()),
        expire_at,
        init_range_end: None,
        index_range_start: None,
        index_range_end: None,
        loudness: None,
        album_loudness: None,
    }
}

fn spec_url(spec: &StreamSourceSpec) -> &str {
    match spec {
        StreamSourceSpec::DirectRange { url, .. } => url.as_str(),
        StreamSourceSpec::EncryptedRange { url, .. } => url.as_str(),
        StreamSourceSpec::SegmentedManifest {
            manifest_url_or_xml,
            ..
        } => manifest_url_or_xml.as_str(),
        StreamSourceSpec::LocalFile { path, .. } => path.as_str(),
        StreamSourceSpec::ExternalBackend { track_uri, .. } => track_uri.as_str(),
    }
}

#[tokio::test]
async fn singleflight_coalesces_five_concurrent_requests() {
    let clock_val = Arc::new(AtomicU64::new(1_700_000_000));
    let clock = {
        let c = Arc::clone(&clock_val);
        Arc::new(move || c.load(Ordering::SeqCst))
    };
    let cache = Arc::new(StreamUrlCache::with_clock(
        StreamCacheConfig::default(),
        None,
        clock,
    ));

    let key = StreamKey::new("qobuz", "track-42", "hi_res");
    let resolver_calls = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for _ in 0..5 {
        let cache = Arc::clone(&cache);
        let key = key.clone();
        let calls = Arc::clone(&resolver_calls);
        handles.push(tokio::spawn(async move {
            let key_for_resolver = key.clone();
            cache
                .resolve_or_cached(&key, CancellationToken::new(), move |_cancel| async move {
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    Ok(direct_spec(
                        &key_for_resolver,
                        format!("https://cdn.example.test/stream/{n}?expire=1700003600"),
                        None,
                    ))
                })
                .await
        }));
    }

    let mut urls = Vec::new();
    for h in handles {
        let spec = h.await.expect("task join").expect("resolution succeeds");
        urls.push(spec_url(&spec).to_string());
    }

    assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
    assert_eq!(urls.len(), 5);
    assert!(
        urls.iter()
            .all(|u| u == "https://cdn.example.test/stream/1?expire=1700003600")
    );
}

#[tokio::test]
async fn ttl_expire_query_param_and_safety_margin() {
    let base_now = 1_700_000_000u64;
    let clock_val = Arc::new(AtomicU64::new(base_now));
    let clock = {
        let c = Arc::clone(&clock_val);
        Arc::new(move || c.load(Ordering::SeqCst))
    };
    // Default safety margin is 300s (5 minutes).
    let cache = StreamUrlCache::with_clock(StreamCacheConfig::default(), None, clock);

    // Case 1: URL expires in 240s (< 300s safety margin) -> never served from cache.
    let short_key = StreamKey::new("youtube_music", "vid-short", "opus");
    let short_calls = Arc::new(AtomicUsize::new(0));
    for expected_call in 1..=2 {
        let calls = Arc::clone(&short_calls);
        let k = short_key.clone();
        let spec = cache
            .resolve_or_cached(&short_key, CancellationToken::new(), move |_| async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(direct_spec(
                    &k,
                    format!(
                        "https://rr1.googlevideo.com/videoplayback?id={n}&expire={}",
                        base_now + 240
                    ),
                    None,
                ))
            })
            .await
            .expect("resolve short-lived URL");
        assert!(spec_url(&spec).contains(&format!("id={expected_call}")));
    }
    assert_eq!(
        short_calls.load(Ordering::SeqCst),
        2,
        "URL within 5-min safety margin must be treated as expired and re-resolved"
    );

    // Case 2: URL expires in 600s -> effective expiry is base_now + 300s.
    let valid_key = StreamKey::new("youtube_music", "vid-valid", "opus");
    let valid_calls = Arc::new(AtomicUsize::new(0));

    async fn resolve_valid(
        cache: &StreamUrlCache,
        key: &StreamKey,
        calls: Arc<AtomicUsize>,
        exp: u64,
    ) -> Result<StreamSourceSpec, ProviderError> {
        let k = key.clone();
        cache
            .resolve_or_cached(key, CancellationToken::new(), move |_| async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(direct_spec(
                    &k,
                    format!("https://rr1.googlevideo.com/videoplayback?v={n}&expire={exp}"),
                    None,
                ))
            })
            .await
    }

    let first = resolve_valid(&cache, &valid_key, Arc::clone(&valid_calls), base_now + 600)
        .await
        .expect("initial resolve");
    assert!(spec_url(&first).contains("v=1"));
    assert_eq!(valid_calls.load(Ordering::SeqCst), 1);

    // Still at base_now + 299 -> cache hit.
    clock_val.store(base_now + 299, Ordering::SeqCst);
    let second = resolve_valid(
        &cache,
        &valid_key,
        Arc::clone(&valid_calls),
        base_now + 1200,
    )
    .await
    .expect("cache hit before safety margin");
    assert!(spec_url(&second).contains("v=1"));
    assert_eq!(valid_calls.load(Ordering::SeqCst), 1);

    // Advance mock clock to base_now + 300 -> past effective expiry, must re-resolve.
    clock_val.store(base_now + 300, Ordering::SeqCst);
    let third = resolve_valid(
        &cache,
        &valid_key,
        Arc::clone(&valid_calls),
        base_now + 1200,
    )
    .await
    .expect("re-resolve after crossing safety margin");
    assert!(spec_url(&third).contains("v=2"));
    assert_eq!(valid_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn invalidate_and_403_410_refresh() {
    let base_now = 1_700_000_000u64;
    let clock = Arc::new(move || base_now);
    let cache = StreamUrlCache::with_clock(StreamCacheConfig::default(), None, clock);

    let key = StreamKey::new("tidal", "track-99", "LOSSLESS");
    let calls = Arc::new(AtomicUsize::new(0));

    let resolve_fn = |calls: Arc<AtomicUsize>, key: StreamKey| {
        move |_cancel: CancellationToken| async move {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(direct_spec(
                &key,
                format!(
                    "https://tidal.cdn.test/track-99/v{n}?expire={}",
                    base_now + 1800
                ),
                None,
            ))
        }
    };

    // Initial resolve + cache hit check
    let s1 = cache
        .resolve_or_cached(
            &key,
            CancellationToken::new(),
            resolve_fn(Arc::clone(&calls), key.clone()),
        )
        .await
        .expect("initial resolve");
    assert!(spec_url(&s1).contains("/v1"));

    let s1_hit = cache
        .resolve_or_cached(
            &key,
            CancellationToken::new(),
            resolve_fn(Arc::clone(&calls), key.clone()),
        )
        .await
        .expect("cached hit");
    assert!(spec_url(&s1_hit).contains("/v1"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // HTTP 403 -> invalidates and refreshes to v2
    let s2 = cache
        .refresh_on_http_error(
            &key,
            403,
            CancellationToken::new(),
            resolve_fn(Arc::clone(&calls), key.clone()),
        )
        .await
        .expect("403 refresh");
    assert!(spec_url(&s2).contains("/v2"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Subsequent normal lookup serves newly cached v2
    let s2_hit = cache
        .resolve_or_cached(
            &key,
            CancellationToken::new(),
            resolve_fn(Arc::clone(&calls), key.clone()),
        )
        .await
        .expect("cached v2 hit");
    assert!(spec_url(&s2_hit).contains("/v2"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // HTTP 410 -> invalidates and refreshes to v3
    let s3 = cache
        .refresh_on_http_error(
            &key,
            410,
            CancellationToken::new(),
            resolve_fn(Arc::clone(&calls), key.clone()),
        )
        .await
        .expect("410 refresh");
    assert!(spec_url(&s3).contains("/v3"));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Explicit invalidate clears cache
    cache.invalidate(&key).await;
    assert!(!cache.contains_valid(&key));
}

#[tokio::test]
async fn singleflight_partial_cancel_does_not_abort_other_waiters() {
    let base_now = 1_700_000_000u64;
    let cache = Arc::new(StreamUrlCache::with_clock(
        StreamCacheConfig::default(),
        None,
        Arc::new(move || base_now),
    ));

    let key = StreamKey::new("deezer", "track-77", "FLAC");
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let flight_cancelled = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));

    let token1 = CancellationToken::new();
    let token2 = CancellationToken::new();

    // Caller 1 starts the flight
    let h1 = {
        let cache = Arc::clone(&cache);
        let key = key.clone();
        let token = token1.clone();
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        let flight_cancelled = Arc::clone(&flight_cancelled);
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            let key_for_resolver = key.clone();
            cache
                .resolve_or_cached(&key, token, move |flight_cancel| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    tokio::select! {
                        _ = flight_cancel.cancelled() => {
                            flight_cancelled.store(true, Ordering::SeqCst);
                            Err(ProviderError::Cancelled)
                        }
                        _ = release.notified() => {
                            Ok(direct_spec(
                                &key_for_resolver,
                                format!("https://deezer.cdn.test/77?expire={}", base_now + 900),
                                None,
                            ))
                        }
                    }
                })
                .await
        })
    };

    // Wait until caller 1 has started the shared flight
    started.notified().await;

    // Caller 2 joins the same flight
    let h2 = {
        let cache = Arc::clone(&cache);
        let key = key.clone();
        let token = token2.clone();
        let calls = Arc::clone(&calls);
        tokio::spawn(async move {
            let key_for_resolver = key.clone();
            cache
                .resolve_or_cached(&key, token, move |_| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(direct_spec(
                        &key_for_resolver,
                        "https://unexpected.test/should-not-run",
                        None,
                    ))
                })
                .await
        })
    };

    // Give caller 2 a moment to register as a waiter on the in-flight entry
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Cancel caller 1 only
    token1.cancel();
    let res1 = h1.await.expect("caller 1 join");
    assert!(
        matches!(res1, Err(ProviderError::Cancelled)),
        "caller 1 should receive ProviderError::Cancelled, got {res1:?}"
    );
    assert!(
        !flight_cancelled.load(Ordering::SeqCst),
        "shared flight must NOT be cancelled while caller 2 is still waiting"
    );

    // Release the shared resolver -> caller 2 succeeds cleanly
    release.notify_one();
    let res2 = h2
        .await
        .expect("caller 2 join")
        .expect("caller 2 must succeed");
    assert!(spec_url(&res2).contains("deezer.cdn.test/77"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct MockPrefetchProvider {
    provider_id: &'static str,
    resolve_calls: Arc<AtomicUsize>,
    delay: Duration,
    slow_track_id: Option<String>,
    slow_started: Arc<Notify>,
    slow_cancelled: Arc<Notify>,
    slow_was_cancelled: Arc<AtomicBool>,
    base_now: u64,
}

#[async_trait]
impl MediaProvider for MockPrefetchProvider {
    fn provider_id(&self) -> &'static str {
        self.provider_id
    }

    async fn search(
        &self,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<CanonicalAlbum>, ProviderError> {
        Ok(Vec::new())
    }

    async fn get_track(&self, track_id: &str) -> Result<TrackSource, ProviderError> {
        Err(ProviderError::track_not_found(self.provider_id, track_id))
    }

    async fn get_playlist(&self, playlist_id: &str) -> Result<MediaPlaylist, ProviderError> {
        Err(ProviderError::Other(format!(
            "playlist {playlist_id} not implemented in mock"
        )))
    }

    async fn resolve_stream(
        &self,
        track_id: &str,
        quality: &str,
        cancel_token: CancellationToken,
    ) -> Result<StreamSourceSpec, ProviderError> {
        self.resolve_calls.fetch_add(1, Ordering::SeqCst);
        let key = StreamKey::new(self.provider_id, track_id, quality);

        if self.slow_track_id.as_deref() == Some(track_id) {
            self.slow_started.notify_one();
            tokio::select! {
                _ = cancel_token.cancelled() => {
                    self.slow_was_cancelled.store(true, Ordering::SeqCst);
                    self.slow_cancelled.notify_one();
                    return Err(ProviderError::Cancelled);
                }
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        } else if !self.delay.is_zero() {
            tokio::select! {
                _ = cancel_token.cancelled() => return Err(ProviderError::Cancelled),
                _ = tokio::time::sleep(self.delay) => {}
            }
        }

        Ok(direct_spec(
            &key,
            format!(
                "https://mock.cdn.test/{track_id}?expire={}",
                self.base_now + 1800
            ),
            None,
        ))
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        Ok(ProviderHealth {
            provider_id: self.provider_id.to_string(),
            healthy: true,
            authenticated: true,
            latency_ms: 1,
            detail: None,
        })
    }

    async fn refresh_credentials(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

#[tokio::test]
async fn prefetcher_triggers_at_15s_threshold_and_cancels_on_skip() {
    let base_now = 1_700_000_000u64;
    let cache = Arc::new(StreamUrlCache::with_clock(
        StreamCacheConfig::default(),
        None,
        Arc::new(move || base_now),
    ));

    let resolve_calls = Arc::new(AtomicUsize::new(0));
    let slow_started = Arc::new(Notify::new());
    let slow_cancelled = Arc::new(Notify::new());
    let slow_was_cancelled = Arc::new(AtomicBool::new(false));

    let provider: Arc<dyn MediaProvider> = Arc::new(MockPrefetchProvider {
        provider_id: "qobuz",
        resolve_calls: Arc::clone(&resolve_calls),
        delay: Duration::from_millis(10),
        slow_track_id: Some("track-B-slow".to_string()),
        slow_started: Arc::clone(&slow_started),
        slow_cancelled: Arc::clone(&slow_cancelled),
        slow_was_cancelled: Arc::clone(&slow_was_cancelled),
        base_now,
    });

    let mut providers = HashMap::new();
    providers.insert("qobuz".to_string(), provider);

    let prefetcher =
        StreamPrefetcher::from_providers(Arc::clone(&cache), providers, PrefetchConfig::default());

    let track_a = StreamKey::new("qobuz", "track-A", "hi_res");
    let track_b = StreamKey::new("qobuz", "track-B", "hi_res");

    prefetcher.on_queue_update(QueueUpdateEvent {
        current: Some(track_a.clone()),
        next: Some(track_b.clone()),
    });

    // Remaining = 25s (> 15s threshold) must NOT trigger prefetch
    prefetcher.on_playback_progress(PlaybackProgressEvent {
        track_key: track_a.clone(),
        remaining_secs: 25,
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(resolve_calls.load(Ordering::SeqCst), 0);
    assert!(!prefetcher.is_prefetched(&track_b));

    // Remaining = 15s triggers background prefetch of B
    prefetcher.on_playback_progress(PlaybackProgressEvent {
        track_key: track_a.clone(),
        remaining_secs: 15,
    });

    // Wait briefly for the mock 10ms resolution to populate the cache
    tokio::time::timeout(Duration::from_secs(2), async {
        while !prefetcher.is_prefetched(&track_b) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("track B should be prefetched into cache");

    assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);
    let cached_b = cache.get(&track_b).await.expect("B cached");
    assert!(spec_url(&cached_b.spec).contains("track-B"));

    // Now test immediate cancellation on queue skip while a slow prefetch of B_slow is in-flight
    let track_b_slow = StreamKey::new("qobuz", "track-B-slow", "hi_res");
    let track_c = StreamKey::new("qobuz", "track-C", "hi_res");
    let track_d = StreamKey::new("qobuz", "track-D", "hi_res");

    prefetcher.on_queue_update(QueueUpdateEvent {
        current: Some(track_a.clone()),
        next: Some(track_b_slow.clone()),
    });
    prefetcher.on_playback_progress(PlaybackProgressEvent {
        track_key: track_a.clone(),
        remaining_secs: 15,
    });

    tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
        .await
        .expect("slow prefetch should start");
    assert_eq!(prefetcher.active_prefetch_key(), Some(track_b_slow.clone()));

    // Manual skip / queue update to C -> D MUST immediately cancel track-B-slow
    prefetcher.on_queue_update(QueueUpdateEvent {
        current: Some(track_c),
        next: Some(track_d),
    });

    tokio::time::timeout(Duration::from_millis(500), slow_cancelled.notified())
        .await
        .expect("in-flight prefetch CancellationToken must fire immediately on skip");
    assert!(slow_was_cancelled.load(Ordering::SeqCst));
    assert_eq!(prefetcher.active_prefetch_key(), None);
}

#[tokio::test]
async fn lru_eviction_and_core_db_store_roundtrip() {
    let base_now = 1_700_000_000u64;
    let pool = core_db::open_test_database().await.expect("open test db");
    let store = Arc::new(CoreDbStreamCacheStore::new(pool));

    let config = StreamCacheConfig {
        max_entries: 2,
        ..StreamCacheConfig::default()
    };
    let cache = StreamUrlCache::with_clock(config, Some(store.clone()), Arc::new(move || base_now));

    let k1 = StreamKey::new("qobuz", "1", "flac");
    let k2 = StreamKey::new("qobuz", "2", "flac");
    let k3 = StreamKey::new("qobuz", "3", "flac");

    cache
        .put(
            &k1,
            direct_spec(
                &k1,
                format!("https://cdn.test/1?expire={}", base_now + 1200),
                None,
            ),
        )
        .await;
    cache
        .put(
            &k2,
            direct_spec(
                &k2,
                format!("https://cdn.test/2?expire={}", base_now + 1200),
                None,
            ),
        )
        .await;
    // Touch k1 so k2 becomes the LRU entry
    assert!(cache.get_memory(&k1).is_some());

    // Inserting k3 evicts k2 from memory LRU (while k2 remains persisted in SQLite store)
    cache
        .put(
            &k3,
            direct_spec(
                &k3,
                format!("https://cdn.test/3?expire={}", base_now + 1200),
                None,
            ),
        )
        .await;
    assert_eq!(cache.len(), 2);
    assert!(cache.contains_valid(&k1));
    assert!(!cache.contains_valid(&k2));
    assert!(cache.contains_valid(&k3));

    // Async get() warms k2 back from CoreDbStreamCacheStore
    let restored = cache
        .get(&k2)
        .await
        .expect("k2 restored from CoreDbStreamCacheStore");
    assert!(spec_url(&restored.spec).contains("/2?"));
    assert!(cache.contains_valid(&k2));

    // invalidate_provider removes entries from memory and SQLite store
    cache.invalidate_provider("qobuz").await;
    assert!(cache.is_empty());
    assert!(cache.get(&k2).await.is_none());
}
