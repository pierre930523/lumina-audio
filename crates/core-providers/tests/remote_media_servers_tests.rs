use std::sync::{Arc, Mutex};

use core_db::credential::MemoryCredentialStore;
use core_db::open_test_database;
use core_providers::{
    HttpResponse, JellyfinConfig, JellyfinProvider, LibrarySyncService, MockHttpTransport,
    MusicProvider, OpenSubsonicConfig, OpenSubsonicProvider, ProviderError, StreamResolver,
};
use core_types::{
    AudioCodec, L2HeadChunkRecord, ProviderKind, StreamKey, StreamProviderCapabilities,
    StreamSourceSpec,
};
use opensubsonic::AlbumListType;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_mock_subsonic_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
where
    F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 1024];
                loop {
                    buf.clear();
                    loop {
                        let n = match socket.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let raw = String::from_utf8_lossy(&buf);
                    let first_line = raw.lines().next().unwrap_or("");
                    let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = h(target);
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    if socket.write_all(resp.as_bytes()).await.is_err()
                        || socket.flush().await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

#[tokio::test]
async fn opensubsonic_auth_browse_stream_lyrics_l2_and_sync() {
    let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = seen_clone_arc(&seen_paths);

    let (base_url, server_handle) = spawn_mock_subsonic_server(move |path| {
        seen_clone.lock().unwrap().push(path.to_string());
        if path.contains("u=baduser") {
            return (200, r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#.to_string());
        }
        if path.starts_with("/rest/ping") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome","serverVersion":"0.53.3","openSubsonic":true}}"#.to_string());
        }
        if path.starts_with("/rest/search3") {
            return (200, r#"{
              "subsonic-response":{
                "status":"ok","version":"1.16.1",
                "searchResult3":{
                  "artist":[{"id":"ar-1","name":"Daft Punk","albumCount":4,"coverArt":"ar-1"}],
                  "album":[{"id":"al-1","name":"Discovery","artist":"Daft Punk","artistId":"ar-1","coverArt":"al-1","songCount":1,"duration":320,"year":2001}],
                  "song":[{"id":"so-1","title":"One More Time","album":"Discovery","albumId":"al-1","artist":"Daft Punk","track":1,"discNumber":1,"duration":320,"suffix":"flac","contentType":"audio/flac","size":45000000,"bitRate":2800,"samplingRate":96000,"bitDepth":24,"channelCount":2,"coverArt":"al-1","replayGain":{"trackGain":-4.2,"trackPeak":0.95}}]
                }
              }
            }"#.to_string());
        }
        if path.starts_with("/rest/getAlbumList2") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","albumList2":{"album":[{"id":"al-1","name":"Discovery","artist":"Daft Punk","coverArt":"al-1","songCount":1,"year":2001}]}}}"#.to_string());
        }
        if path.starts_with("/rest/getAlbum") {
            return (200, r#"{
              "subsonic-response":{
                "status":"ok","version":"1.16.1",
                "album":{
                  "id":"al-1","name":"Discovery","artist":"Daft Punk","coverArt":"al-1","songCount":1,"year":2001,
                  "song":[{"id":"so-1","title":"One More Time","album":"Discovery","albumId":"al-1","artist":"Daft Punk","track":1,"discNumber":1,"duration":320,"suffix":"flac","contentType":"audio/flac","size":45000000,"bitRate":2800,"samplingRate":96000,"bitDepth":24,"channelCount":2,"coverArt":"al-1","replayGain":{"trackGain":-4.2,"trackPeak":0.95}}]
                }
              }
            }"#.to_string());
        }
        if path.starts_with("/rest/getSong") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","song":{"id":"so-1","title":"One More Time","album":"Discovery","albumId":"al-1","artist":"Daft Punk","track":1,"discNumber":1,"duration":320,"suffix":"flac","contentType":"audio/flac","size":45000000,"bitRate":2800,"samplingRate":96000,"bitDepth":24,"channelCount":2,"coverArt":"al-1"}}}"#.to_string());
        }
        if path.starts_with("/rest/getPlaylists") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","playlists":{"playlist":[{"id":"pl-1","name":"Night Drive","owner":"alice","songCount":1,"duration":320,"coverArt":"pl-1"}]}}}"#.to_string());
        }
        if path.starts_with("/rest/getPlaylist") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","playlist":{"id":"pl-1","name":"Night Drive","owner":"alice","songCount":1,"entry":[{"id":"so-1","title":"One More Time","album":"Discovery","artist":"Daft Punk","track":1,"duration":320,"suffix":"flac","samplingRate":96000,"bitDepth":24,"channelCount":2}]}}}"#.to_string());
        }
        if path.starts_with("/rest/getLyricsBySongId") {
            return (200, r#"{"subsonic-response":{"status":"ok","version":"1.16.1","lyricsList":{"structuredLyrics":[{"lang":"eng","synced":true,"line":[{"start":12500.0,"value":"One more time"}]}]}}}"#.to_string());
        }
        (404, r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"not found"}}}"#.to_string())
    }).await;

    let store = Arc::new(MemoryCredentialStore::new());
    let cfg = OpenSubsonicConfig::with_password(&base_url, "alice", "secret123");
    assert!(!format!("{cfg:?}").contains("secret123"));

    let provider = OpenSubsonicProvider::new(cfg, Some(store.clone()));
    provider.save_credentials().await.unwrap();
    let hydrated = OpenSubsonicProvider::load_config_from_store(store.as_ref())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hydrated.username, "alice");
    assert_eq!(hydrated.password.as_deref(), Some("secret123"));

    let test_res = provider.test_connection().await.unwrap();
    assert!(test_res.ok);
    assert_eq!(test_res.server_type_or_name(), Some("navidrome"));
    assert!(test_res.open_subsonic);

    // Search + albums + playlists + lyrics
    let search = provider.search_all("One More", 10).await.unwrap();
    assert_eq!(search.artists.len(), 1);
    assert_eq!(search.albums.len(), 1);
    assert_eq!(search.tracks.len(), 1);
    assert_eq!(search.tracks[0].format.codec, AudioCodec::Flac);
    assert_eq!(search.tracks[0].format.sample_rate_hz, 96_000);
    assert_eq!(search.tracks[0].format.bit_depth, 24);
    assert!(
        search.albums[0]
            .cover_url
            .as_deref()
            .unwrap()
            .contains("getCoverArt")
    );

    let listed = provider
        .list_albums(AlbumListType::AlphabeticalByName, 20, 0)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let (_, alb_tracks) = provider.get_album_with_tracks("al-1").await.unwrap();
    assert_eq!(alb_tracks.len(), 1);

    let playlists = provider.list_playlists().await.unwrap();
    assert_eq!(playlists[0].name, "Night Drive");
    let pl_detail = provider.get_playlist_detail("pl-1").await.unwrap();
    assert_eq!(pl_detail.tracks.len(), 1);

    // Bit-perfect raw stream URL + StreamSourceSpec + L2 cache compatibility
    let stream = provider.resolve_stream(&alb_tracks[0]).await.unwrap();
    assert!(stream.url_or_path.contains("/rest/stream"));
    assert!(stream.url_or_path.contains("format=raw"));
    assert!(stream.url_or_path.contains("maxBitRate=0"));
    assert!(stream.url_or_path.contains("t="));
    assert!(stream.url_or_path.contains("s="));

    let spec = provider
        .resolve_source(&StreamKey::new("opensubsonic", "so-1", "raw"))
        .await
        .unwrap();
    match spec {
        StreamSourceSpec::DirectRange {
            key,
            url,
            content_length,
            bitrate_bps,
            hint_extension,
            loudness,
            ..
        } => {
            assert_eq!(key.provider_id, "opensubsonic");
            assert!(url.contains("format=raw"));
            assert_eq!(content_length, Some(45_000_000));
            assert_eq!(bitrate_bps, Some(2_800_000));
            assert_eq!(hint_extension.as_deref(), Some("flac"));
            assert!(loudness.is_some());
        }
        other => panic!("expected DirectRange, got {other:?}"),
    }
    assert!(StreamProviderCapabilities::for_provider("opensubsonic").supports_l2_head_cache);
    let l2_rec = L2HeadChunkRecord {
        provider_id: "opensubsonic".to_string(),
        track_id: "so-1".to_string(),
        quality_key: "raw".to_string(),
        cache_kind: "direct_head".to_string(),
        file_rel_path: "opensubsonic/so-1/raw.head".to_string(),
        cached_bytes: 524_288,
        total_content_length: Some(45_000_000),
        tail_fingerprint: vec![1, 2, 3, 4],
        pin_level: 0,
        last_accessed_at: 1_700_000_000,
        access_count: 1,
        created_at: 1_700_000_000,
    };
    assert!(l2_rec.validate().is_ok());

    let lrc = provider.get_lyrics(&alb_tracks[0]).await.unwrap().unwrap();
    assert!(lrc.contains("[00:12.50]One more time"));

    // Sync & persist to SQLite
    let sync = provider.sync_library().await.unwrap();
    assert_eq!(sync.albums.len(), 1);
    assert_eq!(sync.tracks.len(), 1);
    let pool = open_test_database().await.unwrap();
    let rep = LibrarySyncService::persist_sync_result(&pool, &sync)
        .await
        .unwrap();
    assert_eq!(rep.tracks_upserted, 1);

    // API key mode omits username parameter
    let api_prov = OpenSubsonicProvider::new(
        OpenSubsonicConfig::with_api_key(&base_url, "sub_api_key_999"),
        None,
    );
    let api_url = api_prov.build_raw_stream_url("so-1").await.unwrap();
    assert!(api_url.contains("apiKey=sub_api_key_999"));
    assert!(!api_url.contains("&u="));

    let bad_auth = OpenSubsonicProvider::new(
        OpenSubsonicConfig::with_password(&base_url, "baduser", "wrongpw"),
        None,
    );
    let auth_err = bad_auth.test_connection().await.unwrap_err();
    assert!(matches!(auth_err, ProviderError::AuthenticationFailed(_)));

    let seen = seen_paths.lock().unwrap().clone();
    assert!(seen.iter().any(|p| p.contains("/rest/ping")));
    assert!(seen.iter().any(|p| p.contains("/rest/search3")));

    provider.delete_credentials().await.unwrap();
    assert!(
        OpenSubsonicProvider::load_config_from_store(store.as_ref())
            .await
            .unwrap()
            .is_none()
    );

    server_handle.abort();
}

trait TestResExt {
    fn server_type_or_name(&self) -> Option<&str>;
}

impl TestResExt for core_providers::RemoteServerTestResult {
    fn server_type_or_name(&self) -> Option<&str> {
        self.server_name.as_deref()
    }
}

fn seen_clone_arc(v: &Arc<Mutex<Vec<String>>>) -> Arc<Mutex<Vec<String>>> {
    Arc::clone(v)
}

#[tokio::test]
async fn jellyfin_auth_search_stream_lyrics_l2_and_sync() {
    let transport = Arc::new(MockHttpTransport::new());

    transport
        .register_fn("/Users/AuthenticateByName", |req| {
            let has_mb = req.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("Authorization") && v.starts_with("MediaBrowser ")
            });
            if !has_mb {
                return Ok(HttpResponse::error_json(401, "Missing MediaBrowser header"));
            }
            let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or_default());
            if body_str.contains("badpass") {
                return Ok(HttpResponse::error_json(401, "Invalid credentials"));
            }
            Ok(HttpResponse::ok_json(
                r#"{"AccessToken":"jf_tok_abc","User":{"Id":"uid-1","Name":"pierre"}}"#,
            ))
        })
        .await;

    transport
        .register_fn("/Users/Me", |req| {
            let ok = req
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("X-Emby-Token") && v == "jf_tok_abc");
            if !ok {
                return Ok(HttpResponse::error_json(401, "Unauthorized"));
            }
            Ok(HttpResponse::ok_json(r#"{"Id":"uid-1","Name":"pierre"}"#))
        })
        .await;

    transport
        .register_exact(
            "/System/Info/Public",
            HttpResponse::ok_json(
                r#"{"ServerName":"Home Jellyfin","Version":"10.10.3","ProductName":"Jellyfin Server"}"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "/Audio/jf-trk-1/Lyrics",
            HttpResponse::ok_json(
                r#"{"Lyrics":[{"Start":255000000,"Text":"Her green plastic watering can"}]}"#,
            ),
        )
        .await;

    transport
        .register_exact(
            "/Audio/jf-trk-missing/Lyrics",
            HttpResponse::error_json(404, "No lyrics"),
        )
        .await;

    transport
        .register_fn("/Playlists/jf-pl-1/Items", |_req| {
            Ok(HttpResponse::ok_json(
                r#"{"Items":[{"Id":"jf-trk-1","Name":"Fake Plastic Trees","Type":"Audio","AlbumId":"jf-alb-1","Album":"The Bends","AlbumArtist":"Radiohead","Artists":["Radiohead"],"IndexNumber":4,"ParentIndexNumber":1,"RunTimeTicks":2900000000,"Path":"/music/04.flac","MediaSources":[{"Size":52000000,"Bitrate":2400000,"Container":"flac","MediaStreams":[{"Type":"Audio","Codec":"flac","SampleRate":96000,"BitDepth":24,"Channels":2,"BitRate":2400000}]}]}]}"#,
            ))
        })
        .await;

    transport
        .register_fn("/Users/uid-1/Items/jf-alb-1", |_req| {
            Ok(HttpResponse::ok_json(
                r#"{"Id":"jf-alb-1","Name":"The Bends","Type":"MusicAlbum","AlbumArtist":"Radiohead","ProductionYear":1995,"ChildCount":1,"ImageTags":{"Primary":"img123"}}"#,
            ))
        })
        .await;

    transport
        .register_fn("/Users/uid-1/Items/jf-pl-1", |_req| {
            Ok(HttpResponse::ok_json(
                r#"{"Id":"jf-pl-1","Name":"90s Alt Lossless","Type":"Playlist","ChildCount":1}"#,
            ))
        })
        .await;

    transport
        .register_fn("/Users/uid-1/Items", |req| {
            let is_search = req.query_params.iter().any(|(k, _)| k == "SearchTerm");
            let is_albums = req
                .query_params
                .iter()
                .any(|(k, v)| k == "IncludeItemTypes" && v == "MusicAlbum");
            let is_playlists = req
                .query_params
                .iter()
                .any(|(k, v)| k == "IncludeItemTypes" && v == "Playlist");
            if is_search {
                return Ok(HttpResponse::ok_json(
                    r#"{"Items":[
                        {"Id":"jf-art-1","Name":"Radiohead","Type":"MusicArtist","ChildCount":9},
                        {"Id":"jf-alb-1","Name":"The Bends","Type":"MusicAlbum","AlbumArtist":"Radiohead","ProductionYear":1995,"ImageTags":{"Primary":"img123"}},
                        {"Id":"jf-trk-1","Name":"Fake Plastic Trees","Type":"Audio","AlbumId":"jf-alb-1","Album":"The Bends","AlbumArtist":"Radiohead","Artists":["Radiohead"],"IndexNumber":4,"ParentIndexNumber":1,"RunTimeTicks":2900000000,"Path":"/music/04.flac","MediaSources":[{"Size":52000000,"Bitrate":2400000,"Container":"flac","MediaStreams":[{"Type":"Audio","Codec":"flac","SampleRate":96000,"BitDepth":24,"Channels":2,"BitRate":2400000}]}]}
                    ]}"#,
                ));
            }
            if is_albums {
                return Ok(HttpResponse::ok_json(
                    r#"{"Items":[{"Id":"jf-alb-1","Name":"The Bends","Type":"MusicAlbum","AlbumArtist":"Radiohead","ProductionYear":1995,"ChildCount":1,"ImageTags":{"Primary":"img123"}}]}"#,
                ));
            }
            if is_playlists {
                return Ok(HttpResponse::ok_json(
                    r#"{"Items":[{"Id":"jf-pl-1","Name":"90s Alt Lossless","Type":"Playlist","ChildCount":1}]}"#,
                ));
            }
            Ok(HttpResponse::ok_json(
                r#"{"Items":[{"Id":"jf-trk-1","Name":"Fake Plastic Trees","Type":"Audio","AlbumId":"jf-alb-1","Album":"The Bends","AlbumArtist":"Radiohead","Artists":["Radiohead"],"IndexNumber":4,"ParentIndexNumber":1,"RunTimeTicks":2900000000,"AlbumPrimaryImageTag":"img123","Path":"/music/04.flac","MediaSources":[{"Size":52000000,"Bitrate":2400000,"Container":"flac","MediaStreams":[{"Type":"Audio","Codec":"flac","SampleRate":96000,"BitDepth":24,"Channels":2,"BitRate":2400000}]}]}]}"#,
            ))
        })
        .await;

    let store = Arc::new(MemoryCredentialStore::new());
    let cfg = JellyfinConfig::with_credentials("https://jf.local:8096/", "pierre", "jf_secret_pw");
    assert!(!format!("{cfg:?}").contains("jf_secret_pw"));

    let provider = JellyfinProvider::with_transport(cfg, transport.clone(), Some(store.clone()));
    let conn = provider.test_connection().await.unwrap();
    assert!(conn.ok);
    assert_eq!(conn.server_name.as_deref(), Some("Home Jellyfin"));
    assert_eq!(conn.server_version.as_deref(), Some("10.10.3"));

    // Token saved into CredentialStore (no plaintext password stored).
    let stored = JellyfinProvider::load_config_from_store(store.as_ref())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.api_key.as_deref(), Some("jf_tok_abc"));
    assert_eq!(stored.user_id.as_deref(), Some("uid-1"));
    assert!(stored.password.is_none());

    let search = provider.search_all("Plastic", 10).await.unwrap();
    assert_eq!(search.artists.len(), 1);
    assert_eq!(search.albums.len(), 1);
    assert_eq!(search.tracks.len(), 1);
    assert_eq!(search.tracks[0].format.sample_rate_hz, 96_000);
    assert_eq!(search.tracks[0].format.bit_depth, 24);
    assert!(
        search.albums[0]
            .cover_url
            .as_deref()
            .unwrap()
            .contains("/Items/jf-alb-1/Images/Primary")
    );

    let (_, alb_tracks) = provider.get_album_with_tracks("jf-alb-1").await.unwrap();
    assert_eq!(alb_tracks.len(), 1);
    let pls = provider.list_playlists().await.unwrap();
    assert_eq!(pls[0].name, "90s Alt Lossless");
    let pl_detail = provider.get_playlist_detail("jf-pl-1").await.unwrap();
    assert_eq!(pl_detail.tracks.len(), 1);

    // Raw stream URL + auth headers + L2 compatibility
    let stream = provider.resolve_stream(&alb_tracks[0]).await.unwrap();
    assert_eq!(
        stream.url_or_path,
        "https://jf.local:8096/Audio/jf-trk-1/stream?static=true"
    );
    assert!(
        stream
            .headers
            .iter()
            .any(|(k, v)| k == "X-Emby-Token" && v == "jf_tok_abc")
    );

    let spec = provider
        .resolve_source(&StreamKey::new("jellyfin", "jf-trk-1", "raw"))
        .await
        .unwrap();
    match spec {
        StreamSourceSpec::DirectRange {
            key,
            url,
            headers,
            content_length,
            hint_extension,
            ..
        } => {
            assert_eq!(key.provider_id, "jellyfin");
            assert!(!url.contains("jf_tok_abc"));
            assert_eq!(
                headers.get("X-Emby-Token").map(String::as_str),
                Some("jf_tok_abc")
            );
            assert_eq!(content_length, Some(52_000_000));
            assert_eq!(hint_extension.as_deref(), Some("flac"));
        }
        other => panic!("expected DirectRange, got {other:?}"),
    }
    assert!(StreamProviderCapabilities::for_provider("jellyfin").supports_l2_head_cache);

    // Lyrics 100-ns tick parsing & 404 graceful empty
    let lyrics = provider.get_lyrics(&alb_tracks[0]).await.unwrap().unwrap();
    assert!(lyrics.contains("[00:25.50]Her green plastic watering can"));

    let mut missing_trk = alb_tracks[0].clone();
    missing_trk.external_track_id = "jf-trk-missing".to_string();
    assert!(provider.get_lyrics(&missing_trk).await.unwrap().is_none());

    // Sync & SQLite persist
    let sync = provider.sync_library().await.unwrap();
    assert_eq!(sync.albums.len(), 1);
    assert_eq!(sync.tracks.len(), 1);
    let pool = open_test_database().await.unwrap();
    let rep = LibrarySyncService::persist_sync_result(&pool, &sync)
        .await
        .unwrap();
    assert_eq!(rep.tracks_upserted, 1);

    // Wrong credentials return AuthenticationFailed
    let bad_prov = JellyfinProvider::with_transport(
        JellyfinConfig::with_credentials("https://jf.local:8096", "pierre", "badpass"),
        transport,
        None,
    );
    let err = bad_prov.test_connection().await.unwrap_err();
    assert!(matches!(err, ProviderError::AuthenticationFailed(_)));
    assert_eq!(provider.kind(), ProviderKind::Jellyfin);
}
