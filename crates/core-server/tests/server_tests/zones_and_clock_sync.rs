use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use core_server::routes::build_router;
use core_server::state::AppState;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn test_server_phase4_dlna_airplay_and_clock_sync_zones() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};

    // 1. Mock ClockSync UDP server (+12_000 us simulated offset)
    let clock_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let clock_addr = clock_sock.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut buf = [0u8; 1024];
        while let Ok((n, peer)) = clock_sock.recv_from(&mut buf).await {
            if let Ok(req) = serde_json::from_slice::<serde_json::Value>(&buf[..n]) {
                let t1 = req["t1_us"].as_i64().unwrap_or(0);
                let now_us = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_micros() as i64;
                let t2 = now_us + 12_000;
                let resp = serde_json::json!({
                    "t1_us": t1,
                    "t2_us": t2,
                    "t3_us": t2 + 20,
                });
                let _ = clock_sock
                    .send_to(&serde_json::to_vec(&resp).unwrap(), peer)
                    .await;
            }
        }
    });

    // 2. Mock DLNA HTTP + SSDP responder
    let played_uri = Arc::new(tokio::sync::RwLock::new(String::new()));
    let played_uri_clone = played_uri.clone();
    let dlna_router = axum::Router::new()
        .route(
            "/description.xml",
            axum::routing::get(|| async {
                r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>Living Room Renderer</friendlyName>
    <UDN>uuid:test-dlna-1</UDN>
    <serviceList>
      <service>
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <controlURL>/ctrl/av</controlURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
        <controlURL>/ctrl/rc</controlURL>
      </service>
    </serviceList>
  </device>
</root>"#
            }),
        )
        .route(
            "/ctrl/av",
            axum::routing::post(move |body: String| {
                let uri_lock = played_uri_clone.clone();
                async move {
                    if let Some(u) = core_server::zones::dlna::extract_soap_tag(&body, "CurrentURI") {
                        *uri_lock.write().await = u;
                    }
                    r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><CurrentTransportState>PLAYING</CurrentTransportState><RelTime>00:00:05</RelTime><TrackURI>http://127.0.0.1/a.flac</TrackURI></s:Body></s:Envelope>"#
                }
            }),
        )
        .route(
            "/ctrl/rc",
            axum::routing::post(|| async {
                r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><CurrentVolume>60</CurrentVolume></s:Body></s:Envelope>"#
            }),
        );
    let dlna_http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dlna_http_port = dlna_http_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(dlna_http_listener, dlna_router).await;
    });

    let ssdp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ssdp_addr = ssdp_sock.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((_n, peer)) = ssdp_sock.recv_from(&mut buf).await {
            let resp = format!(
                "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{dlna_http_port}/description.xml\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:test-dlna-1\r\n\r\n"
            );
            let _ = ssdp_sock.send_to(resp.as_bytes(), peer).await;
        }
    });

    // 3. Mock AirPlay RTSP + UDP RTP receiver
    let rtp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let rtp_port = rtp_sock.local_addr().unwrap().port();
    let rtp_received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rtp_rx_flag = rtp_received.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, _)) = rtp_sock.recv_from(&mut buf).await {
            if n >= 12 {
                rtp_rx_flag.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });

    let rtsp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rtsp_addr = rtsp_listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = rtsp_listener.accept().await {
            tokio::spawn(async move {
                let mut stream_buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 2048];
                loop {
                    while !stream_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => stream_buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let hdr_end = stream_buf
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .unwrap()
                        + 4;
                    let head_txt = String::from_utf8_lossy(&stream_buf[..hdr_end]).to_string();
                    let clen: usize = head_txt
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                        .and_then(|l| l.split_once(':'))
                        .and_then(|(_, v)| v.trim().parse().ok())
                        .unwrap_or(0);
                    while stream_buf.len() < hdr_end + clen {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => stream_buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    stream_buf.drain(..hdr_end + clen);

                    let method = head_txt.split_whitespace().next().unwrap_or("OPTIONS");
                    let cseq = head_txt
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("cseq:"))
                        .and_then(|l| l.split_once(':'))
                        .map(|(_, v)| v.trim())
                        .unwrap_or("1");
                    let extra = match method {
                        "SETUP" => format!(
                            "Session: 1\r\nTransport: RTP/AVP/UDP;unicast;mode=record;server_port={rtp_port};control_port=0;timing_port=0\r\n"
                        ),
                        "RECORD" => "Audio-Latency: 11025\r\n".to_string(),
                        _ => String::new(),
                    };
                    let resp = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n{extra}\r\n");
                    if sock.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });

    // Exercise REST /api/v1/zones endpoints
    let state = Arc::new(AppState::new(None));
    let token = "lum_sec_zones_test";
    state.pairing_manager.register_token(token).await;
    let app = build_router(state);

    let disc_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/zones/discover")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "ssdp_addr": ssdp_addr,
                        "airplay_addrs": [rtsp_addr.clone()],
                        "clock_sync_addr": clock_addr.clone(),
                        "timeout_ms": 200
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disc_resp.status(), StatusCode::OK);
    let zones: Vec<serde_json::Value> =
        serde_json::from_slice(&to_bytes(disc_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    let dlna_id = zones
        .iter()
        .find(|z| z["backend"] == "network_dlna")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let airplay_id = zones
        .iter()
        .find(|z| z["backend"] == "network_airplay")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Sync clock
    let sync_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/zones/{dlna_id}/sync"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"samples": 3, "sample_interval_ms": 5}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let sync_val: serde_json::Value =
        serde_json::from_slice(&to_bytes(sync_resp.into_body(), 1024 * 64).await.unwrap()).unwrap();
    let offset = sync_val["offset_us"].as_i64().unwrap();
    assert!((offset - 12_000).abs() < 5_000);

    // Group + Cast DLNA & AirPlay
    let grp_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/zones/group")
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "group_id": "party-mode",
                        "zone_ids": [dlna_id.clone(), airplay_id.clone()]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(grp_resp.status(), StatusCode::OK);

    let cast_dlna = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/zones/{dlna_id}/cast"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"{"action":"play","media_uri":"http://127.0.0.1/track.flac"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cast_dlna.status(), StatusCode::OK);
    assert_eq!(*played_uri.read().await, "http://127.0.0.1/track.flac");

    let cast_ap = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/zones/{airplay_id}/cast"))
                .method("POST")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"play"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cast_ap.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(rtp_received.load(std::sync::atomic::Ordering::SeqCst) >= 1);
}
