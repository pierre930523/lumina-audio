use std::sync::{Mutex, PoisonError};

use rusty_aac::{AacDecoder as RustyAacDecoder, Error as RustyAacError, config as aac_config};
use symphonia::core::audio::{
    AsAudioBufferRef, AudioBuffer, AudioBufferRef, Channels as SymphoniaChannels, Signal,
    SignalSpec,
};
use symphonia::core::codecs::{
    CODEC_TYPE_AAC, CodecDescriptor, CodecParameters, CodecRegistry, Decoder, DecoderOptions,
    FinalizeResult,
};
use symphonia::core::errors::{
    Error as SymphoniaError, Result as SymphoniaResult, decode_error, unsupported_error,
};
use symphonia::core::formats::Packet;
use symphonia::core::support_codec;
use symphonia::default::codecs::AacDecoder as SymphoniaAacDecoder;

#[cfg(test)]
mod tests;

/// Initial frame capacity per HE-AAC packet (SBR outputs 2048 frames per 1024-frame core).
const INITIAL_HE_AAC_FRAMES: u64 = 2048;

/// Registers [`HeAacSymphoniaDecoder`] into a Symphonia [`CodecRegistry`] for `CODEC_TYPE_AAC`.
pub fn register_aac_codec(registry: &mut CodecRegistry) {
    registry.register_all::<HeAacSymphoniaDecoder>();
}

#[allow(clippy::large_enum_variant)]
enum AacBackend {
    Symphonia(Box<SymphoniaAacDecoder>),
    HeAac {
        // Mutex provides safe Send + Sync for Symphonia's Decoder bound; &mut self uses get_mut().
        decoder: Mutex<RustyAacDecoder>,
        config_bytes: Vec<u8>,
        buf: AudioBuffer<f32>,
    },
}

/// Symphonia [`Decoder`] for `CODEC_TYPE_AAC` that transparently routes HE-AAC (SBR/PS)
/// streams through [`rusty_aac`] while keeping plain AAC-LC on Symphonia's native decoder.
pub struct HeAacSymphoniaDecoder {
    params: CodecParameters,
    backend: AacBackend,
}

impl HeAacSymphoniaDecoder {
    /// Returns `true` when this decoder instance is backed by `rusty_aac` for HE-AAC (SBR).
    pub fn is_he_aac(&self) -> bool {
        matches!(self.backend, AacBackend::HeAac { .. })
    }

    fn decoder_mut(decoder: &mut Mutex<RustyAacDecoder>) -> &mut RustyAacDecoder {
        decoder.get_mut().unwrap_or_else(PoisonError::into_inner)
    }
}

fn symphonia_channels_for_count(
    count: usize,
    fallback: Option<SymphoniaChannels>,
) -> SymphoniaChannels {
    match count {
        1 => SymphoniaChannels::FRONT_LEFT,
        2 => SymphoniaChannels::FRONT_LEFT | SymphoniaChannels::FRONT_RIGHT,
        3 => {
            SymphoniaChannels::FRONT_LEFT
                | SymphoniaChannels::FRONT_RIGHT
                | SymphoniaChannels::FRONT_CENTRE
        }
        4 => {
            SymphoniaChannels::FRONT_LEFT
                | SymphoniaChannels::FRONT_RIGHT
                | SymphoniaChannels::REAR_LEFT
                | SymphoniaChannels::REAR_RIGHT
        }
        6 => {
            SymphoniaChannels::FRONT_LEFT
                | SymphoniaChannels::FRONT_RIGHT
                | SymphoniaChannels::FRONT_CENTRE
                | SymphoniaChannels::LFE1
                | SymphoniaChannels::REAR_LEFT
                | SymphoniaChannels::REAR_RIGHT
        }
        _ => fallback.unwrap_or(SymphoniaChannels::FRONT_LEFT | SymphoniaChannels::FRONT_RIGHT),
    }
}

fn deinterleave_f32_into_buffer(
    interleaved: &[f32],
    channels: usize,
    frames: usize,
    buf: &mut AudioBuffer<f32>,
) {
    buf.clear();
    buf.render_reserved(Some(frames));
    for c in 0..channels {
        let plane = buf.chan_mut(c);
        for (f, dst) in plane.iter_mut().take(frames).enumerate() {
            *dst = interleaved[f * channels + c];
        }
    }
}

impl Decoder for HeAacSymphoniaDecoder {
    fn try_new(params: &CodecParameters, options: &DecoderOptions) -> SymphoniaResult<Self> {
        if params.codec != CODEC_TYPE_AAC {
            return unsupported_error("aac: invalid codec type");
        }

        if let Some(extra) = params.extra_data.as_deref()
            && let Ok(stream_cfg) = aac_config::parse(extra)
            && stream_cfg.sbr
            && stream_cfg.object_type != aac_config::aot::ER_AAC_ELD
        {
            let dec = RustyAacDecoder::with_config_bytes(extra).map_err(|_| {
                SymphoniaError::Unsupported("he-aac: failed to initialize rusty_aac decoder")
            })?;
            let output_rate = dec
                .output_sample_rate()
                .unwrap_or_else(|| stream_cfg.ext_sample_rate.max(stream_cfg.sample_rate));
            let base_ch = stream_cfg.channels().max(1);
            let out_ch = if stream_cfg.ps && base_ch == 1 {
                2
            } else {
                base_ch
            };
            let symphonia_channels = symphonia_channels_for_count(out_ch, params.channels);

            let mut normalized_params = params.clone();
            normalized_params
                .for_codec(CODEC_TYPE_AAC)
                .with_sample_rate(output_rate)
                .with_channels(symphonia_channels);

            let spec = SignalSpec::new(output_rate, symphonia_channels);
            let buf = AudioBuffer::new(INITIAL_HE_AAC_FRAMES, spec);

            return Ok(Self {
                params: normalized_params,
                backend: AacBackend::HeAac {
                    decoder: Mutex::new(dec),
                    config_bytes: extra.to_vec(),
                    buf,
                },
            });
        }

        let inner = SymphoniaAacDecoder::try_new(params, options)?;
        let inner_params = inner.codec_params().clone();
        Ok(Self {
            params: inner_params,
            backend: AacBackend::Symphonia(Box::new(inner)),
        })
    }

    fn supported_codecs() -> &'static [CodecDescriptor] {
        &[support_codec!(
            CODEC_TYPE_AAC,
            "aac",
            "Advanced Audio Coding (AAC-LC / HE-AAC)"
        )]
    }

    fn reset(&mut self) {
        match &mut self.backend {
            AacBackend::Symphonia(inner) => inner.reset(),
            AacBackend::HeAac {
                decoder,
                config_bytes,
                buf,
            } => {
                if let Ok(fresh) = RustyAacDecoder::with_config_bytes(config_bytes) {
                    *Self::decoder_mut(decoder) = fresh;
                }
                buf.clear();
            }
        }
    }

    fn codec_params(&self) -> &CodecParameters {
        match &self.backend {
            AacBackend::Symphonia(inner) => inner.codec_params(),
            AacBackend::HeAac { .. } => &self.params,
        }
    }

    fn decode(&mut self, packet: &Packet) -> SymphoniaResult<AudioBufferRef<'_>> {
        match &mut self.backend {
            AacBackend::Symphonia(inner) => inner.decode(packet),
            AacBackend::HeAac { decoder, buf, .. } => {
                buf.clear();
                let frame = match Self::decoder_mut(decoder).decode(packet.buf(), None) {
                    Ok(frame) => frame,
                    Err(RustyAacError::Again) => return Ok(buf.as_audio_buffer_ref()),
                    Err(_) => return decode_error("he-aac: packet decode failed"),
                };

                let out_ch = frame.channels as usize;
                let out_frames = frame.frames();
                if out_frames == 0 || out_ch == 0 {
                    return Ok(buf.as_audio_buffer_ref());
                }

                if buf.spec().rate != frame.sample_rate
                    || buf.spec().channels.count() != out_ch
                    || buf.capacity() < out_frames
                {
                    let ch_mask = symphonia_channels_for_count(out_ch, self.params.channels);
                    *buf = AudioBuffer::new(
                        (out_frames as u64).max(INITIAL_HE_AAC_FRAMES),
                        SignalSpec::new(frame.sample_rate, ch_mask),
                    );
                }

                deinterleave_f32_into_buffer(&frame.samples, out_ch, out_frames, buf);
                Ok(buf.as_audio_buffer_ref())
            }
        }
    }

    fn finalize(&mut self) -> FinalizeResult {
        match &mut self.backend {
            AacBackend::Symphonia(inner) => inner.finalize(),
            AacBackend::HeAac { .. } => FinalizeResult::default(),
        }
    }

    fn last_decoded(&self) -> AudioBufferRef<'_> {
        match &self.backend {
            AacBackend::Symphonia(inner) => inner.last_decoded(),
            AacBackend::HeAac { buf, .. } => buf.as_audio_buffer_ref(),
        }
    }
}
