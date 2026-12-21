use super::format::format_response_output;
use super::parser::{cli_usage_text, parse_cli_args};
use super::protocol::{DEFAULT_CONNECT_TIMEOUT_MS, IpcRequest, IpcResponse, resolve_socket_name};
use super::transport::{IpcClientOptions, send_request_blocking};
use std::io::Write;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliExecutionResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub should_focus: bool,
}

fn wants_json_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--json" || arg == "-j" {
            return true;
        }
    }
    false
}

/// Parses and executes a CLI invocation against the active Lumina Audio IPC server.
pub fn execute_cli_args(
    args: &[String],
    cwd: Option<&Path>,
    default_timeout_ms: u64,
    retry_if_missing: bool,
) -> CliExecutionResult {
    let parsed = match parse_cli_args(args, cwd) {
        Ok(p) => p,
        Err(err) => {
            if wants_json_flag(args) {
                let resp = IpcResponse::err("parse", "invalid_args", &err.message);
                return CliExecutionResult {
                    exit_code: 2,
                    stdout: format!("{}\n", format_response_output(&resp, true)),
                    stderr: String::new(),
                    should_focus: false,
                };
            }
            return CliExecutionResult {
                exit_code: 2,
                stdout: String::new(),
                stderr: format!("Error: {}\n\n{}\n", err.message, cli_usage_text()),
                should_focus: false,
            };
        }
    };

    if parsed.show_help {
        if parsed.json_output {
            let resp = IpcResponse::ok(
                "help",
                Some(cli_usage_text().to_string()),
                Some(serde_json::json!({ "usage": cli_usage_text() })),
            );
            return CliExecutionResult {
                exit_code: 0,
                stdout: format!("{}\n", format_response_output(&resp, true)),
                stderr: String::new(),
                should_focus: false,
            };
        }
        return CliExecutionResult {
            exit_code: 0,
            stdout: format!("{}\n", cli_usage_text()),
            stderr: String::new(),
            should_focus: false,
        };
    }

    let timeout_ms = parsed.timeout_ms.unwrap_or(default_timeout_ms).max(50);
    let socket_name = resolve_socket_name(parsed.socket_override.as_deref());
    let req = IpcRequest::new(parsed.command.clone());
    let opts = IpcClientOptions {
        socket_name,
        connect_timeout: Duration::from_millis(timeout_ms.min(DEFAULT_CONNECT_TIMEOUT_MS)),
        response_timeout: Duration::from_millis(timeout_ms),
        retry_if_missing,
    };

    match send_request_blocking(&req, &opts) {
        Ok(resp) => {
            let rendered = format_response_output(&resp, parsed.json_output);
            if resp.ok {
                CliExecutionResult {
                    exit_code: 0,
                    stdout: format!("{rendered}\n"),
                    stderr: String::new(),
                    should_focus: parsed.command.should_focus_window(),
                }
            } else if parsed.json_output {
                CliExecutionResult {
                    exit_code: 1,
                    stdout: format!("{rendered}\n"),
                    stderr: String::new(),
                    should_focus: false,
                }
            } else {
                CliExecutionResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("{rendered}\n"),
                    should_focus: false,
                }
            }
        }
        Err(err) => {
            if parsed.json_output {
                let resp = IpcResponse::err(parsed.command.name(), err.code(), err.message());
                CliExecutionResult {
                    exit_code: 1,
                    stdout: format!("{}\n", format_response_output(&resp, true)),
                    stderr: String::new(),
                    should_focus: false,
                }
            } else {
                CliExecutionResult {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: format!("Error: {}\n", err.message()),
                    should_focus: false,
                }
            }
        }
    }
}

/// Entrypoint for the `lumina` CLI binary.
pub fn run_cli_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().ok();
    let res = execute_cli_args(
        &args,
        cwd.as_deref(),
        super::protocol::DEFAULT_RESPONSE_TIMEOUT_MS,
        false,
    );
    if !res.stdout.is_empty() {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(res.stdout.as_bytes());
        let _ = out.flush();
    }
    if !res.stderr.is_empty() {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(res.stderr.as_bytes());
        let _ = err.flush();
    }
    res.exit_code
}
