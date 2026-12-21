use super::protocol::{IpcCommand, OpenFilesMode, SeekAction, VolumeAction};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCliInvocation {
    pub command: IpcCommand,
    pub json_output: bool,
    pub socket_override: Option<String>,
    pub timeout_ms: Option<u64>,
    pub show_help: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliParseError {
    pub message: String,
}

impl CliParseError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

pub fn cli_usage_text() -> &'static str {
    "Lumina Audio CLI\n\n\
Usage:\n\
  lumina [OPTIONS] <file...>\n\
  lumina [OPTIONS] play | pause | toggle | next | prev | stop\n\
  lumina [OPTIONS] volume [0-100 | +N | -N]\n\
  lumina [OPTIONS] seek <TIME | +SEC | -SEC>\n\
  lumina [OPTIONS] current [--json]\n\
  lumina [OPTIONS] queue [--json] | queue add <file...> | queue next <file...>\n\
  lumina [OPTIONS] wakeup\n\n\
Options:\n\
  -j, --json            Output machine-readable JSON\n\
  -e, --enqueue         Append files to queue instead of immediate play\n\
      --play-next       Insert files immediately after current track\n\
      --focus           Raise/focus main window after opening files\n\
      --no-focus        Do not raise main window after opening files\n\
      --socket <NAME>   Override Local Socket name/path\n\
      --timeout-ms <MS> Override connect/response timeout in milliseconds\n\
  -h, --help            Print this help message"
}

fn looks_like_signed_number_or_time(arg: &str) -> bool {
    let bytes = arg.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'-' && bytes[1].is_ascii_digit()
}

/// Decodes `file://` URIs into OS filesystem paths and resolves relative paths against `cwd`.
pub fn normalize_file_arg(raw: &str, cwd: Option<&Path>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = url::Url::parse(trimmed)
        && parsed.scheme().eq_ignore_ascii_case("file")
        && let Ok(path_buf) = parsed.to_file_path()
    {
        return path_buf.to_string_lossy().to_string();
    }

    let path = Path::new(trimmed);
    if path.is_absolute() {
        return path.to_string_lossy().to_string();
    }
    if let Some(base) = cwd {
        let joined: PathBuf = base.join(path);
        return joined.to_string_lossy().to_string();
    }
    trimmed.to_string()
}

fn parse_volume_token(raw: &str) -> Result<VolumeAction, CliParseError> {
    let s = raw.trim().trim_end_matches('%').trim();
    if s.is_empty() {
        return Err(CliParseError::new("Volume value must not be empty"));
    }
    if s.starts_with('+') || s.starts_with('-') {
        let delta: i16 = s
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid volume delta '{raw}'")))?;
        if !(-100..=100).contains(&delta) {
            return Err(CliParseError::new(format!(
                "Volume delta must be within -100..=+100 (got '{raw}')"
            )));
        }
        return Ok(VolumeAction::Delta {
            delta_percent: delta,
        });
    }
    let val: i16 = s
        .parse()
        .map_err(|_| CliParseError::new(format!("Invalid volume level '{raw}'")))?;
    if !(0..=100).contains(&val) {
        return Err(CliParseError::new(format!(
            "Volume level must be within 0..=100 (got '{raw}')"
        )));
    }
    Ok(VolumeAction::Set { percent: val as u8 })
}

fn parse_duration_ms(raw: &str) -> Result<u64, CliParseError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(CliParseError::new("Seek time must not be empty"));
    }
    let s = s
        .strip_suffix('s')
        .or_else(|| s.strip_suffix('S'))
        .unwrap_or(s);
    if s.is_empty() || s.starts_with('+') || s.starts_with('-') {
        return Err(CliParseError::new(format!("Invalid time format '{raw}'")));
    }

    if !s.contains(':') {
        let secs: f64 = s
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid seek seconds '{raw}'")))?;
        if !secs.is_finite() || secs < 0.0 {
            return Err(CliParseError::new(format!("Invalid seek seconds '{raw}'")));
        }
        return Ok((secs * 1000.0).round() as u64);
    }

    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return Err(CliParseError::new(format!("Invalid timestamp '{raw}'")));
    }
    let (hours, mins, secs): (u64, u64, f64) = if parts.len() == 2 {
        let m: u64 = parts[0]
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid minutes in '{raw}'")))?;
        let sec: f64 = parts[1]
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid seconds in '{raw}'")))?;
        if !sec.is_finite() || sec < 0.0 || sec >= 60.0 {
            return Err(CliParseError::new(format!(
                "Seconds must be < 60 in '{raw}'"
            )));
        }
        (0, m, sec)
    } else {
        let h: u64 = parts[0]
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid hours in '{raw}'")))?;
        let m: u64 = parts[1]
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid minutes in '{raw}'")))?;
        let sec: f64 = parts[2]
            .parse()
            .map_err(|_| CliParseError::new(format!("Invalid seconds in '{raw}'")))?;
        if m >= 60 || !sec.is_finite() || sec < 0.0 || sec >= 60.0 {
            return Err(CliParseError::new(format!(
                "Minutes and seconds must be < 60 in '{raw}'"
            )));
        }
        (h, m, sec)
    };
    let total_whole_secs = hours
        .saturating_mul(3600)
        .saturating_add(mins.saturating_mul(60));
    let ms = total_whole_secs
        .saturating_mul(1000)
        .saturating_add((secs * 1000.0).round() as u64);
    Ok(ms)
}

fn parse_seek_token(raw: &str) -> Result<SeekAction, CliParseError> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('+') {
        let mag = parse_duration_ms(rest)?;
        let delta = i64::try_from(mag).map_err(|_| CliParseError::new("Seek offset too large"))?;
        return Ok(SeekAction::Relative { delta_ms: delta });
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let mag = parse_duration_ms(rest)?;
        let delta = i64::try_from(mag).map_err(|_| CliParseError::new("Seek offset too large"))?;
        return Ok(SeekAction::Relative { delta_ms: -delta });
    }
    Ok(SeekAction::Absolute {
        position_ms: parse_duration_ms(trimmed)?,
    })
}

fn ensure_no_extra_args(cmd: &str, rest: &[String]) -> Result<(), CliParseError> {
    if rest.is_empty() {
        return Ok(());
    }
    Err(CliParseError::new(format!(
        "Unexpected argument '{}' for '{cmd}'",
        rest[0]
    )))
}

fn build_open_files(
    raw_paths: &[String],
    cwd: Option<&Path>,
    mode: OpenFilesMode,
    focus: bool,
) -> Result<IpcCommand, CliParseError> {
    let paths: Vec<String> = raw_paths
        .iter()
        .map(|p| normalize_file_arg(p, cwd))
        .filter(|p| !p.is_empty())
        .collect();
    if paths.is_empty() {
        return Err(CliParseError::new("Expected at least one audio file path"));
    }
    Ok(IpcCommand::OpenFiles { paths, mode, focus })
}

pub fn parse_cli_args(
    args: &[String],
    cwd: Option<&Path>,
) -> Result<ParsedCliInvocation, CliParseError> {
    let mut json_output = false;
    let mut open_mode: Option<OpenFilesMode> = None;
    let mut focus_override: Option<bool> = None;
    let mut socket_override: Option<String> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut show_help = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut force_files = false;
    let mut literal_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !literal_only && arg == "--" {
            literal_only = true;
            force_files = true;
            i += 1;
            continue;
        }
        if !literal_only
            && arg.starts_with('-')
            && arg.len() > 1
            && !looks_like_signed_number_or_time(arg)
        {
            if arg == "--json" || arg == "-j" {
                json_output = true;
            } else if arg == "--enqueue" || arg == "-e" || arg == "--append" || arg == "-a" {
                open_mode = Some(OpenFilesMode::Enqueue);
            } else if arg == "--play-next" {
                open_mode = Some(OpenFilesMode::PlayNext);
            } else if arg == "--focus" {
                focus_override = Some(true);
            } else if arg == "--no-focus" {
                focus_override = Some(false);
            } else if arg == "--help" || arg == "-h" {
                show_help = true;
            } else if let Some(val) = arg.strip_prefix("--socket=") {
                socket_override = Some(val.to_string());
            } else if arg == "--socket" {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| CliParseError::new("--socket requires a value"))?;
                socket_override = Some(val.clone());
            } else if let Some(val) = arg.strip_prefix("--timeout-ms=") {
                let parsed: u64 = val
                    .parse()
                    .map_err(|_| CliParseError::new(format!("Invalid --timeout-ms '{val}'")))?;
                timeout_ms = Some(parsed.max(50));
            } else if arg == "--timeout-ms" {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| CliParseError::new("--timeout-ms requires a value"))?;
                let parsed: u64 = val
                    .parse()
                    .map_err(|_| CliParseError::new(format!("Invalid --timeout-ms '{val}'")))?;
                timeout_ms = Some(parsed.max(50));
            } else {
                return Err(CliParseError::new(format!("Unknown option: {arg}")));
            }
            i += 1;
            continue;
        }
        positionals.push(arg.clone());
        i += 1;
    }

    if show_help || (!force_files && positionals.first().is_some_and(|s| s == "help")) {
        return Ok(ParsedCliInvocation {
            command: IpcCommand::Wakeup,
            json_output,
            socket_override,
            timeout_ms,
            show_help: true,
        });
    }

    let eff_mode = open_mode.unwrap_or(OpenFilesMode::PlayNow);
    let default_focus = eff_mode == OpenFilesMode::PlayNow;
    let eff_focus = focus_override.unwrap_or(default_focus);

    if positionals.is_empty() {
        return Ok(ParsedCliInvocation {
            command: IpcCommand::Wakeup,
            json_output,
            socket_override,
            timeout_ms,
            show_help: false,
        });
    }

    let command = if force_files {
        build_open_files(&positionals, cwd, eff_mode, eff_focus)?
    } else {
        let head = positionals[0].as_str();
        let rest = &positionals[1..];
        match head {
            "play" => {
                if rest.is_empty() {
                    IpcCommand::Play
                } else {
                    build_open_files(rest, cwd, eff_mode, eff_focus)?
                }
            }
            "pause" => {
                ensure_no_extra_args("pause", rest)?;
                IpcCommand::Pause
            }
            "toggle" => {
                ensure_no_extra_args("toggle", rest)?;
                IpcCommand::Toggle
            }
            "next" => {
                ensure_no_extra_args("next", rest)?;
                IpcCommand::Next
            }
            "prev" | "previous" => {
                ensure_no_extra_args(head, rest)?;
                IpcCommand::Previous
            }
            "stop" => {
                ensure_no_extra_args("stop", rest)?;
                IpcCommand::Stop
            }
            "wakeup" => {
                ensure_no_extra_args("wakeup", rest)?;
                IpcCommand::Wakeup
            }
            "volume" | "vol" => {
                if rest.is_empty() {
                    IpcCommand::Volume {
                        action: VolumeAction::Get,
                    }
                } else if rest.len() == 1 {
                    IpcCommand::Volume {
                        action: parse_volume_token(&rest[0])?,
                    }
                } else {
                    return Err(CliParseError::new(
                        "volume expects at most 1 argument (0-100 | +N | -N)",
                    ));
                }
            }
            "seek" => {
                if rest.len() != 1 {
                    return Err(CliParseError::new(
                        "seek expects 1 argument (<TIME | +SEC | -SEC>)",
                    ));
                }
                IpcCommand::Seek {
                    action: parse_seek_token(&rest[0])?,
                }
            }
            "current" | "now" | "status" => {
                ensure_no_extra_args(head, rest)?;
                IpcCommand::Current
            }
            "queue" => match rest.first().map(String::as_str) {
                None => IpcCommand::Queue,
                Some("add" | "enqueue") => build_open_files(
                    &rest[1..],
                    cwd,
                    OpenFilesMode::Enqueue,
                    focus_override.unwrap_or(false),
                )?,
                Some("next" | "play-next") => build_open_files(
                    &rest[1..],
                    cwd,
                    OpenFilesMode::PlayNext,
                    focus_override.unwrap_or(false),
                )?,
                Some(other) => {
                    return Err(CliParseError::new(format!(
                        "Unknown queue subcommand '{other}'"
                    )));
                }
            },
            "open" => build_open_files(rest, cwd, eff_mode, eff_focus)?,
            _ => build_open_files(&positionals, cwd, eff_mode, eff_focus)?,
        }
    };

    Ok(ParsedCliInvocation {
        command,
        json_output,
        socket_override,
        timeout_ms,
        show_help: false,
    })
}
