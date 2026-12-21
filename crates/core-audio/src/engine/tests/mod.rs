use super::{AudioPlayer, PlaybackLifecycleState};
use crate::error::DecoderError;
use crate::pipeline::decode_worker::is_fatal_seek_io_error;
use crate::stream::StreamSource;
use core_types::DeckState;
use std::io::{Error, ErrorKind, Write};
use std::time::{Duration, Instant};

mod dsp_and_underrun_tests;
mod dual_deck_tests;

pub(super) fn write_test_wav_16bit(
    path: &std::path::Path,
    sample_rate: u32,
    duration_ms: u64,
    freq_hz: f64,
) {
    let channels: u16 = 2;
    let total_frames = ((sample_rate as u64 * duration_ms) / 1000) as u32;
    let data_bytes = total_frames * (channels as u32) * 2;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    let byte_rate = sample_rate * (channels as u32) * 2;
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    let block_align = channels * 2;
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for f in 0..total_frames {
        let t = (f as f64) / (sample_rate as f64);
        let s = ((2.0 * std::f64::consts::PI * freq_hz * t).sin() * 12000.0) as i16;
        let b = s.to_le_bytes();
        buf.extend_from_slice(&b);
        buf.extend_from_slice(&b);
    }
    let mut file = std::fs::File::create(path).expect("create test wav");
    file.write_all(&buf).expect("write test wav");
}

pub(super) fn make_synth_stream(
    track_id: &str,
    title: &str,
    duration_ms: u64,
    rate: u32,
    ch: u16,
) -> StreamSource {
    let mut s = StreamSource::synth(track_id, title, duration_ms);
    if let crate::stream::StreamOrigin::Synth {
        ref mut sample_rate_hz,
        ref mut channels,
        ..
    } = s.origin
    {
        *sample_rate_hz = rate;
        *channels = ch;
    }
    s
}

pub(super) fn wait_for_standby_ready(player: &AudioPlayer, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let sb = player.standby_deck();
        if player.deck_state(sb) == DeckState::StandbyReady {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    player.deck_state(player.standby_deck()) == DeckState::StandbyReady
}

#[test]
fn non_seekable_unsupported_seek_errors_are_not_fatal() {
    let unsupported = DecoderError::Io(Error::new(
        ErrorKind::Unsupported,
        "Backward seek past retained buffer on non-range HTTP stream",
    ));
    assert!(!is_fatal_seek_io_error(&unsupported));

    let wrapped_unsupported = DecoderError::SeekError(
        "Backward seek past retained buffer on non-range HTTP stream (unsupported)".to_string(),
    );
    assert!(!is_fatal_seek_io_error(&wrapped_unsupported));

    let wrapped_end_unsupported = DecoderError::SeekError(
        "SeekFrom::End unsupported on unseekable HTTP stream without Content-Length".to_string(),
    );
    assert!(!is_fatal_seek_io_error(&wrapped_end_unsupported));

    let http_403_io = DecoderError::Io(Error::new(
        ErrorKind::PermissionDenied,
        "HTTP 403 fetching https://example.com/track",
    ));
    assert!(is_fatal_seek_io_error(&http_403_io));

    let http_403_seek = DecoderError::SeekError(
        "HTTP 403 fetching https://example.com/track (I/O error)".to_string(),
    );
    assert!(is_fatal_seek_io_error(&http_403_seek));
}
