pub mod jellyfin;
pub mod opensubsonic;
pub mod server_types;
pub mod smb;
pub mod uri;
pub mod webdav;

pub use jellyfin::{
    JELLYFIN_CREDENTIAL_KEY, JELLYFIN_CREDENTIAL_SERVICE, JellyfinConfig, JellyfinProvider,
};
pub use opensubsonic::{
    OPENSUBSONIC_CREDENTIAL_KEY, OPENSUBSONIC_CREDENTIAL_SERVICE, OpenSubsonicConfig,
    OpenSubsonicProvider,
};

pub use server_types::{
    RemoteArtistSummary, RemotePlaylistSummary, RemoteSearchResults, RemoteServerTestResult,
    format_lrc_timestamp_ms, infer_audio_format_and_hint, normalize_server_base_url,
};

pub use smb::{
    FilesystemSmbTransport, MockSmbTransport, SMB_CREDENTIAL_SERVICE, SmbConfig, SmbEntry,
    SmbProvider, SmbTransport, UncSmbTransport,
};
pub use uri::{RemoteShareUri, make_basic_auth, parse_remote_share_uri, percent_decode};
pub use webdav::{WEBDAV_CREDENTIAL_SERVICE, WebDavConfig, WebDavProvider};
