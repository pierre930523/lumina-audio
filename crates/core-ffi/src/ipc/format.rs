use super::protocol::IpcResponse;

pub fn format_duration_mmss(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub fn format_response_output(resp: &IpcResponse, json_output: bool) -> String {
    if json_output {
        return serde_json::to_string(resp).unwrap_or_else(|_| {
            r#"{"ok":false,"command":"unknown","error":"JSON serialization failed"}"#.to_string()
        });
    }
    if !resp.ok {
        return resp
            .error
            .clone()
            .unwrap_or_else(|| format!("Command '{}' failed", resp.command));
    }
    if let Some(ref data) = resp.data {
        match resp.command.as_str() {
            "current" => return format_current_text(data),
            "queue" => return format_queue_text(data),
            "volume" => {
                if let Some(pct) = data.get("volume_percent").and_then(|v| v.as_u64()) {
                    let muted = data
                        .get("is_muted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    return if muted {
                        format!("Volume: {pct}% (muted)")
                    } else {
                        format!("Volume: {pct}%")
                    };
                }
            }
            "seek" => {
                let pos = data
                    .get("position_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let dur = data
                    .get("duration_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                return format!(
                    "Position: {} / {}",
                    format_duration_mmss(pos),
                    format_duration_mmss(dur)
                );
            }
            _ => {}
        }
    }
    resp.message
        .clone()
        .unwrap_or_else(|| format!("OK ({})", resp.command))
}

fn format_current_text(data: &serde_json::Value) -> String {
    let status = data
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let pos = data
        .get("position_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let dur = data
        .get("duration_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let vol = data
        .get("volume_percent")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if let Some(track) = data.get("track").filter(|v| !v.is_null()) {
        let title = track
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Title");
        let artist = track
            .get("artist")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Artist");
        let album = track.get("album").and_then(|v| v.as_str()).unwrap_or("");
        let mut line = if album.is_empty() {
            format!("[{status}] {artist} - {title}")
        } else {
            format!("[{status}] {artist} - {title} ({album})")
        };
        line.push_str(&format!(
            "  [{}/{} | vol {}%]",
            format_duration_mmss(pos),
            format_duration_mmss(dur),
            vol
        ));
        return line;
    }
    format!("[{status}] No active track  [vol {vol}%]")
}

fn format_queue_text(data: &serde_json::Value) -> String {
    let total = data.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
    let repeat = data
        .get("repeat_mode")
        .and_then(|v| v.as_str())
        .unwrap_or("off");
    let shuffle = data
        .get("shuffle")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let mut lines = vec![format!(
        "Queue: {total} track(s) (repeat={repeat}, shuffle={shuffle})"
    )];
    if let Some(items) = data.get("items").and_then(|v| v.as_array()) {
        for item in items {
            let idx = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
            let is_cur = item
                .get("is_current")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let marker = if is_cur { ">" } else { " " };
            let track = item.get("track");
            let title = track
                .and_then(|t| t.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown");
            let artist = track
                .and_then(|t| t.get("artist"))
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown");
            let dur = track
                .and_then(|t| t.get("duration_ms"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            lines.push(format!(
                "{marker} {}. {} - {} [{}]",
                idx + 1,
                artist,
                title,
                format_duration_mmss(dur)
            ));
        }
    }
    lines.join("\n")
}
