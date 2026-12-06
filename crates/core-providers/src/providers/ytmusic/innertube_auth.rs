use std::collections::BTreeMap;
use std::path::Path;

use tracing::warn;

/// Parsed YouTube Music cookie credentials used to sign `SAPISIDHASH` headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtMusicCookieAuth {
    pub cookie_header: String,
    pub sapisid: String,
}

impl YtMusicCookieAuth {
    /// Computes the `Authorization: SAPISIDHASH <ts>_<sha1>` header for the given origin.
    pub fn authorization_header(&self, timestamp_secs: u64, origin: &str) -> String {
        compute_sapisid_hash(&self.sapisid, timestamp_secs, origin)
    }
}

/// Computes `SAPISIDHASH <timestamp_secs>_<sha1_hex>` per Google InnerTube auth spec.
pub fn compute_sapisid_hash(sapisid: &str, timestamp_secs: u64, origin: &str) -> String {
    let payload = format!("{timestamp_secs} {sapisid} {origin}");
    let digest = sha1_hex(payload.as_bytes());
    format!("SAPISIDHASH {timestamp_secs}_{digest}")
}

/// Extracts `SAPISID`, `__Secure-3PAPISID`, or `__Secure-1PAPISID` from a `Cookie` header string.
pub fn extract_sapisid_from_cookie_header(cookie_header: &str) -> Option<String> {
    let mut cookies = BTreeMap::new();
    for raw_part in cookie_header.split(';') {
        let Some((raw_name, raw_val)) = raw_part.split_once('=') else {
            continue;
        };
        let name = raw_name.trim();
        let val = trim_cookie_quotes(raw_val.trim());
        if !name.is_empty() && !val.is_empty() {
            cookies.insert(name.to_string(), val.to_string());
        }
    }
    pick_sapisid(&cookies)
}

/// Parses a Netscape HTTP Cookie File (`cookies.txt`) for YouTube Music cookies and SAPISID.
pub fn parse_netscape_cookies_content(
    content: &str,
    now_epoch_secs: u64,
) -> Option<YtMusicCookieAuth> {
    // Store `(is_music_subdomain, value)` so `music.youtube.com` wins over `.youtube.com`.
    let mut selected: BTreeMap<String, (bool, String)> = BTreeMap::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Netscape `#HttpOnly_` prefix carries real cookie lines and must be stripped before `#` comment check.
        let line = trimmed.strip_prefix("#HttpOnly_").unwrap_or(trimmed);
        if line.starts_with('#') {
            continue;
        }

        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 7 {
            continue;
        }

        let domain = fields[0].trim().to_ascii_lowercase();
        if !is_ytmusic_cookie_domain(&domain) {
            continue;
        }

        let expires = fields[4].trim().parse::<u64>().unwrap_or(0);
        if expires > 0 && expires < now_epoch_secs {
            continue;
        }

        let name = fields[5].trim();
        let value = trim_cookie_quotes(fields[6].trim());
        if name.is_empty() || value.is_empty() {
            continue;
        }

        let is_music_host = domain.trim_start_matches('.') == "music.youtube.com";
        match selected.get(name) {
            Some((existing_music_host, _)) if *existing_music_host && !is_music_host => {}
            _ => {
                selected.insert(name.to_string(), (is_music_host, value.to_string()));
            }
        }
    }

    if selected.is_empty() {
        return None;
    }

    let flat: BTreeMap<String, String> = selected
        .iter()
        .map(|(k, (_, v))| (k.clone(), v.clone()))
        .collect();
    let sapisid = pick_sapisid(&flat)?;
    let cookie_header = flat
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");

    Some(YtMusicCookieAuth {
        cookie_header,
        sapisid,
    })
}

/// Loads YouTube Music cookie auth from `cookies_file` or an inline `Cookie` header string.
pub fn load_cookie_auth(
    cookies_file: Option<&Path>,
    cookies_header: Option<&str>,
    now_epoch_secs: u64,
) -> Option<YtMusicCookieAuth> {
    if let Some(path) = cookies_file {
        match std::fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                if let Some(auth) = parse_netscape_cookies_content(&text, now_epoch_secs) {
                    return Some(auth);
                }
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read YouTube Music cookies_file; falling back to inline header/guest mode"
                );
            }
        }
    }

    let raw_header = cookies_header?.trim();
    if raw_header.is_empty() {
        return None;
    }
    let sapisid = extract_sapisid_from_cookie_header(raw_header)?;
    Some(YtMusicCookieAuth {
        cookie_header: raw_header.to_string(),
        sapisid,
    })
}

fn is_ytmusic_cookie_domain(domain: &str) -> bool {
    let host = domain.trim_start_matches('.');
    host == "youtube.com" || host == "music.youtube.com" || host.ends_with(".youtube.com")
}

fn trim_cookie_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(s)
}

fn pick_sapisid(cookies: &BTreeMap<String, String>) -> Option<String> {
    cookies
        .get("SAPISID")
        .or_else(|| cookies.get("__Secure-3PAPISID"))
        .or_else(|| cookies.get("__Secure-1PAPISID"))
        .cloned()
}

/// Pure-Rust FIPS 180-4 SHA-1 digest formatted as 40 lowercase hex characters.
pub(crate) fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_hex_matches_fips_180_4_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }
}
