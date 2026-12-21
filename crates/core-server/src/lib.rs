pub mod discovery;
pub mod error;
pub mod middleware;
pub mod pairing;
pub mod routes;
pub mod state;
pub mod ws;
pub mod zones;

use anyhow::Result;
use core_audio::AudioPlayer;
use core_db::SqlitePool;
use discovery::{MdnsConfig, MdnsService};
use routes::build_router_with_allowed_origins;
use state::AppState;
pub use state::spawn_playback_transition_watcher;
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::info;

pub const DEFAULT_SERVER_PORT: u16 = 9888;
pub const LOOPBACK_BIND_ADDR: &str = "127.0.0.1:9888";
pub const REMOTE_BIND_ADDR: &str = "0.0.0.0:9888";

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub enable_mdns: bool,
    /// Must be explicitly enabled before binding on non-loopback interfaces or advertising via mDNS.
    pub allow_remote_control: bool,
    /// Optional extra CORS origins (in addition to loopback) allowed for browser-based remote clients.
    pub allowed_origins: Vec<String>,
    pub db_pool: Option<SqlitePool>,
    pub player: Option<AudioPlayer>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: LOOPBACK_BIND_ADDR
                .parse()
                .expect("valid default socket addr"),
            enable_mdns: false,
            allow_remote_control: false,
            allowed_origins: Vec::new(),
            db_pool: None,
            player: None,
        }
    }
}

impl ServerConfig {
    /// Creates a config that explicitly enables LAN/remote control on `0.0.0.0:<port>` with mDNS.
    pub fn with_remote_control(port: u16) -> Self {
        let effective_port = if port == 0 { DEFAULT_SERVER_PORT } else { port };
        Self {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], effective_port)),
            enable_mdns: true,
            allow_remote_control: true,
            ..Default::default()
        }
    }

    /// Clamps non-loopback bind addresses to `127.0.0.1` unless `allow_remote_control` is `true`.
    pub fn effective_bind_addr(&self) -> SocketAddr {
        if self.allow_remote_control || self.bind_addr.ip().is_loopback() {
            self.bind_addr
        } else {
            SocketAddr::from(([127, 0, 0, 1], self.bind_addr.port()))
        }
    }
}

pub struct AppServer {
    pub config: ServerConfig,
    pub state: Arc<AppState>,
    pub mdns: Option<MdnsService>,
}

impl AppServer {
    pub fn new(config: ServerConfig) -> Self {
        let effective_addr = config.effective_bind_addr();
        let state = Arc::new(AppState::with_player(
            config.db_pool.clone(),
            config.player.clone(),
        ));
        let mdns = if config.enable_mdns && config.allow_remote_control {
            let mdns_cfg = MdnsConfig {
                port: effective_addr.port(),
                ..Default::default()
            };
            Some(MdnsService::new(mdns_cfg))
        } else {
            None
        };

        Self {
            config,
            state,
            mdns,
        }
    }

    pub async fn run(self) -> Result<()> {
        self.state.bootstrap_from_db().await;
        if let Some(mdns) = &self.mdns {
            mdns.start().await;
        }

        let bind_addr = self.config.effective_bind_addr();
        let app = build_router_with_allowed_origins(
            self.state.clone(),
            self.config.allowed_origins.clone(),
        );
        info!("Lumina Server listening on http://{}", bind_addr);

        let listener = tokio::net::TcpListener::bind(bind_addr).await?;
        let watcher_handle = spawn_playback_transition_watcher(self.state.clone());
        let serve_res = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;

        if let Some(handle) = watcher_handle {
            handle.abort();
        }
        if let Some(mdns) = &self.mdns {
            mdns.stop().await;
        }

        serve_res?;
        Ok(())
    }
}

pub async fn start_embedded_server(config: ServerConfig) -> Result<()> {
    let server = AppServer::new(config);
    server.run().await
}

pub async fn serve_with_shutdown<F>(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    shutdown_signal: F,
) -> Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal)
    .await?;
    Ok(())
}
