use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use core_providers::{
    HttpRequest, HttpResponse, HttpTransport, MockHttpTransport, ProviderError,
    PublicCoverArtConfig, PublicCoverArtLookup, PublicCoverArtSource, normalize_cover_cache_key,
    upgrade_itunes_artwork_url,
};

#[tokio::test]
async fn deezer_primary_hit_and_placeholder_rejection() {
    let transport = Arc::new(MockHttpTransport::new());
    let itunes_calls = Arc::new(AtomicUsize::new(0));
    let itunes_calls_c = Arc::clone(&itunes_calls);

    transport
        .register_exact(
            "api.deezer.com/search/album",
            HttpResponse::ok_json(
                r#"{
                    "data": [
                        { "cover_xl": "https://e-cdns-images.dzcdn.net/images/cover//500x500-000000-80-0-0.jpg" },
                        { "cover_big": "http://e-cdns-images.dzcdn.net/images/cover/abc123/500x500.jpg" }
                    ]
                }"#,
            ),
        )
        .await;
    transport
        .register_fn("itunes.apple.com/search", move |_| {
            itunes_calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json(r#"{"results":[]}"#))
        })
        .await;

    let lookup = PublicCoverArtLookup::with_transport(transport, PublicCoverArtConfig::default());
    let res = lookup
        .lookup_cover_url("Daft Punk", "Discovery", Some("One More Time"))
        .await
        .expect("deezer hit");

    assert_eq!(res.source, PublicCoverArtSource::Deezer);
    assert_eq!(
        res.url,
        "https://e-cdns-images.dzcdn.net/images/cover/abc123/500x500.jpg"
    );
    assert_eq!(itunes_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn itunes_fallback_upgrades_thumbnail_to_600x600bb() {
    assert_eq!(
        upgrade_itunes_artwork_url(
            "http://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cover/100x100bb.jpg"
        )
        .as_deref(),
        Some("https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cover/600x600bb.jpg")
    );
    assert_eq!(
        upgrade_itunes_artwork_url(
            "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cover/60x60bb-75.jpg"
        )
        .as_deref(),
        Some("https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/bb/cover/600x600bb-75.jpg")
    );

    let transport = Arc::new(MockHttpTransport::new());
    let mb_calls = Arc::new(AtomicUsize::new(0));
    let mb_calls_c = Arc::clone(&mb_calls);

    transport
        .register_exact("api.deezer.com", HttpResponse::ok_json(r#"{"data":[]}"#))
        .await;
    transport
        .register_exact(
            "itunes.apple.com/search",
            HttpResponse::ok_json(
                r#"{
                    "results": [
                        {
                            "artistName": "Other Band",
                            "collectionName": "Unrelated",
                            "artworkUrl100": "https://is1-ssl.mzstatic.com/image/thumb/wrong/100x100bb.jpg"
                        },
                        {
                            "artistName": "Radiohead",
                            "collectionName": "In Rainbows",
                            "artworkUrl100": "http://is1-ssl.mzstatic.com/image/thumb/Music126/in_rainbows/100x100bb.jpg"
                        }
                    ]
                }"#,
            ),
        )
        .await;
    transport
        .register_fn("musicbrainz.org", move |_| {
            mb_calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json(r#"{"release-groups":[]}"#))
        })
        .await;

    let lookup = PublicCoverArtLookup::with_transport(transport, PublicCoverArtConfig::default());
    let res = lookup
        .lookup_cover_url("Radiohead", "In Rainbows", Some("15 Step"))
        .await
        .expect("itunes hit");

    assert_eq!(res.source, PublicCoverArtSource::Itunes);
    assert_eq!(
        res.url,
        "https://is1-ssl.mzstatic.com/image/thumb/Music126/in_rainbows/600x600bb.jpg"
    );
    assert_eq!(mb_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn musicbrainz_score_threshold_and_user_agent_and_caa() {
    let transport = Arc::new(MockHttpTransport::new());
    let caa_calls = Arc::new(AtomicUsize::new(0));
    let caa_calls_c = Arc::clone(&caa_calls);

    transport
        .register_exact("api.deezer.com", HttpResponse::ok_json(r#"{"data":[]}"#))
        .await;
    transport
        .register_exact(
            "itunes.apple.com",
            HttpResponse::ok_json(r#"{"results":[]}"#),
        )
        .await;
    transport
        .register_fn("musicbrainz.org/ws/2/release-group", |req| {
            let ua = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            assert!(ua.contains("LuminaAudio/"), "missing User-Agent: {ua}");
            let query = req
                .query_params
                .iter()
                .find(|(k, _)| k == "query")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if query.contains("Low Score") {
                return Ok(HttpResponse::ok_json(
                    r#"{"release-groups":[{"id":"rg-low","score":89}]}"#,
                ));
            }
            if query.contains("No Caa") {
                return Ok(HttpResponse::ok_json(
                    r#"{"release-groups":[{"id":"rg-404","score":95}]}"#,
                ));
            }
            Ok(HttpResponse::ok_json(
                r#"{"release-groups":[{"id":"rg-89","score":89},{"id":"rg-exact90","score":"90"}]}"#,
            ))
        })
        .await;
    transport
        .register_fn("coverartarchive.org/release-group", move |req| {
            caa_calls_c.fetch_add(1, Ordering::SeqCst);
            let ua = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("User-Agent"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            assert!(ua.contains("LuminaAudio/"), "missing CAA User-Agent: {ua}");
            if req.url.ends_with("/rg-404") {
                return Ok(HttpResponse::error_json(404, "Not Found"));
            }
            Ok(HttpResponse::ok_json(
                r#"{
                    "images": [
                        {
                            "front": false,
                            "image": "http://coverartarchive.org/release/1/back.jpg",
                            "thumbnails": { "500": "http://coverartarchive.org/release/1/back-500.jpg" }
                        },
                        {
                            "front": true,
                            "image": "http://coverartarchive.org/release/1/front.jpg",
                            "thumbnails": { "500": "http://coverartarchive.org/release/1/front-500.jpg" }
                        }
                    ]
                }"#,
            ))
        })
        .await;

    let lookup = PublicCoverArtLookup::with_transport(transport, PublicCoverArtConfig::default());

    assert!(
        lookup
            .lookup_cover_url("Artist", "Low Score", None)
            .await
            .is_none()
    );
    assert_eq!(caa_calls.load(Ordering::SeqCst), 0);

    let hit = lookup
        .lookup_cover_url("Nujabes", "Modal Soul", None)
        .await
        .expect("score 90 hit");
    assert_eq!(hit.source, PublicCoverArtSource::MusicBrainzCaa);
    assert_eq!(
        hit.url,
        "https://coverartarchive.org/release/1/front-500.jpg"
    );
    assert_eq!(caa_calls.load(Ordering::SeqCst), 1);

    assert!(
        lookup
            .lookup_cover_url("Artist", "No Caa", None)
            .await
            .is_none()
    );
    assert_eq!(caa_calls.load(Ordering::SeqCst), 2);
}

struct FlakyOnceTransport {
    calls: AtomicUsize,
}

#[async_trait]
impl HttpTransport for FlakyOnceTransport {
    async fn execute(&self, req: HttpRequest) -> Result<HttpResponse, ProviderError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n < 3 {
            return Err(ProviderError::Network("temporary outage".to_string()));
        }
        if req.url.contains("api.deezer.com") {
            return Ok(HttpResponse::ok_json(
                r#"{"data":[{"cover_xl":"https://cdn.example.com/recovered.jpg"}]}"#,
            ));
        }
        Ok(HttpResponse::ok_json(r#"{}"#))
    }
}

#[tokio::test]
async fn lru_cache_hits_same_album_and_evicts_least_recently_used() {
    assert_eq!(
        normalize_cover_cache_key("  Daft   Punk ", " Discovery ", Some("Track 1")),
        Some(("daft punk".to_string(), "discovery".to_string()))
    );
    assert_eq!(
        normalize_cover_cache_key("Unknown Artist", "未知專輯", Some("Only Title")),
        Some((String::new(), "only title".to_string()))
    );

    let transport = Arc::new(MockHttpTransport::new());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);

    transport
        .register_fn("api.deezer.com", move |req| {
            hits_c.fetch_add(1, Ordering::SeqCst);
            let q = req
                .query_params
                .iter()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if q.contains("Missing") {
                return Ok(HttpResponse::ok_json(r#"{"data":[]}"#));
            }
            let slug = if q.contains("Album A") {
                "a"
            } else if q.contains("Album B") {
                "b"
            } else {
                "c"
            };
            Ok(HttpResponse::ok_json(format!(
                r#"{{"data":[{{"cover_xl":"https://cdn.example.com/{slug}.jpg"}}]}}"#
            )))
        })
        .await;
    transport
        .register_exact(
            "itunes.apple.com",
            HttpResponse::ok_json(r#"{"results":[]}"#),
        )
        .await;
    transport
        .register_exact(
            "musicbrainz.org",
            HttpResponse::ok_json(r#"{"release-groups":[]}"#),
        )
        .await;

    let cfg = PublicCoverArtConfig {
        cache_capacity: 2,
        timeout: Duration::from_secs(2),
        ..Default::default()
    };
    let lookup = PublicCoverArtLookup::with_transport(transport, cfg);

    // Same (artist, album) across different tracks hits LRU on second call.
    let a1 = lookup
        .lookup_cover_url("Artist", "Album A", Some("Track 1"))
        .await
        .unwrap();
    let a2 = lookup
        .lookup_cover_url("  artist ", " album   a ", Some("Track 2"))
        .await
        .unwrap();
    assert_eq!(a1.url, "https://cdn.example.com/a.jpg");
    assert_eq!(a2.url, a1.url);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Fill capacity with B, touch A so B is LRU, then insert C (evicts B).
    let _b = lookup
        .lookup_cover_url("Artist", "Album B", None)
        .await
        .unwrap();
    let _a3 = lookup
        .lookup_cover_url("Artist", "Album A", None)
        .await
        .unwrap();
    let _c = lookup
        .lookup_cover_url("Artist", "Album C", None)
        .await
        .unwrap();
    assert_eq!(lookup.cache_len(), 2);
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // A stays cached (0 new hits), B was evicted (+1 hit).
    let _a4 = lookup
        .lookup_cover_url("Artist", "Album A", None)
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    let _b2 = lookup
        .lookup_cover_url("Artist", "Album B", None)
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 4);

    // Negative miss is cached (second miss = 0 new calls).
    assert!(
        lookup
            .lookup_cover_url("Artist", "Missing", None)
            .await
            .is_none()
    );
    let before = hits.load(Ordering::SeqCst);
    assert!(
        lookup
            .lookup_cover_url("Artist", "Missing", None)
            .await
            .is_none()
    );
    assert_eq!(hits.load(Ordering::SeqCst), before);

    // Transient transport errors are NOT cached and recover on retry.
    let flaky = PublicCoverArtLookup::with_transport(
        Arc::new(FlakyOnceTransport {
            calls: AtomicUsize::new(0),
        }),
        PublicCoverArtConfig::default(),
    );
    assert!(
        flaky
            .lookup_cover_url("Artist", "Recover", None)
            .await
            .is_none()
    );
    assert_eq!(flaky.cache_len(), 0);
    let recovered = flaky
        .lookup_cover_url("Artist", "Recover", None)
        .await
        .expect("recovers after transient error");
    assert_eq!(recovered.url, "https://cdn.example.com/recovered.jpg");
    assert_eq!(flaky.cache_len(), 1);
}
