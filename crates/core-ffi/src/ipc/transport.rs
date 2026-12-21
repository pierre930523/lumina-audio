use super::protocol::{
    IPC_PROTOCOL_VERSION, IpcRequest, IpcResponse, MAX_IPC_FRAME_BYTES, to_local_socket_name,
};
use interprocess::local_socket::ListenerOptions;
use interprocess::local_socket::tokio::{Listener, Stream as TokioStream, prelude::*};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

pub type IpcHandler =
    Arc<dyn Fn(IpcRequest) -> Pin<Box<dyn Future<Output = IpcResponse> + Send>> + Send + Sync>;

#[derive(Debug, Clone)]
pub struct IpcClientOptions {
    pub socket_name: String,
    pub connect_timeout: Duration,
    pub response_timeout: Duration,
    pub retry_if_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcClientError {
    NotRunning(String),
    ConnectTimeout(String),
    ResponseTimeout(String),
    Protocol(String),
    Io(String),
}

impl IpcClientError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotRunning(_) => "ipc_not_running",
            Self::ConnectTimeout(_) => "ipc_connect_timeout",
            Self::ResponseTimeout(_) => "ipc_response_timeout",
            Self::Protocol(_) => "ipc_protocol_error",
            Self::Io(_) => "ipc_io_error",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotRunning(m)
            | Self::ConnectTimeout(m)
            | Self::ResponseTimeout(m)
            | Self::Protocol(m)
            | Self::Io(m) => m,
        }
    }
}

impl std::fmt::Display for IpcClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

pub struct IpcServerHandle {
    socket_name: String,
    cancel: CancellationToken,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

impl IpcServerHandle {
    /// Starts an asynchronous Local Socket server on `socket_name` within the current Tokio runtime.
    pub fn start(socket_name: String, handler: IpcHandler) -> io::Result<Self> {
        let name = to_local_socket_name(&socket_name)?;
        let listener: Listener = ListenerOptions::new()
            .name(name)
            .try_overwrite(true)
            .create_tokio()?;
        let cancel = CancellationToken::new();
        let child_cancel = cancel.clone();
        let accept_task = tokio::spawn(async move {
            run_accept_loop(listener, handler, child_cancel).await;
        });
        Ok(Self {
            socket_name,
            cancel,
            accept_task: Some(accept_task),
        })
    }

    pub fn socket_name(&self) -> &str {
        &self.socket_name
    }

    pub fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.accept_task.take() {
            handle.abort();
        }
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn run_accept_loop(listener: Listener, handler: IpcHandler, cancel: CancellationToken) {
    loop {
        let accepted = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = listener.accept() => res,
        };
        let conn = match accepted {
            Ok(c) => c,
            Err(_) => {
                if cancel.is_cancelled() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let conn_handler = Arc::clone(&handler);
        let conn_cancel = cancel.child_token();
        tokio::spawn(async move {
            let _ = handle_connection(conn, conn_handler, conn_cancel).await;
        });
    }
}

async fn handle_connection(
    conn: TokioStream,
    handler: IpcHandler,
    cancel: CancellationToken,
) -> io::Result<()> {
    let mut raw_line = String::new();
    let mut reader = BufReader::new((&conn).take(MAX_IPC_FRAME_BYTES as u64 + 1));
    let bytes_read = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(()),
        res = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut raw_line)) => {
            res.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC read timed out"))??
        }
    };
    if bytes_read == 0 {
        return Ok(());
    }

    let response = if raw_line.len() > MAX_IPC_FRAME_BYTES || !raw_line.ends_with('\n') {
        IpcResponse::err(
            "unknown",
            "frame_too_large",
            "IPC frame exceeds 1 MiB limit or lacks newline",
        )
    } else {
        match serde_json::from_str::<IpcRequest>(raw_line.trim_end_matches(['\r', '\n'])) {
            Ok(req) if req.version != IPC_PROTOCOL_VERSION => IpcResponse::err(
                req.command.name(),
                "unsupported_version",
                format!("Unsupported IPC protocol version {}", req.version),
            ),
            Ok(req) => handler(req).await,
            Err(e) => IpcResponse::err(
                "unknown",
                "invalid_request",
                format!("Invalid IPC JSON: {e}"),
            ),
        }
    };

    let mut payload = serde_json::to_string(&response).unwrap_or_else(|_| {
        r#"{"ok":false,"command":"unknown","error":"encode failed"}"#.to_string()
    });
    payload.push('\n');

    let mut writer = &conn;
    tokio::time::timeout(Duration::from_secs(5), async {
        writer.write_all(payload.as_bytes()).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "IPC write timed out"))??;
    Ok(())
}

fn is_transient_connect_error(err: &io::Error, retry_if_missing: bool) -> bool {
    #[cfg(windows)]
    if err.raw_os_error() == Some(231) {
        // Windows ERROR_PIPE_BUSY
        return true;
    }
    match err.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted | io::ErrorKind::TimedOut => true,
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => retry_if_missing,
        _ => false,
    }
}

async fn connect_with_timeout(opts: &IpcClientOptions) -> Result<TokioStream, IpcClientError> {
    let deadline = Instant::now() + opts.connect_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IpcClientError::ConnectTimeout(format!(
                "Timed out connecting to Lumina Audio IPC socket '{}'",
                opts.socket_name
            )));
        }
        let name = to_local_socket_name(&opts.socket_name).map_err(|e| {
            IpcClientError::Io(format!("Invalid socket '{}': {e}", opts.socket_name))
        })?;
        match tokio::time::timeout(remaining, TokioStream::connect(name)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => {
                if !is_transient_connect_error(&err, opts.retry_if_missing) {
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) {
                        return Err(IpcClientError::NotRunning(format!(
                            "Lumina Audio is not running (socket '{}' unavailable)",
                            opts.socket_name
                        )));
                    }
                    return Err(IpcClientError::Io(format!(
                        "Failed to connect to '{}': {err}",
                        opts.socket_name
                    )));
                }
                let sleep_for = Duration::from_millis(40)
                    .min(deadline.saturating_duration_since(Instant::now()));
                if sleep_for.is_zero() {
                    let msg = format!(
                        "Lumina Audio is not responding on socket '{}'",
                        opts.socket_name
                    );
                    return Err(
                        if opts.retry_if_missing
                            && matches!(
                                err.kind(),
                                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                            )
                        {
                            IpcClientError::NotRunning(msg)
                        } else {
                            IpcClientError::ConnectTimeout(msg)
                        },
                    );
                }
                tokio::time::sleep(sleep_for).await;
            }
            Err(_) => {
                return Err(IpcClientError::ConnectTimeout(format!(
                    "Timed out connecting to Lumina Audio IPC socket '{}'",
                    opts.socket_name
                )));
            }
        }
    }
}

pub async fn send_request_async(
    req: &IpcRequest,
    opts: &IpcClientOptions,
) -> Result<IpcResponse, IpcClientError> {
    let stream = connect_with_timeout(opts).await?;
    let mut encoded = serde_json::to_string(req)
        .map_err(|e| IpcClientError::Protocol(format!("Failed to serialize IPC request: {e}")))?;
    encoded.push('\n');

    let io_res = tokio::time::timeout(opts.response_timeout, async {
        let mut writer = &stream;
        writer.write_all(encoded.as_bytes()).await?;
        writer.flush().await?;

        let mut reader = BufReader::new((&stream).take(MAX_IPC_FRAME_BYTES as u64 + 1));
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "IPC server closed connection before responding",
            ));
        }
        Ok::<String, io::Error>(line)
    })
    .await;

    let raw_line = match io_res {
        Ok(Ok(line)) => line,
        Ok(Err(e)) => {
            return Err(IpcClientError::Io(format!("IPC communication error: {e}")));
        }
        Err(_) => {
            return Err(IpcClientError::ResponseTimeout(format!(
                "Timed out after {} ms waiting for Lumina Audio response",
                opts.response_timeout.as_millis()
            )));
        }
    };

    if raw_line.len() > MAX_IPC_FRAME_BYTES {
        return Err(IpcClientError::Protocol(
            "IPC response exceeded 1 MiB frame limit".to_string(),
        ));
    }
    serde_json::from_str::<IpcResponse>(raw_line.trim_end_matches(['\r', '\n']))
        .map_err(|e| IpcClientError::Protocol(format!("Invalid IPC response JSON: {e}")))
}

pub fn send_request_blocking(
    req: &IpcRequest,
    opts: &IpcClientOptions,
) -> Result<IpcResponse, IpcClientError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| IpcClientError::Io(format!("Failed to create Tokio runtime: {e}")))?;
    rt.block_on(send_request_async(req, opts))
}
