use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use core_providers::process_guard::{BinaryKind, BinaryLocator, ProcessOutput, ProcessSpec};
use core_providers::providers::{
    AppleMusicConfig, AppleMusicCredentials, AppleMusicProvider, DeezerMediaProvider,
    QobuzMediaProvider, TidalMediaProvider, YtDlpCommandRunner, YtMusicConfig, YtMusicProvider,
};
use core_providers::{
    DeezerConfig, DeezerProvider, HttpRequest, HttpResponse, MediaProvider, MockHttpTransport,
    ProviderError, QobuzConfig, QobuzProvider, RetryPolicy, SingleFlightRefreshGate, TidalConfig,
    TidalProvider, TidalTokenResponse, send_http_with_retry,
};
use core_types::{StreamKey, StreamSourceSpec};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fast_retry_policy() -> RetryPolicy {
    RetryPolicy {
        max_retries: 3,
        base_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(50),
        jitter_ratio: 0.0,
    }
}

#[tokio::test]
async fn retry_policy_handles_429_retry_after_and_fast_cancel_mid_backoff() {
    let transport = MockHttpTransport::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cl = Arc::clone(&calls);

    transport
        .register_fn("/catalog/rate-limited", move |_req| {
            let n = calls_cl.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Ok(HttpResponse {
                    status: 429,
                    headers: vec![("Retry-After".to_string(), "0".to_string())],
                    body: r#"{"error":"rate limited"}"#.to_string(),
                })
            } else {
                Ok(HttpResponse::ok_json(r#"{"status":"recovered"}"#))
            }
        })
        .await;

    let cancel = CancellationToken::new();
    let resp = send_http_with_retry(
        &transport,
        &HttpRequest::get("https://api.example.test/catalog/rate-limited"),
        &fast_retry_policy(),
        &cancel,
    )
    .await
    .expect("should succeed after retrying 429 with Retry-After");
    assert_eq!(resp.status, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Now test cancelling mid-backoff on a long Retry-After returns Cancelled in < 200ms.
    let slow_transport = MockHttpTransport::new();
    slow_transport
        .register_exact(
            "/catalog/slow-429",
            HttpResponse {
                status: 429,
                headers: vec![("Retry-After".to_string(), "30".to_string())],
                body: "slow down".to_string(),
            },
        )
        .await;

    let long_policy = RetryPolicy {
        max_retries: 3,
        base_delay: Duration::from_secs(10),
        max_delay: Duration::from_secs(30),
        jitter_ratio: 0.0,
    };
    let cancel_token = CancellationToken::new();
    let trigger = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        trigger.cancel();
    });

    let started = Instant::now();
    let err = send_http_with_retry(
        &slow_transport,
        &HttpRequest::get("https://api.example.test/catalog/slow-429"),
        &long_policy,
        &cancel_token,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ProviderError::Cancelled));
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "cancellation during Retry-After backoff took {:?}, expected < 200ms",
        started.elapsed()
    );
}

#[tokio::test]
async fn single_flight_refresh_gate_runs_once_for_five_concurrent_callers() {
    let gate = Arc::new(SingleFlightRefreshGate::new());
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let observed = gate.current_epoch();

    let mut handles = Vec::new();
    for _ in 0..5 {
        let gate = Arc::clone(&gate);
        let refresh_calls = Arc::clone(&refresh_calls);
        handles.push(tokio::spawn(async move {
            let cancel = CancellationToken::new();
            gate.refresh_once(observed, &cancel, || async {
                refresh_calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(())
            })
            .await
        }));
    }

    let mut leaders = 0usize;
    let mut followers = 0usize;
    for h in handles {
        match h.await.unwrap().unwrap() {
            true => leaders += 1,
            false => followers += 1,
        }
    }

    assert_eq!(leaders, 1);
    assert_eq!(followers, 4);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(gate.current_epoch(), observed + 1);
}

#[tokio::test]
async fn tidal_media_provider_full_contract_and_cancellation() {
    let transport = Arc::new(MockHttpTransport::new());
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_cl = Arc::clone(&refresh_calls);

    transport
        .register_fn("token", move |_req| {
            refresh_calls_cl.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json(
                serde_json::json!({
                    "access_token": "test-tidal-fresh-token",
                    "refresh_token": "test-tidal-refresh-2",
                    "token_type": "Bearer",
                    "expires_in": 3600,
                    "user_id": 100
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_fn("search/albums", |req| {
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if auth == "Bearer test-tidal-stale-token" {
                return Ok(HttpResponse::error_json(401, r#"{"message":"expired"}"#));
            }
            Ok(HttpResponse::ok_json(
                serde_json::json!({
                    "items": [{
                        "id": 9001,
                        "title": "Kind of Blue",
                        "artist": { "name": "Miles Davis" },
                        "releaseDate": "1959-08-17",
                        "audioQuality": "HI_RES_LOSSLESS"
                    }]
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_exact(
            "tracks/7001/playbackinfo",
            HttpResponse::ok_json(
                serde_json::json!({
                    "audioQuality": "LOSSLESS",
                    "sampleRate": 44100,
                    "bitDepth": 16,
                    "manifestMimeType": "application/vnd.tidal.bts",
                    "manifest": STANDARD.encode(
                        serde_json::json!({
                            "mimeType": "audio/flac",
                            "codecs": "flac",
                            "encryptionType": "NONE",
                            "urls": ["https://stream.tidal.test/7001.flac?expire=1893456000"]
                        })
                        .to_string()
                        .as_bytes()
                    )
                })
                .to_string(),
            ),
        )
        .await;

    transport
        .register_exact(
            "tracks/7001",
            HttpResponse::ok_json(
                serde_json::json!({
                    "id": 7001,
                    "title": "So What",
                    "trackNumber": 1,
                    "volumeNumber": 1,
                    "duration": 562,
                    "audioQuality": "LOSSLESS",
                    "album": { "id": 9001 }
                })
                .to_string(),
            ),
        )
        .await;

    transport
        .register_exact(
            "playlists/pl-tidal-1",
            HttpResponse::ok_json(
                serde_json::json!({
                    "uuid": "pl-tidal-1",
                    "title": "Jazz Classics",
                    "description": "Late night jazz",
                    "creator": { "name": "Curator" },
                    "tracks": {
                        "items": [{
                            "id": 7001,
                            "title": "So What",
                            "trackNumber": 1,
                            "volumeNumber": 1,
                            "duration": 562,
                            "audioQuality": "LOSSLESS",
                            "album": { "id": 9001 }
                        }]
                    }
                })
                .to_string(),
            ),
        )
        .await;

    let inner = Arc::new(TidalProvider::with_config(
        TidalConfig::default(),
        transport,
        None,
    ));
    inner
        .login_with_tokens(TidalTokenResponse {
            access_token: "test-tidal-stale-token".to_string(),
            refresh_token: "test-tidal-refresh-1".to_string(),
            token_type: "Bearer".to_string(),
            expires_in: 3600,
            user_id: 100,
            issued_at: now_secs(),
        })
        .await
        .unwrap();

    let provider = TidalMediaProvider::new(inner).with_retry_policy(fast_retry_policy());
    assert_eq!(provider.provider_id(), "tidal");

    let health = provider.health_check().await.unwrap();
    assert!(health.healthy && health.authenticated);

    // Search triggers 401 -> single-flight refresh -> succeeds.
    let albums = provider.search("Miles Davis", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Kind of Blue");
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

    let track = provider.get_track("7001").await.unwrap();
    assert_eq!(track.title, "So What");

    let playlist = provider.get_playlist("pl-tidal-1").await.unwrap();
    assert_eq!(playlist.title, "Jazz Classics");
    assert_eq!(playlist.tracks.len(), 1);

    let spec = provider
        .resolve_stream("7001", "LOSSLESS", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(spec.key(), &StreamKey::new("tidal", "7001", "LOSSLESS"));

    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let err = provider
        .resolve_stream("7001", "LOSSLESS", pre_cancelled)
        .await
        .unwrap_err();
    assert!(matches!(err, ProviderError::Cancelled));
}

#[tokio::test]
async fn qobuz_media_provider_full_contract_and_single_flight_401() {
    let transport = Arc::new(MockHttpTransport::new());
    let login_calls = Arc::new(AtomicUsize::new(0));
    let login_calls_cl = Arc::clone(&login_calls);

    transport
        .register_fn("user/login", move |_req| {
            login_calls_cl.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json(
                serde_json::json!({
                    "user": {
                        "id": 42,
                        "user_auth_token": "test-qobuz-fresh-token",
                        "credential": {
                            "parameters": {
                                "hires": true,
                                "max_streaming_quality": 27
                            }
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_exact(
            "catalog/search",
            HttpResponse::ok_json(
                serde_json::json!({
                    "albums": {
                        "items": [{
                            "id": "qb-alb-1",
                            "title": "Aja",
                            "artist": { "name": "Steely Dan" },
                            "maximum_sampling_rate": 192.0,
                            "maximum_bit_depth": 24
                        }]
                    }
                })
                .to_string(),
            ),
        )
        .await;

    transport
        .register_exact(
            "track/getFileUrl",
            HttpResponse::ok_json(
                serde_json::json!({
                    "format_id": 27,
                    "mime_type": "audio/flac",
                    "sampling_rate": 192.0,
                    "bit_depth": 24,
                    "url": "https://stream.qobuz.test/555.flac?exp=1893456000"
                })
                .to_string(),
            ),
        )
        .await;

    transport
        .register_exact(
            "track/get",
            HttpResponse::ok_json(
                serde_json::json!({
                    "id": "555",
                    "title": "Deacon Blues",
                    "track_number": 3,
                    "media_number": 1,
                    "duration": 457,
                    "maximum_sampling_rate": 192.0,
                    "maximum_bit_depth": 24
                })
                .to_string(),
            ),
        )
        .await;

    transport
        .register_fn("playlist/get", |req| {
            let tok = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-user-auth-token"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if tok != "test-qobuz-fresh-token" {
                return Ok(HttpResponse::error_json(401, r#"{"message":"expired"}"#));
            }
            Ok(HttpResponse::ok_json(
                serde_json::json!({
                    "id": "pl-qb-1",
                    "name": "Audiophile Reference",
                    "owner": { "name": "Test Curator" },
                    "tracks": {
                        "items": [{
                            "id": "555",
                            "title": "Deacon Blues",
                            "track_number": 1,
                            "media_number": 1,
                            "duration": 457,
                            "maximum_sampling_rate": 192.0,
                            "maximum_bit_depth": 24
                        }]
                    }
                })
                .to_string(),
            ))
        })
        .await;

    let cfg = QobuzConfig::from_credentials(
        "test-user@example.test",
        "test-password",
        Some("test-app-id".to_string()),
        None,
    )
    .unwrap();
    let inner = Arc::new(QobuzProvider::new(cfg, transport, None));
    let provider = Arc::new(QobuzMediaProvider::new(inner).with_retry_policy(fast_retry_policy()));
    assert_eq!(provider.provider_id(), "qobuz");

    // 5 concurrent playlist requests hitting 401 should coalesce login to a single call.
    let mut handles = Vec::new();
    for _ in 0..5 {
        let p = Arc::clone(&provider);
        handles.push(tokio::spawn(async move { p.get_playlist("pl-qb-1").await }));
    }
    for h in handles {
        let pl = h.await.unwrap().unwrap();
        assert_eq!(pl.title, "Audiophile Reference");
        assert_eq!(pl.tracks.len(), 1);
    }
    assert_eq!(login_calls.load(Ordering::SeqCst), 1);

    let health = provider.health_check().await.unwrap();
    assert!(health.healthy && health.authenticated);

    let albums = provider.search("Steely Dan", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Aja");

    let track = provider.get_track("555").await.unwrap();
    assert_eq!(track.title, "Deacon Blues");

    let spec = provider
        .resolve_stream("555", "hi_res_192", CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(spec.key(), &StreamKey::new("qobuz", "555", "hi_res_192"));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        provider
            .resolve_stream("555", "hi_res_192", cancelled)
            .await,
        Err(ProviderError::Cancelled)
    ));
}

#[tokio::test]
async fn deezer_media_provider_full_contract_and_arl_single_flight() {
    let test_arl = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let transport = Arc::new(MockHttpTransport::new());
    let gw_login_calls = Arc::new(AtomicUsize::new(0));
    let gw_login_calls_cl = Arc::clone(&gw_login_calls);

    transport
        .register_fn("gw-light.php", move |req| {
            let is_song = req
                .query_params
                .iter()
                .any(|(k, v)| k == "method" && v == "song.getData");
            if is_song {
                return Ok(HttpResponse::ok_json(
                    r#"{"error":[],"results":{"TRACK_TOKEN":"test-track-token","GAIN":-3.0}}"#,
                ));
            }
            gw_login_calls_cl.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json(
                r#"{
                    "error": [],
                    "results": {
                        "checkForm": "test-csrf",
                        "OFFER_NAME": "Deezer HiFi",
                        "USER": {
                            "USER_ID": 90001,
                            "BLOG_NAME": "Test Listener",
                            "OPTIONS": {
                                "web_hq": true,
                                "web_lossless": true,
                                "license_token": "test-license"
                            }
                        }
                    }
                }"#,
            ))
        })
        .await;

    transport
        .register_exact(
            "get_url",
            HttpResponse::ok_json(
                r#"{
                    "data": [{
                        "media": [{
                            "format": "FLAC",
                            "exp": 1893456000,
                            "sources": [{ "url": "https://stream.deezer.test/track-88.flac" }]
                        }]
                    }]
                }"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "search/album",
            HttpResponse::ok_json(
                r#"{
                    "data": [{
                        "id": 3001,
                        "title": "Random Access Memories",
                        "artist": { "name": "Daft Punk" },
                        "release_date": "2013-05-17"
                    }]
                }"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "track/88",
            HttpResponse::ok_json(
                r#"{
                    "id": 88,
                    "title": "Giorgio by Moroder",
                    "duration": 544,
                    "track_position": 3,
                    "disk_number": 1,
                    "album": { "id": 3001 }
                }"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "playlist/pl-dz-1",
            HttpResponse::ok_json(
                r#"{
                    "id": 777,
                    "title": "French Touch",
                    "creator": { "name": "Test User" },
                    "tracks": {
                        "data": [{
                            "id": 88,
                            "title": "Giorgio by Moroder",
                            "duration": 544,
                            "track_position": 1,
                            "disk_number": 1,
                            "album": { "id": 3001 }
                        }]
                    }
                }"#,
            ),
        )
        .await;

    let inner = Arc::new(DeezerProvider::with_transport(
        DeezerConfig::from_arl(test_arl),
        transport,
        None,
    ));
    let provider = DeezerMediaProvider::new(inner).with_retry_policy(fast_retry_policy());
    assert_eq!(provider.provider_id(), "deezer");

    let health = provider.health_check().await.unwrap();
    assert!(health.healthy && health.authenticated);

    provider.refresh_credentials().await.unwrap();
    assert_eq!(gw_login_calls.load(Ordering::SeqCst), 1);

    let albums = provider.search("Daft Punk", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Random Access Memories");

    let track = provider.get_track("88").await.unwrap();
    assert_eq!(track.title, "Giorgio by Moroder");

    let playlist = provider.get_playlist("pl-dz-1").await.unwrap();
    assert_eq!(playlist.title, "French Touch");
    assert_eq!(playlist.tracks.len(), 1);

    let spec = provider
        .resolve_stream("88", "FLAC", CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(spec, StreamSourceSpec::EncryptedRange { .. }));
    assert_eq!(spec.key(), &StreamKey::new("deezer", "88", "FLAC"));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        provider.resolve_stream("88", "FLAC", cancelled).await,
        Err(ProviderError::Cancelled)
    ));
}

#[tokio::test]
async fn apple_music_provider_full_contract_401_refresh_451_and_cancel() {
    let transport = Arc::new(MockHttpTransport::new());
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_cl = Arc::clone(&refresh_calls);

    transport
        .register_fn("catalog/us/search", |req| {
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if auth == "Bearer test-expired-dev-token" {
                return Ok(HttpResponse::error_json(401, r#"{"message":"expired"}"#));
            }
            Ok(HttpResponse::ok_json(
                r#"{
                    "results": {
                        "albums": {
                            "data": [{
                                "id": "am-alb-1",
                                "attributes": {
                                    "name": "In Rainbows",
                                    "artistName": "Radiohead",
                                    "releaseDate": "2007-10-10",
                                    "artwork": { "url": "https://img.apple.test/{w}x{h}.jpg" }
                                }
                            }]
                        }
                    }
                }"#,
            ))
        })
        .await;

    transport
        .register_exact(
            "catalog/us/songs/1440857781",
            HttpResponse::ok_json(
                r#"{
                    "data": [{
                        "id": "1440857781",
                        "attributes": {
                            "name": "15 Step",
                            "albumName": "In Rainbows",
                            "discNumber": 1,
                            "trackNumber": 1,
                            "durationInMillis": 237000,
                            "isrc": "GBBKS0700001",
                            "url": "https://music.apple.test/us/song/1440857781",
                            "previews": [{ "url": "https://preview.apple.test/1440857781.m4a" }]
                        }
                    }]
                }"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "catalog/us/songs/geo-blocked",
            HttpResponse::error_json(451, r#"{"message":"Unavailable in storefront"}"#),
        )
        .await;

    transport
        .register_exact(
            "catalog/us/playlists/pl.u-test",
            HttpResponse::ok_json(
                r#"{
                    "data": [{
                        "id": "pl.u-test",
                        "attributes": {
                            "name": "Spatial Essentials",
                            "curatorName": "Apple Music",
                            "description": { "standard": "Reference tracks" }
                        },
                        "relationships": {
                            "tracks": {
                                "data": [{
                                    "id": "1440857781",
                                    "attributes": {
                                        "name": "15 Step",
                                        "albumName": "In Rainbows",
                                        "durationInMillis": 237000
                                    }
                                }]
                            }
                        }
                    }]
                }"#,
            ),
        )
        .await;

    let provider = AppleMusicProvider::new(
        AppleMusicConfig {
            developer_token: Some("test-expired-dev-token".to_string()),
            music_user_token: Some("test-user-token".to_string()),
            storefront: "us".to_string(),
            base_url: "https://api.music.apple.test/v1".to_string(),
        },
        transport,
    )
    .with_retry_policy(fast_retry_policy())
    .with_credential_refresher(Arc::new(move || {
        let counter = Arc::clone(&refresh_calls_cl);
        Box::pin(async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(AppleMusicCredentials {
                developer_token: Some("test-fresh-dev-token".to_string()),
                music_user_token: None,
            })
        })
    }));

    assert_eq!(provider.provider_id(), "apple_music");
    let health = provider.health_check().await.unwrap();
    assert!(health.healthy && health.authenticated);

    let albums = provider.search("Radiohead", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "In Rainbows");
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

    let track = provider.get_track("1440857781").await.unwrap();
    assert_eq!(track.title, "15 Step");

    let playlist = provider.get_playlist("pl.u-test").await.unwrap();
    assert_eq!(playlist.title, "Spatial Essentials");
    assert_eq!(playlist.tracks.len(), 1);

    let spec = provider
        .resolve_stream("1440857781", "lossless", CancellationToken::new())
        .await
        .unwrap();
    match spec {
        StreamSourceSpec::ExternalBackend {
            key,
            provider_id,
            preview_url,
            external_web_url,
            ..
        } => {
            assert_eq!(key, StreamKey::new("apple_music", "1440857781", "lossless"));
            assert_eq!(provider_id, "apple_music");
            assert_eq!(
                preview_url.as_deref(),
                Some("https://preview.apple.test/1440857781.m4a")
            );
            assert_eq!(
                external_web_url.as_deref(),
                Some("https://music.apple.test/us/song/1440857781")
            );
        }
        other => panic!("expected ExternalBackend, got {other:?}"),
    }

    let geo_err = provider
        .resolve_stream("geo-blocked", "lossless", CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(geo_err, ProviderError::RegionBlocked(_)));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        provider
            .resolve_stream("1440857781", "lossless", cancelled)
            .await,
        Err(ProviderError::Cancelled)
    ));
}

struct MockYtDlpRunner {
    recorded_args: Mutex<Vec<Vec<String>>>,
}

impl MockYtDlpRunner {
    fn new() -> Self {
        Self {
            recorded_args: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl YtDlpCommandRunner for MockYtDlpRunner {
    async fn run(
        &self,
        spec: &ProcessSpec,
        cancel: CancellationToken,
    ) -> Result<ProcessOutput, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        self.recorded_args.lock().await.push(spec.args.clone());

        let target = spec.args.last().cloned().unwrap_or_default();
        if target.starts_with("ytsearch") {
            let body = serde_json::json!({
                "entries": [{
                    "id": "yt123456789",
                    "title": "Nude",
                    "artist": "Radiohead",
                    "duration": 255.0,
                    "thumbnail": "https://i.ytimg.test/vi/yt123456789/hqdefault.jpg"
                }]
            })
            .to_string();
            return Ok(ProcessOutput {
                exit_code: Some(0),
                stdout: body.into_bytes(),
                stderr: String::new(),
                stdout_truncated: false,
            });
        }
        if target.contains("playlist?list=") {
            let body = serde_json::json!({
                "id": "PL-TEST-1",
                "title": "Focus Beats",
                "uploader": "Test Channel",
                "entries": [{
                    "id": "yt123456789",
                    "title": "Nude",
                    "duration": 255.0
                }]
            })
            .to_string();
            return Ok(ProcessOutput {
                exit_code: Some(0),
                stdout: body.into_bytes(),
                stderr: String::new(),
                stdout_truncated: false,
            });
        }
        if target.contains("geoBlockedId") {
            return Err(ProviderError::ProcessFailed {
                binary: "yt-dlp".to_string(),
                exit_code: Some(1),
                stderr: "ERROR: This video is not available in your country".to_string(),
            });
        }

        let body = serde_json::json!({
            "id": "yt123456789",
            "title": "Nude",
            "album": "In Rainbows",
            "duration": 255.0,
            "url": "https://rr1.googlevideo.test/videoplayback?itag=251&expire=1893456000",
            "ext": "webm",
            "acodec": "opus",
            "asr": 48000,
            "abr": 160.0,
            "filesize": 4_194_304,
            "loudnessDb": -2.5,
            "http_headers": { "User-Agent": "LuminaTest/1.0" }
        })
        .to_string();

        Ok(ProcessOutput {
            exit_code: Some(0),
            stdout: body.into_bytes(),
            stderr: String::new(),
            stdout_truncated: false,
        })
    }
}

#[tokio::test]
async fn ytmusic_provider_full_contract_binary_locator_flags_and_cancel() {
    let temp = tempfile::tempdir().unwrap();
    let fake_ytdlp = temp.path().join(BinaryKind::YtDlp.executable_name());
    let fake_deno = temp.path().join(BinaryKind::Deno.executable_name());
    let fake_ffmpeg = temp.path().join(BinaryKind::Ffmpeg.executable_name());
    std::fs::write(&fake_ytdlp, b"stub").unwrap();
    std::fs::write(&fake_deno, b"stub").unwrap();
    std::fs::write(&fake_ffmpeg, b"stub").unwrap();

    let locator = BinaryLocator::new()
        .with_override(BinaryKind::YtDlp, &fake_ytdlp)
        .with_override(BinaryKind::Deno, &fake_deno)
        .with_override(BinaryKind::Ffmpeg, &fake_ffmpeg)
        .with_system_fallback(false);

    let transport = Arc::new(MockHttpTransport::new());
    transport
        .register_exact(
            "youtubei/v1/search",
            HttpResponse::ok_json(
                serde_json::json!({
                    "contents": {
                        "tabbedSearchResultsRenderer": {
                            "tabs": [{
                                "tabRenderer": {
                                    "content": {
                                        "sectionListRenderer": {
                                            "contents": [{
                                                "musicShelfRenderer": {
                                                    "contents": [{
                                                        "musicResponsiveListItemRenderer": {
                                                            "playlistItemData": { "videoId": "yt123456789" },
                                                            "flexColumns": [
                                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Nude" }] } } },
                                                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Radiohead", "navigationEndpoint": { "browseEndpoint": { "browseId": "UC-rh", "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_ARTIST" } } } }] } } }
                                                            ],
                                                            "thumbnail": { "musicThumbnailRenderer": { "thumbnail": { "thumbnails": [{ "url": "https://i.ytimg.test/vi/yt123456789/hqdefault.jpg", "width": 480, "height": 360 }] } } }
                                                        }
                                                    }]
                                                }
                                            }]
                                        }
                                    }
                                }
                            }]
                        }
                    }
                })
                .to_string(),
            ),
        )
        .await;
    transport
        .register_exact(
            "youtubei/v1/next",
            HttpResponse::ok_json(
                serde_json::json!({
                    "contents": {
                        "singleColumnMusicWatchNextResultsRenderer": {
                            "tabbedRenderer": {
                                "watchNextTabbedResultsRenderer": {
                                    "tabs": [{
                                        "tabRenderer": {
                                            "content": {
                                                "musicQueueRenderer": {
                                                    "content": {
                                                        "playlistPanelRenderer": {
                                                            "contents": [{
                                                                "playlistPanelVideoRenderer": {
                                                                    "videoId": "yt123456789",
                                                                    "selected": true,
                                                                    "title": { "runs": [{ "text": "Nude" }] },
                                                                    "longBylineText": { "runs": [{ "text": "Radiohead" }, { "text": " • " }, { "text": "In Rainbows" }] },
                                                                    "lengthText": { "runs": [{ "text": "4:15" }] }
                                                                }
                                                            }]
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }
                })
                .to_string(),
            ),
        )
        .await;
    transport
        .register_exact(
            "youtubei/v1/browse",
            HttpResponse::ok_json(
                serde_json::json!({
                    "header": {
                        "musicResponsiveHeaderRenderer": {
                            "title": { "runs": [{ "text": "Focus Beats" }] },
                            "straplineTextOne": { "runs": [{ "text": "Test Channel" }] }
                        }
                    },
                    "contents": {
                        "twoColumnBrowseResultsRenderer": {
                            "secondaryContents": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicPlaylistShelfRenderer": {
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "yt123456789" },
                                                    "flexColumns": [
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Nude" }] } } },
                                                        { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Radiohead" }, { "text": " • " }, { "text": "4:15" }] } } }
                                                    ]
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }
                })
                .to_string(),
            ),
        )
        .await;

    let runner = Arc::new(MockYtDlpRunner::new());
    let provider = YtMusicProvider::with_runner_and_transport(
        YtMusicConfig {
            binary_locator: locator,
            retry_policy: fast_retry_policy(),
            ..Default::default()
        },
        runner.clone(),
        transport,
    );

    assert_eq!(provider.provider_id(), "youtube_music");
    let health = provider.health_check().await.unwrap();
    assert!(health.healthy);

    let albums = provider.search("Radiohead Nude", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Nude");

    let track = provider.get_track("yt123456789").await.unwrap();
    assert_eq!(track.title, "Nude");

    let playlist = provider.get_playlist("PL-TEST-1").await.unwrap();
    assert_eq!(playlist.title, "Focus Beats");
    assert_eq!(playlist.tracks.len(), 1);
    assert!(
        runner.recorded_args.lock().await.is_empty(),
        "InnerTube search/get_track/get_playlist should not spawn yt-dlp"
    );

    let spec = provider
        .resolve_stream("yt123456789", "opus", CancellationToken::new())
        .await
        .unwrap();
    match spec {
        StreamSourceSpec::DirectRange {
            key,
            url,
            headers,
            content_length,
            bitrate_bps,
            hint_extension,
            expire_at,
            loudness,
            ..
        } => {
            assert_eq!(key, StreamKey::new("youtube_music", "yt123456789", "opus"));
            assert!(url.contains("googlevideo.test"));
            assert_eq!(
                headers.get("User-Agent").map(String::as_str),
                Some("LuminaTest/1.0")
            );
            assert_eq!(content_length, Some(4_194_304));
            assert_eq!(bitrate_bps, Some(160_000));
            assert_eq!(hint_extension.as_deref(), Some("webm"));
            assert_eq!(expire_at, Some(1_893_456_000));
            let l = loudness.expect("loudnessDb should map to NormalizedLoudness");
            assert!((l.gain_db - 2.5).abs() < 1e-4);
        }
        other => panic!("expected DirectRange, got {other:?}"),
    }

    // Verify yt-dlp was invoked with --no-config, --force-ipv4, -j, --js-runtimes deno:<path>, --ffmpeg-location <dir>.
    {
        let recorded = runner.recorded_args.lock().await;
        let last_args = recorded.last().unwrap();
        assert!(last_args.contains(&"--no-config".to_string()));
        assert!(last_args.contains(&"--force-ipv4".to_string()));
        assert!(last_args.contains(&"-j".to_string()));
        assert!(last_args.iter().any(|a| a.starts_with("deno:")));
        assert!(last_args.contains(&"--ffmpeg-location".to_string()));
    }

    let geo_err = provider
        .resolve_stream("geoBlockedId", "opus", CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(geo_err, ProviderError::RegionBlocked(_)));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        provider
            .resolve_stream("yt123456789", "opus", cancelled)
            .await,
        Err(ProviderError::Cancelled)
    ));

    // Verify missing binary reports unhealthy in health_check and BinaryMissing in resolve_stream.
    let missing_provider = YtMusicProvider::new(YtMusicConfig {
        binary_locator: BinaryLocator::new().with_system_fallback(false),
        retry_policy: fast_retry_policy(),
        ..Default::default()
    });
    let missing_health = missing_provider.health_check().await.unwrap();
    assert!(!missing_health.healthy);
    let missing_err = missing_provider
        .resolve_stream("yt123456789", "opus", CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(missing_err, ProviderError::BinaryMissing { .. }));
}

#[tokio::test]
async fn ytmusic_provider_executes_real_guarded_subprocess_via_binary_locator() {
    let temp = tempfile::tempdir().unwrap();

    #[cfg(target_os = "windows")]
    let fake_ytdlp = {
        let path = temp.path().join("fake-yt-dlp.cmd");
        let script = "@echo off\r\necho {\"id\":\"subproc01\",\"title\":\"Guarded Track\",\"duration\":120,\"url\":\"https://cdn.example.test/subproc01.webm?expire=1893456789\",\"ext\":\"webm\",\"acodec\":\"opus\",\"abr\":128}\r\n";
        std::fs::write(&path, script).unwrap();
        path
    };

    #[cfg(unix)]
    let fake_ytdlp = {
        use std::os::unix::fs::PermissionsExt;
        let path = temp.path().join("fake-yt-dlp");
        let script = "#!/bin/sh\necho '{\"id\":\"subproc01\",\"title\":\"Guarded Track\",\"duration\":120,\"url\":\"https://cdn.example.test/subproc01.webm?expire=1893456789\",\"ext\":\"webm\",\"acodec\":\"opus\",\"abr\":128}'\n";
        std::fs::write(&path, script).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    };

    let provider = YtMusicProvider::new(YtMusicConfig {
        binary_locator: BinaryLocator::new()
            .with_override(BinaryKind::YtDlp, fake_ytdlp)
            .with_system_fallback(false),
        retry_policy: fast_retry_policy(),
        ..Default::default()
    });

    let spec = provider
        .resolve_stream("subproc01", "opus", CancellationToken::new())
        .await
        .expect("real ProcessGuard execution via BinaryLocator override should succeed");
    match spec {
        StreamSourceSpec::DirectRange {
            key,
            url,
            expire_at,
            bitrate_bps,
            ..
        } => {
            assert_eq!(key, StreamKey::new("youtube_music", "subproc01", "opus"));
            assert_eq!(
                url,
                "https://cdn.example.test/subproc01.webm?expire=1893456789"
            );
            assert_eq!(expire_at, Some(1_893_456_789));
            assert_eq!(bitrate_bps, Some(128_000));
        }
        other => panic!("expected DirectRange, got {other:?}"),
    }
}
