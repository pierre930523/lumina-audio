use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

use crate::engine::EngineState;

use super::format::{
    BuiltPresence, DiscordPlaybackStatus, DiscordPresenceUpdateInput, DiscordRpcConfigInput,
    build_presence, is_public_https_url,
};

pub(crate) trait DiscordIpcTransport: Send {
    fn connect(&mut self) -> Result<(), String>;
    fn set_activity(&mut self, presence: &BuiltPresence) -> Result<(), String>;
    fn clear_activity(&mut self) -> Result<(), String>;
    fn disconnect(&mut self);
}

pub(crate) struct RealDiscordIpcTransport {
    client_id: String,
    client: Option<DiscordIpcClient>,
}

impl RealDiscordIpcTransport {
    pub(crate) fn new(client_id: String) -> Self {
        Self {
            client_id,
            client: None,
        }
    }
}

impl DiscordIpcTransport for RealDiscordIpcTransport {
    fn connect(&mut self) -> Result<(), String> {
        self.disconnect();
        let mut client = DiscordIpcClient::new(&self.client_id);
        client
            .connect()
            .map_err(|e| format!("discord IPC connect failed: {e}"))?;
        self.client = Some(client);
        Ok(())
    }

    fn set_activity(&mut self, presence: &BuiltPresence) -> Result<(), String> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| "discord IPC not connected".to_string())?;
        client
            .set_activity(presence.to_activity())
            .map_err(|e| format!("discord set_activity failed: {e}"))
    }

    fn clear_activity(&mut self) -> Result<(), String> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| "discord IPC not connected".to_string())?;
        client
            .clear_activity()
            .map_err(|e| format!("discord clear_activity failed: {e}"))
    }

    fn disconnect(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.close();
            drop(client);
        }
    }
}

pub(crate) type CoverResolverFn = Box<dyn Fn(&str, &str, &str) -> Option<String> + Send + 'static>;
pub(crate) type TransportFactoryFn =
    Box<dyn Fn(&str) -> Box<dyn DiscordIpcTransport> + Send + 'static>;

#[derive(Debug, Clone, Copy)]
pub(crate) struct DiscordWorkerTiming {
    pub debounce: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
}

impl Default for DiscordWorkerTiming {
    fn default() -> Self {
        Self {
            debounce: Duration::from_secs(1),
            backoff_base: Duration::from_secs(2),
            backoff_max: Duration::from_secs(60),
        }
    }
}

pub(crate) fn compute_reconnect_backoff(attempt: u32, base: Duration, max: Duration) -> Duration {
    let mult = 1u32.checked_shl(attempt.min(10)).unwrap_or(u32::MAX);
    base.saturating_mul(mult).min(max)
}

pub(crate) enum WorkerCmd {
    SetConfig(DiscordRpcConfigInput, String),
    Update(DiscordPresenceUpdateInput),
    Shutdown,
}

pub(crate) struct DiscordRpcWorker {
    tx: Sender<WorkerCmd>,
    thread: Option<JoinHandle<()>>,
}

impl DiscordRpcWorker {
    pub(crate) fn spawn(
        initial_config: DiscordRpcConfigInput,
        initial_client_id: String,
        timing: DiscordWorkerTiming,
        transport_factory: TransportFactoryFn,
        cover_resolver: CoverResolverFn,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let thread = thread::Builder::new()
            .name("lumina-discord-rpc".to_string())
            .spawn(move || {
                run_worker_loop(
                    rx,
                    initial_config,
                    initial_client_id,
                    timing,
                    transport_factory,
                    cover_resolver,
                );
            })
            .ok();
        Self { tx, thread }
    }

    pub(crate) fn set_config(&self, config: DiscordRpcConfigInput, resolved_client_id: String) {
        let _ = self
            .tx
            .send(WorkerCmd::SetConfig(config, resolved_client_id));
    }

    pub(crate) fn update(&self, input: DiscordPresenceUpdateInput) {
        let _ = self.tx.send(WorkerCmd::Update(input));
    }

    pub(crate) fn shutdown(&mut self) {
        if let Some(handle) = self.thread.take() {
            let _ = self.tx.send(WorkerCmd::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Drop for DiscordRpcWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WorkerState {
    config: DiscordRpcConfigInput,
    client_id: String,
    transport: Box<dyn DiscordIpcTransport>,
    connected: bool,
    backoff_attempt: u32,
    next_reconnect_at: Option<Instant>,
    pending_update: Option<DiscordPresenceUpdateInput>,
    debounce_deadline: Option<Instant>,
    latest_input: Option<DiscordPresenceUpdateInput>,
    desired_presence: Option<BuiltPresence>,
    last_pushed: Option<BuiltPresence>,
    last_cover_key: Option<(String, String)>,
    last_resolved_cover: Option<String>,
}

impl WorkerState {
    fn handle_cmd(
        &mut self,
        cmd: WorkerCmd,
        timing: DiscordWorkerTiming,
        transport_factory: &TransportFactoryFn,
    ) -> bool {
        match cmd {
            WorkerCmd::Shutdown => return true,
            WorkerCmd::SetConfig(next_cfg, next_client_id) => {
                let client_changed = !next_client_id.is_empty() && next_client_id != self.client_id;
                if client_changed {
                    self.disconnect();
                    self.client_id = next_client_id;
                    self.transport = transport_factory(&self.client_id);
                    self.backoff_attempt = 0;
                    self.next_reconnect_at = None;
                }
                let platform_changed =
                    self.config.show_platform_source != next_cfg.show_platform_source;
                let was_enabled = self.config.enabled;
                self.config = next_cfg;
                if !self.config.enabled {
                    self.pending_update = None;
                    self.debounce_deadline = None;
                    self.clear_and_disconnect();
                } else if !was_enabled || client_changed || platform_changed {
                    self.backoff_attempt = 0;
                    self.next_reconnect_at = None;
                    self.rebuild_desired_from_latest();
                }
            }
            WorkerCmd::Update(input) => {
                let is_stop = DiscordPlaybackStatus::from_str_lossy(&input.status)
                    == DiscordPlaybackStatus::Stopped;
                if !self.config.enabled {
                    self.latest_input = (!is_stop).then_some(input);
                    self.pending_update = None;
                    self.debounce_deadline = None;
                    return false;
                }
                self.pending_update = Some(input);
                self.debounce_deadline = Some(Instant::now() + timing.debounce);
            }
        }
        false
    }

    fn rebuild_desired_from_latest(&mut self) {
        let Some(ref latest) = self.latest_input else {
            return;
        };
        let now_ms = i64::try_from(EngineState::now_unix_ms()).unwrap_or(i64::MAX);
        self.desired_presence = build_presence(
            latest,
            self.last_resolved_cover.as_deref(),
            self.config.show_platform_source,
            now_ms,
        );
    }

    fn disconnect(&mut self) {
        if self.connected {
            self.transport.disconnect();
            self.connected = false;
        }
        self.last_pushed = None;
    }

    fn clear_and_disconnect(&mut self) {
        if self.connected {
            let _ = self.transport.clear_activity();
            self.transport.disconnect();
            self.connected = false;
        }
        self.last_pushed = None;
        self.next_reconnect_at = None;
        self.backoff_attempt = 0;
    }

    fn sync_transport(&mut self, timing: DiscordWorkerTiming) {
        if !self.config.enabled {
            self.clear_and_disconnect();
            return;
        }

        let Some(ref presence) = self.desired_presence else {
            if self.connected {
                if self.transport.clear_activity().is_err() {
                    self.disconnect();
                } else {
                    self.last_pushed = None;
                }
            }
            self.next_reconnect_at = None;
            return;
        };

        let now = Instant::now();
        if !self.connected {
            if self.next_reconnect_at.is_some_and(|t| now < t) {
                return;
            }
            match self.transport.connect() {
                Ok(()) => {
                    self.connected = true;
                    self.backoff_attempt = 0;
                    self.next_reconnect_at = None;
                    self.last_pushed = None;
                }
                Err(err) => {
                    let delay = compute_reconnect_backoff(
                        self.backoff_attempt,
                        timing.backoff_base,
                        timing.backoff_max,
                    );
                    self.backoff_attempt = self.backoff_attempt.saturating_add(1);
                    self.next_reconnect_at = Some(now + delay);
                    tracing::debug!(error = %err, delay_ms = delay.as_millis() as u64, "Discord IPC connect failed; backing off");
                    return;
                }
            }
        }

        if self.last_pushed.as_ref() == Some(presence) {
            return;
        }

        match self.transport.set_activity(presence) {
            Ok(()) => {
                self.backoff_attempt = 0;
                self.next_reconnect_at = None;
                self.last_pushed = Some(presence.clone());
            }
            Err(err) => {
                tracing::debug!(error = %err, "Discord set_activity failed; scheduling reconnect");
                self.disconnect();
                let delay = compute_reconnect_backoff(
                    self.backoff_attempt,
                    timing.backoff_base,
                    timing.backoff_max,
                );
                self.backoff_attempt = self.backoff_attempt.saturating_add(1);
                self.next_reconnect_at = Some(Instant::now() + delay);
            }
        }
    }
}

fn cover_lookup_key(input: &DiscordPresenceUpdateInput) -> (String, String) {
    let artist = input.artist.trim().to_lowercase();
    let album = input.album.trim().to_lowercase();
    if !album.is_empty() {
        (artist, album)
    } else {
        (artist, input.title.trim().to_lowercase())
    }
}

fn run_worker_loop(
    rx: mpsc::Receiver<WorkerCmd>,
    initial_config: DiscordRpcConfigInput,
    initial_client_id: String,
    timing: DiscordWorkerTiming,
    transport_factory: TransportFactoryFn,
    cover_resolver: CoverResolverFn,
) {
    let transport = transport_factory(&initial_client_id);
    let mut state = WorkerState {
        config: initial_config,
        client_id: initial_client_id,
        transport,
        connected: false,
        backoff_attempt: 0,
        next_reconnect_at: None,
        pending_update: None,
        debounce_deadline: None,
        latest_input: None,
        desired_presence: None,
        last_pushed: None,
        last_cover_key: None,
        last_resolved_cover: None,
    };

    loop {
        let now = Instant::now();
        if state.pending_update.is_some() && state.debounce_deadline.is_some_and(|d| now >= d) {
            let input = state.pending_update.take().unwrap();
            state.debounce_deadline = None;
            let status = DiscordPlaybackStatus::from_str_lossy(&input.status);
            if status == DiscordPlaybackStatus::Stopped {
                state.latest_input = None;
                state.desired_presence = None;
                state.sync_transport(timing);
            } else if state.config.enabled {
                let has_public_cover = input
                    .cover_url
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(is_public_https_url);
                let resolved_cover = if has_public_cover {
                    None
                } else {
                    let key = cover_lookup_key(&input);
                    if state.last_cover_key.as_ref() == Some(&key) {
                        state.last_resolved_cover.clone()
                    } else {
                        let fetched = cover_resolver(&input.artist, &input.album, &input.title);
                        state.last_cover_key = Some(key);
                        state.last_resolved_cover = fetched.clone();
                        fetched
                    }
                };

                // Discard stale HTTP lookup result if newer commands arrived while resolving.
                let mut had_newer = false;
                while let Ok(cmd) = rx.try_recv() {
                    had_newer = true;
                    if state.handle_cmd(cmd, timing, &transport_factory) {
                        state.clear_and_disconnect();
                        return;
                    }
                }
                if !had_newer || state.pending_update.is_none() {
                    let now_ms = i64::try_from(EngineState::now_unix_ms()).unwrap_or(i64::MAX);
                    state.desired_presence = build_presence(
                        &input,
                        resolved_cover.as_deref(),
                        state.config.show_platform_source,
                        now_ms,
                    );
                    state.latest_input = Some(input);
                    state.sync_transport(timing);
                }
            }
            continue;
        }

        if state.config.enabled
            && ((!state.connected
                && state.desired_presence.is_some()
                && state.next_reconnect_at.is_some_and(|t| now >= t))
                || (state.connected && state.pending_update.is_none()))
        {
            state.sync_transport(timing);
        }

        let next_deadline = [state.debounce_deadline, state.next_reconnect_at]
            .into_iter()
            .flatten()
            .min();

        let cmd = match next_deadline {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
        };

        if state.handle_cmd(cmd, timing, &transport_factory) {
            break;
        }
        while let Ok(more) = rx.try_recv() {
            if state.handle_cmd(more, timing, &transport_factory) {
                state.clear_and_disconnect();
                return;
            }
        }
        if state.pending_update.is_none() {
            state.sync_transport(timing);
        }
    }

    state.clear_and_disconnect();
}
