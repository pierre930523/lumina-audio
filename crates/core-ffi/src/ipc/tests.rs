use super::format::{format_duration_mmss, format_response_output};
use super::parser::parse_cli_args;
use super::protocol::{
    DEBUG_SOCKET_NAME, IpcCommand, IpcCurrentData, IpcQueueData, IpcQueueEntry, IpcResponse,
    IpcTrackSummary, OpenFilesMode, RELEASE_SOCKET_NAME, SeekAction, VolumeAction,
    default_socket_name, resolve_socket_name, socket_name_for_profile,
};
use std::path::Path;

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn socket_name_distinguishes_debug_and_release() {
    assert_eq!(socket_name_for_profile(true), DEBUG_SOCKET_NAME);
    assert_eq!(socket_name_for_profile(false), RELEASE_SOCKET_NAME);
    assert_ne!(DEBUG_SOCKET_NAME, RELEASE_SOCKET_NAME);
    assert_eq!(
        default_socket_name(),
        socket_name_for_profile(cfg!(debug_assertions))
    );
    assert_eq!(resolve_socket_name(Some("  custom.sock  ")), "custom.sock");
}

#[test]
fn parse_empty_args_yields_wakeup() {
    let parsed = parse_cli_args(&[], None).expect("parse empty");
    assert_eq!(parsed.command, IpcCommand::Wakeup);
    assert!(parsed.command.should_focus_window());
    assert!(!parsed.json_output);
}

#[test]
fn parse_transport_commands_and_aliases() {
    assert_eq!(
        parse_cli_args(&svec(&["play"]), None).unwrap().command,
        IpcCommand::Play
    );
    assert_eq!(
        parse_cli_args(&svec(&["pause"]), None).unwrap().command,
        IpcCommand::Pause
    );
    assert_eq!(
        parse_cli_args(&svec(&["toggle"]), None).unwrap().command,
        IpcCommand::Toggle
    );
    assert_eq!(
        parse_cli_args(&svec(&["next"]), None).unwrap().command,
        IpcCommand::Next
    );
    assert_eq!(
        parse_cli_args(&svec(&["prev"]), None).unwrap().command,
        IpcCommand::Previous
    );
    assert_eq!(
        parse_cli_args(&svec(&["previous"]), None).unwrap().command,
        IpcCommand::Previous
    );
    assert_eq!(
        parse_cli_args(&svec(&["stop"]), None).unwrap().command,
        IpcCommand::Stop
    );
    assert!(parse_cli_args(&svec(&["next", "extra"]), None).is_err());
}

#[test]
fn parse_volume_absolute_relative_and_bounds() {
    assert_eq!(
        parse_cli_args(&svec(&["volume"]), None).unwrap().command,
        IpcCommand::Volume {
            action: VolumeAction::Get
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["volume", "75"]), None)
            .unwrap()
            .command,
        IpcCommand::Volume {
            action: VolumeAction::Set { percent: 75 }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["volume", "+10%"]), None)
            .unwrap()
            .command,
        IpcCommand::Volume {
            action: VolumeAction::Delta { delta_percent: 10 }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["volume", "-5"]), None)
            .unwrap()
            .command,
        IpcCommand::Volume {
            action: VolumeAction::Delta { delta_percent: -5 }
        }
    );
    assert!(parse_cli_args(&svec(&["volume", "105"]), None).is_err());
    assert!(parse_cli_args(&svec(&["volume", "abc"]), None).is_err());
}

#[test]
fn parse_seek_absolute_and_signed_relative_formats() {
    assert_eq!(
        parse_cli_args(&svec(&["seek", "90"]), None)
            .unwrap()
            .command,
        IpcCommand::Seek {
            action: SeekAction::Absolute {
                position_ms: 90_000
            }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["seek", "1:30"]), None)
            .unwrap()
            .command,
        IpcCommand::Seek {
            action: SeekAction::Absolute {
                position_ms: 90_000
            }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["seek", "1:02:03.5"]), None)
            .unwrap()
            .command,
        IpcCommand::Seek {
            action: SeekAction::Absolute {
                position_ms: 3_723_500
            }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["seek", "+15s"]), None)
            .unwrap()
            .command,
        IpcCommand::Seek {
            action: SeekAction::Relative { delta_ms: 15_000 }
        }
    );
    assert_eq!(
        parse_cli_args(&svec(&["seek", "-0:30"]), None)
            .unwrap()
            .command,
        IpcCommand::Seek {
            action: SeekAction::Relative { delta_ms: -30_000 }
        }
    );
    assert!(parse_cli_args(&svec(&["seek", "1:75"]), None).is_err());
    assert!(parse_cli_args(&svec(&["seek"]), None).is_err());
}

#[test]
fn parse_open_files_relative_paths_uri_and_modes() {
    let cwd = Path::new(if cfg!(windows) { r"C:\Music" } else { "/music" });
    let p1 = parse_cli_args(&svec(&["--enqueue", "track1.flac"]), Some(cwd)).unwrap();
    assert_eq!(
        p1.command,
        IpcCommand::OpenFiles {
            paths: vec![cwd.join("track1.flac").to_string_lossy().to_string()],
            mode: OpenFilesMode::Enqueue,
            focus: false,
        }
    );

    let p2 = parse_cli_args(&svec(&["play", "track1.flac", "track2.mp3"]), Some(cwd)).unwrap();
    assert_eq!(
        p2.command,
        IpcCommand::OpenFiles {
            paths: vec![
                cwd.join("track1.flac").to_string_lossy().to_string(),
                cwd.join("track2.mp3").to_string_lossy().to_string(),
            ],
            mode: OpenFilesMode::PlayNow,
            focus: true,
        }
    );

    let p3 = parse_cli_args(&svec(&["--", "-weird-name.wav"]), Some(cwd)).unwrap();
    assert_eq!(
        p3.command,
        IpcCommand::OpenFiles {
            paths: vec![cwd.join("-weird-name.wav").to_string_lossy().to_string()],
            mode: OpenFilesMode::PlayNow,
            focus: true,
        }
    );

    let p4 = parse_cli_args(&svec(&["queue", "next", "a.flac"]), Some(cwd)).unwrap();
    assert_eq!(
        p4.command,
        IpcCommand::OpenFiles {
            paths: vec![cwd.join("a.flac").to_string_lossy().to_string()],
            mode: OpenFilesMode::PlayNext,
            focus: false,
        }
    );
}

#[test]
fn parse_current_and_queue_json_flags() {
    let cur = parse_cli_args(&svec(&["current", "--json"]), None).unwrap();
    assert_eq!(cur.command, IpcCommand::Current);
    assert!(cur.json_output);

    let q = parse_cli_args(&svec(&["-j", "queue"]), None).unwrap();
    assert_eq!(q.command, IpcCommand::Queue);
    assert!(q.json_output);
}

#[test]
fn format_text_and_json_responses() {
    assert_eq!(format_duration_mmss(95_000), "01:35");
    assert_eq!(format_duration_mmss(3_661_000), "1:01:01");

    let cur_resp = IpcResponse::ok(
        "current",
        None,
        serde_json::to_value(IpcCurrentData {
            status: "playing".to_string(),
            track: Some(IpcTrackSummary {
                id: "t1".to_string(),
                title: "Blue Train".to_string(),
                artist: "John Coltrane".to_string(),
                album: "Blue Train".to_string(),
                duration_ms: 643_000,
                path: Some("blue.flac".to_string()),
                codec: Some("flac".to_string()),
                sample_rate_hz: Some(96000),
                bit_depth: Some(24),
            }),
            position_ms: 95_000,
            duration_ms: 643_000,
            volume_percent: 80,
            is_muted: false,
            repeat_mode: "off".to_string(),
            shuffle: false,
            queue_index: Some(0),
            queue_length: 2,
        })
        .ok(),
    );
    let txt = format_response_output(&cur_resp, false);
    assert!(txt.contains("John Coltrane - Blue Train"));
    assert!(txt.contains("01:35/10:43"));

    let json_txt = format_response_output(&cur_resp, true);
    let parsed: serde_json::Value = serde_json::from_str(&json_txt).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["data"]["track"]["title"], "Blue Train");

    let queue_resp = IpcResponse::ok(
        "queue",
        None,
        serde_json::to_value(IpcQueueData {
            current_index: Some(0),
            total: 1,
            repeat_mode: "all".to_string(),
            shuffle: true,
            items: vec![IpcQueueEntry {
                index: 0,
                is_current: true,
                track: IpcTrackSummary {
                    id: "t1".to_string(),
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    album: "Kind of Blue".to_string(),
                    duration_ms: 562_000,
                    path: None,
                    codec: None,
                    sample_rate_hz: None,
                    bit_depth: None,
                },
            }],
        })
        .ok(),
    );
    let q_txt = format_response_output(&queue_resp, false);
    assert!(q_txt.contains("> 1. Miles Davis - So What [09:22]"));
}
