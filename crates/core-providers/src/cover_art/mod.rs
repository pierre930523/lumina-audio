mod cache;
mod providers;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::http::{HttpTransport, ReqwestHttpTransport};

pub use cache::{PublicCoverArtResult, PublicCoverArtSource, normalize_cover_cache_key};
pub use providers::upgrade_itunes_artwork_url;

use cache::{CoverArtLruCache, clean_metadata_field};
use providers::{query_deezer, query_itunes, query_musicbrainz_caa};

pub const DEFAULT_DEEZER_SEARCH_BASE_URL: &str = "https://api.deezer.com";
pub const DEFAULT_ITUNES_SEARCH_BASE_URL: &str = "https://itunes.apple.com";
pub const DEFAULT_MUSICBRAINZ_COVER_BASE_URL: &str = "https://musicbrainz.org/ws/2";
pub const DEFAULT_COVER_ART_ARCHIVE_BASE_URL: &str = "https://coverartarchive.org";
pub const DEFAULT_COVER_ART_USER_AGENT: &str = concat!(
    "LuminaAudio/",
    env!("CARGO_PKG_VERSION"),
    " (https://lumina.audio)"
);
pub const MIN_MUSICBRAINZ_SCORE: u8 = 90;
pub const DEFAULT_COVER_ART_CACHE_CAPACITY: usize = 256;
pub const DEFAULT_COVER_ART_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct PublicCoverArtConfig {
    pub deezer_base_url: String,
    pub itunes_base_url: String,
    pub musicbrainz_base_url: String,
    pub caa_base_url: String,
    pub user_agent: String,
    pub timeout: Duration,
    pub cache_capacity: usize,
}

impl Default for PublicCoverArtConfig {
    fn default() -> Self {
        Self {
            deezer_base_url: DEFAULT_DEEZER_SEARCH_BASE_URL.to_string(),
            itunes_base_url: DEFAULT_ITUNES_SEARCH_BASE_URL.to_string(),
            musicbrainz_base_url: DEFAULT_MUSICBRAINZ_COVER_BASE_URL.to_string(),
            caa_base_url: DEFAULT_COVER_ART_ARCHIVE_BASE_URL.to_string(),
            user_agent: DEFAULT_COVER_ART_USER_AGENT.to_string(),
            timeout: DEFAULT_COVER_ART_TIMEOUT,
            cache_capacity: DEFAULT_COVER_ART_CACHE_CAPACITY,
        }
    }
}

pub struct PublicCoverArtLookup {
    transport: Arc<dyn HttpTransport>,
    config: PublicCoverArtConfig,
    cache: Mutex<CoverArtLruCache>,
}

impl PublicCoverArtLookup {
    pub fn live() -> Self {
        Self::with_transport(
            Arc::new(ReqwestHttpTransport::new()),
            PublicCoverArtConfig::default(),
        )
    }

    pub fn with_transport(transport: Arc<dyn HttpTransport>, config: PublicCoverArtConfig) -> Self {
        let user_agent = if config.user_agent.trim().is_empty() {
            DEFAULT_COVER_ART_USER_AGENT.to_string()
        } else {
            config.user_agent.trim().to_string()
        };
        let timeout = if config.timeout.is_zero() {
            DEFAULT_COVER_ART_TIMEOUT
        } else {
            config.timeout
        };
        let cap = config.cache_capacity;
        Self {
            transport,
            config: PublicCoverArtConfig {
                user_agent,
                timeout,
                ..config
            },
            cache: Mutex::new(CoverArtLruCache::new(cap)),
        }
    }

    pub fn cache_len(&self) -> usize {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn clear_cache(&self) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn get_cached(
        &self,
        artist: &str,
        album: &str,
        title: Option<&str>,
    ) -> Option<Option<PublicCoverArtResult>> {
        let key = normalize_cover_cache_key(artist, album, title)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
    }

    /// Queries Deezer -> iTunes -> MusicBrainz + CAA in order, caching resolved results in LRU.
    pub async fn lookup_cover_url(
        &self,
        artist: &str,
        album: &str,
        title: Option<&str>,
    ) -> Option<PublicCoverArtResult> {
        let clean_artist = clean_metadata_field(artist);
        let clean_album = clean_metadata_field(album);
        let clean_title = title.map(clean_metadata_field).unwrap_or_default();
        if clean_album.is_empty() && clean_title.is_empty() {
            return None;
        }

        let cache_key = normalize_cover_cache_key(&clean_artist, &clean_album, Some(&clean_title));
        if let Some(ref k) = cache_key
            && let Some(hit) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(k)
        {
            return hit;
        }

        let mut had_transient_error = false;
        let mut found = match query_deezer(
            self.transport.as_ref(),
            &self.config.deezer_base_url,
            &self.config.user_agent,
            self.config.timeout,
            &clean_artist,
            &clean_album,
            &clean_title,
        )
        .await
        {
            Ok(Some(url)) => Some(PublicCoverArtResult {
                url,
                source: PublicCoverArtSource::Deezer,
            }),
            Ok(None) => None,
            Err(()) => {
                had_transient_error = true;
                None
            }
        };

        if found.is_none() {
            match query_itunes(
                self.transport.as_ref(),
                &self.config.itunes_base_url,
                &self.config.user_agent,
                self.config.timeout,
                &clean_artist,
                &clean_album,
                &clean_title,
            )
            .await
            {
                Ok(Some(url)) => {
                    found = Some(PublicCoverArtResult {
                        url,
                        source: PublicCoverArtSource::Itunes,
                    });
                }
                Ok(None) => {}
                Err(()) => {
                    had_transient_error = true;
                }
            }
        }

        if found.is_none() && !clean_album.is_empty() {
            match query_musicbrainz_caa(
                self.transport.as_ref(),
                &self.config.musicbrainz_base_url,
                &self.config.caa_base_url,
                &self.config.user_agent,
                self.config.timeout,
                MIN_MUSICBRAINZ_SCORE,
                &clean_artist,
                &clean_album,
            )
            .await
            {
                Ok(Some(url)) => {
                    found = Some(PublicCoverArtResult {
                        url,
                        source: PublicCoverArtSource::MusicBrainzCaa,
                    });
                }
                Ok(None) => {}
                Err(()) => {
                    had_transient_error = true;
                }
            }
        }

        if (found.is_some() || !had_transient_error)
            && let Some(k) = cache_key
        {
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(k, found.clone());
        }

        found
    }
}
