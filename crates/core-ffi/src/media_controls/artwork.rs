use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};

use super::types::{MediaMetadataInput, clean_opt};
use crate::engine::EngineState;

const MAX_BASE64_ARTWORK_BYTES: usize = 4 * 1024 * 1024;

/// Resolves and caches album cover URIs/paths for OS media overlays without rewriting
/// temp files on every playback frame.
#[derive(Debug)]
pub struct ArtworkResolverCache {
    last_key: Option<String>,
    last_cover_url: Option<String>,
    temp_dir: PathBuf,
    active_temp_file: Option<PathBuf>,
}

impl Default for ArtworkResolverCache {
    fn default() -> Self {
        Self::new(std::env::temp_dir().join("lumina_smtc_cover"))
    }
}

impl ArtworkResolverCache {
    pub fn new(temp_dir: PathBuf) -> Self {
        Self {
            last_key: None,
            last_cover_url: None,
            temp_dir,
            active_temp_file: None,
        }
    }

    pub fn strip_windows_unc_prefix(path: &Path) -> PathBuf {
        let s = path.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            PathBuf::from(format!(r"\\{stripped}"))
        } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
            PathBuf::from(stripped)
        } else {
            path.to_path_buf()
        }
    }

    pub fn normalize_local_path_to_file_url(path: &Path) -> Option<String> {
        if !path.is_file() {
            return None;
        }
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let clean = Self::strip_windows_unc_prefix(&canonical);

        #[cfg(target_os = "windows")]
        {
            // souvlaki 0.8.3 Windows SMTC trims `file://` directly before calling
            // `StorageFile::GetFileFromPathAsync`, so a 3-slash URI `/C:/...` would fail.
            Some(format!("file://{}", clean.to_string_lossy()))
        }

        #[cfg(not(target_os = "windows"))]
        {
            url::Url::from_file_path(&clean).ok().map(|u| u.to_string())
        }
    }

    pub fn validate_http_url(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return None;
        }
        let parsed = url::Url::parse(trimmed).ok()?;
        match parsed.scheme() {
            "http" | "https" if parsed.host_str().is_some() => Some(parsed.to_string()),
            _ => None,
        }
    }

    pub fn resolve_cover_url(
        &mut self,
        input: &MediaMetadataInput,
        engine: Option<&EngineState>,
    ) -> Option<String> {
        let key = build_cache_key(input);
        if self.last_key.as_deref() == Some(key.as_str()) {
            return self.last_cover_url.clone();
        }

        let resolved = self.resolve_uncached(input, engine);
        self.last_key = Some(key);
        self.last_cover_url = resolved.clone();
        resolved
    }

    fn resolve_uncached(
        &mut self,
        input: &MediaMetadataInput,
        engine: Option<&EngineState>,
    ) -> Option<String> {
        if let Some(cover_path) = clean_opt(input.cover_path.as_deref())
            && let Some(uri) = Self::normalize_local_path_to_file_url(Path::new(&cover_path))
        {
            return Some(uri);
        }

        if let Some(raw_url) = clean_opt(input.cover_url.as_deref()) {
            if raw_url.to_ascii_lowercase().starts_with("file://") {
                if let Ok(parsed) = url::Url::parse(&raw_url)
                    && let Ok(file_path) = parsed.to_file_path()
                    && let Some(uri) = Self::normalize_local_path_to_file_url(&file_path)
                {
                    return Some(uri);
                }
            } else if let Some(valid_http) = Self::validate_http_url(&raw_url) {
                return Some(valid_http);
            } else if let Some(uri) = Self::normalize_local_path_to_file_url(Path::new(&raw_url)) {
                return Some(uri);
            }
        }

        if let Some(b64) = clean_opt(input.cover_base64.as_deref())
            && let Some(uri) = self.resolve_base64_temp_file(&b64, input.cover_mime.as_deref())
        {
            return Some(uri);
        }

        if let Some(eng) = engine
            && let Some(uri) = self.resolve_from_library(eng, input)
        {
            return Some(uri);
        }

        None
    }

    fn resolve_base64_temp_file(&mut self, b64: &str, mime: Option<&str>) -> Option<String> {
        if b64.len() > (MAX_BASE64_ARTWORK_BYTES * 4 / 3) + 16 {
            return None;
        }
        let bytes = BASE64_STANDARD.decode(b64.trim()).ok()?;
        if bytes.is_empty() || bytes.len() > MAX_BASE64_ARTWORK_BYTES {
            return None;
        }

        let digest = Sha256::digest(&bytes);
        let hex = format!(
            "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
        );
        let ext = extension_for_artwork(mime, &bytes);
        let target_path = self.temp_dir.join(format!("{hex}.{ext}"));

        if !target_path.is_file() {
            fs::create_dir_all(&self.temp_dir).ok()?;
            fs::write(&target_path, &bytes).ok()?;
        }

        if let Some(prev) = self.active_temp_file.take()
            && prev != target_path
            && prev.starts_with(&self.temp_dir)
        {
            let _ = fs::remove_file(prev);
        }
        self.active_temp_file = Some(target_path.clone());

        Self::normalize_local_path_to_file_url(&target_path)
    }

    fn resolve_from_library(
        &self,
        engine: &EngineState,
        input: &MediaMetadataInput,
    ) -> Option<String> {
        let track_id = clean_opt(input.track_id.as_deref());
        let file_path = clean_opt(input.file_path.as_deref());
        if track_id.is_none() && file_path.is_none() {
            return None;
        }
        let pool = engine.db_pool.read().ok().and_then(|g| g.clone())?;
        let target_json = serde_json::json!({
            "track_id": track_id,
            "file_path": file_path,
        })
        .to_string();
        let cache_dir = crate::library::resolve_artwork_cache_dir(engine);
        let res = engine
            .runtime
            .block_on(core_providers::ArtworkManager::resolve_artwork(
                &pool,
                &target_json,
                512,
                &cache_dir,
            ))
            .ok()?;
        if !res.found {
            return None;
        }
        let cache_path = res.cache_path?;
        Self::normalize_local_path_to_file_url(Path::new(&cache_path))
    }

    pub fn cleanup_temp_files(&mut self) {
        if let Some(path) = self.active_temp_file.take()
            && path.starts_with(&self.temp_dir)
        {
            let _ = fs::remove_file(path);
        }
        self.last_key = None;
        self.last_cover_url = None;
    }
}

impl Drop for ArtworkResolverCache {
    fn drop(&mut self) {
        self.cleanup_temp_files();
    }
}

fn build_cache_key(input: &MediaMetadataInput) -> String {
    let b64_tag = match clean_opt(input.cover_base64.as_deref()) {
        Some(raw) => {
            let d = Sha256::digest(raw.as_bytes());
            format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
        }
        None => String::new(),
    };
    format!(
        "{}|{}|{}|{}|{}",
        input.track_id.as_deref().unwrap_or("").trim(),
        input.cover_path.as_deref().unwrap_or("").trim(),
        input.cover_url.as_deref().unwrap_or("").trim(),
        input.file_path.as_deref().unwrap_or("").trim(),
        b64_tag,
    )
}

fn extension_for_artwork(mime: Option<&str>, bytes: &[u8]) -> &'static str {
    if let Some(m) = mime.map(|s| s.trim().to_ascii_lowercase()) {
        if m.contains("png") {
            return "png";
        }
        if m.contains("webp") {
            return "webp";
        }
        if m.contains("jpeg") || m.contains("jpg") {
            return "jpg";
        }
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}
