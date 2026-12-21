use std::io::SeekFrom;

use symphonia::core::io::MediaSource;

const MAX_MOOV_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOP_LEVEL_BOXES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RawMp4EditList {
    pub track_id: Option<u32>,
    pub movie_timescale: u32,
    pub media_timescale: u32,
    pub media_time: u64,
    pub segment_duration: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mp4FrameTrim {
    pub skip_frames: u64,
    pub play_frames: Option<u64>,
}

impl RawMp4EditList {
    pub(super) fn to_frame_trim(self, sample_rate: u32) -> Option<Mp4FrameTrim> {
        if sample_rate == 0 || self.media_timescale == 0 || self.movie_timescale == 0 {
            return None;
        }
        let skip_frames = ((self.media_time as u128 * sample_rate as u128
            + (self.media_timescale as u128 / 2))
            / self.media_timescale as u128) as u64;
        let play_frames = (self.segment_duration > 0).then(|| {
            ((self.segment_duration as u128 * sample_rate as u128
                + (self.movie_timescale as u128 / 2))
                / self.movie_timescale as u128) as u64
        });
        if skip_frames == 0 && play_frames.is_none() {
            return None;
        }
        Some(Mp4FrameTrim {
            skip_frames,
            play_frames,
        })
    }
}

pub(super) fn probe_mp4_edit_lists_from_source(
    source: &mut dyn MediaSource,
) -> Vec<RawMp4EditList> {
    if !source.is_seekable() {
        return Vec::new();
    }
    let lists = probe_mp4_inner(source);
    let _ = source.seek(SeekFrom::Start(0));
    lists
}

fn probe_mp4_inner(source: &mut dyn MediaSource) -> Vec<RawMp4EditList> {
    if source.seek(SeekFrom::Start(0)).is_err() {
        return Vec::new();
    }
    let mut sniff = [0u8; 12];
    if source.read_exact(&mut sniff).is_err() {
        return Vec::new();
    }
    if !matches!(&sniff[4..8], b"ftyp" | b"moov" | b"free" | b"wide") {
        return Vec::new();
    }
    if source.seek(SeekFrom::Start(0)).is_err() {
        return Vec::new();
    }

    for _ in 0..MAX_TOP_LEVEL_BOXES {
        let mut hdr = [0u8; 8];
        if source.read_exact(&mut hdr).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let (hdr_len, total_size) = if size32 == 1 {
            let mut large = [0u8; 8];
            if source.read_exact(&mut large).is_err() {
                break;
            }
            (16u64, u64::from_be_bytes(large))
        } else if size32 == 0 {
            if &fourcc == b"moov"
                && let Some(len) = source.byte_len()
                && let Ok(pos) = source.stream_position()
                && len >= pos
                && (len - pos) <= MAX_MOOV_BYTES as u64
            {
                (8u64, 8 + (len - pos))
            } else {
                break;
            }
        } else {
            (8u64, u64::from(size32))
        };

        if total_size < hdr_len {
            break;
        }
        let payload_len = total_size - hdr_len;
        if &fourcc == b"moov" {
            if payload_len > MAX_MOOV_BYTES as u64 {
                break;
            }
            let mut payload = vec![0u8; payload_len as usize];
            if source.read_exact(&mut payload).is_err() {
                break;
            }
            return parse_moov_edit_lists(&payload);
        }

        let Ok(skip) = i64::try_from(payload_len) else {
            break;
        };
        if source.seek(SeekFrom::Current(skip)).is_err() {
            break;
        }
    }

    Vec::new()
}

pub(super) fn parse_moov_edit_lists(moov_payload: &[u8]) -> Vec<RawMp4EditList> {
    let Some(mvhd) = find_child_box(moov_payload, *b"mvhd") else {
        return Vec::new();
    };
    let Some(movie_timescale) = parse_fullbox_u32(mvhd, 12, 20).filter(|&ts| ts > 0) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for trak in iter_child_boxes(moov_payload, *b"trak") {
        let Some(mdia) = find_child_box(trak, *b"mdia") else {
            continue;
        };
        if let Some(hdlr) = find_child_box(mdia, *b"hdlr")
            && (hdlr.len() < 12 || &hdlr[8..12] != b"soun")
        {
            continue;
        }
        let Some(mdhd) = find_child_box(mdia, *b"mdhd") else {
            continue;
        };
        let Some(media_timescale) = parse_fullbox_u32(mdhd, 12, 20).filter(|&ts| ts > 0) else {
            continue;
        };
        let Some(edts) = find_child_box(trak, *b"edts") else {
            continue;
        };
        let Some(elst) = find_child_box(edts, *b"elst") else {
            continue;
        };
        let Some((segment_duration, media_time)) = parse_elst_first_active_edit(elst) else {
            continue;
        };
        if media_time == 0 && segment_duration == 0 {
            continue;
        }
        let track_id =
            find_child_box(trak, *b"tkhd").and_then(|tkhd| parse_fullbox_u32(tkhd, 12, 20));
        out.push(RawMp4EditList {
            track_id,
            movie_timescale,
            media_timescale,
            media_time,
            segment_duration,
        });
    }
    out
}

fn find_child_box(data: &[u8], target: [u8; 4]) -> Option<&[u8]> {
    iter_child_boxes(data, target).next()
}

fn iter_child_boxes(data: &[u8], target: [u8; 4]) -> impl Iterator<Item = &[u8]> {
    let mut offset = 0usize;
    std::iter::from_fn(move || {
        while offset + 8 <= data.len() {
            let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?);
            let fourcc = &data[offset + 4..offset + 8];
            let (hdr_len, total_len) = match size32 {
                1 => {
                    let large = data.get(offset + 8..offset + 16)?;
                    (
                        16usize,
                        usize::try_from(u64::from_be_bytes(large.try_into().ok()?)).ok()?,
                    )
                }
                0 => (8usize, data.len() - offset),
                n => (8usize, n as usize),
            };
            if total_len < hdr_len || offset + total_len > data.len() {
                offset = data.len();
                return None;
            }
            let payload = &data[offset + hdr_len..offset + total_len];
            offset += total_len;
            if fourcc == &target[..] {
                return Some(payload);
            }
        }
        None
    })
}

fn parse_fullbox_u32(payload: &[u8], v0_off: usize, v1_off: usize) -> Option<u32> {
    let version = *payload.first()?;
    let off = if version == 1 { v1_off } else { v0_off };
    let bytes = payload.get(off..off + 4)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn parse_elst_first_active_edit(elst: &[u8]) -> Option<(u64, u64)> {
    let version = *elst.first()?;
    let count = u32::from_be_bytes(elst.get(4..8)?.try_into().ok()?) as usize;
    let entry_width = if version == 1 { 20usize } else { 12usize };
    let mut pos = 8usize;

    for _ in 0..count.min(32) {
        let entry = elst.get(pos..pos + entry_width)?;
        pos += entry_width;
        let (segment_duration, media_time) = if version == 1 {
            (
                u64::from_be_bytes(entry[0..8].try_into().ok()?),
                i64::from_be_bytes(entry[8..16].try_into().ok()?),
            )
        } else {
            (
                u64::from(u32::from_be_bytes(entry[0..4].try_into().ok()?)),
                i64::from(i32::from_be_bytes(entry[4..8].try_into().ok()?)),
            )
        };
        if media_time >= 0 {
            return Some((segment_duration, media_time as u64));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Seek};
    use symphonia::core::io::MediaSource;

    use super::*;
    use crate::decoder::pcm::decoder::sources::GenericSource;

    fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn full_box(fourcc: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
        let mut inner = Vec::with_capacity(4 + payload.len());
        inner.extend_from_slice(&[version, 0, 0, 0]);
        inner.extend_from_slice(payload);
        mp4_box(fourcc, &inner)
    }

    fn build_elst_v0(entries: &[(u32, i32)]) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for &(seg, mt) in entries {
            p.extend_from_slice(&seg.to_be_bytes());
            p.extend_from_slice(&mt.to_be_bytes());
            p.extend_from_slice(&0x0001_0000i32.to_be_bytes());
        }
        full_box(b"elst", 0, &p)
    }

    fn build_test_mp4(movie_ts: u32, media_ts: u32, elst: &[u8], moov_after_mdat: bool) -> Vec<u8> {
        let mut mvhd = vec![0u8; 16];
        mvhd[8..12].copy_from_slice(&movie_ts.to_be_bytes());
        let mvhd = full_box(b"mvhd", 0, &mvhd);

        let mut tkhd = vec![0u8; 16];
        tkhd[8..12].copy_from_slice(&1u32.to_be_bytes());
        let tkhd = full_box(b"tkhd", 0, &tkhd);

        let mut mdhd = vec![0u8; 16];
        mdhd[8..12].copy_from_slice(&media_ts.to_be_bytes());
        let mdhd = full_box(b"mdhd", 0, &mdhd);

        let mut hdlr = vec![0u8; 12];
        hdlr[4..8].copy_from_slice(b"soun");
        let hdlr = full_box(b"hdlr", 0, &hdlr);

        let mdia = mp4_box(b"mdia", &[mdhd, hdlr].concat());
        let edts = mp4_box(b"edts", elst);
        let trak = mp4_box(b"trak", &[tkhd, edts, mdia].concat());
        let moov = mp4_box(b"moov", &[mvhd, trak].concat());
        let ftyp = mp4_box(b"ftyp", b"M4A \0\0\0\0M4A ");
        let mdat = mp4_box(b"mdat", &[0xAAu8; 64]);

        if moov_after_mdat {
            [ftyp, mdat, moov].concat()
        } else {
            [ftyp, moov, mdat].concat()
        }
    }

    #[test]
    fn parses_v0_elst_skips_empty_edit_and_finds_moov_after_mdat() {
        let elst = build_elst_v0(&[(500, -1), (1000, 2112)]);
        let bytes = build_test_mp4(1000, 44_100, &elst, true);
        let mut src = GenericSource::new(Cursor::new(bytes));
        let lists = probe_mp4_edit_lists_from_source(&mut src);
        assert_eq!(src.stream_position().unwrap(), 0);
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].track_id, Some(1));
        let trim = lists[0].to_frame_trim(44_100).unwrap();
        assert_eq!(trim.skip_frames, 2112);
        assert_eq!(trim.play_frames, Some(44_100));
    }

    #[test]
    fn parses_v1_elst_correctly() {
        let mut p = Vec::new();
        p.extend_from_slice(&1u32.to_be_bytes());
        p.extend_from_slice(&96_000u64.to_be_bytes());
        p.extend_from_slice(&1024i64.to_be_bytes());
        p.extend_from_slice(&0x0001_0000i32.to_be_bytes());
        let elst = full_box(b"elst", 1, &p);
        let bytes = build_test_mp4(48_000, 48_000, &elst, false);
        let mut src = GenericSource::new(Cursor::new(bytes));
        let lists = probe_mp4_edit_lists_from_source(&mut src);
        let trim = lists[0].to_frame_trim(48_000).unwrap();
        assert_eq!(trim.skip_frames, 1024);
        assert_eq!(trim.play_frames, Some(96_000));
    }

    #[test]
    fn non_mp4_restores_cursor_to_zero() {
        let mut src = GenericSource::new(Cursor::new(b"RIFF\x24\0\0\0WAVEfmt ".to_vec()));
        assert!(probe_mp4_edit_lists_from_source(&mut src).is_empty());
        assert_eq!(src.stream_position().unwrap(), 0);
        let _ = MediaSource::is_seekable(&src);
    }
}
