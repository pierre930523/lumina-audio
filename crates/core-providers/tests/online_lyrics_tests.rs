use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::tempdir;

use core_db::open_test_database;
use core_providers::http::{HttpResponse, MockHttpTransport};
use core_providers::local::lyrics::{
    DEFAULT_LRCLIB_BASE_URL, LyricsKind, LyricsManager, LyricsSource, LyricsTarget,
};

#[tokio::test]
async fn test_online_lrclib_exact_get_and_sqlite_cache_hit() {
    let pool = open_test_database().await.unwrap();
    let dir = tempdir().unwrap();
    let audio_path = dir.path().join("song.flac");
    fs::write(&audio_path, b"dummy audio").unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let transport = MockHttpTransport::new();
    transport
        .register_fn("/api/get", move |req| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            let ua = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .map(|(_, v)| v.as_str())
                .unwrap_or_default();
            assert!(ua.starts_with("Lumina-Audio/"));
            Ok(HttpResponse::ok_json(
                r#"{
                    "trackName": "Test Song",
                    "artistName": "Test Artist",
                    "albumName": "Test Album",
                    "duration": 180.0,
                    "instrumental": false,
                    "syncedLyrics": "[00:01.00]Hello LRCLIB\n[00:04.00]Second line"
                }"#,
            ))
        })
        .await;

    let target = LyricsTarget {
        track_id: None,
        file_path: Some(audio_path.to_str().unwrap().to_string()),
        title: Some("Test Song".to_string()),
        artist: Some("Test Artist".to_string()),
        album: Some("Test Album".to_string()),
        duration_ms: Some(180_000),
        allow_online: None,
    };

    let res1 = LyricsManager::get_lyrics_with_transport(
        &target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(res1.found);
    assert_eq!(res1.source, LyricsSource::OnlineLrclib);
    assert_eq!(res1.kind, LyricsKind::Synced);
    assert_eq!(res1.lines.len(), 2);
    assert_eq!(res1.lines[0].text, "Hello LRCLIB");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Second call must hit SQLite cache without making another HTTP request.
    let res2 = LyricsManager::get_lyrics_with_transport(
        &target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(res2.found);
    assert_eq!(res2.source, LyricsSource::OnlineLrclib);
    assert_eq!(res2.lines.len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_online_lrclib_search_fallback_selects_best_duration_synced_match() {
    let pool = open_test_database().await.unwrap();
    let transport = MockHttpTransport::new();
    transport
        .register_exact("/api/get", HttpResponse::error_json(404, "{}"))
        .await;
    transport
        .register_exact(
            "/api/search",
            HttpResponse::ok_json(
                r#"[
                    {
                        "trackName": "Starlight",
                        "artistName": "Muse",
                        "duration": 240.0,
                        "instrumental": true,
                        "syncedLyrics": null,
                        "plainLyrics": null
                    },
                    {
                        "trackName": "Starlight (Live)",
                        "artistName": "Muse",
                        "duration": 290.0,
                        "instrumental": false,
                        "syncedLyrics": "[00:01.00]Wrong duration",
                        "plainLyrics": "Wrong duration"
                    },
                    {
                        "trackName": "Starlight",
                        "artistName": "Muse",
                        "duration": 241.0,
                        "instrumental": false,
                        "syncedLyrics": "[00:02.00]Far away",
                        "plainLyrics": "Far away"
                    }
                ]"#,
            ),
        )
        .await;

    let target = LyricsTarget {
        track_id: Some("qobuz:123".to_string()),
        file_path: None,
        title: Some("Starlight".to_string()),
        artist: Some("Muse".to_string()),
        album: Some("Black Holes".to_string()),
        duration_ms: Some(240_000),
        allow_online: Some(true),
    };

    let res = LyricsManager::get_lyrics_with_transport(
        &target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(res.found);
    assert_eq!(res.source, LyricsSource::OnlineLrclib);
    assert_eq!(res.kind, LyricsKind::Synced);
    assert_eq!(res.lines[0].text, "Far away");
}

#[tokio::test]
async fn test_online_lrclib_negative_cache_vs_transient_error() {
    let pool = open_test_database().await.unwrap();

    // 1. 404 NotFound -> negative cached (2nd call makes 0 HTTP requests)
    let calls_404 = Arc::new(AtomicUsize::new(0));
    let calls_404_ref = Arc::clone(&calls_404);
    let transport_404 = MockHttpTransport::new();
    transport_404
        .register_fn("/api/search", move |_| {
            calls_404_ref.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json("[]"))
        })
        .await;

    let target_404 = LyricsTarget {
        track_id: Some("tidal:404".to_string()),
        title: Some("No Lyrics Track".to_string()),
        artist: Some("Artist A".to_string()),
        ..Default::default()
    };

    let r1 = LyricsManager::get_lyrics_with_transport(
        &target_404,
        Some(&pool),
        &transport_404,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(!r1.found);
    assert_eq!(calls_404.load(Ordering::SeqCst), 1);

    let r2 = LyricsManager::get_lyrics_with_transport(
        &target_404,
        Some(&pool),
        &transport_404,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(!r2.found);
    assert_eq!(calls_404.load(Ordering::SeqCst), 1);

    // 2. 503 TransientError -> NOT negative cached (2nd call retries HTTP)
    let calls_503 = Arc::new(AtomicUsize::new(0));
    let calls_503_ref = Arc::clone(&calls_503);
    let transport_503 = MockHttpTransport::new();
    transport_503
        .register_fn("/api/search", move |_| {
            calls_503_ref.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::error_json(503, "Service Unavailable"))
        })
        .await;

    let target_503 = LyricsTarget {
        track_id: Some("tidal:503".to_string()),
        title: Some("Transient Track".to_string()),
        artist: Some("Artist B".to_string()),
        ..Default::default()
    };

    let t1 = LyricsManager::get_lyrics_with_transport(
        &target_503,
        Some(&pool),
        &transport_503,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(!t1.found);
    let t2 = LyricsManager::get_lyrics_with_transport(
        &target_503,
        Some(&pool),
        &transport_503,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(!t2.found);
    assert_eq!(calls_503.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_online_lrclib_respects_local_priority_and_allow_online_false() {
    let pool = open_test_database().await.unwrap();
    let dir = tempdir().unwrap();
    let song_path = dir.path().join("local_first.flac");
    fs::write(&song_path, b"dummy").unwrap();
    fs::write(dir.path().join("local_first.lrc"), "[00:01.00]Local Wins").unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&calls);
    let transport = MockHttpTransport::new();
    transport
        .register_fn("/api/", move |_| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json("[]"))
        })
        .await;

    // Local .lrc sidecar must win with 0 HTTP calls
    let local_target = LyricsTarget {
        file_path: Some(song_path.to_str().unwrap().to_string()),
        title: Some("Local First".to_string()),
        artist: Some("Artist".to_string()),
        ..Default::default()
    };
    let res = LyricsManager::get_lyrics_with_transport(
        &local_target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(res.found);
    assert_eq!(res.source, LyricsSource::SidecarLrc);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // allow_online: Some(false) must skip HTTP even without local lyrics
    let disabled_target = LyricsTarget {
        track_id: Some("ytm:disabled".to_string()),
        title: Some("Disabled".to_string()),
        artist: Some("Artist".to_string()),
        allow_online: Some(false),
        ..Default::default()
    };
    let disabled_res = LyricsManager::get_lyrics_with_transport(
        &disabled_target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(!disabled_res.found);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_online_lrclib_streaming_track_without_local_file() {
    let pool = open_test_database().await.unwrap();
    let transport = MockHttpTransport::new();
    transport
        .register_exact(
            "/api/search",
            HttpResponse::ok_json(
                r#"[{
                    "trackName": "Streaming Hit",
                    "artistName": "Stream Artist",
                    "duration": 200.0,
                    "syncedLyrics": "[00:05.00]Streamed line"
                }]"#,
            ),
        )
        .await;

    let target = LyricsTarget {
        track_id: Some("ytm:abc".to_string()),
        file_path: None,
        title: Some("Streaming Hit".to_string()),
        artist: Some("Stream Artist".to_string()),
        album: None,
        duration_ms: Some(200_000),
        allow_online: None,
    };

    let res = LyricsManager::get_lyrics_with_transport(
        &target,
        Some(&pool),
        &transport,
        DEFAULT_LRCLIB_BASE_URL,
    )
    .await;
    assert!(res.found);
    assert_eq!(res.source, LyricsSource::OnlineLrclib);
    assert_eq!(res.kind, LyricsKind::Synced);
    assert_eq!(res.lines[0].text, "Streamed line");
}
