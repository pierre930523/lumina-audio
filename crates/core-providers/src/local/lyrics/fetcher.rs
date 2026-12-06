use std::path::{Path, PathBuf};

use super::models::{LyricsManager, LyricsResult, LyricsSource, LyricsTarget};
use super::online::{
    self, DEFAULT_LRCLIB_BASE_URL, ONLINE_LYRICS_PREF_KEY, OnlineLyricsQuery,
    is_placeholder_metadata,
};
use crate::error::ProviderError;
use crate::http::HttpTransport;

impl LyricsManager {
    /// Loads lyrics for a given file and optional DB pool, following the strict priority chain:
    /// 1. User-specified file override (app_preferences DB table or explicit override path)
    /// 2. Embedded synchronized lyrics (MP3 SYLT, FLAC/Ogg SYNCEDLYRICS)
    /// 3. Same-name `.lrc` sidecar
    /// 4. Embedded unsynchronized lyrics (MP3 USLT, FLAC/Ogg LYRICS / UNSYNCEDLYRICS, MP4 ©lyr, WAV id3 chunk)
    /// 5. Same-name `.txt` sidecar
    /// 6. Online LRCLIB public API (cached in SQLite)
    /// 7. None (clean empty state)
    pub async fn get_lyrics(
        target: &LyricsTarget,
        pool: Option<&core_db::SqlitePool>,
    ) -> LyricsResult {
        Self::get_lyrics_with_transport(
            target,
            pool,
            online::default_lrclib_transport(),
            DEFAULT_LRCLIB_BASE_URL,
        )
        .await
    }

    pub async fn get_lyrics_with_transport(
        target: &LyricsTarget,
        pool: Option<&core_db::SqlitePool>,
        transport: &dyn HttpTransport,
        lrclib_base_url: &str,
    ) -> LyricsResult {
        // Resolve target file path and track id
        let (file_path_buf, track_id) = Self::resolve_target(target, pool).await;

        // 1. Check user override (external file override OR inline user/cloud DB edit)
        if let Some(user_override_path) = Self::get_user_override(target, pool).await {
            let p = Path::new(&user_override_path);
            if p.is_file() {
                if let Ok(bytes) = std::fs::read(p) {
                    if let Some(res) = Self::parse_lyrics_bytes(&bytes, p, LyricsSource::UserFile) {
                        return res;
                    }
                }
            }
        }
        if let (Some(p), Some(tid)) = (pool, track_id.as_deref())
            && let Ok(Some(edited_lyrics)) =
                core_db::LibraryRepository::get_track_lyrics_override(p, tid).await
        {
            let source = if edited_lyrics.contains('[') && edited_lyrics.contains(']') {
                LyricsSource::EmbeddedSynced
            } else {
                LyricsSource::EmbeddedUnsynced
            };
            if let Some(res) = Self::parse_lyrics_str(&edited_lyrics, source)
                && res.found
            {
                return res;
            }
        }

        let local_path = file_path_buf.as_deref().filter(|p| p.is_file());
        let embedded = local_path.map(Self::extract_embedded_lyrics);

        if let Some(path) = local_path {
            // 2. Embedded synchronized lyrics
            if let Some(emb_synced) = embedded.as_ref().and_then(|e| e.synced.as_ref()) {
                if let Some(res) = Self::parse_lyrics_str(emb_synced, LyricsSource::EmbeddedSynced)
                    && res.found
                {
                    return res;
                }
            }

            // 3. Same-name .lrc / .LRC sidecar
            if let Some(res) = Self::read_sidecar_with_ext(path, "lrc", LyricsSource::SidecarLrc) {
                return res;
            }
            if let Some(res) = Self::read_sidecar_with_ext(path, "LRC", LyricsSource::SidecarLrc) {
                return res;
            }

            // 3b. Same-name .ttml / .TTML sidecar
            if let Some(res) = Self::read_sidecar_with_ext(path, "ttml", LyricsSource::SidecarTtml)
            {
                return res;
            }
            if let Some(res) = Self::read_sidecar_with_ext(path, "TTML", LyricsSource::SidecarTtml)
            {
                return res;
            }

            // 4. Embedded unsynchronized lyrics
            if let Some(emb_unsynced) = embedded.as_ref().and_then(|e| e.unsynced.as_ref()) {
                if let Some(res) =
                    Self::parse_lyrics_str(emb_unsynced, LyricsSource::EmbeddedUnsynced)
                    && res.found
                {
                    return res;
                }
            }
        }

        // Fallback: DB embedded_lyrics cache if track_id is known
        if let (Some(p), Some(tid)) = (pool, track_id.as_deref()) {
            if let Ok(Some(db_lyrics)) =
                core_db::LibraryRepository::get_track_embedded_lyrics(p, tid).await
            {
                if !db_lyrics.trim().is_empty() {
                    let source = if db_lyrics.contains('[') && db_lyrics.contains(']') {
                        LyricsSource::EmbeddedSynced
                    } else {
                        LyricsSource::EmbeddedUnsynced
                    };
                    if let Some(res) = Self::parse_lyrics_str(&db_lyrics, source)
                        && res.found
                    {
                        return res;
                    }
                }
            }
        }

        if let Some(path) = local_path {
            // 5. Same-name .txt / .TXT sidecar
            if let Some(res) = Self::read_sidecar_with_ext(path, "txt", LyricsSource::SidecarTxt) {
                return res;
            }
            if let Some(res) = Self::read_sidecar_with_ext(path, "TXT", LyricsSource::SidecarTxt) {
                return res;
            }
        }

        // 6. Online LRCLIB fallback (local + streaming tracks)
        if Self::is_online_enabled(target, pool).await
            && let Some(query) =
                Self::resolve_online_query(target, local_path, track_id.as_deref(), pool).await
            && let Some(res) =
                online::lookup_or_fetch_lrclib(&query, pool, transport, lrclib_base_url).await
            && res.found
        {
            return res;
        }

        // 7. None
        LyricsResult::empty()
    }

    fn read_sidecar_with_ext(path: &Path, ext: &str, source: LyricsSource) -> Option<LyricsResult> {
        let sidecar = path.with_extension(ext);
        if !sidecar.is_file() {
            return None;
        }
        let bytes = std::fs::read(&sidecar).ok()?;
        let res = Self::parse_lyrics_bytes(&bytes, &sidecar, source)?;
        res.found.then_some(res)
    }

    async fn is_online_enabled(target: &LyricsTarget, pool: Option<&core_db::SqlitePool>) -> bool {
        if let Some(v) = target.allow_online {
            return v;
        }
        if let Some(p) = pool
            && let Ok(Some(pref)) =
                core_db::LibraryRepository::get_preference(p, ONLINE_LYRICS_PREF_KEY).await
        {
            return !matches!(
                pref.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            );
        }
        true
    }

    async fn resolve_online_query(
        target: &LyricsTarget,
        local_path: Option<&Path>,
        track_id: Option<&str>,
        pool: Option<&core_db::SqlitePool>,
    ) -> Option<OnlineLyricsQuery> {
        let mut title = clean_non_empty(target.title.as_deref());
        let mut artist = clean_non_empty(target.artist.as_deref());
        let mut album = clean_non_empty(target.album.as_deref());
        let mut duration_ms = target.duration_ms.filter(|&d| d > 0);

        if (title.is_none() || artist.is_none() || duration_ms.is_none())
            && let (Some(p), Some(tid)) = (pool, track_id)
            && let Ok(Some(ts)) = core_db::LibraryRepository::find_track_source_by_id(p, tid).await
        {
            if title.is_none() {
                title = clean_non_empty(Some(ts.title.as_str()));
            }
            if artist.is_none() {
                artist = clean_non_empty(ts.artist_name.as_deref())
                    .or_else(|| clean_non_empty(ts.album_artist.as_deref()));
            }
            if duration_ms.is_none() && ts.duration_ms > 0 {
                duration_ms = Some(ts.duration_ms);
            }
        }

        if (title.is_none() || artist.is_none() || album.is_none() || duration_ms.is_none())
            && let Some(path) = local_path
            && let Ok(meta) = crate::local::MetadataExtractor::extract(path)
        {
            if title.is_none() && !is_placeholder_metadata(&meta.title) {
                title = clean_non_empty(Some(meta.title.as_str()));
            }
            if artist.is_none() && !is_placeholder_metadata(&meta.artist) {
                artist = clean_non_empty(Some(meta.artist.as_str()));
            }
            if album.is_none() && !is_placeholder_metadata(&meta.album) {
                album = clean_non_empty(Some(meta.album.as_str()));
            }
            if duration_ms.is_none() && meta.duration_ms > 0 {
                duration_ms = Some(meta.duration_ms);
            }
        }

        let title = title.filter(|t| !is_placeholder_metadata(t))?;
        let artist = artist.filter(|a| !is_placeholder_metadata(a))?;
        let duration_secs = duration_ms.filter(|&ms| ms > 0).map(|ms| (ms + 500) / 1000);

        Some(OnlineLyricsQuery {
            title,
            artist,
            album,
            duration_secs,
        })
    }

    /// Sets a user lyrics file override for a track or file path.
    pub async fn set_user_override(
        target: &LyricsTarget,
        file_path: &str,
        pool: &core_db::SqlitePool,
    ) -> Result<(), ProviderError> {
        let key = Self::override_pref_key(target, pool).await;
        core_db::LibraryRepository::set_preference(pool, &key, file_path)
            .await
            .map_err(|e| ProviderError::Other(e.to_string()))?;
        Ok(())
    }

    /// Clears any user lyrics file override for a track or file path.
    pub async fn clear_user_override(
        target: &LyricsTarget,
        pool: &core_db::SqlitePool,
    ) -> Result<bool, ProviderError> {
        let key = Self::override_pref_key(target, pool).await;
        core_db::LibraryRepository::delete_preference(pool, &key)
            .await
            .map_err(|e| ProviderError::Other(e.to_string()))
    }

    async fn get_user_override(
        target: &LyricsTarget,
        pool: Option<&core_db::SqlitePool>,
    ) -> Option<String> {
        let pool = pool?;
        let key = Self::override_pref_key(target, pool).await;
        core_db::LibraryRepository::get_preference(pool, &key)
            .await
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty())
    }

    async fn override_pref_key(target: &LyricsTarget, pool: &core_db::SqlitePool) -> String {
        if let Some(ref tid) = target.track_id {
            if !tid.trim().is_empty() {
                return format!("lyrics_override:track:{}", tid.trim());
            }
        }
        if let Some(ref fp) = target.file_path {
            // Try resolving track ID from DB first
            if let Ok(Some(track)) =
                core_db::LibraryRepository::get_track_file_cache_info(pool, "local", fp).await
            {
                return format!("lyrics_override:track:{}", track.track_id);
            }
            return format!("lyrics_override:path:{}", normalize_path(fp));
        }
        "lyrics_override:unknown".to_string()
    }

    async fn resolve_target(
        target: &LyricsTarget,
        pool: Option<&core_db::SqlitePool>,
    ) -> (Option<PathBuf>, Option<String>) {
        if let Some(ref fp) = target.file_path {
            let p = PathBuf::from(fp);
            let tid = target.track_id.clone();
            return (Some(p), tid);
        }

        if let (Some(tid), Some(p)) = (&target.track_id, pool) {
            if let Ok(Some(ts)) = core_db::LibraryRepository::find_track_source_by_id(p, tid).await
            {
                return (Some(PathBuf::from(ts.external_track_id)), Some(tid.clone()));
            }
        }

        (None, target.track_id.clone())
    }
}

fn normalize_path(path: &str) -> String {
    path.trim().replace('\\', "/").to_lowercase()
}

fn clean_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
