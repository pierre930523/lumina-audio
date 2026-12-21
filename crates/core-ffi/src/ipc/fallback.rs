use super::protocol::{
    IpcCommand, IpcCurrentData, IpcOpenFilesData, IpcQueueData, IpcQueueEntry, IpcRequest,
    IpcResponse, IpcSeekData, IpcTrackSummary, IpcVolumeData, OpenFilesMode, SeekAction,
    VolumeAction,
};
use crate::engine::{EngineState, get_engine};
use crate::error::LUMINA_OK;
use crate::playback::commands::lumina_playback_dispatch_command;
use crate::playback::snapshot::build_canonical_playback_state;
use core_providers::{ExtractOptions, MetadataExtractor};
use core_types::{PlaybackCommand, TrackMetadata};
use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::Ordering;
use uuid::Uuid;

fn fallback_stem_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Title")
        .to_string()
}

/// Probes local audio file paths using `MetadataExtractor` without image decoding.
pub(crate) fn probe_local_audio_files_json(paths: &[String]) -> Vec<serde_json::Value> {
    paths
        .iter()
        .map(|raw| {
            let path = Path::new(raw);
            if !path.is_file() {
                return serde_json::json!({
                    "path": raw,
                    "exists": false,
                });
            }
            match MetadataExtractor::extract_with_options(
                path,
                ExtractOptions {
                    include_pictures: false,
                },
            ) {
                Ok(meta) => {
                    let title = if meta.title.trim().is_empty() {
                        fallback_stem_title(path)
                    } else {
                        meta.title
                    };
                    let artist = if meta.artist.trim().is_empty() {
                        "Unknown Artist".to_string()
                    } else {
                        meta.artist
                    };
                    serde_json::json!({
                        "path": raw,
                        "exists": true,
                        "title": title,
                        "artist": artist,
                        "album": meta.album,
                        "duration_ms": meta.duration_ms,
                        "codec": meta.format.codec.as_str(),
                        "sample_rate_hz": meta.format.sample_rate_hz,
                        "bit_depth": meta.format.bit_depth,
                        "channels": meta.format.channels,
                    })
                }
                Err(_) => serde_json::json!({
                    "path": raw,
                    "exists": true,
                    "title": fallback_stem_title(path),
                    "artist": "Unknown Artist",
                    "album": "",
                    "duration_ms": 0,
                }),
            }
        })
        .collect()
}

fn dispatch_engine_command(cmd: &PlaybackCommand) -> bool {
    let Ok(json) = serde_json::to_string(cmd) else {
        return false;
    };
    let Ok(c_str) = CString::new(json) else {
        return false;
    };
    lumina_playback_dispatch_command(c_str.as_ptr()) == LUMINA_OK
}

fn track_summary_from_proto(t: &TrackMetadata) -> IpcTrackSummary {
    IpcTrackSummary {
        id: t.track_id.clone(),
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        duration_ms: t.duration_ms,
        path: t.uri.clone(),
        codec: t.audio_quality.as_ref().map(|q| q.codec.clone()),
        sample_rate_hz: t.audio_quality.as_ref().map(|q| q.sample_rate_hz),
        bit_depth: t.audio_quality.as_ref().map(|q| q.bit_depth),
    }
}

fn repeat_mode_str(mode: core_types::RepeatMode) -> &'static str {
    match mode {
        core_types::RepeatMode::Off => "off",
        core_types::RepeatMode::One => "one",
        core_types::RepeatMode::All => "all",
    }
}

fn current_snapshot_response(engine: &EngineState) -> IpcResponse {
    let parts = build_canonical_playback_state(engine);
    let queue = engine
        .queue_state
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let vol_pct = (parts.state.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
    let data = IpcCurrentData {
        status: parts.state.state_name.to_ascii_lowercase(),
        track: parts.state.track.as_ref().map(track_summary_from_proto),
        position_ms: parts.state.position_ms,
        duration_ms: parts.state.duration_ms,
        volume_percent: vol_pct,
        is_muted: parts.state.is_muted,
        repeat_mode: repeat_mode_str(parts.state.repeat_mode).to_string(),
        shuffle: parts.state.shuffle,
        queue_index: queue.current_index,
        queue_length: queue.items.len(),
    };
    IpcResponse::ok("current", None, serde_json::to_value(data).ok())
}

fn queue_snapshot_response(engine: &EngineState) -> IpcResponse {
    let queue = engine
        .queue_state
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let items = queue
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| IpcQueueEntry {
            index,
            is_current: queue.current_index == Some(index),
            track: track_summary_from_proto(&item.track),
        })
        .collect::<Vec<_>>();
    let data = IpcQueueData {
        current_index: queue.current_index,
        total: items.len(),
        repeat_mode: repeat_mode_str(queue.repeat_mode).to_string(),
        shuffle: queue.shuffle,
        items,
    };
    IpcResponse::ok("queue", None, serde_json::to_value(data).ok())
}

fn build_track_metadata_from_path(raw_path: &str) -> Option<TrackMetadata> {
    let path = Path::new(raw_path);
    if !path.is_file() {
        return None;
    }
    let probed = MetadataExtractor::extract_with_options(
        path,
        ExtractOptions {
            include_pictures: false,
        },
    )
    .ok();
    let title = probed
        .as_ref()
        .map(|m| m.title.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_stem_title(path));
    let artist = probed
        .as_ref()
        .map(|m| m.artist.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Artist".to_string());
    let album = probed.as_ref().map(|m| m.album.clone()).unwrap_or_default();
    let duration_ms = probed.as_ref().map(|m| m.duration_ms).unwrap_or(0);
    Some(TrackMetadata {
        track_id: format!("cli-{}", Uuid::new_v4()),
        provider_id: "local".to_string(),
        title,
        artist,
        album,
        duration_ms,
        uri: Some(raw_path.to_string()),
        ..Default::default()
    })
}

/// Executes an [`IpcRequest`] directly against the Rust `EngineState` when no Dart callback is registered.
pub(crate) fn execute_native_fallback(req: IpcRequest) -> IpcResponse {
    let engine = get_engine();
    let cmd_name = req.command.name();
    if !engine.initialized.load(Ordering::SeqCst) {
        return IpcResponse::err(
            cmd_name,
            "not_initialized",
            "Audio engine is not initialized",
        );
    }

    match req.command {
        IpcCommand::Current => current_snapshot_response(&engine),
        IpcCommand::Queue => queue_snapshot_response(&engine),
        IpcCommand::Wakeup => IpcResponse::ok("wakeup", Some("Window woken up".to_string()), None),
        IpcCommand::Pause => {
            if dispatch_engine_command(&PlaybackCommand::Pause) {
                IpcResponse::ok("pause", Some("Paused".to_string()), None)
            } else {
                IpcResponse::err("pause", "command_failed", "Failed to pause playback")
            }
        }
        IpcCommand::Stop => {
            if dispatch_engine_command(&PlaybackCommand::Stop) {
                IpcResponse::ok("stop", Some("Stopped".to_string()), None)
            } else {
                IpcResponse::err("stop", "command_failed", "Failed to stop playback")
            }
        }
        IpcCommand::Next => {
            if dispatch_engine_command(&PlaybackCommand::Next) {
                IpcResponse::ok("next", Some("Skipped to next track".to_string()), None)
            } else {
                IpcResponse::err("next", "command_failed", "Failed to skip to next track")
            }
        }
        IpcCommand::Previous => {
            if dispatch_engine_command(&PlaybackCommand::Previous) {
                IpcResponse::ok(
                    "previous",
                    Some("Skipped to previous track".to_string()),
                    None,
                )
            } else {
                IpcResponse::err(
                    "previous",
                    "command_failed",
                    "Failed to skip to previous track",
                )
            }
        }
        IpcCommand::Play => {
            let parts = build_canonical_playback_state(&engine);
            let ok = if parts.state.state_code == 3 {
                dispatch_engine_command(&PlaybackCommand::Resume)
            } else if let Some(track) = parts.state.track {
                dispatch_engine_command(&PlaybackCommand::Play {
                    track,
                    start_position_ms: None,
                    playback_epoch: None,
                })
            } else {
                dispatch_engine_command(&PlaybackCommand::Resume)
            };
            if ok {
                IpcResponse::ok("play", Some("Playing".to_string()), None)
            } else {
                IpcResponse::err("play", "command_failed", "Failed to start playback")
            }
        }
        IpcCommand::Toggle => {
            let parts = build_canonical_playback_state(&engine);
            let ok = match parts.state.state_code {
                2 | 5 => dispatch_engine_command(&PlaybackCommand::Pause),
                3 => dispatch_engine_command(&PlaybackCommand::Resume),
                _ => {
                    if let Some(track) = parts.state.track {
                        dispatch_engine_command(&PlaybackCommand::Play {
                            track,
                            start_position_ms: None,
                            playback_epoch: None,
                        })
                    } else {
                        dispatch_engine_command(&PlaybackCommand::Resume)
                    }
                }
            };
            if ok {
                IpcResponse::ok("toggle", Some("Toggled playback".to_string()), None)
            } else {
                IpcResponse::err("toggle", "command_failed", "Failed to toggle playback")
            }
        }
        IpcCommand::Volume { action } => {
            let cur_pct = (engine.get_volume().clamp(0.0, 1.0) * 100.0).round() as i16;
            let target_pct = match action {
                VolumeAction::Get => cur_pct,
                VolumeAction::Set { percent } => i16::from(percent).clamp(0, 100),
                VolumeAction::Delta { delta_percent } => (cur_pct + delta_percent).clamp(0, 100),
            };
            if !matches!(action, VolumeAction::Get)
                && !dispatch_engine_command(&PlaybackCommand::SetVolume {
                    volume: (target_pct as f32) / 100.0,
                })
            {
                return IpcResponse::err("volume", "command_failed", "Failed to update volume");
            }
            let vol = (engine.get_volume().clamp(0.0, 1.0) * 100.0).round() as u8;
            let muted = engine.is_muted.load(Ordering::SeqCst);
            IpcResponse::ok(
                "volume",
                None,
                serde_json::to_value(IpcVolumeData {
                    volume_percent: vol,
                    is_muted: muted,
                })
                .ok(),
            )
        }
        IpcCommand::Seek { action } => {
            let parts = build_canonical_playback_state(&engine);
            let cur = parts.state.position_ms;
            let dur = parts.state.duration_ms;
            let raw_target = match action {
                SeekAction::Absolute { position_ms } => position_ms,
                SeekAction::Relative { delta_ms } => {
                    if delta_ms >= 0 {
                        cur.saturating_add(delta_ms as u64)
                    } else {
                        cur.saturating_sub(delta_ms.unsigned_abs())
                    }
                }
            };
            let target_ms = if dur > 0 {
                raw_target.min(dur)
            } else {
                raw_target
            };
            if !dispatch_engine_command(&PlaybackCommand::Seek {
                position_ms: target_ms,
            }) {
                return IpcResponse::err("seek", "command_failed", "Failed to seek");
            }
            IpcResponse::ok(
                "seek",
                None,
                serde_json::to_value(IpcSeekData {
                    position_ms: target_ms,
                    duration_ms: dur,
                })
                .ok(),
            )
        }
        IpcCommand::OpenFiles { paths, mode, .. } => {
            let tracks: Vec<TrackMetadata> = paths
                .iter()
                .filter_map(|p| build_track_metadata_from_path(p))
                .collect();
            if tracks.is_empty() {
                return IpcResponse::err(
                    "open_files",
                    "file_not_found",
                    format!("No valid audio file found in: {}", paths.join(", ")),
                );
            }
            let accepted_paths: Vec<String> = tracks.iter().filter_map(|t| t.uri.clone()).collect();
            let cmd = match mode {
                OpenFilesMode::PlayNow => PlaybackCommand::LoadQueue {
                    items: tracks,
                    start_index: 0,
                    auto_play: true,
                },
                OpenFilesMode::Enqueue => PlaybackCommand::Enqueue {
                    items: tracks,
                    play_next: false,
                },
                OpenFilesMode::PlayNext => PlaybackCommand::Enqueue {
                    items: tracks,
                    play_next: true,
                },
            };
            if !dispatch_engine_command(&cmd) {
                return IpcResponse::err(
                    "open_files",
                    "command_failed",
                    "Failed to open audio file(s)",
                );
            }
            let data = IpcOpenFilesData {
                mode,
                count: accepted_paths.len(),
                paths: accepted_paths,
            };
            IpcResponse::ok(
                "open_files",
                Some(format!("Opened {} track(s)", data.count)),
                serde_json::to_value(data).ok(),
            )
        }
    }
}
