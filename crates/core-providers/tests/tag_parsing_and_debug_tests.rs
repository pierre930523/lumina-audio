use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;

use core_providers::local::dsd_meta::{
    parse_disc_number, parse_slash_number, parse_track_and_disc_number,
};
use core_providers::local::encoding::{
    DetectedEncoding, decode_with_detected_encoding, detect_tag_block_encoding,
    recover_latin1_mojibake, sanitize_tag_text,
};
use core_providers::{
    AlbumMapper, ExtractedMetadata, MetadataExtractor, compute_album_key,
    extract_disc_number_from_dir_name, format_tag_inspection_report, inspect_audio_tags,
    should_ignore_name, should_ignore_path, strip_disc_suffix_from_album,
};
use core_types::{AudioCodec, AudioFormat, ProviderKind};
use encoding_rs::{BIG5, GBK, SHIFT_JIS, WINDOWS_1252};
use tempfile::tempdir;

fn encode_syncsafe(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7F) as u8,
        ((val >> 14) & 0x7F) as u8,
        ((val >> 7) & 0x7F) as u8,
        (val & 0x7F) as u8,
    ]
}

fn id3v23_frame(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(payload);
    out
}

fn build_id3v23_tag(frames: Vec<Vec<u8>>) -> Vec<u8> {
    let mut body = Vec::new();
    for f in frames {
        body.extend_from_slice(&f);
    }
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[3, 0, 0]);
    out.extend_from_slice(&encode_syncsafe(body.len() as u32));
    out.extend_from_slice(&body);
    out
}

fn build_id3v22_tag(frames: &[(&[u8; 3], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        let len = payload.len();
        body.extend_from_slice(*id);
        body.push(((len >> 16) & 0xFF) as u8);
        body.push(((len >> 8) & 0xFF) as u8);
        body.push((len & 0xFF) as u8);
        body.extend_from_slice(payload);
    }
    let mut out = Vec::with_capacity(10 + body.len());
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[2, 0, 0]);
    out.extend_from_slice(&encode_syncsafe(body.len() as u32));
    out.extend_from_slice(&body);
    out
}

fn id3_text_payload(enc: u8, bytes: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(1 + bytes.len());
    p.push(enc);
    p.extend_from_slice(bytes);
    p
}

fn id3_txxx_payload(enc: u8, desc: &[u8], val: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(2 + desc.len() + val.len());
    p.push(enc);
    p.extend_from_slice(desc);
    p.push(0);
    p.extend_from_slice(val);
    p
}

/// Minimal valid MPEG-1 Layer III 128kbps 44.1kHz stereo frame (417 bytes).
fn minimal_mp3_frames(count: usize) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    let mut out = Vec::with_capacity(417 * count);
    for _ in 0..count {
        out.extend_from_slice(&frame);
    }
    out
}

fn build_apev2_tag(items: &[(&str, &[u8])]) -> Vec<u8> {
    let mut items_buf = Vec::new();
    for (k, v) in items {
        items_buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
        items_buf.extend_from_slice(&0u32.to_le_bytes()); // UTF-8 text item
        items_buf.extend_from_slice(k.as_bytes());
        items_buf.push(0);
        items_buf.extend_from_slice(v);
    }
    let tag_size = (items_buf.len() + 32) as u32;
    let item_count = items.len() as u32;

    let mut header = Vec::with_capacity(32);
    header.extend_from_slice(b"APETAGEX");
    header.extend_from_slice(&2000u32.to_le_bytes());
    header.extend_from_slice(&tag_size.to_le_bytes());
    header.extend_from_slice(&item_count.to_le_bytes());
    header.extend_from_slice(&(0x8000_0000u32 | 0x2000_0000u32).to_le_bytes()); // has header + is header
    header.extend_from_slice(&[0u8; 8]);

    let mut footer = Vec::with_capacity(32);
    footer.extend_from_slice(b"APETAGEX");
    footer.extend_from_slice(&2000u32.to_le_bytes());
    footer.extend_from_slice(&tag_size.to_le_bytes());
    footer.extend_from_slice(&item_count.to_le_bytes());
    footer.extend_from_slice(&0x8000_0000u32.to_le_bytes()); // has header, is footer
    footer.extend_from_slice(&[0u8; 8]);

    let mut out = Vec::with_capacity(32 + items_buf.len() + 32);
    out.extend_from_slice(&header);
    out.extend_from_slice(&items_buf);
    out.extend_from_slice(&footer);
    out
}

fn build_id3v1_tag(
    title: &[u8],
    artist: &[u8],
    album: &[u8],
    year: &[u8],
    comment: &[u8],
    track: Option<u8>,
    genre: u8,
) -> [u8; 128] {
    let mut buf = [0u8; 128];
    buf[0..3].copy_from_slice(b"TAG");
    let copy_field = |dst: &mut [u8], src: &[u8]| {
        let n = src.len().min(dst.len());
        dst[..n].copy_from_slice(&src[..n]);
    };
    copy_field(&mut buf[3..33], title);
    copy_field(&mut buf[33..63], artist);
    copy_field(&mut buf[63..93], album);
    copy_field(&mut buf[93..97], year);
    if let Some(t) = track {
        copy_field(&mut buf[97..125], comment);
        buf[125] = 0;
        buf[126] = t;
    } else {
        copy_field(&mut buf[97..127], comment);
    }
    buf[127] = genre;
    buf
}

fn build_flac_bytes(prepended_id3: Option<&[u8]>, vorbis_entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(id3) = prepended_id3 {
        out.extend_from_slice(id3);
    }
    out.extend_from_slice(b"fLaC");

    // STREAMINFO (34B, 44.1kHz, 2ch, 16-bit, 441000 samples)
    let mut si = [0u8; 34];
    let sr: u32 = 44100;
    let total_samples: u64 = 441_000;
    si[10] = (sr >> 12) as u8;
    si[11] = ((sr >> 4) & 0xFF) as u8;
    si[12] = (((sr & 0x0F) << 4) as u8) | (1 << 1);
    si[13] = (15 << 4) | (((total_samples >> 32) & 0x0F) as u8);
    si[14] = ((total_samples >> 24) & 0xFF) as u8;
    si[15] = ((total_samples >> 16) & 0xFF) as u8;
    si[16] = ((total_samples >> 8) & 0xFF) as u8;
    si[17] = (total_samples & 0xFF) as u8;
    out.extend_from_slice(&[0x00, 0x00, 0x00, 34]);
    out.extend_from_slice(&si);

    // VORBIS_COMMENT (last block: 0x84)
    let mut vc = Vec::new();
    let vendor = b"LuminaTagTest";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(vorbis_entries.len() as u32).to_le_bytes());
    for (k, v) in vorbis_entries {
        let mut entry = Vec::with_capacity(k.len() + 1 + v.len());
        entry.extend_from_slice(k.as_bytes());
        entry.push(b'=');
        entry.extend_from_slice(v);
        vc.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        vc.extend_from_slice(&entry);
    }
    let vc_len = vc.len();
    out.extend_from_slice(&[
        0x84,
        ((vc_len >> 16) & 0xFF) as u8,
        ((vc_len >> 8) & 0xFF) as u8,
        (vc_len & 0xFF) as u8,
    ]);
    out.extend_from_slice(&vc);
    out.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x00]); // minimal trailing bytes
    out
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_data_atom(data_type: u32, payload: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(8 + payload.len());
    inner.extend_from_slice(&data_type.to_be_bytes());
    inner.extend_from_slice(&0u32.to_be_bytes());
    inner.extend_from_slice(payload);
    mp4_box(b"data", &inner)
}

fn build_synthetic_m4a_with_6byte_disk_trkn() -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"M4A \x00\x00\x00\x00M4A isom");

    let mut mvhd_payload = vec![0u8; 100];
    mvhd_payload[12..16].copy_from_slice(&44100u32.to_be_bytes());
    mvhd_payload[16..20].copy_from_slice(&44100u32.to_be_bytes());
    let mvhd = mp4_box(b"mvhd", &mvhd_payload);

    let mut tkhd_payload = vec![0u8; 84];
    tkhd_payload[3] = 1;
    tkhd_payload[12..16].copy_from_slice(&1u32.to_be_bytes());
    let tkhd = mp4_box(b"tkhd", &tkhd_payload);

    let mut mdhd_payload = vec![0u8; 24];
    mdhd_payload[12..16].copy_from_slice(&44100u32.to_be_bytes());
    mdhd_payload[16..20].copy_from_slice(&44100u32.to_be_bytes());
    let mdhd = mp4_box(b"mdhd", &mdhd_payload);

    let mut hdlr_payload = vec![0u8; 24];
    hdlr_payload[8..12].copy_from_slice(b"soun");
    let hdlr = mp4_box(b"hdlr", &hdlr_payload);

    let mut mp4a_payload = vec![0u8; 28];
    mp4a_payload[16..18].copy_from_slice(&2u16.to_be_bytes());
    mp4a_payload[18..20].copy_from_slice(&16u16.to_be_bytes());
    mp4a_payload[24..26].copy_from_slice(&44100u16.to_be_bytes());
    let mp4a = mp4_box(b"mp4a", &mp4a_payload);

    let mut stsd_payload = vec![0u8; 8];
    stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    stsd_payload.extend_from_slice(&mp4a);
    let stsd = mp4_box(b"stsd", &stsd_payload);

    let mut stbl_inner = Vec::new();
    stbl_inner.extend_from_slice(&stsd);
    stbl_inner.extend_from_slice(&mp4_box(b"stts", &[0u8; 8]));
    stbl_inner.extend_from_slice(&mp4_box(b"stsc", &[0u8; 8]));
    stbl_inner.extend_from_slice(&mp4_box(b"stsz", &[0u8; 12]));
    stbl_inner.extend_from_slice(&mp4_box(b"stco", &[0u8; 8]));
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_inner));

    let mut mdia_inner = Vec::new();
    mdia_inner.extend_from_slice(&mdhd);
    mdia_inner.extend_from_slice(&hdlr);
    mdia_inner.extend_from_slice(&minf);
    let mut trak_inner = Vec::new();
    trak_inner.extend_from_slice(&tkhd);
    trak_inner.extend_from_slice(&mp4_box(b"mdia", &mdia_inner));
    let trak = mp4_box(b"trak", &trak_inner);

    let mut meta_hdlr_payload = vec![0u8; 24];
    meta_hdlr_payload[8..12].copy_from_slice(b"mdir");
    let meta_hdlr = mp4_box(b"hdlr", &meta_hdlr_payload);

    let mut ilst_inner = Vec::new();
    ilst_inner.extend_from_slice(&mp4_box(b"\xa9nam", &mp4_data_atom(1, b"M4A SixByte Song")));
    ilst_inner.extend_from_slice(&mp4_box(b"\xa9ART", &mp4_data_atom(1, b"Guest Vocalist")));
    ilst_inner.extend_from_slice(&mp4_box(b"\xa9alb", &mp4_data_atom(1, b"M4A Compilation")));
    ilst_inner.extend_from_slice(&mp4_box(b"aART", &mp4_data_atom(1, b"Album Artist M4A")));
    ilst_inner.extend_from_slice(&mp4_box(b"\xa9day", &mp4_data_atom(1, b"2021-05-10")));
    // Standard 6-byte trkn & disk atoms (which Symphonia 0.5 drops!)
    ilst_inner.extend_from_slice(&mp4_box(
        b"trkn",
        &mp4_data_atom(0, &[0x00, 0x00, 0x00, 5, 0x00, 12]),
    ));
    ilst_inner.extend_from_slice(&mp4_box(
        b"disk",
        &mp4_data_atom(0, &[0x00, 0x00, 0x00, 2, 0x00, 3]),
    ));
    ilst_inner.extend_from_slice(&mp4_box(b"cpil", &mp4_data_atom(21, &[1])));

    let mut meta_inner = vec![0u8; 4];
    meta_inner.extend_from_slice(&meta_hdlr);
    meta_inner.extend_from_slice(&mp4_box(b"ilst", &ilst_inner));
    let udta = mp4_box(b"udta", &mp4_box(b"meta", &meta_inner));

    let mut moov_inner = Vec::new();
    moov_inner.extend_from_slice(&mvhd);
    moov_inner.extend_from_slice(&trak);
    moov_inner.extend_from_slice(&udta);

    let mut out = Vec::new();
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&mp4_box(b"moov", &moov_inner));
    out.extend_from_slice(&mp4_box(b"mdat", &[]));
    out
}

#[test]
fn test_mp3_priority_id3v2_over_apev2_over_id3v1_and_v22_txxx() {
    let dir = tempdir().unwrap();

    // 1. MP3 with ID3v2 + APEv2 + ID3v1.1: verify ID3v2 > APEv2 > ID3v1
    let id3v2 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(3, b"ID3v2 Title")),
        id3v23_frame(b"TPE1", &id3_text_payload(3, b"ID3v2 Artist")),
        id3v23_frame(b"TPE2", &id3_text_payload(3, b"ID3v2 AlbumArtist")),
        id3v23_frame(b"TCMP", &id3_text_payload(3, b"1")),
    ]);
    let apev2 = build_apev2_tag(&[
        ("Title", b"APEv2 Should Lose"),
        ("Artist", b"APEv2 Artist Lose"),
        ("Album", b"APEv2 Album Wins Over ID3v1"),
        ("Disc", b"Disc 2 of 3"),
        ("Year", b"2019"),
        ("Genre", b"Jazz"),
    ]);
    let id3v1 = build_id3v1_tag(
        b"ID3v1 Should Lose",
        b"ID3v1 Artist Lose",
        b"ID3v1 Album Lose",
        b"1999",
        b"ID3v1 comment",
        Some(7), // Track 7 only in ID3v1.1
        17,      // Rock
    );

    let mut mp3_bytes = Vec::new();
    mp3_bytes.extend_from_slice(&id3v2);
    mp3_bytes.extend_from_slice(&minimal_mp3_frames(4));
    mp3_bytes.extend_from_slice(&apev2);
    mp3_bytes.extend_from_slice(&id3v1);

    let mp3_path = dir.path().join("priority_test.mp3");
    File::create(&mp3_path)
        .unwrap()
        .write_all(&mp3_bytes)
        .unwrap();

    for meta in [
        MetadataExtractor::extract(&mp3_path).unwrap(),
        MetadataExtractor::extract_from_bytes(mp3_bytes.clone(), "mp3", Some(&mp3_path)).unwrap(),
    ] {
        assert_eq!(meta.title, "ID3v2 Title");
        assert_eq!(meta.artist, "ID3v2 Artist");
        assert_eq!(meta.album_artist.as_deref(), Some("ID3v2 AlbumArtist"));
        assert_eq!(meta.album, "APEv2 Album Wins Over ID3v1");
        assert_eq!(meta.disc_number, 2);
        assert_eq!(meta.release_year, Some(2019));
        assert_eq!(meta.genre.as_deref(), Some("Jazz"));
        assert_eq!(meta.track_number, 7); // Filled from ID3v1.1 even though title/artist existed!
        assert_eq!(meta.compilation, Some(true));
    }

    // 2. MP3 with ID3v2.2 (3-char frames) + TXXX:ALBUM ARTIST fallback
    let txxx_aa = id3_txxx_payload(3, b"ALBUM ARTIST", b"TXXX Album Artist");
    let v22 = build_id3v22_tag(&[
        (b"TT2", &id3_text_payload(3, b"V22 Song")),
        (b"TP1", &id3_text_payload(3, b"V22 Performer")),
        (b"TAL", &id3_text_payload(3, b"V22 Album")),
        (b"TRK", &id3_text_payload(3, b"03/10")),
        (b"TPA", &id3_text_payload(3, b"2 / 2")),
        (b"TYE", &id3_text_payload(3, b"1994")),
        (b"TRC", &id3_text_payload(3, b"USRC17607839")),
        (b"TXX", &txxx_aa),
    ]);
    let mut v22_mp3 = v22;
    v22_mp3.extend_from_slice(&minimal_mp3_frames(3));
    let v22_path = dir.path().join("v22_test.mp3");
    File::create(&v22_path)
        .unwrap()
        .write_all(&v22_mp3)
        .unwrap();

    let v22_meta = MetadataExtractor::extract(&v22_path).unwrap();
    assert_eq!(v22_meta.title, "V22 Song");
    assert_eq!(v22_meta.artist, "V22 Performer");
    assert_eq!(v22_meta.album, "V22 Album");
    assert_eq!(v22_meta.album_artist.as_deref(), Some("TXXX Album Artist"));
    assert_eq!(v22_meta.track_number, 3);
    assert_eq!(v22_meta.disc_number, 2);
    assert_eq!(v22_meta.release_year, Some(1994));
    assert_eq!(v22_meta.isrc.as_deref(), Some("USRC17607839"));
}

#[test]
fn test_flac_prioritizes_vorbis_over_prepended_id3v2_and_recovers_fallback() {
    let dir = tempdir().unwrap();

    let prepended_id3 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(3, b"Wrong ID3 Title")),
        id3v23_frame(b"TALB", &id3_text_payload(3, b"Wrong ID3 Album")),
        id3v23_frame(b"TPE2", &id3_text_payload(3, b"Wrong ID3 AlbArtist")),
        id3v23_frame(b"TCON", &id3_text_payload(3, b"ID3 Fallback Genre")),
        id3v23_frame(b"TCOM", &id3_text_payload(3, b"ID3 Fallback Composer")),
    ]);

    let flac_bytes = build_flac_bytes(
        Some(&prepended_id3),
        &[
            ("TITLE", b"Vorbis True Title"),
            ("ARTIST", b"Vorbis Artist"),
            ("ALBUM", b"Vorbis True Album"),
            ("ALBUM ARTIST", b"Vorbis AlbArtist"),
            ("TRACKNUMBER", b"04/12"),
            ("DISCNUMBER", b"Disc 2 of 3"),
            ("DATE", b"2022"),
        ],
    );

    let flac_path = dir.path().join("prepended_id3.flac");
    File::create(&flac_path)
        .unwrap()
        .write_all(&flac_bytes)
        .unwrap();

    let meta = MetadataExtractor::extract(&flac_path).unwrap();
    assert_eq!(meta.title, "Vorbis True Title");
    assert_eq!(meta.album, "Vorbis True Album");
    assert_eq!(meta.album_artist.as_deref(), Some("Vorbis AlbArtist"));
    assert_eq!(meta.track_number, 4);
    assert_eq!(meta.disc_number, 2);
    assert_eq!(meta.release_year, Some(2022));
    // Strict FLAC precedence: when valid Vorbis Comments exist, residual prepended ID3v2 fields
    // MUST NOT bleed through to fill missing Vorbis tags.
    assert_eq!(meta.genre, None);
    assert_eq!(meta.composer, None);

    // Legacy non-UTF-8 GBK bytes inside Vorbis Comments
    let (gbk_title, _, _) = GBK.encode("叶惠美主打歌");
    let (gbk_album, _, _) = GBK.encode("叶惠美");
    let gbk_flac = build_flac_bytes(
        None,
        &[
            ("TITLE", &gbk_title),
            ("ARTIST", &GBK.encode("周杰伦").0),
            ("ALBUM", &gbk_album),
        ],
    );
    let gbk_meta = MetadataExtractor::extract_from_bytes(gbk_flac, "flac", None).unwrap();
    assert_eq!(gbk_meta.title, "叶惠美主打歌");
    assert_eq!(gbk_meta.artist, "周杰伦");
    assert_eq!(gbk_meta.album, "叶惠美");
}

#[test]
fn test_wav_id3_chunk_odd_unpadded_recovery_and_full_metadata_propagation() {
    let dir = tempdir().unwrap();
    let wav_path = dir.path().join("odd_chunk_id3.wav");

    let id3 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(3, b"WAV ID3 Title")),
        id3v23_frame(b"TPE1", &id3_text_payload(3, b"WAV ID3 Artist")),
        id3v23_frame(b"TALB", &id3_text_payload(3, b"WAV ID3 Album")),
        id3v23_frame(b"TPE2", &id3_text_payload(3, b"WAV ID3 AlbArt")),
        id3v23_frame(b"TRCK", &id3_text_payload(3, b"02 / 10")),
        id3v23_frame(b"TPOS", &id3_text_payload(3, b"1 / 2")),
        id3v23_frame(b"TDRC", &id3_text_payload(3, b"2023")),
        id3v23_frame(b"TSRC", &id3_text_payload(3, b"GBAYE7300001")),
        id3v23_frame(b"TXXX", &id3_txxx_payload(3, b"UPC", b"012345678905")),
        id3v23_frame(
            b"TXXX",
            &id3_txxx_payload(3, b"REPLAYGAIN_TRACK_GAIN", b"-5.25 dB"),
        ),
        id3v23_frame(
            b"TXXX",
            &id3_txxx_payload(
                3,
                b"MUSICBRAINZ RELEASE GROUP ID",
                b"aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            ),
        ),
    ]);

    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF\x00\x00\x00\x00WAVE");
    // fmt chunk
    wav.extend_from_slice(b"fmt \x10\x00\x00\x00");
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&44100u32.to_le_bytes());
    wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    // data chunk (100 bytes)
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&100u32.to_le_bytes());
    wav.extend_from_slice(&[0u8; 100]);
    // Broken odd-sized custom chunk WITHOUT pad byte right before uppercase "ID3 " chunk!
    wav.extend_from_slice(b"JUNK");
    wav.extend_from_slice(&3u32.to_le_bytes());
    wav.extend_from_slice(&[1, 2, 3]); // intentionally omitted 0x00 pad byte
    // Uppercase "ID3 " chunk
    wav.extend_from_slice(b"ID3 ");
    wav.extend_from_slice(&(id3.len() as u32).to_le_bytes());
    wav.extend_from_slice(&id3);
    if id3.len() % 2 == 1 {
        wav.push(0);
    }
    let riff_len = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&riff_len.to_le_bytes());

    File::create(&wav_path).unwrap().write_all(&wav).unwrap();

    let meta = MetadataExtractor::extract(&wav_path).unwrap();
    assert_eq!(meta.title, "WAV ID3 Title");
    assert_eq!(meta.artist, "WAV ID3 Artist");
    assert_eq!(meta.album, "WAV ID3 Album");
    assert_eq!(meta.album_artist.as_deref(), Some("WAV ID3 AlbArt"));
    assert_eq!(meta.track_number, 2);
    assert_eq!(meta.disc_number, 1);
    assert_eq!(meta.release_year, Some(2023));
    assert_eq!(meta.isrc.as_deref(), Some("GBAYE7300001"));
    assert_eq!(meta.upc.as_deref(), Some("012345678905"));
    assert_eq!(
        meta.musicbrainz_release_group_id.as_deref(),
        Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
    );
    assert!((meta.replay_gain_track_db.unwrap() - (-5.25)).abs() < 1e-6);
}

#[test]
fn test_m4a_6byte_disk_trkn_aart_date_and_compilation() {
    let dir = tempdir().unwrap();
    let m4a_path = dir.path().join("six_byte.m4a");
    let bytes = build_synthetic_m4a_with_6byte_disk_trkn();
    File::create(&m4a_path).unwrap().write_all(&bytes).unwrap();

    let meta = MetadataExtractor::extract(&m4a_path).unwrap();
    assert_eq!(meta.title, "M4A SixByte Song");
    assert_eq!(meta.artist, "Guest Vocalist");
    assert_eq!(meta.album, "M4A Compilation");
    assert_eq!(meta.album_artist.as_deref(), Some("Album Artist M4A"));
    assert_eq!(meta.track_number, 5);
    assert_eq!(meta.disc_number, 2);
    assert_eq!(meta.release_year, Some(2021));
    assert_eq!(meta.compilation, Some(true));
}

#[test]
fn test_track_and_disc_integer_parsing_edge_cases() {
    // Track parsing
    assert_eq!(parse_track_and_disc_number("01/12"), (Some(1), None));
    assert_eq!(parse_track_and_disc_number("1 / 12"), (Some(1), None));
    assert_eq!(parse_track_and_disc_number("02"), (Some(2), None));
    assert_eq!(
        parse_track_and_disc_number("Track 03 of 12"),
        (Some(3), None)
    );
    assert_eq!(parse_track_and_disc_number("０５/１０"), (Some(5), None));
    assert_eq!(parse_track_and_disc_number("0"), (None, None));
    assert_eq!(parse_track_and_disc_number("0/12"), (None, None));
    assert_eq!(parse_track_and_disc_number("00/00"), (None, None));
    assert_eq!(parse_track_and_disc_number("1-02"), (Some(2), Some(1)));

    // Disc parsing
    assert_eq!(parse_disc_number("01/02"), Some(1));
    assert_eq!(parse_disc_number("1 / 2"), Some(1));
    assert_eq!(parse_disc_number("02"), Some(2));
    assert_eq!(parse_disc_number("Disc 1/2"), Some(1));
    assert_eq!(parse_disc_number("Disc 1 of 2"), Some(1));
    assert_eq!(parse_disc_number("CD 2 of 3"), Some(2));
    assert_eq!(parse_disc_number("Part 2"), Some(2));
    assert_eq!(parse_disc_number("1-2"), Some(1));
    assert_eq!(parse_disc_number("0"), None);
    assert_eq!(parse_disc_number("0/2"), None);

    // Backwards compatibility for parse_slash_number
    assert_eq!(parse_slash_number("1-02"), Some(2));
    assert_eq!(parse_slash_number("03/12"), Some(3));
}

#[test]
fn test_legacy_encoding_cjk_recovery_and_western_latin1_safety() {
    // 1. Genuine Western European Latin-1 / Windows-1252 names MUST NEVER be corrupted!
    for name in [
        "Café",
        "Björk",
        "Sigur Rós",
        "Tiësto",
        "Amélie",
        "Naïve",
        "Beyoncé",
        "Motörhead",
    ] {
        let (encoded, _, _) = WINDOWS_1252.encode(name);
        let enc = detect_tag_block_encoding(&[&encoded]);
        assert_eq!(
            enc,
            DetectedEncoding::Windows1252,
            "Western name {name:?} must resolve to Windows1252, got {enc:?}"
        );
        let (decoded, _) = decode_with_detected_encoding(&encoded);
        assert_eq!(decoded, name);
        let (recovered, rec_enc) = recover_latin1_mojibake(name);
        assert_eq!(recovered, name);
        assert_eq!(rec_enc, None);
    }

    // 2. MP3 with Shift-JIS bytes mislabeled as ID3v2 enc=0 (ISO-8859-1)
    let dir = tempdir().unwrap();
    let (sjis_title, _, _) = SHIFT_JIS.encode("空から降ってきた少女");
    let (sjis_artist, _, _) = SHIFT_JIS.encode("久石譲");
    let (sjis_album, _, _) = SHIFT_JIS.encode("天空の城ラピュタ");
    let sjis_id3 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(0, &sjis_title)),
        id3v23_frame(b"TPE1", &id3_text_payload(0, &sjis_artist)),
        id3v23_frame(b"TALB", &id3_text_payload(0, &sjis_album)),
        id3v23_frame(b"TPE2", &id3_text_payload(0, &sjis_artist)),
    ]);
    let mut sjis_mp3 = sjis_id3;
    sjis_mp3.extend_from_slice(&minimal_mp3_frames(3));
    let sjis_path = dir.path().join("sjis_track.mp3");
    File::create(&sjis_path)
        .unwrap()
        .write_all(&sjis_mp3)
        .unwrap();

    let meta_sjis = MetadataExtractor::extract(&sjis_path).unwrap();
    assert_eq!(meta_sjis.title, "空から降ってきた少女");
    assert_eq!(meta_sjis.artist, "久石譲");
    assert_eq!(meta_sjis.album, "天空の城ラピュタ");
    assert_eq!(meta_sjis.album_artist.as_deref(), Some("久石譲"));

    // 3. MP3 with Big5 bytes mislabeled as ID3v2 enc=0
    let (big5_title, _, _) = BIG5.encode("七里香");
    let (big5_artist, _, _) = BIG5.encode("周杰倫");
    let (big5_album, _, _) = BIG5.encode("繁體中文歌詞測試");
    let big5_id3 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(0, &big5_title)),
        id3v23_frame(b"TPE1", &id3_text_payload(0, &big5_artist)),
        id3v23_frame(b"TALB", &id3_text_payload(0, &big5_album)),
    ]);
    let mut big5_mp3 = big5_id3;
    big5_mp3.extend_from_slice(&minimal_mp3_frames(3));
    let big5_path = dir.path().join("big5_track.mp3");
    File::create(&big5_path)
        .unwrap()
        .write_all(&big5_mp3)
        .unwrap();

    let meta_big5 = MetadataExtractor::extract(&big5_path).unwrap();
    assert_eq!(meta_big5.title, "七里香");
    assert_eq!(meta_big5.artist, "周杰倫");
    assert_eq!(meta_big5.album, "繁體中文歌詞測試");

    // 4. MP3 with Western Latin-1 (enc=0) "Café" / "Björk"
    let (w_title, _, _) = WINDOWS_1252.encode("Café del Mar");
    let (w_artist, _, _) = WINDOWS_1252.encode("Björk");
    let (w_album, _, _) = WINDOWS_1252.encode("Amélie & Tiësto");
    let west_id3 = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(0, &w_title)),
        id3v23_frame(b"TPE1", &id3_text_payload(0, &w_artist)),
        id3v23_frame(b"TALB", &id3_text_payload(0, &w_album)),
    ]);
    let mut west_mp3 = west_id3;
    west_mp3.extend_from_slice(&minimal_mp3_frames(3));
    let west_path = dir.path().join("western_track.mp3");
    File::create(&west_path)
        .unwrap()
        .write_all(&west_mp3)
        .unwrap();

    let meta_west = MetadataExtractor::extract(&west_path).unwrap();
    assert_eq!(meta_west.title, "Café del Mar");
    assert_eq!(meta_west.artist, "Björk");
    assert_eq!(meta_west.album, "Amélie & Tiësto");
}

#[test]
fn test_unicode_nfc_nfkc_multidisc_and_album_key_grouping() {
    // 1. Multi-disc directory recognition
    assert_eq!(extract_disc_number_from_dir_name("CD1"), Some(1));
    assert_eq!(extract_disc_number_from_dir_name("CD 2"), Some(2));
    assert_eq!(extract_disc_number_from_dir_name("Disc 1"), Some(1));
    assert_eq!(extract_disc_number_from_dir_name("Disk 02"), Some(2));
    assert_eq!(extract_disc_number_from_dir_name("Part 1"), Some(1));
    assert_eq!(extract_disc_number_from_dir_name("Pt. 2"), Some(2));
    assert_eq!(extract_disc_number_from_dir_name("CD1 - Bonus"), Some(1));
    assert_eq!(
        extract_disc_number_from_dir_name("Disc 2 (Acoustic)"),
        Some(2)
    );
    assert_eq!(extract_disc_number_from_dir_name("ＣＤ１"), Some(1));
    assert_eq!(extract_disc_number_from_dir_name("第1碟"), Some(1));
    assert_eq!(extract_disc_number_from_dir_name("ディスク2"), Some(2));
    // Negative guards
    assert_eq!(extract_disc_number_from_dir_name("Disco Classics"), None);
    assert_eq!(extract_disc_number_from_dir_name("CD-ROM"), None);
    assert_eq!(extract_disc_number_from_dir_name("Partner"), None);
    assert_eq!(extract_disc_number_from_dir_name("Part of Me"), None);

    // 2. Multi-disc album suffix stripping
    assert_eq!(
        strip_disc_suffix_from_album("The Wall (Disc 1)"),
        ("The Wall".to_string(), Some(1))
    );
    assert_eq!(
        strip_disc_suffix_from_album("The Wall [CD 2]"),
        ("The Wall".to_string(), Some(2))
    );
    assert_eq!(
        strip_disc_suffix_from_album("The Wall - Disc 2"),
        ("The Wall".to_string(), Some(2))
    );
    assert_eq!(
        strip_disc_suffix_from_album("The Wall (Part 1)"),
        ("The Wall".to_string(), Some(1))
    );
    assert_eq!(
        strip_disc_suffix_from_album("Compact Disc"),
        ("Compact Disc".to_string(), None)
    );
    assert_eq!(
        strip_disc_suffix_from_album("Part of Me"),
        ("Part of Me".to_string(), None)
    );

    // 3. NFD vs NFC + multi-disc album title + Part 1/Part 2 subfolders collapse into ONE album!
    let fmt = AudioFormat::pcm(AudioCodec::Flac, 44100, 16, 2).unwrap();
    let nfd_album = "Cafe\u{0301} ボカロ (Disc 1)"; // NFD e + combining acute
    let nfc_album = "Caf\u{00E9} ホ\u{3099}カロ [CD 2]"; // NFC é + NFD ボ (ホ + U+3099)

    let p1 = Path::new("C:/Music/Artist/CafeAlbum/Part 1/01.flac").to_path_buf();
    let p2 = Path::new("C:/Music/Artist/CafeAlbum/Part 2/01.flac").to_path_buf();

    let m1 = ExtractedMetadata {
        title: sanitize_tag_text("  Track\0 One  "),
        artist: "Artist A".to_string(),
        album: sanitize_tag_text(nfd_album),
        album_artist: Some("  Cafe\u{0301} Band  ".to_string()),
        track_number: 1,
        disc_number: 1,
        format: fmt.clone(),
        ..Default::default()
    };
    let m2 = ExtractedMetadata {
        title: "Track Two".to_string(),
        artist: "Artist B".to_string(),
        album: sanitize_tag_text(nfc_album),
        album_artist: Some("Caf\u{00E9} Band".to_string()),
        track_number: 1,
        disc_number: 1, // should be promoted to 2 from "[CD 2]"!
        format: fmt.clone(),
        ..Default::default()
    };

    let k1 = compute_album_key(&m1, &p1);
    let k2 = compute_album_key(&m2, &p2);
    assert_eq!(k1.group_artist_key, k2.group_artist_key);
    assert_eq!(k1.group_album_key, k2.group_album_key);
    assert_eq!(k1.external_album_id, k2.external_album_id);

    let (albums, tracks) =
        AlbumMapper::map_scanned_items(vec![(p1, m1), (p2, m2)], ProviderKind::Local).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].versions.len(), 1);
    assert_eq!(albums[0].album_artist.as_deref(), Some("Café Band"));
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].disc_number, 1);
    assert_eq!(tracks[1].disc_number, 2);

    // 4. Compilation album without ALBUMARTIST collapses into ONE "Various Artists" album
    let comp1 = ExtractedMetadata {
        title: "Song A".to_string(),
        artist: "Singer One".to_string(),
        album: "OST 2025".to_string(),
        compilation: Some(true),
        track_number: 1,
        disc_number: 1,
        format: fmt.clone(),
        ..Default::default()
    };
    let comp2 = ExtractedMetadata {
        title: "Song B".to_string(),
        artist: "Singer Two".to_string(),
        album: "OST 2025".to_string(),
        compilation: Some(true),
        track_number: 2,
        disc_number: 1,
        format: fmt,
        ..Default::default()
    };
    let (comp_albums, _) = AlbumMapper::map_scanned_items(
        vec![
            (Path::new("C:/Music/OST/01.flac").to_path_buf(), comp1),
            (Path::new("C:/Music/OST/02.flac").to_path_buf(), comp2),
        ],
        ProviderKind::Local,
    )
    .unwrap();
    assert_eq!(comp_albums.len(), 1);
    assert_eq!(comp_albums[0].artist_name, "Various Artists");
    assert_eq!(
        comp_albums[0].album_artist.as_deref(),
        Some("Various Artists")
    );
}

#[test]
fn test_bug1_ignore_appledouble_macosx_and_reject_truncated_stubs() {
    assert!(should_ignore_name("._01 - Track.flac"));
    assert!(should_ignore_name("__MACOSX"));
    assert!(should_ignore_path(Path::new(
        "Artist/Album/__MACOSX/01.flac"
    )));
    assert!(should_ignore_path(Path::new("Artist/Album/._01.flac")));

    let dir = tempdir().unwrap();

    // Truncated WAV (missing fmt/data)
    let stub_wav = dir.path().join("stub.wav");
    fs::write(&stub_wav, b"RIFF\x04\x00\x00\x00WAVE").unwrap();
    assert!(MetadataExtractor::extract(&stub_wav).is_err());

    // Truncated FLAC (missing STREAMINFO)
    let stub_flac = dir.path().join("stub.flac");
    fs::write(&stub_flac, b"fLaC").unwrap();
    assert!(MetadataExtractor::extract(&stub_flac).is_err());

    // Truncated DSF (header + fmt without data chunk)
    let stub_dsf = dir.path().join("stub.dsf");
    let mut dsf = vec![0u8; 80];
    dsf[0..4].copy_from_slice(b"DSD ");
    dsf[28..32].copy_from_slice(b"fmt ");
    dsf[52..56].copy_from_slice(&2u32.to_le_bytes());
    dsf[56..60].copy_from_slice(&2822400u32.to_le_bytes());
    dsf[64..72].copy_from_slice(&2822400u64.to_le_bytes());
    fs::write(&stub_dsf, &dsf).unwrap();
    assert!(MetadataExtractor::extract(&stub_dsf).is_err());

    // Truncated DFF (header only, no PROP / DSD data)
    let stub_dff = dir.path().join("stub.dff");
    fs::write(&stub_dff, b"FRM8\x00\x00\x00\x00\x00\x00\x00\x04DSD ").unwrap();
    assert!(MetadataExtractor::extract(&stub_dff).is_err());
}

#[test]
fn test_tag_debug_library_api_and_cli_binary() {
    let dir = tempdir().unwrap();
    let alb_dir = dir.path().join("TestAlbum");
    fs::create_dir_all(&alb_dir).unwrap();

    // Track 1: Shift-JIS ID3v2 + APEv2
    let (sjis_title, _, _) = SHIFT_JIS.encode("空から降ってきた少女");
    let (sjis_artist, _, _) = SHIFT_JIS.encode("久石譲");
    let (sjis_album, _, _) = SHIFT_JIS.encode("天空の城ラピュタ");
    let mut t1_bytes = build_id3v23_tag(vec![
        id3v23_frame(b"TIT2", &id3_text_payload(0, &sjis_title)),
        id3v23_frame(b"TPE1", &id3_text_payload(0, &sjis_artist)),
        id3v23_frame(b"TALB", &id3_text_payload(0, &sjis_album)),
    ]);
    t1_bytes.extend_from_slice(&minimal_mp3_frames(3));
    t1_bytes.extend_from_slice(&build_apev2_tag(&[("Genre", b"Soundtrack")]));
    let t1_path = alb_dir.join("01.mp3");
    File::create(&t1_path)
        .unwrap()
        .write_all(&t1_bytes)
        .unwrap();

    // Track 2: Intentionally different album artist in same folder to verify mismatch warning
    let t2_bytes = build_flac_bytes(
        None,
        &[
            ("TITLE", b"Track Two"),
            ("ARTIST", b"Different Artist"),
            ("ALBUM", b"Different Album"),
        ],
    );
    let t2_path = alb_dir.join("02.flac");
    File::create(&t2_path)
        .unwrap()
        .write_all(&t2_bytes)
        .unwrap();

    // 1. Library API inspection
    let report = inspect_audio_tags(&t1_path).unwrap();
    assert_eq!(report.parsed_metadata.title, "空から降ってきた少女");
    assert_eq!(report.parsed_metadata.artist, "久石譲");
    assert_eq!(report.parsed_metadata.album, "天空の城ラピュタ");
    assert_eq!(report.parsed_metadata.genre.as_deref(), Some("Soundtrack"));
    assert_eq!(report.tag_blocks.len(), 2); // ID3v2.3 + APEv2
    assert_eq!(report.tag_blocks[0].detected_encoding, "shift_jis");
    assert_eq!(
        report.resolved_encodings.get("ID3v2.3").map(String::as_str),
        Some("shift_jis")
    );
    assert!(!report.album_key.group_album_key.is_empty());

    let formatted = format_tag_inspection_report(&report);
    assert!(formatted.contains("[1] Raw Tag Blocks"));
    assert!(formatted.contains("[2] Resolved Encodings"));
    assert!(formatted.contains("[3] Final Parsed Metadata"));
    assert!(formatted.contains("[4] Computed AlbumKey"));
    assert!(formatted.contains("shift_jis"));

    // 2. CLI binary invocation (`tag_debug`)
    let bin_path = env!("CARGO_BIN_EXE_tag_debug");
    let out_json = Command::new(bin_path)
        .arg("--json")
        .arg(&t1_path)
        .output()
        .expect("failed to execute tag_debug binary");
    assert!(
        out_json.status.success(),
        "tag_debug --json failed: {}",
        String::from_utf8_lossy(&out_json.stderr)
    );
    let parsed_json: serde_json::Value =
        serde_json::from_slice(&out_json.stdout).expect("valid json output");
    assert_eq!(parsed_json["parsed_metadata"]["album"], "天空の城ラピュタ");
    assert_eq!(parsed_json["resolved_encodings"]["ID3v2.3"], "shift_jis");

    let out_dir = Command::new(bin_path)
        .arg(&alb_dir)
        .output()
        .expect("failed to execute tag_debug binary on directory");
    assert!(out_dir.status.success());
    let stdout_text = String::from_utf8_lossy(&out_dir.stdout);
    assert!(
        stdout_text.contains("[ALBUM KEY MISMATCH WARNING]"),
        "expected mismatch warning in output:\n{stdout_text}"
    );
}
