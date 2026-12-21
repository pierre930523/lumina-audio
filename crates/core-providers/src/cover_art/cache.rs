use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicCoverArtSource {
    Deezer,
    Itunes,
    MusicBrainzCaa,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicCoverArtResult {
    pub url: String,
    pub source: PublicCoverArtSource,
}

struct LruSlot {
    value: Option<PublicCoverArtResult>,
    last_access: u64,
}

pub(crate) struct CoverArtLruCache {
    entries: HashMap<(String, String), LruSlot>,
    access_seq: u64,
    capacity: usize,
}

impl CoverArtLruCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            access_seq: 0,
            capacity,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    pub(crate) fn get(&mut self, key: &(String, String)) -> Option<Option<PublicCoverArtResult>> {
        if !self.entries.contains_key(key) {
            return None;
        }
        let seq = self.next_seq();
        let slot = self.entries.get_mut(key)?;
        slot.last_access = seq;
        Some(slot.value.clone())
    }

    pub(crate) fn put(&mut self, key: (String, String), value: Option<PublicCoverArtResult>) {
        if self.capacity == 0 {
            return;
        }
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.capacity {
                let oldest_key = self
                    .entries
                    .iter()
                    .min_by_key(|(_, slot)| slot.last_access)
                    .map(|(k, _)| k.clone());
                match oldest_key {
                    Some(k) => {
                        self.entries.remove(&k);
                    }
                    None => break,
                }
            }
        }
        let seq = self.next_seq();
        self.entries.insert(
            key,
            LruSlot {
                value,
                last_access: seq,
            },
        );
    }
}

/// Normalizes `(artist, album)` (falling back to `title` if `album` is empty)
/// into a canonical cache key, treating unknown-metadata placeholders as empty.
pub fn normalize_cover_cache_key(
    artist: &str,
    album: &str,
    title: Option<&str>,
) -> Option<(String, String)> {
    let artist_norm = clean_metadata_field(artist).to_lowercase();
    let album_norm = clean_metadata_field(album).to_lowercase();
    if !album_norm.is_empty() {
        return Some((artist_norm, album_norm));
    }
    let title_norm = title
        .map(clean_metadata_field)
        .unwrap_or_default()
        .to_lowercase();
    if artist_norm.is_empty() && title_norm.is_empty() {
        None
    } else {
        Some((artist_norm, title_norm))
    }
}

pub(crate) fn clean_metadata_field(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.to_lowercase().as_str() {
        "" | "unknown" | "unknown artist" | "unknown album" | "未知藝術家" | "未知專輯"
        | "未知曲目" => String::new(),
        _ => collapsed,
    }
}
