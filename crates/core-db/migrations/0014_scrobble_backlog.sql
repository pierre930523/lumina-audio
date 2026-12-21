-- Migration 0014: Bidirectional Scrobbling & Offline Backlog Queue.
-- Secrets (API keys, API secrets, session keys, user tokens) live exclusively in OS Keyring
-- via core-db::credential::KeyringStore and MUST NEVER be written to these tables.

CREATE TABLE IF NOT EXISTS scrobble_settings (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    threshold_percent INTEGER NOT NULL DEFAULT 50 CHECK (threshold_percent BETWEEN 50 AND 100),
    min_duration_secs INTEGER NOT NULL DEFAULT 30 CHECK (min_duration_secs >= 30),
    max_play_secs     INTEGER NOT NULL DEFAULT 240 CHECK (max_play_secs >= 30),
    updated_at        TEXT NOT NULL DEFAULT (datetime('now'))
);

INSERT OR IGNORE INTO scrobble_settings (id, threshold_percent, min_duration_secs, max_play_secs)
VALUES (1, 50, 30, 240);

CREATE TABLE IF NOT EXISTS scrobble_service_states (
    service          TEXT PRIMARY KEY CHECK (service IN ('lastfm', 'librefm', 'listenbrainz', 'maloja')),
    enabled          INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    base_url         TEXT,
    username         TEXT,
    last_scrobble_at INTEGER,
    last_error       TEXT,
    updated_at       TEXT NOT NULL DEFAULT (datetime('now'))
);

INSERT OR IGNORE INTO scrobble_service_states (service, enabled) VALUES ('lastfm', 0);
INSERT OR IGNORE INTO scrobble_service_states (service, enabled) VALUES ('librefm', 0);
INSERT OR IGNORE INTO scrobble_service_states (service, enabled) VALUES ('listenbrainz', 0);
INSERT OR IGNORE INTO scrobble_service_states (service, enabled) VALUES ('maloja', 0);

CREATE TABLE IF NOT EXISTS scrobble_backlog (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    service         TEXT NOT NULL CHECK (service IN ('lastfm', 'librefm', 'listenbrainz', 'maloja')),
    artist          TEXT NOT NULL CHECK (length(trim(artist)) > 0),
    track           TEXT NOT NULL CHECK (length(trim(track)) > 0),
    album           TEXT,
    album_artist    TEXT,
    duration_secs   INTEGER NOT NULL CHECK (duration_secs >= 30),
    track_number    INTEGER,
    timestamp       INTEGER NOT NULL CHECK (timestamp >= 0),
    mbid            TEXT,
    isrc            TEXT,
    source_track_id TEXT,
    attempt_count   INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_retry_at   INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    created_at      INTEGER NOT NULL DEFAULT (strftime('%s', 'now')),
    UNIQUE (service, artist, track, timestamp)
);

CREATE INDEX IF NOT EXISTS idx_scrobble_backlog_service_retry
    ON scrobble_backlog (service, next_retry_at, timestamp, id);
