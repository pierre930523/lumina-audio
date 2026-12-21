use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use core_db::{MemoryCredentialStore, ScrobbleRepository, open_test_database};
use core_providers::{
    HttpResponse, MockHttpTransport, ProviderError, ScrobbleManager, compute_backoff_secs,
    is_track_eligible, required_play_secs, should_scrobble, sign_params,
};
use core_types::{
    ScrobbleServiceConfigureRequest, ScrobbleServiceKind, ScrobbleSettings, ScrobbleTrackPayload,
};

fn parse_form_body(body: Option<&[u8]>) -> HashMap<String, String> {
    let raw = body.unwrap_or(&[]);
    url::form_urlencoded::parse(raw)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn sample_track(title: &str, timestamp: i64, duration_secs: u32) -> ScrobbleTrackPayload {
    ScrobbleTrackPayload {
        artist: "Olafur Arnalds".to_string(),
        track: title.to_string(),
        album: Some("re:member".to_string()),
        album_artist: Some("Olafur Arnalds".to_string()),
        duration_secs,
        track_number: Some(3),
        timestamp,
        mbid: Some("rec-mbid-001".to_string()),
        isrc: Some("GBUM71800001".to_string()),
        source_track_id: Some("local-1".to_string()),
    }
}

#[test]
fn test_scrobble_rules_threshold_cap_and_backoff() {
    let default_settings = ScrobbleSettings::default();
    assert!(!is_track_eligible(29, &default_settings));
    assert!(is_track_eligible(30, &default_settings));
    assert_eq!(required_play_secs(29, &default_settings), None);
    assert_eq!(required_play_secs(200, &default_settings), Some(100));
    // 600s at 50% = 300s, capped at 240s.
    assert_eq!(required_play_secs(600, &default_settings), Some(240));
    assert!(should_scrobble(600, 240, &default_settings));
    assert!(!should_scrobble(600, 239, &default_settings));

    let strict_settings = ScrobbleSettings {
        threshold_percent: 80,
        min_duration_secs: 30,
        max_play_secs: 240,
    };
    assert_eq!(required_play_secs(200, &strict_settings), Some(160));
    // 600s at 80% = 480s, still capped at 240s.
    assert_eq!(required_play_secs(600, &strict_settings), Some(240));

    let full_settings = ScrobbleSettings {
        threshold_percent: 100,
        min_duration_secs: 30,
        max_play_secs: 240,
    };
    assert_eq!(required_play_secs(120, &full_settings), Some(120));

    assert_eq!(compute_backoff_secs(0), 30);
    assert_eq!(compute_backoff_secs(1), 60);
    assert_eq!(compute_backoff_secs(6), 1800);
    assert_eq!(compute_backoff_secs(20), 1800);
}

#[tokio::test]
async fn test_lastfm_api_sig_mobile_session_now_playing_and_submit() {
    let mut sig_params = BTreeMap::new();
    sig_params.insert("method".to_string(), "track.updateNowPlaying".to_string());
    sig_params.insert("api_key".to_string(), "k123".to_string());
    sig_params.insert("sk".to_string(), "sk456".to_string());
    sig_params.insert("format".to_string(), "json".to_string());
    let expected_sig =
        core_providers::md5_hex(b"api_keyk123methodtrack.updateNowPlayingsksk456sec789");
    assert_eq!(sign_params(&sig_params, "sec789"), expected_sig);

    let pool = open_test_database().await.expect("open db");
    let creds = Arc::new(MemoryCredentialStore::new());
    let transport = Arc::new(MockHttpTransport::new());
    let captured: Arc<Mutex<Vec<HashMap<String, String>>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_clone = Arc::clone(&captured);

    transport
        .register_method_fn("POST", "audioscrobbler.com", move |req| {
            let form = parse_form_body(req.body.as_deref());
            cap_clone.lock().unwrap().push(form.clone());
            assert!(form.contains_key("api_sig"), "api_sig must be present");
            match form.get("method").map(String::as_str) {
                Some("auth.getMobileSession") => Ok(HttpResponse::ok_json(
                    r#"{"session":{"name":"LuminaUser","key":"session_abc_999","subscriber":0}}"#,
                )),
                Some("track.updateNowPlaying") => {
                    Ok(HttpResponse::ok_json(r#"{"nowplaying":{"track":{"corrected":"0"}}}"#))
                }
                Some("track.scrobble") => Ok(HttpResponse::ok_json(
                    r##"{"scrobbles":{"scrobble":{"ignoredMessage":{"code":"0","#text":""}},"@attr":{"accepted":1,"ignored":0}}}"##,
                )),
                other => Err(ProviderError::InvalidConfig(format!("unexpected method {other:?}"))),
            }
        })
        .await;

    let manager = ScrobbleManager::new(pool.clone(), creds.clone(), transport);
    let status = manager
        .configure_service(ScrobbleServiceConfigureRequest {
            service: ScrobbleServiceKind::LastFm,
            enabled: Some(true),
            base_url: None,
            username: Some("LuminaUser".into()),
            api_key: Some("lastfm_key_1".into()),
            api_secret: Some("lastfm_secret_1".into()),
            session_key: None,
            password: Some("super_secret_pw".into()),
            token: None,
            clear_credentials: None,
        })
        .await
        .expect("configure lastfm mobile session");
    assert!(status.enabled);
    assert!(status.configured);
    assert_eq!(status.username.as_deref(), Some("LuminaUser"));

    // Verify password is never persisted and secrets only live in CredentialStore, not SQLite.
    let db_cfgs_json = serde_json::to_string(
        &ScrobbleRepository::list_service_configs(&pool)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!db_cfgs_json.contains("super_secret_pw"));
    assert!(!db_cfgs_json.contains("lastfm_secret_1"));
    assert!(!db_cfgs_json.contains("session_abc_999"));
    assert!(!db_cfgs_json.contains("lastfm_key_1"));

    let t = sample_track("Saman", 1_700_001_000, 180);
    let np_sent = manager.send_now_playing(&t).await.expect("now playing");
    assert_eq!(np_sent, 1);

    let report = manager.submit_track(&t).await.expect("submit lastfm");
    assert_eq!(report.submitted, 1);
    assert_eq!(report.remaining_pending, 0);

    {
        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[0].get("method").map(String::as_str),
            Some("auth.getMobileSession")
        );
        assert_eq!(
            calls[1].get("method").map(String::as_str),
            Some("track.updateNowPlaying")
        );
        assert_eq!(
            calls[2].get("method").map(String::as_str),
            Some("track.scrobble")
        );
        assert_eq!(calls[2].get("track[0]").map(String::as_str), Some("Saman"));
    }

    // Secret exists in vault.
    let loaded =
        core_providers::ScrobbleCredentialVault::load(creds.as_ref(), ScrobbleServiceKind::LastFm)
            .await
            .unwrap();
    assert!(loaded.is_some());
}

#[tokio::test]
async fn test_listenbrainz_submit_and_offline_5xx_retry_batch() {
    let pool = open_test_database().await.expect("open db");
    let creds = Arc::new(MemoryCredentialStore::new());
    let transport = Arc::new(MockHttpTransport::new());
    let fail_mode = Arc::new(AtomicUsize::new(1)); // 1 = return 503, 0 = succeed
    let submit_bodies: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));

    transport
        .register_method_fn("GET", "/1/validate-token", |req| {
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if auth == "Token lb_valid_token" {
                Ok(HttpResponse::ok_json(
                    r#"{"valid":true,"user_name":"lb_tester"}"#,
                ))
            } else {
                Ok(HttpResponse::error_json(401, r#"{"error":"Unauthorized"}"#))
            }
        })
        .await;

    let fail_ref = Arc::clone(&fail_mode);
    let bodies_ref = Arc::clone(&submit_bodies);
    transport
        .register_method_fn("POST", "/1/submit-listens", move |req| {
            let parsed: serde_json::Value =
                serde_json::from_slice(req.body.as_deref().unwrap_or(&[])).unwrap();
            bodies_ref.lock().unwrap().push(parsed);
            if fail_ref.load(Ordering::SeqCst) == 1 {
                Ok(HttpResponse::error_json(
                    503,
                    r#"{"error":"Service Unavailable"}"#,
                ))
            } else {
                Ok(HttpResponse::ok_json(r#"{"status":"ok"}"#))
            }
        })
        .await;

    let manager = ScrobbleManager::new(pool.clone(), creds, transport);
    let lb_status = manager
        .configure_service(ScrobbleServiceConfigureRequest {
            service: ScrobbleServiceKind::ListenBrainz,
            enabled: Some(true),
            base_url: None,
            username: None,
            api_key: None,
            api_secret: None,
            session_key: None,
            password: None,
            token: Some("lb_valid_token".into()),
            clear_credentials: None,
        })
        .await
        .expect("configure listenbrainz");
    assert_eq!(lb_status.username.as_deref(), Some("lb_tester"));

    // Submit two tracks while ListenBrainz returns 503 -> both retained in SQLite backlog.
    let r1 = manager
        .submit_track(&sample_track("Track A", 1_700_002_000, 210))
        .await
        .expect("submit 1 fails transiently");
    assert_eq!(r1.submitted, 0);
    assert_eq!(r1.deferred_retry, 1);
    assert_eq!(r1.remaining_pending, 1);

    let r2 = manager
        .submit_track(&sample_track("Track B", 1_700_002_300, 220))
        .await
        .expect("submit 2 fails transiently");
    assert_eq!(r2.submitted, 0);
    assert_eq!(r2.remaining_pending, 2);

    // Server recovers -> flush_backlog(true) sends batch ("import") and empties backlog!
    fail_mode.store(0, Ordering::SeqCst);
    let flush = manager
        .flush_backlog(true)
        .await
        .expect("flush backlog succeeds");
    assert_eq!(flush.submitted, 2);
    assert_eq!(flush.deferred_retry, 0);
    assert_eq!(flush.remaining_pending, 0);

    let bodies = submit_bodies.lock().unwrap();
    let last = bodies.last().expect("batch import body");
    assert_eq!(last["listen_type"], "import");
    assert_eq!(last["payload"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn test_permanent_4xx_rejection_drops_backlog_entry_and_records_error() {
    let pool = open_test_database().await.expect("open db");
    let creds = Arc::new(MemoryCredentialStore::new());
    let transport = Arc::new(MockHttpTransport::new());

    transport
        .register_method_fn("POST", "audioscrobbler.com", |_req| {
            Ok(HttpResponse::error_json(
                400,
                r#"{"error":6,"message":"Invalid parameters - artist too long"}"#,
            ))
        })
        .await;

    let manager = ScrobbleManager::new(pool.clone(), creds, transport);
    manager
        .configure_service(ScrobbleServiceConfigureRequest {
            service: ScrobbleServiceKind::LastFm,
            enabled: Some(true),
            base_url: None,
            username: Some("u".into()),
            api_key: Some("k".into()),
            api_secret: Some("s".into()),
            session_key: Some("sk".into()),
            password: None,
            token: None,
            clear_credentials: None,
        })
        .await
        .expect("configure with pre-existing sk");

    let report = manager
        .submit_track(&sample_track("Bad Track", 1_700_003_000, 180))
        .await
        .expect("submit returns permanent drop report");
    assert_eq!(report.submitted, 0);
    assert_eq!(report.dropped_permanent, 1);
    assert_eq!(report.remaining_pending, 0);

    let snap = manager.status_snapshot().await.expect("status");
    let lastfm = snap
        .services
        .into_iter()
        .find(|s| s.service == ScrobbleServiceKind::LastFm)
        .unwrap();
    assert!(
        lastfm
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("Invalid parameters"))
    );
}

#[tokio::test]
async fn test_maloja_and_librefm_and_short_track_ignored() {
    let pool = open_test_database().await.expect("open db");
    let creds = Arc::new(MemoryCredentialStore::new());
    let transport = Arc::new(MockHttpTransport::new());

    transport
        .register_method_fn("POST", "libre.fm", |_req| {
            Ok(HttpResponse::ok_json(
                r#"{"scrobbles":{"scrobble":{"ignoredMessage":{"code":"0"}},"@attr":{"accepted":1,"ignored":0}}}"#,
            ))
        })
        .await;
    transport
        .register_method_fn("POST", "/apis/mlj_1/newscrobble", |_req| {
            Ok(HttpResponse::ok_json(r#"{"status":"success"}"#))
        })
        .await;

    let manager = ScrobbleManager::new(pool.clone(), creds, transport);
    manager
        .configure_service(ScrobbleServiceConfigureRequest {
            service: ScrobbleServiceKind::LibreFm,
            enabled: Some(true),
            base_url: None,
            username: Some("libre_u".into()),
            api_key: Some("lk".into()),
            api_secret: Some("ls".into()),
            session_key: Some("lsk".into()),
            password: None,
            token: None,
            clear_credentials: None,
        })
        .await
        .expect("configure librefm");
    manager
        .configure_service(ScrobbleServiceConfigureRequest {
            service: ScrobbleServiceKind::Maloja,
            enabled: Some(true),
            base_url: Some("https://maloja.example.org".into()),
            username: None,
            api_key: Some("maloja_secret_key".into()),
            api_secret: None,
            session_key: None,
            password: None,
            token: None,
            clear_credentials: None,
        })
        .await
        .expect("configure maloja");

    // Tracks < 30s must be ignored completely.
    let short_report = manager
        .submit_track(&sample_track("Interlude", 1_700_004_000, 25))
        .await
        .expect("short track ignored");
    assert_eq!(short_report.submitted, 0);
    assert_eq!(short_report.remaining_pending, 0);

    // Valid track fans out to both Libre.fm and Maloja.
    let report = manager
        .submit_track(&sample_track("Dayvan Cowboy", 1_700_004_100, 300))
        .await
        .expect("submit both");
    assert_eq!(report.submitted, 2);
    assert_eq!(report.remaining_pending, 0);
}
