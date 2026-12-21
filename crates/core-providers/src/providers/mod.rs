//! Isolated concrete `MediaProvider` implementations and adapters.

pub mod apple_music;
pub mod deezer;
pub mod qobuz;
pub mod tidal;
pub mod ytmusic;

pub use apple_music::{
    AppleMusicConfig, AppleMusicCredentialRefresher, AppleMusicCredentials, AppleMusicProvider,
    DEFAULT_APPLE_MUSIC_BASE_URL, DEFAULT_APPLE_MUSIC_STOREFRONT,
};
pub use deezer::DeezerMediaProvider;
pub use qobuz::QobuzMediaProvider;
pub use tidal::TidalMediaProvider;
pub use ytmusic::{
    DEFAULT_INNERTUBE_BASE_URL, DEFAULT_SPONSORBLOCK_BASE_URL, DEFAULT_SPONSORBLOCK_TIMEOUT,
    GuardedProcessRunner, InnerTubeClient, RawSponsorSegment, ResolvedJsRuntime,
    ResolvedYtDlpRuntime, SkipSegment, SponsorBlockCategory, SponsorBlockClient,
    YtDlpCommandRunner, YtMusicAuthUpdate, YtMusicConfig, YtMusicCookieAuth,
    YtMusicCredentialRefresher, YtMusicProvider, compute_sapisid_hash,
    extract_sapisid_from_cookie_header, load_cookie_auth, parse_netscape_cookies_content,
    resolve_js_runtime, resolve_yt_dlp_runtime, sha256_prefix_4,
};
