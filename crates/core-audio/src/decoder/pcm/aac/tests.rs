use super::*;
use symphonia::core::codecs::{CodecParameters, CodecRegistry, DecoderOptions};

/// Builds a hierarchical HE-AAC v1 AudioSpecificConfig (AOT 5 SBR):
/// core AOT 2 (AAC-LC), core 22.05 kHz (index 7), stereo (2ch), extension 44.1 kHz (index 4).
fn build_he_aac_hierarchical_asc() -> Vec<u8> {
    // Bit layout (MSB first):
    // AOT=5 (5 bits): 00101
    // core sf_index=7 (4 bits): 0111
    // channel_config=2 (4 bits): 0010
    // ext sf_index=4 (4 bits): 0100
    // core AOT=2 (5 bits): 00010
    // GASpecificConfig: frameLengthFlag=0 (1), dependsOnCoreCoder=0 (1), extensionFlag=0 (1)
    // Total = 25 bits -> 4 bytes:
    // 00101_011 1_0010_010 0_00010_00 00000000
    // = 0x2B, 0x92, 0x08, 0x00
    vec![0x2B, 0x92, 0x08, 0x00]
}

#[test]
fn plain_aac_lc_uses_symphonia_backend() {
    // AOT 2 (AAC-LC), 44.1 kHz (index 4), stereo (2ch)
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_sample_rate(44_100)
        .with_extra_data(Box::from([0x12u8, 0x10]));

    let dec = HeAacSymphoniaDecoder::try_new(&params, &DecoderOptions::default())
        .expect("AAC-LC init failed");
    assert!(!dec.is_he_aac());
    assert_eq!(dec.codec_params().sample_rate, Some(44_100));
}

#[test]
fn hierarchical_he_aac_uses_rusty_aac_and_doubles_sample_rate() {
    let asc = build_he_aac_hierarchical_asc();
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_sample_rate(22_050)
        .with_extra_data(asc.into_boxed_slice());

    let mut dec = HeAacSymphoniaDecoder::try_new(&params, &DecoderOptions::default())
        .expect("HE-AAC init failed");
    assert!(dec.is_he_aac());
    assert_eq!(dec.codec_params().sample_rate, Some(44_100));

    dec.reset();
    assert_eq!(dec.codec_params().sample_rate, Some(44_100));
}

#[test]
fn codec_registry_registers_he_aac_wrapper() {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    register_aac_codec(&mut registry);

    let asc = build_he_aac_hierarchical_asc();
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_sample_rate(22_050)
        .with_extra_data(asc.into_boxed_slice());

    let dec = registry
        .make(&params, &DecoderOptions::default())
        .expect("registry failed to instantiate CODEC_TYPE_AAC");
    assert_eq!(dec.codec_params().sample_rate, Some(44_100));
}
