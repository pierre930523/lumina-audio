use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use core_providers::process_guard::{BinaryKind, BinaryLocator, ProcessOutput, ProcessSpec};
use core_providers::{
    HttpResponse, MediaProvider, MockHttpTransport, ProviderError, RetryPolicy, YtDlpCommandRunner,
    YtMusicConfig, YtMusicProvider, compute_sapisid_hash, parse_netscape_cookies_content,
};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

struct RecordingRunner {
    specs: Mutex<Vec<ProcessSpec>>,
    reply: String,
}

impl RecordingRunner {
    fn new(reply: impl Into<String>) -> Self {
        Self {
            specs: Mutex::new(Vec::new()),
            reply: reply.into(),
        }
    }
}

#[async_trait]
impl YtDlpCommandRunner for RecordingRunner {
    async fn run(
        &self,
        spec: &ProcessSpec,
        _cancel: CancellationToken,
    ) -> Result<ProcessOutput, ProviderError> {
        self.specs.lock().await.push(spec.clone());
        Ok(ProcessOutput {
            exit_code: Some(0),
            stdout: self.reply.as_bytes().to_vec(),
            stderr: String::new(),
            stdout_truncated: false,
        })
    }
}

fn fast_policy() -> RetryPolicy {
    RetryPolicy {
        max_retries: 1,
        base_delay: Duration::from_millis(2),
        max_delay: Duration::from_millis(10),
        jitter_ratio: 0.0,
    }
}

#[test]
fn sapisidhash_and_netscape_cookies_parsing_work() {
    let h1 = compute_sapisid_hash("secret_sapisid", 1_700_000_000, "https://music.youtube.com");
    assert_eq!(
        h1,
        "SAPISIDHASH 1700000000_7909adbff4f4faedfc1e0de0f37680a5077218f1"
    );
    let netscape = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\told_sapisid
#HttpOnly_music.youtube.com\tFALSE\t/\tTRUE\t0\tSAPISID\tmusic_session_sapisid
.youtube.com\tTRUE\t/\tTRUE\t1000\tEXPIRED_COOKIE\tshould_skip
.example.com\tTRUE\t/\tTRUE\t1900000000\tOTHER\tignore_domain
";
    let parsed = parse_netscape_cookies_content(netscape, 1_700_000_000).expect("valid cookies");
    assert_eq!(parsed.sapisid, "music_session_sapisid");
    assert!(
        parsed
            .cookie_header
            .contains("SAPISID=music_session_sapisid")
    );
    assert!(!parsed.cookie_header.contains("should_skip"));
    assert!(!parsed.cookie_header.contains("ignore_domain"));
}

#[tokio::test]
async fn innertube_attaches_sapisidhash_and_parses_search_next_browse_edge_cases() {
    let temp = tempfile::tempdir().unwrap();
    let cookies_path = temp.path().join("cookies.txt");
    std::fs::write(
        &cookies_path,
        "#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\t__Secure-3PAPISID\t3p_val_123\n",
    )
    .unwrap();

    let transport = Arc::new(MockHttpTransport::new());
    let seen_auth = Arc::new(Mutex::new(Vec::<(String, Option<String>, Value)>::new()));
    let seen_auth_search = Arc::clone(&seen_auth);

    transport
        .register_method_fn("POST", "youtubei/v1/search", move |req| {
            let auth = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.clone());
            let body_json: Value =
                serde_json::from_slice(req.body.as_deref().unwrap_or_default()).unwrap();
            seen_auth_search
                .try_lock()
                .unwrap()
                .push(("search".into(), auth, body_json));
            Ok(HttpResponse::ok_json(
                json!({
                    "responseContext": { "visitorData": "Cgt_test_visitor_1" },
                    "contents": {
                        "musicShelfRenderer": {
                            "contents": [
                                {
                                    "musicResponsiveListItemRenderer": {
                                        "navigationEndpoint": {
                                            "browseEndpoint": {
                                                "browseId": "MPREb_album1",
                                                "browseEndpointContextMusicConfig": {
                                                    "pageType": "MUSIC_PAGE_TYPE_ALBUM"
                                                }
                                            }
                                        },
                                        "flexColumns": [
                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Random Access Memories (Deluxe Edition)" }] } } },
                                            { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Daft Punk", "navigationEndpoint": { "browseEndpoint": { "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_ARTIST" } } } }, { "text": " • " }, { "text": "2013" }] } } }
                                        ]
                                    }
                                },
                                { "musicResponsiveListItemRenderer": { "flexColumns": null } }
                            ]
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_method_fn("POST", "youtubei/v1/next", |req| {
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or_default()).unwrap();
            if body.get("videoId").and_then(Value::as_str) == Some("fallbackOnly") {
                return Ok(HttpResponse::ok_json(r#"{"contents":null}"#));
            }
            Ok(HttpResponse::ok_json(
                json!({
                    "contents": {
                        "playlistPanelRenderer": {
                            "contents": [
                                {
                                    "playlistPanelVideoRenderer": {
                                        "videoId": "seedVid1234",
                                        "title": { "simpleText": "Seed Track" },
                                        "longBylineText": { "runs": [{ "text": "Artist A • Album A" }] },
                                        "lengthText": { "simpleText": "3:20" }
                                    }
                                },
                                {
                                    "playlistPanelVideoRenderer": {
                                        "videoId": "nextVid5678",
                                        "title": { "runs": [{ "text": "Up Next Track" }] },
                                        "shortBylineText": { "simpleText": "Artist B • 4:05" },
                                        "lengthText": { "simpleText": "4:05" }
                                    }
                                },
                                { "playlistPanelVideoRenderer": { "videoId": null, "title": null } }
                            ],
                            "continuations": [{ "nextRadioContinuationData": { "continuation": "CONT_TOKEN_1" } }]
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_method_fn("POST", "youtubei/v1/player", |_| {
            Ok(HttpResponse::ok_json(
                json!({
                    "playabilityStatus": { "status": "OK" },
                    "videoDetails": {
                        "videoId": "fallbackOnly",
                        "title": "Player Fallback Track",
                        "author": "Player Artist",
                        "lengthSeconds": "215"
                    }
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_method_fn("POST", "youtubei/v1/browse", |req| {
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or_default()).unwrap();
            let bid = body.get("browseId").and_then(Value::as_str).unwrap_or("");
            if bid == "FEmusic_home" {
                return Ok(HttpResponse::ok_json(
                    json!({
                        "contents": {
                            "musicCarouselShelfRenderer": {
                                "header": { "musicCarouselShelfBasicHeaderRenderer": { "title": { "runs": [{ "text": "Quick picks" }] } } },
                                "contents": [
                                    {
                                        "musicTwoRowItemRenderer": {
                                            "title": { "runs": [{ "text": "Home Pick" }] },
                                            "subtitle": { "runs": [{ "text": "Pick Artist" }] },
                                            "navigationEndpoint": { "watchEndpoint": { "videoId": "homeVid0001" } }
                                        }
                                    },
                                    {
                                        "musicTwoRowItemRenderer": {
                                            "title": { "runs": [{ "text": "My Mix 1" }] },
                                            "navigationEndpoint": {
                                                "browseEndpoint": {
                                                    "browseId": "VLRDCLAK5uy_mix1",
                                                    "browseEndpointContextMusicConfig": { "pageType": "MUSIC_PAGE_TYPE_PLAYLIST" }
                                                }
                                            }
                                        }
                                    }
                                ]
                            }
                        }
                    })
                    .to_string(),
                ));
            }
            if bid == "FEmusic_liked_playlists" {
                return Ok(HttpResponse::ok_json(
                    json!({
                        "contents": {
                            "musicTwoRowItemRenderer": {
                                "title": { "simpleText": "Liked Mix" },
                                "navigationEndpoint": { "browseEndpoint": { "browseId": "VLPL_LIKED" } }
                            }
                        }
                    })
                    .to_string(),
                ));
            }
            Ok(HttpResponse::ok_json(
                json!({
                    "header": { "musicResponsiveHeaderRenderer": { "title": { "runs": [{ "text": "Test Playlist" }] } } },
                    "contents": {
                        "musicResponsiveListItemRenderer": {
                            "playlistItemData": { "videoId": "plVid0001" },
                            "flexColumns": [
                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "Playlist Song" }] } } },
                                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "runs": [{ "text": "PL Artist" }, { "text": " • " }, { "text": "2:30" }] } } }
                            ]
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    let provider = YtMusicProvider::with_transport(
        YtMusicConfig {
            cookies_file: Some(cookies_path),
            binary_locator: BinaryLocator::new().with_system_fallback(false),
            retry_policy: fast_policy(),
            ..Default::default()
        },
        transport,
    );

    let albums = provider.search("Daft Punk", 10).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Random Access Memories");
    assert_eq!(albums[0].release_year, Some(2013));
    assert_eq!(
        albums[0].versions[0].edition_label.as_deref(),
        Some("Deluxe Edition")
    );

    {
        let recorded = seen_auth.lock().await;
        assert_eq!(recorded.len(), 1);
        assert!(
            recorded[0]
                .1
                .as_deref()
                .is_some_and(|a| a.starts_with("SAPISIDHASH "))
        );
        assert_eq!(
            recorded[0].2["context"]["client"]["clientName"].as_str(),
            Some("WEB_REMIX")
        );
    }

    let player_track = provider.get_track("fallbackOnly").await.unwrap();
    assert_eq!(player_track.title, "Player Fallback Track");
    assert_eq!(player_track.duration_ms, 215_000);

    let (up_next, cont) = provider
        .get_up_next_continuation("seedVid1234", None, 10, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(up_next.len(), 1);
    assert_eq!(up_next[0].external_track_id, "nextVid5678");
    assert_eq!(cont.as_deref(), Some("CONT_TOKEN_1"));

    let home = provider
        .get_home_recommendations(CancellationToken::new())
        .await
        .unwrap();
    assert!(
        home.iter()
            .any(|p| p.title == "Quick picks" && p.tracks.len() == 1)
    );
    assert!(home.iter().any(|p| p.id == "VLRDCLAK5uy_mix1"));

    let liked = provider
        .get_personalized_playlists(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(liked.len(), 1);
    assert_eq!(liked[0].id, "VLPL_LIKED");

    let playlist = provider.get_playlist("PL_ABC").await.unwrap();
    assert_eq!(playlist.title, "Test Playlist");
    assert_eq!(playlist.tracks.len(), 1);
}

#[tokio::test]
async fn innertube_error_edge_cases_and_search_fallback_work() {
    let temp = tempfile::tempdir().unwrap();
    let fake_ytdlp = temp.path().join(BinaryKind::YtDlp.executable_name());
    std::fs::write(&fake_ytdlp, b"stub").unwrap();

    let transport = Arc::new(MockHttpTransport::new());
    transport
        .register_method_fn("POST", "youtubei/v1/search", |_| {
            Ok(HttpResponse::error_json(
                500,
                r#"{"error":"upstream fail"}"#,
            ))
        })
        .await;
    transport
        .register_method_fn("POST", "youtubei/v1/next", |_| {
            Ok(HttpResponse::ok_json(r#"{}"#))
        })
        .await;
    transport
        .register_method_fn("POST", "youtubei/v1/player", |_| {
            Ok(HttpResponse::ok_json(
                json!({
                    "playabilityStatus": { "status": "UNPLAYABLE", "reason": "Track removed" }
                })
                .to_string(),
            ))
        })
        .await;

    let fallback_json = json!({
        "entries": [{
            "id": "fbVid01",
            "title": "Fallback Song",
            "artist": "Fallback Artist",
            "duration": 180.0
        }]
    })
    .to_string();

    let provider = YtMusicProvider::with_runner_and_transport(
        YtMusicConfig {
            binary_locator: BinaryLocator::new()
                .with_override(BinaryKind::YtDlp, &fake_ytdlp)
                .with_system_fallback(false),
            retry_policy: fast_policy(),
            ..Default::default()
        },
        Arc::new(RecordingRunner::new(fallback_json)),
        transport,
    );

    let albums = provider.search("Fallback", 5).await.unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, "Fallback Song");

    let unplayable = provider.get_track("badVid").await.unwrap_err();
    assert!(matches!(unplayable, ProviderError::TrackUnavailable(_)));

    assert!(provider.search("   ", 5).await.unwrap().is_empty());
}

#[tokio::test]
async fn build_yt_dlp_spec_prefers_slim_zipapp_and_quickjs_with_fallbacks() {
    let temp = tempfile::tempdir().unwrap();
    let py_dir = temp.path().join("python");
    std::fs::create_dir_all(&py_dir).unwrap();
    let py_exe = py_dir.join(BinaryKind::Python.executable_name());
    let pyz = temp.path().join(BinaryKind::YtDlpZipapp.executable_name());
    let ytdlp_exe = temp.path().join(BinaryKind::YtDlp.executable_name());
    let qjs_exe = temp.path().join(BinaryKind::QuickJs.executable_name());
    let deno_exe = temp.path().join(BinaryKind::Deno.executable_name());

    std::fs::write(&py_exe, b"py").unwrap();
    std::fs::write(&pyz, b"pyz").unwrap();
    std::fs::write(&ytdlp_exe, b"exe").unwrap();
    std::fs::write(&qjs_exe, b"qjs").unwrap();
    std::fs::write(&deno_exe, b"deno").unwrap();

    // 1. Slim zipapp + QuickJS preferred over yt-dlp.exe and deno.exe, no ffmpeg required.
    let slim_provider = YtMusicProvider::with_runner(
        YtMusicConfig {
            binary_locator: BinaryLocator::new()
                .with_extra_dir(temp.path())
                .with_system_fallback(false),
            ..Default::default()
        },
        Arc::new(RecordingRunner::new("{}")),
    );
    let (spec, _) = slim_provider
        .build_yt_dlp_spec(vec!["-j".into()])
        .await
        .unwrap();
    assert_eq!(spec.program, py_exe);
    assert_eq!(spec.args[0], "-I");
    assert_eq!(spec.args[1], "-X");
    assert_eq!(spec.args[2], "utf8");
    assert_eq!(spec.args[3], pyz.display().to_string());
    assert!(
        spec.args
            .contains(&format!("quickjs:{}", qjs_exe.display()))
    );
    assert!(!spec.args.contains(&"--ffmpeg-location".to_string()));
    let health = slim_provider.health_check().await.unwrap();
    assert!(health.healthy);
    let detail = health.detail.unwrap();
    assert!(detail.contains("innertube=ready"));
    assert!(detail.contains("runtime=zipapp"));
    assert!(detail.contains("js=quickjs"));

    // 2. Fallback to yt-dlp.exe + deno.exe when pyz and qjs are absent.
    let fallback_provider = YtMusicProvider::new(YtMusicConfig {
        binary_locator: BinaryLocator::new()
            .with_override(BinaryKind::YtDlp, &ytdlp_exe)
            .with_override(BinaryKind::Deno, &deno_exe)
            .with_system_fallback(false),
        ..Default::default()
    });
    let (fb_spec, _) = fallback_provider
        .build_yt_dlp_spec(vec!["-j".into()])
        .await
        .unwrap();
    assert_eq!(fb_spec.program, ytdlp_exe);
    assert!(
        fb_spec
            .args
            .contains(&format!("deno:{}", deno_exe.display()))
    );
    let fb_detail = fallback_provider
        .health_check()
        .await
        .unwrap()
        .detail
        .unwrap();
    assert!(fb_detail.contains("runtime=exe"));
    assert!(fb_detail.contains("js=deno"));

    // 3. No JS runtime available -> omits --js-runtimes and reports js=none.
    let no_js_provider = YtMusicProvider::new(YtMusicConfig {
        binary_locator: BinaryLocator::new()
            .with_override(BinaryKind::YtDlp, &ytdlp_exe)
            .with_system_fallback(false),
        ..Default::default()
    });
    let (no_js_spec, _) = no_js_provider
        .build_yt_dlp_spec(vec!["-j".into()])
        .await
        .unwrap();
    assert!(!no_js_spec.args.contains(&"--js-runtimes".to_string()));
    assert!(
        no_js_provider
            .health_check()
            .await
            .unwrap()
            .detail
            .unwrap()
            .contains("js=none")
    );
}

fn panel_video(vid: &str, title: &str, music_video_type: Option<&str>) -> Value {
    let mut obj = json!({
        "videoId": vid,
        "title": { "simpleText": title },
        "longBylineText": { "runs": [{ "text": "Test Artist • Test Album" }] },
        "lengthText": { "simpleText": "3:30" }
    });
    if let Some(mvt) = music_video_type {
        obj["navigationEndpoint"] = json!({
            "watchEndpoint": {
                "videoId": vid,
                "watchEndpointMusicSupportedConfigs": {
                    "watchEndpointMusicConfig": { "musicVideoType": mvt }
                }
            }
        });
    }
    json!({ "playlistPanelVideoRenderer": obj })
}

fn panel_wrapper(primary: Value, counterparts: Vec<Value>) -> Value {
    json!({
        "playlistPanelVideoWrapperRenderer": {
            "primaryRenderer": primary,
            "counterpart": counterparts
                .into_iter()
                .map(|c| json!({ "counterpartRenderer": c }))
                .collect::<Vec<_>>()
        }
    })
}

fn responsive_alias_item(vid: &str, title: &str) -> Value {
    json!({
        "musicResponsiveListItemRenderer": {
            "playlistItemData": { "videoId": vid },
            "flexColumns": [
                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "simpleText": title } } },
                { "musicResponsiveListItemFlexColumnRenderer": { "text": { "simpleText": "Test Artist • 3:30" } } }
            ]
        }
    })
}

#[tokio::test]
async fn up_next_and_playlist_dedup_omv_atv_wrappers_and_skip_seed_aliases() {
    let transport = Arc::new(MockHttpTransport::new());

    transport
        .register_method_fn("POST", "youtubei/v1/next", |_| {
            Ok(HttpResponse::ok_json(
                json!({
                    "contents": {
                        "playlistPanelRenderer": {
                            "contents": [
                                // Seed MV in primary + ATV counterpart -> entire wrapper skipped.
                                panel_wrapper(
                                    panel_video("seedMV00001", "Seed MV", Some("MUSIC_VIDEO_TYPE_OMV")),
                                    vec![panel_video("seedATV0001", "Seed ATV", Some("MUSIC_VIDEO_TYPE_ATV"))],
                                ),
                                // ATV primary + seed MV counterpart -> entire wrapper skipped.
                                panel_wrapper(
                                    panel_video("seedATV0002", "Seed ATV Alt", Some("MUSIC_VIDEO_TYPE_ATV")),
                                    vec![panel_video("seedMV00001", "Seed MV Again", Some("MUSIC_VIDEO_TYPE_OMV"))],
                                ),
                                // OMV primary + ATV counterpart -> prefer ATV.
                                panel_wrapper(
                                    panel_video("omvFirst001", "Song 1 MV", Some("MUSIC_VIDEO_TYPE_OMV")),
                                    vec![panel_video("atvSecond01", "Song 1 ATV", Some("MUSIC_VIDEO_TYPE_ATV"))],
                                ),
                                // ATV primary + OMV counterpart -> prefer ATV.
                                panel_wrapper(
                                    panel_video("atvFirst002", "Song 2 ATV", Some("MUSIC_VIDEO_TYPE_ATV")),
                                    vec![panel_video("omvSecond02", "Song 2 MV", Some("MUSIC_VIDEO_TYPE_OMV"))],
                                ),
                                // No ATV (UGC primary + OMV counterpart) -> keep primary.
                                panel_wrapper(
                                    panel_video("ugcFirst003", "Song 3 UGC", Some("MUSIC_VIDEO_TYPE_UGC")),
                                    vec![panel_video("omvSecond03", "Song 3 MV", Some("MUSIC_VIDEO_TYPE_OMV"))],
                                ),
                                // Flat unwrapped renderer -> still parsed normally.
                                panel_video("flatVid0004", "Flat Track", Some("MUSIC_VIDEO_TYPE_ATV")),
                            ]
                        },
                        "extraShelf": {
                            "contents": [
                                responsive_alias_item("omvFirst001", "Song 1 MV Leak"),
                                responsive_alias_item("omvSecond02", "Song 2 MV Leak"),
                                responsive_alias_item("omvSecond03", "Song 3 MV Leak"),
                                responsive_alias_item("seedATV0001", "Seed ATV Leak"),
                                responsive_alias_item("seedATV0002", "Seed ATV Alt Leak"),
                            ]
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    transport
        .register_method_fn("POST", "youtubei/v1/browse", |_| {
            Ok(HttpResponse::ok_json(
                json!({
                    "header": { "musicResponsiveHeaderRenderer": { "title": { "simpleText": "Panel Fallback Playlist" } } },
                    "contents": {
                        "playlistPanelRenderer": {
                            "contents": [
                                panel_wrapper(
                                    panel_video("omvFirst001", "Song 1 MV", Some("MUSIC_VIDEO_TYPE_OMV")),
                                    vec![panel_video("atvSecond01", "Song 1 ATV", Some("MUSIC_VIDEO_TYPE_ATV"))],
                                ),
                                panel_video("flatVid0004", "Flat Track", Some("MUSIC_VIDEO_TYPE_ATV")),
                            ]
                        }
                    }
                })
                .to_string(),
            ))
        })
        .await;

    let provider = YtMusicProvider::with_transport(
        YtMusicConfig {
            binary_locator: BinaryLocator::new().with_system_fallback(false),
            retry_policy: fast_policy(),
            ..Default::default()
        },
        transport,
    );

    let (up_next, _) = provider
        .get_up_next_continuation("seedMV00001", None, 20, CancellationToken::new())
        .await
        .unwrap();
    let ids: Vec<&str> = up_next
        .iter()
        .map(|t| t.external_track_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["atvSecond01", "atvFirst002", "ugcFirst003", "flatVid0004"]
    );

    let playlist = provider.get_playlist("PL_PANEL_WRAP").await.unwrap();
    let pl_ids: Vec<&str> = playlist
        .tracks
        .iter()
        .map(|t| t.external_track_id.as_str())
        .collect();
    assert_eq!(pl_ids, vec!["atvSecond01", "flatVid0004"]);
}
