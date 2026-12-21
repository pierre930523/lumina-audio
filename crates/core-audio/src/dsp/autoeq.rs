use std::borrow::Cow;
use std::fmt::Write as _;

use core_types::{PeqBandConfig, PeqFilterKind};
use serde::{Deserialize, Serialize};

use super::biquad::FilterType;
use super::peq::{ParametricBand, ParametricEq};
use crate::error::{CoreAudioError, DspError};

/// Maximum AutoEQ / Equalizer APO text size accepted (1 MiB).
pub const MAX_AUTOEQ_TEXT_BYTES: usize = 1024 * 1024;

const APO_COMMANDS: &[&str] = &[
    "Channel",
    "Device",
    "Stage",
    "Include",
    "Copy",
    "Delay",
    "Convolution",
    "GraphicEQ",
    "If",
    "ElseIf",
    "Else",
    "EndIf",
    "Eval",
    "VSTPlugin",
    "LoudnessCorrection",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoEqProfile {
    pub preamp_db: f64,
    pub bands: Vec<ParametricBand>,
}

/// A line skipped during tolerant Equalizer APO parsing, with its 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoEqSkippedLine {
    pub line_number: usize,
    pub reason: String,
}

/// Result of tolerant Equalizer APO parsing containing the usable curve and any skipped lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoEqParseReport {
    pub profile: AutoEqProfile,
    pub skipped: Vec<AutoEqSkippedLine>,
}

fn strip_unit_suffix<'a>(token: &'a str, unit_lower: &str) -> &'a str {
    let trimmed = token.trim();
    if trimmed.len() > unit_lower.len()
        && trimmed[trimmed.len() - unit_lower.len()..].eq_ignore_ascii_case(unit_lower)
    {
        &trimmed[..trimmed.len() - unit_lower.len()]
    } else {
        trimmed
    }
}

fn normalize_nbsp(line: &str) -> Cow<'_, str> {
    if !line.contains('\u{00A0}') {
        return Cow::Borrowed(line);
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == '\u{00A0}' {
            let prev_digit = idx > 0 && chars[idx - 1].is_ascii_digit();
            let next_digit = idx + 1 < chars.len() && chars[idx + 1].is_ascii_digit();
            if !(prev_digit && next_digit) {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

fn parse_apo_number(raw: &str, unit_lower: Option<&str>) -> Result<f64, String> {
    let stripped = match unit_lower {
        Some(unit) => strip_unit_suffix(raw, unit),
        None => raw.trim(),
    };
    if stripped.contains('`') {
        return Err("expression in backticks is not supported".to_string());
    }
    stripped
        .parse::<f64>()
        .map_err(|_| format!("invalid number '{stripped}'"))
}

fn bandwidth_oct_to_q(bw_oct: f64) -> Result<f64, DspError> {
    if !bw_oct.is_finite() || bw_oct <= 0.0 || bw_oct > 20.0 {
        return Err(DspError::InvalidFilterParameters(format!(
            "Bandwidth (Oct) out of bounds: {bw_oct}"
        )));
    }
    let pow_bw = 2.0_f64.powf(bw_oct);
    let denom = pow_bw - 1.0;
    if denom <= 0.0 || !denom.is_finite() {
        return Err(DspError::InvalidFilterParameters(format!(
            "Bandwidth (Oct) out of bounds: {bw_oct}"
        )));
    }
    Ok(2.0_f64.powf(bw_oct / 2.0) / denom)
}

fn parse_preamp_line(line: &str) -> Result<f64, DspError> {
    let normalized = normalize_nbsp(line);
    let rest = normalized["preamp:".len()..].trim();
    if rest.starts_with('`') {
        return Err(DspError::InvalidAutoEqSyntax(format!(
            "Preamp expression in backticks is not supported: {line}"
        )));
    }
    let val_str = rest
        .split_whitespace()
        .next()
        .ok_or_else(|| DspError::InvalidAutoEqSyntax(format!("Missing Preamp value: {line}")))?;
    let val = parse_apo_number(val_str, Some("db"))
        .map_err(|_| DspError::InvalidAutoEqSyntax(format!("Invalid Preamp value: {line}")))?;
    if !val.is_finite() || val.abs() > 60.0 {
        return Err(DspError::InvalidFilterParameters(format!(
            "Preamp out of bounds (+/-60dB): {val}"
        )));
    }
    Ok(val)
}

fn parse_filter_line(line: &str) -> Result<Option<ParametricBand>, DspError> {
    let normalized = normalize_nbsp(line);
    let line = normalized.as_ref();
    let colon_idx = line.find(':').ok_or_else(|| {
        DspError::InvalidAutoEqSyntax(format!("Missing colon in filter line: {line}"))
    })?;
    let tokens: Vec<&str> = line[colon_idx + 1..].split_whitespace().collect();
    if tokens.is_empty() {
        return Ok(None);
    }

    let mut enabled = true;
    let mut filter_type = FilterType::Peaking;
    let mut freq_hz: Option<f64> = None;
    let mut gain_db: f64 = 0.0;
    let mut q_factor: f64 = std::f64::consts::FRAC_1_SQRT_2;

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].to_ascii_uppercase();
        match tok.as_str() {
            "ON" => {
                enabled = true;
                i += 1;
            }
            "OFF" => {
                enabled = false;
                i += 1;
            }
            "PK" | "PEQ" => {
                filter_type = FilterType::Peaking;
                i += 1;
            }
            "LSC" | "LS" | "LSQ" => {
                filter_type = FilterType::LowShelf;
                i += 1;
            }
            "HSC" | "HS" | "HSQ" => {
                filter_type = FilterType::HighShelf;
                i += 1;
            }
            "LP" | "LPF" | "LPQ" => {
                filter_type = FilterType::LowPass;
                i += 1;
            }
            "HP" | "HPF" | "HPQ" => {
                filter_type = FilterType::HighPass;
                i += 1;
            }
            "NO" | "NOTCH" | "AP" | "BP" | "MODAL" => {
                return Err(DspError::InvalidAutoEqSyntax(format!(
                    "Unsupported APO filter type '{tok}' in line: {line}"
                )));
            }
            "FC" => {
                if i + 1 >= tokens.len() {
                    return Err(DspError::InvalidAutoEqSyntax(format!(
                        "Missing Fc value in line: {line}"
                    )));
                }
                let parsed_freq = parse_apo_number(tokens[i + 1], Some("hz")).map_err(|_| {
                    DspError::InvalidAutoEqSyntax(format!("Invalid Fc: {}", tokens[i + 1]))
                })?;
                freq_hz = Some(parsed_freq);
                i += 2;
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("HZ") {
                    i += 1;
                }
            }
            "GAIN" => {
                if i + 1 >= tokens.len() {
                    return Err(DspError::InvalidAutoEqSyntax(format!(
                        "Missing Gain value in line: {line}"
                    )));
                }
                gain_db = parse_apo_number(tokens[i + 1], Some("db")).map_err(|_| {
                    DspError::InvalidAutoEqSyntax(format!("Invalid Gain: {}", tokens[i + 1]))
                })?;
                i += 2;
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("DB") {
                    i += 1;
                }
            }
            "Q" => {
                if i + 1 >= tokens.len() {
                    return Err(DspError::InvalidAutoEqSyntax(format!(
                        "Missing Q value in line: {line}"
                    )));
                }
                q_factor = parse_apo_number(tokens[i + 1], None).map_err(|_| {
                    DspError::InvalidAutoEqSyntax(format!("Invalid Q: {}", tokens[i + 1]))
                })?;
                i += 2;
            }
            "BW" => {
                if i + 1 < tokens.len() && tokens[i + 1].eq_ignore_ascii_case("OCT") {
                    i += 1;
                }
                if i + 1 >= tokens.len() {
                    return Err(DspError::InvalidAutoEqSyntax(format!(
                        "Missing BW value in line: {line}"
                    )));
                }
                let bw = parse_apo_number(tokens[i + 1], Some("oct")).map_err(|_| {
                    DspError::InvalidAutoEqSyntax(format!("Invalid BW: {}", tokens[i + 1]))
                })?;
                q_factor = bandwidth_oct_to_q(bw)?;
                i += 2;
                if i < tokens.len() && tokens[i].eq_ignore_ascii_case("OCT") {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }

    let freq_hz = freq_hz.ok_or_else(|| {
        DspError::InvalidAutoEqSyntax(format!("Missing Fc frequency in filter line: {line}"))
    })?;

    if !freq_hz.is_finite() || freq_hz <= 0.0 || freq_hz > 100_000.0 {
        return Err(DspError::InvalidFilterParameters(format!(
            "Frequency out of bounds: {freq_hz}"
        )));
    }
    if !q_factor.is_finite() || q_factor <= 0.0 || q_factor > 100.0 {
        return Err(DspError::InvalidFilterParameters(format!(
            "Q factor out of bounds: {q_factor}"
        )));
    }
    if !gain_db.is_finite() || gain_db.abs() > 60.0 {
        return Err(DspError::InvalidFilterParameters(format!(
            "Gain out of bounds (+/-60dB): {gain_db}"
        )));
    }

    Ok(Some(ParametricBand {
        filter_type,
        frequency_hz: freq_hz,
        gain_db,
        q_factor,
        enabled,
    }))
}

fn validate_text_envelope(text: &str) -> Result<(), DspError> {
    if text.len() > MAX_AUTOEQ_TEXT_BYTES {
        return Err(DspError::InvalidAutoEqSyntax(format!(
            "AutoEQ text exceeds {MAX_AUTOEQ_TEXT_BYTES} byte limit"
        )));
    }
    if text.trim().is_empty() {
        return Err(DspError::InvalidAutoEqSyntax(
            "AutoEQ text is empty".to_string(),
        ));
    }
    Ok(())
}

fn unsupported_apo_command(line: &str) -> Option<&'static str> {
    let head = line.split([':', ' ', '\t']).next().unwrap_or("");
    APO_COMMANDS
        .iter()
        .copied()
        .find(|cmd| cmd.eq_ignore_ascii_case(head))
}

pub struct AutoEqParser;

impl AutoEqParser {
    /// Parses an AutoEQ or Equalizer APO parametric export configuration strictly.
    pub fn parse(text: &str) -> Result<AutoEqProfile, DspError> {
        validate_text_envelope(text)?;

        let mut preamp_db = 0.0;
        let mut bands = Vec::new();

        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("preamp:") {
                preamp_db = parse_preamp_line(line)?;
            } else if lower.starts_with("filter")
                && let Some(band) = parse_filter_line(line)?
            {
                bands.push(band);
            }
        }

        if bands.is_empty() {
            return Err(DspError::InvalidAutoEqSyntax(
                "No valid Filter lines found in AutoEQ input".to_string(),
            ));
        }

        Ok(AutoEqProfile { preamp_db, bands })
    }

    /// Parses an Equalizer APO file tolerantly, collecting unsupported directives or
    /// malformed individual lines into [`AutoEqParseReport::skipped`] instead of aborting.
    pub fn parse_tolerant(text: &str) -> Result<AutoEqParseReport, DspError> {
        validate_text_envelope(text)?;

        let mut preamp_db = 0.0;
        let mut bands = Vec::new();
        let mut skipped = Vec::new();

        for (idx, raw_line) in text.lines().enumerate() {
            let line_number = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("preamp:") {
                match parse_preamp_line(line) {
                    Ok(val) => preamp_db = val,
                    Err(e) => skipped.push(AutoEqSkippedLine {
                        line_number,
                        reason: e.to_string(),
                    }),
                }
            } else if lower.starts_with("filter") {
                match parse_filter_line(line) {
                    Ok(Some(band)) => bands.push(band),
                    Ok(None) => skipped.push(AutoEqSkippedLine {
                        line_number,
                        reason: "empty filter specification".to_string(),
                    }),
                    Err(e) => skipped.push(AutoEqSkippedLine {
                        line_number,
                        reason: e.to_string(),
                    }),
                }
            } else if let Some(cmd) = unsupported_apo_command(line) {
                skipped.push(AutoEqSkippedLine {
                    line_number,
                    reason: format!("unsupported Equalizer APO command '{cmd}'"),
                });
            } else {
                skipped.push(AutoEqSkippedLine {
                    line_number,
                    reason: "unrecognized Equalizer APO directive".to_string(),
                });
            }
        }

        if bands.is_empty() {
            return Err(DspError::InvalidAutoEqSyntax(
                "No valid Filter lines found in AutoEQ input".to_string(),
            ));
        }

        Ok(AutoEqParseReport {
            profile: AutoEqProfile { preamp_db, bands },
            skipped,
        })
    }
}

impl AutoEqProfile {
    pub fn to_peq(&self, sample_rate_hz: f64, channels: usize) -> Result<ParametricEq, DspError> {
        ParametricEq::new(sample_rate_hz, channels, self.bands.clone())
    }

    pub fn to_band_configs(&self) -> Vec<PeqBandConfig> {
        self.bands
            .iter()
            .map(|b| PeqBandConfig {
                filter_type: match b.filter_type {
                    FilterType::Peaking => PeqFilterKind::Peaking,
                    FilterType::LowShelf => PeqFilterKind::LowShelf,
                    FilterType::HighShelf => PeqFilterKind::HighShelf,
                    FilterType::LowPass => PeqFilterKind::LowPass,
                    FilterType::HighPass => PeqFilterKind::HighPass,
                },
                frequency_hz: b.frequency_hz,
                gain_db: b.gain_db,
                q_factor: b.q_factor,
                enabled: b.enabled,
            })
            .collect()
    }

    /// Formats this profile as standard Equalizer APO configuration text.
    pub fn to_apo_text(&self) -> String {
        export_autoeq_txt(self.preamp_db, &self.to_band_configs())
    }
}

/// Formats a preamp gain and list of parametric bands as Equalizer APO text.
pub fn export_autoeq_txt(preamp_db: f64, bands: &[PeqBandConfig]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Preamp: {preamp_db:.2} dB");
    for (idx, band) in bands.iter().enumerate() {
        let state = if band.enabled { "ON" } else { "OFF" };
        let kind = match band.filter_type {
            PeqFilterKind::Peaking => "PK",
            PeqFilterKind::LowShelf => "LSC",
            PeqFilterKind::HighShelf => "HSC",
            PeqFilterKind::LowPass => "LP",
            PeqFilterKind::HighPass => "HP",
        };
        let _ = writeln!(
            out,
            "Filter {}: {state} {kind} Fc {:.2} Hz Gain {:.2} dB Q {:.4}",
            idx + 1,
            band.frequency_hz,
            band.gain_db,
            band.q_factor
        );
    }
    out
}

/// Parses an AutoEQ / Equalizer APO parametric EQ text into `core_types::PeqBandConfig` items.
pub fn parse_autoeq_txt(input: &str) -> Result<Vec<PeqBandConfig>, CoreAudioError> {
    let profile = AutoEqParser::parse(input)?;
    Ok(profile.to_band_configs())
}

/// Parses an AutoEQ / Equalizer APO text preserving both `Preamp` dB and `PeqBandConfig` list.
pub fn parse_autoeq_profile_dto(input: &str) -> Result<(f64, Vec<PeqBandConfig>), CoreAudioError> {
    let profile = AutoEqParser::parse(input)?;
    Ok((profile.preamp_db, profile.to_band_configs()))
}
