use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::{Arc, OnceLock};

use core_providers::{SponsorBlockCategory, SponsorBlockClient};
use serde::Deserialize;

use crate::engine::get_engine;
use crate::error::{catch_unwind_ffi, string_to_c_char};

static SPONSORBLOCK_CLIENT: OnceLock<Arc<SponsorBlockClient>> = OnceLock::new();

fn get_client() -> Arc<SponsorBlockClient> {
    Arc::clone(SPONSORBLOCK_CLIENT.get_or_init(|| Arc::new(SponsorBlockClient::live())))
}

#[derive(Deserialize)]
struct SponsorBlockSegmentsRequest {
    video_id: String,
    #[serde(default)]
    categories: Option<Vec<String>>,
    #[serde(default)]
    duration_secs: Option<f64>,
}

/// Fetches SponsorBlock skip segments via privacy-prefix SHA-256 lookup.
/// Returns a JSON array of `SkipSegment` objects (or `[]` on error/miss).
/// Caller must free the returned pointer with `lumina_string_free`.
#[unsafe(no_mangle)]
pub extern "C" fn lumina_ytm_sponsorblock_segments(req_json: *const c_char) -> *mut c_char {
    catch_unwind_ffi(
        std::ptr::null_mut(),
        "lumina_ytm_sponsorblock_segments",
        || {
            if req_json.is_null() {
                anyhow::bail!("req_json is null");
            }
            let raw = unsafe { CStr::from_ptr(req_json) }.to_str()?;
            let req: SponsorBlockSegmentsRequest = serde_json::from_str(raw)?;

            let categories = match req.categories {
                None => SponsorBlockCategory::default_categories(),
                Some(list) => list
                    .iter()
                    .filter_map(|s| SponsorBlockCategory::from_str_lossy(s))
                    .collect(),
            };
            if categories.is_empty() {
                return Ok(string_to_c_char("[]"));
            }

            let engine = get_engine();
            let client = get_client();
            let segments = engine.runtime.block_on(client.fetch_skip_segments(
                &req.video_id,
                &categories,
                req.duration_secs,
            ));
            let json_str = serde_json::to_string(&segments)?;
            Ok(string_to_c_char(&json_str))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn sponsorblock_ffi_null_and_empty_categories_safe() {
        assert!(lumina_ytm_sponsorblock_segments(std::ptr::null()).is_null());

        let req = CString::new(r#"{"video_id":"dQw4w9WgXcQ","categories":[]}"#).unwrap();
        let ptr = lumina_ytm_sponsorblock_segments(req.as_ptr());
        assert!(!ptr.is_null());
        let out = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_string();
        unsafe { crate::lumina_string_free(ptr) };
        assert_eq!(out, "[]");
    }
}
