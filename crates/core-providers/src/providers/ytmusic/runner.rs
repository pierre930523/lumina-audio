use std::path::PathBuf;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::models::YtMusicConfig;
use crate::error::ProviderError;
use crate::process_guard::{BinaryKind, BinaryLocator, ProcessGuard, ProcessOutput, ProcessSpec};

/// Subprocess execution abstraction whose default implementation delegates directly to
/// [`ProcessGuard::run_capture`].
#[async_trait]
pub trait YtDlpCommandRunner: Send + Sync {
    async fn run(
        &self,
        spec: &ProcessSpec,
        cancel: CancellationToken,
    ) -> Result<ProcessOutput, ProviderError>;
}

/// Default runner executing every subprocess through [`ProcessGuard::run_capture`].
#[derive(Debug, Default)]
pub struct GuardedProcessRunner;

#[async_trait]
impl YtDlpCommandRunner for GuardedProcessRunner {
    async fn run(
        &self,
        spec: &ProcessSpec,
        cancel: CancellationToken,
    ) -> Result<ProcessOutput, ProviderError> {
        ProcessGuard::run_capture(spec, cancel).await
    }
}

/// Resolved `yt-dlp` execution strategy: slim `python-embed` + zipapp preferred, standalone exe fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedYtDlpRuntime {
    SlimZipapp { python: PathBuf, zipapp: PathBuf },
    StandaloneExe(PathBuf),
}

/// Resolved JS runtime for `yt-dlp` EJS challenges: `qjs` preferred, `deno` fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedJsRuntime {
    QuickJs(PathBuf),
    Deno(PathBuf),
}

/// Resolves the preferred `yt-dlp` runtime (`python` + `yt-dlp-youtube.pyz`, else `yt-dlp`).
pub fn resolve_yt_dlp_runtime(
    locator: &BinaryLocator,
) -> Result<ResolvedYtDlpRuntime, ProviderError> {
    if let (Ok(python), Ok(zipapp)) = (
        locator.resolve(BinaryKind::Python),
        locator.resolve(BinaryKind::YtDlpZipapp),
    ) {
        return Ok(ResolvedYtDlpRuntime::SlimZipapp { python, zipapp });
    }
    locator
        .resolve(BinaryKind::YtDlp)
        .map(ResolvedYtDlpRuntime::StandaloneExe)
}

/// Resolves the preferred JS runtime (`qjs`, else `deno`).
pub fn resolve_js_runtime(locator: &BinaryLocator) -> Option<ResolvedJsRuntime> {
    if let Ok(qjs) = locator.resolve(BinaryKind::QuickJs) {
        return Some(ResolvedJsRuntime::QuickJs(qjs));
    }
    locator
        .resolve(BinaryKind::Deno)
        .ok()
        .map(ResolvedJsRuntime::Deno)
}

pub(super) fn build_yt_dlp_process_spec(
    cfg: &YtMusicConfig,
    extra_args: Vec<String>,
) -> Result<ProcessSpec, ProviderError> {
    let mut spec = match resolve_yt_dlp_runtime(&cfg.binary_locator)? {
        ResolvedYtDlpRuntime::SlimZipapp { python, zipapp } => ProcessSpec::new(python)
            .arg("-I")
            .arg("-X")
            .arg("utf8")
            .arg(zipapp.display().to_string()),
        ResolvedYtDlpRuntime::StandaloneExe(yt_dlp_path) => ProcessSpec::new(yt_dlp_path),
    };

    spec = spec
        .arg("--no-config")
        .arg("--force-ipv4")
        .arg("--no-warnings");

    match resolve_js_runtime(&cfg.binary_locator) {
        Some(ResolvedJsRuntime::QuickJs(qjs_path)) => {
            spec = spec
                .arg("--js-runtimes")
                .arg(format!("quickjs:{}", qjs_path.display()));
        }
        Some(ResolvedJsRuntime::Deno(deno_path)) => {
            spec = spec
                .arg("--js-runtimes")
                .arg(format!("deno:{}", deno_path.display()));
        }
        None => {}
    }

    if let Ok(ffmpeg_path) = cfg.binary_locator.resolve(BinaryKind::Ffmpeg) {
        let ffmpeg_dir = ffmpeg_path.parent().unwrap_or(ffmpeg_path.as_path());
        spec = spec
            .arg("--ffmpeg-location")
            .arg(ffmpeg_dir.display().to_string());
    }

    if let Some(cookies_file) = &cfg.cookies_file {
        spec = spec
            .arg("--cookies")
            .arg(cookies_file.display().to_string());
    }
    if let Some(browser) = cfg
        .cookies_from_browser
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec = spec.arg("--cookies-from-browser").arg(browser);
    }
    if let Some(ua) = cfg
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec = spec.arg("--user-agent").arg(ua);
    }

    spec = spec.args(cfg.extra_yt_dlp_args.iter().cloned());
    spec = spec.args(extra_args);
    Ok(spec)
}

pub(super) fn yt_track_url(track_id: &str) -> String {
    let trimmed = track_id.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://music.youtube.com/watch?v={trimmed}")
    }
}

pub(super) fn yt_playlist_url(playlist_id: &str) -> String {
    let trimmed = playlist_id.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://music.youtube.com/playlist?list={trimmed}")
    }
}

pub(super) fn yt_dlp_format_selector(quality: &str) -> &'static str {
    match quality.trim().to_ascii_lowercase().as_str() {
        "" | "default" | "auto" | "best" | "high" | "max" | "opus" | "lossless" => {
            "bestaudio[acodec=opus]/bestaudio/best"
        }
        "aac" | "m4a" | "mp4" => "bestaudio[ext=m4a]/bestaudio[acodec^=mp4a]/bestaudio/best",
        "low" | "128" | "saver" => "bestaudio[abr<=128]/worstaudio/bestaudio/best",
        _ => "bestaudio/best",
    }
}

pub(super) fn classify_yt_dlp_error(err: ProviderError) -> ProviderError {
    match err {
        ProviderError::ProcessFailed {
            binary,
            exit_code,
            stderr,
        } => {
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("429") || lower.contains("too many requests") {
                return ProviderError::rate_limited(
                    format!("{binary} rate limited: {stderr}"),
                    None,
                );
            }
            if lower.contains("451")
                || lower.contains("not available in your country")
                || lower.contains("geo-block")
                || lower.contains("geoblock")
                || lower.contains("region")
            {
                return ProviderError::RegionBlocked(format!("{binary} region blocked: {stderr}"));
            }
            if lower.contains("401")
                || lower.contains("sign in to confirm")
                || lower.contains("authentication")
                || lower.contains("cookies are no longer valid")
            {
                return ProviderError::AuthExpired(format!(
                    "{binary} authentication required/expired: {stderr}"
                ));
            }
            if lower.contains("video unavailable")
                || lower.contains("private video")
                || lower.contains("has been removed")
            {
                return ProviderError::TrackUnavailable(format!(
                    "{binary} track unavailable: {stderr}"
                ));
            }
            if lower.contains("502")
                || lower.contains("503")
                || lower.contains("504")
                || lower.contains("timed out")
                || lower.contains("temporary failure")
            {
                return ProviderError::Network(format!(
                    "{binary} transient network failure: {stderr}"
                ));
            }
            ProviderError::ProcessFailed {
                binary,
                exit_code,
                stderr,
            }
        }
        other => other,
    }
}

pub(super) fn format_health_detail(
    cfg: &YtMusicConfig,
    has_cookie_auth: bool,
    has_browser_auth: bool,
) -> (bool, String) {
    let innertube_state = if has_cookie_auth {
        "ready(auth=cookie)"
    } else if has_browser_auth {
        "ready(auth=browser)"
    } else {
        "ready(auth=guest)"
    };
    let js_label = match resolve_js_runtime(&cfg.binary_locator) {
        Some(ResolvedJsRuntime::QuickJs(p)) => format!("quickjs({})", p.display()),
        Some(ResolvedJsRuntime::Deno(p)) => format!("deno({})", p.display()),
        None => "none".to_string(),
    };
    let ffmpeg_label = if cfg.binary_locator.resolve(BinaryKind::Ffmpeg).is_ok() {
        "present"
    } else {
        "optional(absent)"
    };
    match resolve_yt_dlp_runtime(&cfg.binary_locator) {
        Ok(ResolvedYtDlpRuntime::SlimZipapp { python, zipapp }) => (
            true,
            format!(
                "innertube={innertube_state}; runtime=zipapp({} + {}); js={js_label}; ffmpeg={ffmpeg_label}",
                python.display(),
                zipapp.display()
            ),
        ),
        Ok(ResolvedYtDlpRuntime::StandaloneExe(exe)) => (
            true,
            format!(
                "innertube={innertube_state}; runtime=exe({}); js={js_label}; ffmpeg={ffmpeg_label}",
                exe.display()
            ),
        ),
        Err(err) => (
            false,
            format!(
                "innertube={innertube_state}; runtime=missing({err}); js={js_label}; ffmpeg={ffmpeg_label}"
            ),
        ),
    }
}
