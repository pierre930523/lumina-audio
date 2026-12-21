pub mod audioscrobbler;
pub mod configure;
pub mod credentials;
pub mod listenbrainz;
pub mod maloja;
pub mod rules;
pub mod service;

pub use audioscrobbler::{AudioScrobblerClient, classify_audioscrobbler_error, sign_params};
pub use credentials::{SCROBBLE_CREDENTIAL_SERVICE, ScrobbleCredentialVault, ScrobbleCredentials};
pub use listenbrainz::ListenBrainzClient;
pub use maloja::MalojaClient;
pub use rules::{
    DEFAULT_MAX_PLAY_SECS, DEFAULT_THRESHOLD_PERCENT, MAX_THRESHOLD_PERCENT,
    MIN_SCROBBLE_DURATION_SECS, MIN_THRESHOLD_PERCENT, ScrobbleDispatchError, ScrobbleItemOutcome,
    clamp_threshold_percent, compute_backoff_secs, is_track_eligible, required_play_secs,
    should_scrobble,
};
pub use service::ScrobbleManager;
