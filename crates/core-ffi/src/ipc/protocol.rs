use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, Name, NameType, ToFsName, ToNsName,
};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;

pub const IPC_PROTOCOL_VERSION: u32 = 1;
pub const MAX_IPC_FRAME_BYTES: usize = 1024 * 1024;
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 1500;
pub const DEFAULT_RESPONSE_TIMEOUT_MS: u64 = 5000;
pub const SOCKET_ENV_VAR: &str = "LUMINA_IPC_SOCKET";

pub const DEBUG_SOCKET_NAME: &str = "lumina-audio-ipc-debug.sock";
pub const RELEASE_SOCKET_NAME: &str = "lumina-audio-ipc.sock";

/// Returns the default Local Socket identifier for either debug or release builds.
pub const fn socket_name_for_profile(is_debug: bool) -> &'static str {
    if is_debug {
        DEBUG_SOCKET_NAME
    } else {
        RELEASE_SOCKET_NAME
    }
}

/// Returns the active build profile's default Local Socket identifier.
pub const fn default_socket_name() -> &'static str {
    socket_name_for_profile(cfg!(debug_assertions))
}

/// Resolves the Local Socket name: explicit override > `LUMINA_IPC_SOCKET` > profile default.
pub fn resolve_socket_name(override_name: Option<&str>) -> String {
    if let Some(raw) = override_name {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(env_val) = std::env::var(SOCKET_ENV_VAR) {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    default_socket_name().to_string()
}

/// Converts a logical socket identifier or explicit path into an `interprocess` `Name`.
pub fn to_local_socket_name(socket_name: &str) -> io::Result<Name<'static>> {
    let trimmed = socket_name.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Local socket name must not be empty",
        ));
    }

    let is_explicit_path = trimmed.contains('/') || trimmed.contains('\\');
    if !is_explicit_path && GenericNamespaced::is_supported() {
        return trimmed.to_string().to_ns_name::<GenericNamespaced>();
    }

    let path = if is_explicit_path {
        PathBuf::from(trimmed)
    } else {
        std::env::temp_dir().join(trimmed)
    };
    path.to_fs_name::<GenericFilePath>()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcRequest {
    pub version: u32,
    pub command: IpcCommand,
}

impl IpcRequest {
    pub fn new(command: IpcCommand) -> Self {
        Self {
            version: IPC_PROTOCOL_VERSION,
            command,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenFilesMode {
    PlayNow,
    Enqueue,
    PlayNext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VolumeAction {
    Get,
    Set { percent: u8 },
    Delta { delta_percent: i16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SeekAction {
    Absolute { position_ms: u64 },
    Relative { delta_ms: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcCommand {
    OpenFiles {
        paths: Vec<String>,
        mode: OpenFilesMode,
        focus: bool,
    },
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    Volume {
        action: VolumeAction,
    },
    Seek {
        action: SeekAction,
    },
    Current,
    Queue,
    Wakeup,
}

impl IpcCommand {
    pub const fn name(&self) -> &'static str {
        match self {
            Self::OpenFiles { .. } => "open_files",
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Toggle => "toggle",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::Stop => "stop",
            Self::Volume { .. } => "volume",
            Self::Seek { .. } => "seek",
            Self::Current => "current",
            Self::Queue => "queue",
            Self::Wakeup => "wakeup",
        }
    }

    pub const fn should_focus_window(&self) -> bool {
        matches!(self, Self::Wakeup | Self::OpenFiles { focus: true, .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl IpcResponse {
    pub fn ok(
        command: impl Into<String>,
        message: Option<String>,
        data: Option<serde_json::Value>,
    ) -> Self {
        Self {
            ok: true,
            command: command.into(),
            message,
            data,
            error: None,
            code: None,
        }
    }

    pub fn err(
        command: impl Into<String>,
        code: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            command: command.into(),
            message: None,
            data: None,
            error: Some(error.into()),
            code: Some(code.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcTrackSummary {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate_hz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcCurrentData {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<IpcTrackSummary>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume_percent: u8,
    pub is_muted: bool,
    pub repeat_mode: String,
    pub shuffle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_index: Option<usize>,
    pub queue_length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcQueueEntry {
    pub index: usize,
    pub is_current: bool,
    pub track: IpcTrackSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcQueueData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_index: Option<usize>,
    pub total: usize,
    pub repeat_mode: String,
    pub shuffle: bool,
    pub items: Vec<IpcQueueEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcVolumeData {
    pub volume_percent: u8,
    pub is_muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcSeekData {
    pub position_ms: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcOpenFilesData {
    pub mode: OpenFilesMode,
    pub count: usize,
    pub paths: Vec<String>,
}
