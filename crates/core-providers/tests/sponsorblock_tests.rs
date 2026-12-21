use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use core_providers::providers::ytmusic::sponsorblock::merge_and_filter_segments;
use core_providers::{
    HttpRequest, HttpResponse, HttpTransport, MockHttpTransport, ProviderError, RawSponsorSegment,
    SponsorBlockCategory, SponsorBlockClient, sha256_prefix_4,
};

struct HangingTransport;

#[async_trait]
impl HttpTransport for HangingTransport {
    async fn execute(&self, _req: HttpRequest) -> Result<HttpResponse, ProviderError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn test_sponsorblock_privacy_prefix_query_matches_exact_video_id_and_merges_segments() {
    let video_id = "dQw4w9WgXcQ";
    let expected_prefix = sha256_prefix_4(video_id);
    assert_eq!(expected_prefix.len(), 4);
    assert!(expected_prefix.chars().all(|c| c.is_ascii_hexdigit()));

    let transport = Arc::new(MockHttpTransport::new());
    let seen_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_clone = Arc::clone(&seen_urls);

    let body = format!(
        r#"[
            {{
                "videoID": "OtherVid123",
                "segments": [
                    {{"segment": [10.0, 90.0], "category": "sponsor", "actionType": "skip", "videoDuration": 212.0}}
                ]
            }},
            {{
                "videoID": "{video_id}",
                "segments": [
                    {{"segment": [32.0, 48.0], "category": "sponsor", "actionType": "skip", "videoDuration": 212.0}},
                    {{"segment": [0.0, 12.4], "category": "music_offtopic", "actionType": "skip", "videoDuration": 212.0}},
                    {{"segment": [12.0, 20.5], "category": "selfpromo", "actionType": "skip", "videoDuration": 212.0}},
                    {{"segment": [60.0, 80.0], "category": "sponsor", "actionType": "mute", "videoDuration": 212.0}},
                    {{"segment": [90.0, 100.0], "category": "outro", "actionType": "skip", "videoDuration": 212.0}}
                ]
            }}
        ]"#
    );

    transport
        .register_method_fn("GET", "/api/skipSegments/", move |req| {
            assert!(
                !req.url.contains(video_id),
                "full video_id must never be leaked in URL"
            );
            assert!(
                req.query_params.iter().all(|(_, v)| !v.contains(video_id)),
                "full video_id must never be leaked in query params"
            );
            let action_param = req
                .query_params
                .iter()
                .find(|(k, _)| k == "actionTypes")
                .map(|(_, v)| v.as_str());
            assert_eq!(action_param, Some(r#"["skip"]"#));
            seen_clone.lock().unwrap().push(req.url.clone());
            Ok(HttpResponse::ok_json(body.clone()))
        })
        .await;

    let client = SponsorBlockClient::with_transport(transport);
    let segments = client
        .fetch_skip_segments(
            &format!("ytm:{video_id}"),
            &SponsorBlockCategory::default_categories(),
            Some(212.0),
        )
        .await;

    let urls = seen_urls.lock().unwrap();
    assert_eq!(urls.len(), 1);
    assert!(urls[0].ends_with(&format!("/api/skipSegments/{expected_prefix}")));

    // Merged [0.0, 12.4] + [12.0, 20.5] -> [0, 20500] with music_offtopic priority;
    // [32.0, 48.0] -> [32000, 48000]; mute and disabled outro excluded.
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].start_ms, 0);
    assert_eq!(segments[0].end_ms, 20500);
    assert_eq!(segments[0].category, SponsorBlockCategory::MusicOfftopic);
    assert_eq!(
        segments[0].categories,
        vec![
            SponsorBlockCategory::MusicOfftopic,
            SponsorBlockCategory::Selfpromo
        ]
    );
    assert_eq!(segments[1].start_ms, 32000);
    assert_eq!(segments[1].end_ms, 48000);
    assert_eq!(segments[1].category, SponsorBlockCategory::Sponsor);
}

#[test]
fn test_merge_and_filter_segments_rejects_duration_anomalies_and_clamps_eof() {
    let allowed: HashSet<SponsorBlockCategory> = SponsorBlockCategory::default_categories()
        .into_iter()
        .collect();

    let raw = vec![
        // Mismatched videoDuration (400s vs 200s track) -> rejected.
        RawSponsorSegment {
            segment: [5.0, 25.0],
            category: "sponsor".into(),
            action_type: Some("skip".into()),
            video_duration: 400.0,
        },
        // Full track skip (>= 95%) -> rejected.
        RawSponsorSegment {
            segment: [0.0, 195.0],
            category: "music_offtopic".into(),
            action_type: Some("skip".into()),
            video_duration: 200.0,
        },
        // Way beyond end + tolerance -> rejected.
        RawSponsorSegment {
            segment: [220.0, 250.0],
            category: "sponsor".into(),
            action_type: Some("skip".into()),
            video_duration: 200.0,
        },
        // Slightly exceeds 200s within 5% tolerance (202.0 <= 210.0) -> clamped to 200s.
        RawSponsorSegment {
            segment: [185.0, 202.0],
            category: "music_offtopic".into(),
            action_type: Some("skip".into()),
            video_duration: 200.0,
        },
        // Tiny segment < 0.5s -> rejected.
        RawSponsorSegment {
            segment: [50.0, 50.3],
            category: "sponsor".into(),
            action_type: Some("skip".into()),
            video_duration: 200.0,
        },
    ];

    let merged = merge_and_filter_segments(&raw, &allowed, Some(200.0));
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].start_ms, 185_000);
    assert_eq!(merged[0].end_ms, 200_000);
}

#[tokio::test]
async fn test_sponsorblock_degrades_silently_on_404_5xx_malformed_and_timeout() {
    for status in [404_u16, 503_u16] {
        let transport = Arc::new(MockHttpTransport::new());
        transport
            .register_method_fn("GET", "/api/skipSegments/", move |_| {
                Ok(HttpResponse::error_json(status, r#"{"error":"nope"}"#))
            })
            .await;
        let client = SponsorBlockClient::with_transport(transport);
        let res = client
            .fetch_skip_segments(
                "abcDEF12345",
                &SponsorBlockCategory::default_categories(),
                None,
            )
            .await;
        assert!(
            res.is_empty(),
            "status {status} should silently return empty"
        );
    }

    let bad_json_transport = Arc::new(MockHttpTransport::new());
    bad_json_transport
        .register_method_fn("GET", "/api/skipSegments/", |_| {
            Ok(HttpResponse::ok_json("not-json"))
        })
        .await;
    let client_bad = SponsorBlockClient::with_transport(bad_json_transport);
    assert!(
        client_bad
            .fetch_skip_segments(
                "abcDEF12345",
                &SponsorBlockCategory::default_categories(),
                None
            )
            .await
            .is_empty()
    );

    // Timeout case with short 50ms timeout.
    let client_timeout = SponsorBlockClient::with_base_url_and_timeout(
        "https://sponsor.ajay.app",
        Duration::from_millis(50),
        Arc::new(HangingTransport),
    );
    assert!(
        client_timeout
            .fetch_skip_segments(
                "abcDEF12345",
                &SponsorBlockCategory::default_categories(),
                None
            )
            .await
            .is_empty()
    );

    // Empty categories or invalid video_id never touches network.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let spy_transport = Arc::new(MockHttpTransport::new());
    spy_transport
        .register_method_fn("GET", "/api/skipSegments/", move |_| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            Ok(HttpResponse::ok_json("[]"))
        })
        .await;
    let spy_client = SponsorBlockClient::with_transport(spy_transport);
    assert!(
        spy_client
            .fetch_skip_segments(
                "not-a-valid-video-id",
                &SponsorBlockCategory::default_categories(),
                None
            )
            .await
            .is_empty()
    );
    assert!(
        spy_client
            .fetch_skip_segments("abcDEF12345", &[], None)
            .await
            .is_empty()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
