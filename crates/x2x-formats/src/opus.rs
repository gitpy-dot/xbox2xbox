//! Opus decoding through the pure-Rust `opus-pure` codec.
//!
//! Two paths are provided: stateful decoding of raw packets, where the caller
//! supplies the stream's rate and channel count, and decoding of a complete
//! Ogg Opus stream. The Ogg path honours the identification header's output
//! gain and, by default, applies RFC 7845 pre-skip and end-trim. Mapping family
//! 1 (Vorbis surround) is decoded with a multistream decoder; custom mappings
//! are rejected explicitly instead of being decoded as mono or stereo.

use std::io::Cursor;

use opus_pure::{
    ChannelLayout, MAX_PACKET_SAMPLES, OggOpusReader, OpusDecoder, OpusHead, OpusMSDecoder, Trim,
};

/// Largest channel count supported by the Opus multistream mapping.
const MAX_CHANNELS: usize = 8;

/// Default Ogg output limit, in sample frames per channel.
pub const DEFAULT_MAX_FRAMES: usize = 16 << 20;

/// Errors produced by the Opus wrappers.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Codec(#[from] opus_pure::Error),
    #[error("Opus: mapping family {family} with {channels} channels is unsupported")]
    UnsupportedMapping { family: u8, channels: u8 },
    #[error("Opus: decoded output exceeds the {limit}-frame limit")]
    OutputLimit { limit: usize },
    #[error("Opus: output buffer needs {needed} samples, got {provided}")]
    OutputTooSmall { needed: usize, provided: usize },
    #[error("Opus: cannot allocate {len} samples")]
    Allocation { len: usize },
    #[error("Opus: decoder reported an inconsistent sample count")]
    SampleCount,
}

/// Stateful decoder for one raw Opus stream.
#[derive(Debug)]
pub struct Decoder {
    inner: Inner,
    sample_rate: u32,
    channels: usize,
    scratch: Vec<i16>,
    stream_scratch: Vec<i16>,
}

#[derive(Debug)]
enum Inner {
    Plain(Box<OpusDecoder>),
    Multi(OpusMSDecoder),
}

impl Decoder {
    /// Creates a decoder producing interleaved signed 16-bit PCM.
    ///
    /// Mono and stereo use a plain decoder. Three through eight channels use
    /// the standard mapping-family-1 multistream layout.
    pub fn new(sample_rate: u32, channels: usize) -> Result<Self, Error> {
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(opus_pure::Error::InvalidArgument(
                "Opus raw decoding supports 1 through 8 channels",
            )
            .into());
        }
        let rate = i32::try_from(sample_rate)
            .map_err(|_| opus_pure::Error::InvalidArgument("sample rate does not fit i32"))?;
        let inner = if channels <= 2 {
            Inner::Plain(Box::new(OpusDecoder::new(rate, channels)?))
        } else {
            Inner::Multi(OpusMSDecoder::new(rate, channels, 1)?)
        };
        Ok(Self {
            inner,
            sample_rate,
            channels,
            scratch: Vec::new(),
            stream_scratch: Vec::new(),
        })
    }

    fn from_head(head: &OpusHead, sample_rate: u32) -> Result<Self, Error> {
        let channels = usize::from(head.channel_count);
        match head.mapping_family {
            0 => {
                let rate = i32::try_from(sample_rate).map_err(|_| {
                    opus_pure::Error::InvalidArgument("sample rate does not fit i32")
                })?;
                Ok(Self {
                    inner: Inner::Plain(Box::new(head.decoder(rate)?)),
                    sample_rate,
                    channels,
                    scratch: Vec::new(),
                    stream_scratch: Vec::new(),
                })
            }
            1 => {
                let expected = ChannelLayout::surround(channels, 1)?;
                if usize::from(head.stream_count) != expected.nb_streams
                    || usize::from(head.coupled_count) != expected.nb_coupled_streams
                    || head.channel_mapping != expected.mapping
                {
                    return Err(opus_pure::Error::InvalidArgument(
                        "Opus mapping family 1 does not use the standard channel layout",
                    )
                    .into());
                }
                let rate = i32::try_from(sample_rate).map_err(|_| {
                    opus_pure::Error::InvalidArgument("sample rate does not fit i32")
                })?;
                let mut inner = OpusMSDecoder::new(rate, channels, 1)?;
                for stream in inner.streams_mut() {
                    stream.gain_q8 = i32::from(head.output_gain_q8);
                }
                Ok(Self {
                    inner: Inner::Multi(inner),
                    sample_rate,
                    channels,
                    scratch: Vec::new(),
                    stream_scratch: Vec::new(),
                })
            }
            family => Err(Error::UnsupportedMapping {
                family,
                channels: head.channel_count,
            }),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes one packet and appends interleaved PCM to `output`.
    ///
    /// Returns the number of sample frames per channel appended. Empty packets
    /// are not accepted here because their duration cannot be inferred; use
    /// [`Self::decode_loss`] for packet-loss concealment.
    pub fn decode(&mut self, packet: &[u8], output: &mut Vec<i16>) -> Result<usize, Error> {
        let frames = packet_samples(packet, self.sample_rate)?;
        self.decode_with_frames(packet, frames, output)
    }

    /// Conceals a lost packet of `frames` sample frames per channel.
    pub fn decode_loss(&mut self, frames: usize, output: &mut Vec<i16>) -> Result<usize, Error> {
        if frames > MAX_PACKET_SAMPLES {
            return Err(opus_pure::Error::InvalidArgument(
                "packet loss exceeds the 120 ms Opus limit",
            )
            .into());
        }
        self.decode_with_frames(&[], frames, output)
    }

    fn decode_with_frames(
        &mut self,
        packet: &[u8],
        frames: usize,
        output: &mut Vec<i16>,
    ) -> Result<usize, Error> {
        let samples = frames
            .checked_mul(self.channels)
            .ok_or(Error::Allocation { len: usize::MAX })?;
        output.try_reserve(samples).map_err(|_| Error::Allocation {
            len: output.len().saturating_add(samples),
        })?;
        let decoded = self.decode_scratch(packet, frames)?;
        let written = decoded
            .checked_mul(self.channels)
            .ok_or(Error::SampleCount)?;
        output.extend_from_slice(&self.scratch[..written]);
        Ok(decoded)
    }

    fn decode_scratch(&mut self, packet: &[u8], frames: usize) -> Result<usize, Error> {
        let samples = frames
            .checked_mul(self.channels)
            .ok_or(Error::Allocation { len: usize::MAX })?;
        if self.scratch.len() < samples {
            self.scratch
                .try_reserve(samples - self.scratch.len())
                .map_err(|_| Error::Allocation { len: samples })?;
            self.scratch.resize(samples, 0);
        }
        let decoded = match &mut self.inner {
            Inner::Plain(decoder) => decoder
                .decode_s16(packet, frames, &mut self.scratch)
                .map_err(Error::from),
            Inner::Multi(decoder) if packet.is_empty() => decode_multistream_loss(
                decoder,
                frames,
                &mut self.scratch,
                &mut self.stream_scratch,
            ),
            Inner::Multi(decoder) => decoder
                .decode_s16(packet, frames, &mut self.scratch)
                .map_err(Error::from),
        }?;
        if decoded > frames {
            return Err(Error::SampleCount);
        }
        Ok(decoded)
    }

    /// Clears codec history so the next packet starts a fresh stream.
    pub fn reset(&mut self) -> Result<(), Error> {
        match &mut self.inner {
            Inner::Plain(decoder) => decoder.reset_state()?,
            Inner::Multi(decoder) => decoder.reset_state()?,
        }
        Ok(())
    }
}

/// Conceals loss in each multistream decoder and remuxes the interleaved PCM.
///
/// `opus-pure`'s packet splitter cannot frame an empty self-delimited stream,
/// so its multistream decode entry point rejects packet loss. Driving the
/// underlying decoders directly is the same operation libopus performs.
fn decode_multistream_loss(
    decoder: &mut OpusMSDecoder,
    frames: usize,
    output: &mut [i16],
    stream_scratch: &mut Vec<i16>,
) -> Result<usize, Error> {
    let layout = decoder.layout().clone();
    let channels = layout.nb_channels;
    let samples = frames
        .checked_mul(channels)
        .ok_or(Error::Allocation { len: usize::MAX })?;
    if output.len() < samples {
        return Err(Error::OutputTooSmall {
            needed: samples,
            provided: output.len(),
        });
    }
    output[..samples].fill(0);

    for (stream_index, stream) in decoder.streams_mut().iter_mut().enumerate() {
        let coupled = stream_index < layout.nb_coupled_streams;
        let stream_channels = if coupled { 2 } else { 1 };
        let stream_samples = frames
            .checked_mul(stream_channels)
            .ok_or(Error::Allocation { len: usize::MAX })?;
        if stream_scratch.len() < stream_samples {
            stream_scratch
                .try_reserve(stream_samples - stream_scratch.len())
                .map_err(|_| Error::Allocation {
                    len: stream_samples,
                })?;
            stream_scratch.resize(stream_samples, 0);
        }
        if stream.decode_s16(&[], frames, stream_scratch)? != frames {
            return Err(Error::SampleCount);
        }

        for (output_channel, &target) in layout.mapping.iter().enumerate() {
            let target = usize::from(target);
            let component = if coupled {
                if target == stream_index * 2 {
                    Some(0)
                } else if target == stream_index * 2 + 1 {
                    Some(1)
                } else {
                    None
                }
            } else if target == stream_index + layout.nb_coupled_streams {
                Some(0)
            } else {
                None
            };
            let Some(component) = component else {
                continue;
            };
            for frame in 0..frames {
                output[frame * channels + output_channel] =
                    stream_scratch[frame * stream_channels + component];
            }
        }
    }
    Ok(frames)
}

/// Returns the decoded sample frames per channel described by a raw packet.
pub fn packet_samples(packet: &[u8], sample_rate: u32) -> Result<usize, Error> {
    let rate = i32::try_from(sample_rate)
        .map_err(|_| opus_pure::Error::InvalidArgument("sample rate does not fit i32"))?;
    Ok(opus_pure::packet::samples(packet, rate)?)
}

/// Options for decoding a complete Ogg Opus stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OggOptions {
    /// Output rate: 8000, 12000, 16000, 24000 or 48000.
    pub sample_rate: u32,
    /// Maximum output sample frames per channel. The limit is inclusive.
    pub max_frames: usize,
    /// Apply the header's pre-skip and the final granule's end-trim.
    pub trim: bool,
}

impl OggOptions {
    pub const fn new(sample_rate: u32, max_frames: usize) -> Self {
        Self {
            sample_rate,
            max_frames,
            trim: true,
        }
    }
}

impl Default for OggOptions {
    fn default() -> Self {
        Self::new(48_000, DEFAULT_MAX_FRAMES)
    }
}

/// PCM and stream metadata decoded from Ogg Opus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedStream {
    /// Interleaved signed 16-bit PCM.
    pub pcm: Vec<i16>,
    pub sample_rate: u32,
    pub channels: usize,
    pub packets: usize,
    pub pre_skip: u16,
    pub input_sample_rate: u32,
    pub output_gain_q8: i16,
}

/// Decodes one complete Ogg Opus stream from bytes.
pub fn decode_ogg(input: &[u8], options: OggOptions) -> Result<DecodedStream, Error> {
    let mut reader = OggOpusReader::new(Cursor::new(input))?;
    let head = reader.head().clone();
    let mut decoder = Decoder::from_head(&head, options.sample_rate)?;
    let channels = decoder.channels();
    let mut trim = options
        .trim
        .then(|| Trim::new(&head, decoder.sample_rate as i32, channels))
        .transpose()?;
    let mut pcm = Vec::new();
    let mut packets = 0usize;
    let mut packet = opus_pure::OggPacket::default();
    while reader.read_packet_into(&mut packet)? {
        let decoded = decoder.decode_scratch(&packet.data, MAX_PACKET_SAMPLES)?;
        let decoded_samples = decoded.checked_mul(channels).ok_or(Error::SampleCount)?;
        let decoded = &decoder.scratch[..decoded_samples];
        let kept = trim
            .as_mut()
            .map_or(decoded, |trim| trim.keep(&packet, decoded));
        let kept_frames = kept.len() / channels;
        let total_frames = pcm
            .len()
            .checked_div(channels)
            .and_then(|frames| frames.checked_add(kept_frames))
            .ok_or(Error::OutputLimit {
                limit: options.max_frames,
            })?;
        if total_frames > options.max_frames {
            return Err(Error::OutputLimit {
                limit: options.max_frames,
            });
        }
        pcm.try_reserve(kept.len()).map_err(|_| Error::Allocation {
            len: pcm.len().saturating_add(kept.len()),
        })?;
        pcm.extend_from_slice(kept);
        packets += 1;
    }

    Ok(DecodedStream {
        pcm,
        sample_rate: options.sample_rate,
        channels,
        packets,
        pre_skip: head.pre_skip,
        input_sample_rate: head.input_sample_rate,
        output_gain_q8: head.output_gain_q8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{
        Application, MAX_PACKET_BYTES, OggOpusWriter, OpusEncoder, OpusHead, OpusMSEncoder,
    };

    fn signal(frames: usize, channels: usize) -> Vec<i16> {
        (0..frames * channels)
            .map(|i| {
                let frame = i / channels;
                ((frame as i32 * 193 + i as i32 * 17) % 20_000 - 10_000) as i16
            })
            .collect()
    }

    fn encode_packet(encoder: &mut OpusEncoder, pcm: &[i16], channels: usize) -> Vec<u8> {
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let frames = pcm.len() / channels;
        let n = encoder.encode_s16(pcm, frames, &mut packet).unwrap();
        packet.truncate(n);
        packet
    }

    fn encode_multistream_packet(
        encoder: &mut OpusMSEncoder,
        pcm: &[i16],
        channels: usize,
    ) -> Vec<u8> {
        let mut packet = vec![0u8; MAX_PACKET_BYTES];
        let frames = pcm.len() / channels;
        let n = encoder.encode_s16(pcm, frames, &mut packet).unwrap();
        packet.truncate(n);
        packet
    }

    fn ogg_stream(channels: usize, real_frames: usize) -> Vec<u8> {
        let frame = 960;
        let mut encoder = OpusEncoder::new(48_000, channels, Application::Audio).unwrap();
        let head = OpusHead::for_encoder(&encoder, 48_000);
        let lookahead = head.pre_skip as usize;
        let packets = (real_frames + lookahead).div_ceil(frame);
        let final_granule = lookahead as u64 + real_frames as u64;
        let mut writer = OggOpusWriter::new(Vec::new(), head.clone()).unwrap();
        let mut pcm = signal(real_frames + lookahead, channels);
        // The encoder emits whole 20 ms packets. Zero-pad the final packet;
        // RFC 7845 end-trim removes those samples below.
        pcm.resize(packets * frame * channels, 0);
        for i in 0..packets {
            let start = i * frame * channels;
            let block = &pcm[start..start + frame * channels];
            let packet = encode_packet(&mut encoder, block, channels);
            if i + 1 == packets {
                let duration = final_granule - writer.granule() as u64;
                writer
                    .write_packet_with_duration(&packet, duration as u32)
                    .unwrap();
            } else {
                writer.write_packet(&packet).unwrap();
            }
        }
        writer.finish().unwrap()
    }

    fn ogg_multistream_stream(channels: usize, real_frames: usize, output_gain_q8: i16) -> Vec<u8> {
        let frame = 960;
        let mut encoder = OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
        let mut head = OpusHead::for_ms_encoder(&encoder, 48_000);
        head.output_gain_q8 = output_gain_q8;
        let lookahead = head.pre_skip as usize;
        let packets = (real_frames + lookahead).div_ceil(frame);
        let final_granule = lookahead as u64 + real_frames as u64;
        let mut writer = OggOpusWriter::new(Vec::new(), head).unwrap();
        let mut pcm = signal(real_frames + lookahead, channels);
        // The encoder emits whole 20 ms packets. Zero-pad the final packet;
        // RFC 7845 end-trim removes those samples below.
        pcm.resize(packets * frame * channels, 0);
        for i in 0..packets {
            let start = i * frame * channels;
            let block = &pcm[start..start + frame * channels];
            let packet = encode_multistream_packet(&mut encoder, block, channels);
            if i + 1 == packets {
                let duration = final_granule - writer.granule() as u64;
                writer
                    .write_packet_with_duration(&packet, duration as u32)
                    .unwrap();
            } else {
                writer.write_packet(&packet).unwrap();
            }
        }
        writer.finish().unwrap()
    }

    #[test]
    fn raw_packets_decode_deterministically() {
        for channels in 1..=MAX_CHANNELS {
            let packet = if channels <= 2 {
                let mut encoder = OpusEncoder::new(48_000, channels, Application::Audio).unwrap();
                encode_packet(&mut encoder, &signal(960, channels), channels)
            } else {
                let mut encoder =
                    OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
                encode_multistream_packet(&mut encoder, &signal(960, channels), channels)
            };
            let mut first = Decoder::new(48_000, channels).unwrap();
            let mut a = Vec::new();
            let mut b = Vec::new();
            assert_eq!(first.decode(&packet, &mut a).unwrap(), 960);
            first.reset().unwrap();
            assert_eq!(first.decode(&packet, &mut b).unwrap(), 960);
            assert_eq!(a, b);
            assert_eq!(a.len(), 960 * channels);
            assert!(a.iter().any(|&sample| sample != 0));
        }
    }

    #[test]
    fn multichannel_packets_match_the_direct_decoder() {
        for channels in 3..=MAX_CHANNELS {
            let mut encoder = OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
            let packet = encode_multistream_packet(&mut encoder, &signal(960, channels), channels);
            let mut direct = OpusMSDecoder::new(48_000, channels, 1).unwrap();
            let mut expected = vec![0i16; 960 * channels];
            let frames = direct.decode_s16(&packet, 960, &mut expected).unwrap();
            assert_eq!(frames, 960);

            let mut decoder = Decoder::new(48_000, channels).unwrap();
            let mut actual = vec![1234i16];
            assert_eq!(decoder.decode(&packet, &mut actual).unwrap(), frames);
            assert_eq!(&actual[1..], expected);
            assert_eq!(actual[0], 1234);
            assert_eq!(decoder.sample_rate(), 48_000);
            assert_eq!(decoder.channels(), channels);
        }
    }

    #[test]
    fn raw_decoder_resamples() {
        for channels in [1, 6] {
            let packet = if channels == 1 {
                let mut encoder = OpusEncoder::new(48_000, channels, Application::Audio).unwrap();
                encode_packet(&mut encoder, &signal(960, channels), channels)
            } else {
                let mut encoder =
                    OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
                encode_multistream_packet(&mut encoder, &signal(960, channels), channels)
            };
            for (rate, frames) in [(8_000, 160), (12_000, 240), (16_000, 320), (24_000, 480)] {
                let mut decoder = Decoder::new(rate, channels).unwrap();
                let mut pcm = Vec::new();
                assert_eq!(decoder.decode(&packet, &mut pcm).unwrap(), frames);
                assert_eq!(pcm.len(), frames * channels);
            }
        }
    }

    #[test]
    fn packet_loss_concealment_has_explicit_duration() {
        for channels in [1, 2, 6] {
            let mut decoder = Decoder::new(48_000, channels).unwrap();
            let mut pcm = Vec::new();
            assert_eq!(decoder.decode_loss(960, &mut pcm).unwrap(), 960);
            assert_eq!(pcm, vec![0i16; 960 * channels]);
            assert!(
                decoder
                    .decode_loss(MAX_PACKET_SAMPLES + 1, &mut pcm)
                    .is_err()
            );
            assert!(decoder.decode(&[], &mut pcm).is_err());
        }
    }

    #[test]
    fn malformed_packets_are_rejected_without_panicking() {
        let malformed = [
            &[][..],
            &[0xF8, 3][..],
            &[0xF8, 3, 0][..],
            &[0xF8, 3, 48][..],
            &[0xFF, 0, 0, 0][..],
        ];
        for packet in malformed {
            // Duration parsing intentionally validates the TOC, not the
            // entropy-coded payload. Full decoding below validates both.
            let _ = packet_samples(packet, 48_000);
            for channels in [1, 6] {
                let mut decoder = Decoder::new(48_000, channels).unwrap();
                let mut pcm = Vec::new();
                if decoder.decode(packet, &mut pcm).is_err() {
                    assert!(pcm.is_empty());
                }
            }
        }
        let mut state = 0x243F_6A88_85A3_08D3u64;
        for len in 0..96 {
            let packet: Vec<u8> = (0..len)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state as u8
                })
                .collect();
            let _ = packet_samples(&packet, 48_000);
            for channels in [1, 6] {
                let _ = Decoder::new(48_000, channels)
                    .unwrap()
                    .decode(&packet, &mut Vec::new());
            }
        }
    }

    #[test]
    fn invalid_decoder_configuration_is_rejected() {
        for rate in [0, 44_100, 96_000, u32::MAX] {
            assert!(Decoder::new(rate, 1).is_err());
        }
        for channels in [0, MAX_CHANNELS + 1, usize::MAX] {
            assert!(Decoder::new(48_000, channels).is_err());
        }
    }

    #[test]
    fn ogg_decode_applies_pre_skip_and_end_trim() {
        for channels in [1, 2] {
            let real_frames = 960 * 4 + 333;
            let stream = ogg_stream(channels, real_frames);
            let decoded = decode_ogg(&stream, OggOptions::new(48_000, real_frames + 1)).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
            assert_eq!(decoded.channels, channels);
            assert_eq!(decoded.pcm.len(), real_frames * channels);
            assert_eq!(decoded.input_sample_rate, 48_000);
            assert_eq!(
                decoded.pre_skip,
                OpusHead::new(channels as u8, 48_000).unwrap().pre_skip
            );
            assert!(decoded.packets >= 5);
            assert!(decoded.pcm.iter().any(|&sample| sample != 0));

            let untrimmed = decode_ogg(
                &stream,
                OggOptions {
                    trim: false,
                    ..OggOptions::new(48_000, real_frames * 2)
                },
            )
            .unwrap();
            assert!(untrimmed.pcm.len() > decoded.pcm.len());
        }
    }

    #[test]
    fn ogg_family_one_decodes_every_standard_layout() {
        for channels in 1..=MAX_CHANNELS {
            let real_frames = 960 * 3 + 333;
            let stream = ogg_multistream_stream(channels, real_frames, 0);
            let decoded = decode_ogg(&stream, OggOptions::new(48_000, real_frames + 1)).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
            assert_eq!(decoded.channels, channels);
            assert_eq!(decoded.pcm.len(), real_frames * channels);
            assert_eq!(decoded.input_sample_rate, 48_000);
            assert_eq!(decoded.pre_skip, 312);
            assert!(decoded.packets >= 4);
            assert!(decoded.pcm.iter().any(|&sample| sample != 0));

            let untrimmed = decode_ogg(
                &stream,
                OggOptions {
                    trim: false,
                    ..OggOptions::new(48_000, real_frames * 2)
                },
            )
            .unwrap();
            assert!(untrimmed.pcm.len() > decoded.pcm.len());
            assert!(decode_ogg(&stream, OggOptions::new(48_000, 100)).is_err());
        }
    }

    #[test]
    fn ogg_family_one_applies_gain_to_every_stream() {
        let channels = 6;
        let real_frames = 960 * 2;
        let gained_stream = ogg_multistream_stream(channels, real_frames, 768);
        let unity_stream = ogg_multistream_stream(channels, real_frames, 0);
        let options = OggOptions {
            trim: false,
            ..OggOptions::new(48_000, real_frames * 3)
        };
        let gained = decode_ogg(&gained_stream, options).unwrap();
        let unity = decode_ogg(&unity_stream, options).unwrap();
        assert_eq!(gained.output_gain_q8, 768);
        assert_eq!(gained.pcm.len(), unity.pcm.len());
        assert_ne!(gained.pcm, unity.pcm);
        let energy = |pcm: &[i16]| {
            pcm.iter()
                .map(|&sample| {
                    let sample = i64::from(sample);
                    sample * sample
                })
                .sum::<i64>()
        };
        assert!(energy(&gained.pcm) > energy(&unity.pcm));

        let encoder = OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
        let mut head = OpusHead::for_ms_encoder(&encoder, 48_000);
        head.output_gain_q8 = 768;
        let decoder = Decoder::from_head(&head, 48_000).unwrap();
        let Inner::Multi(multistream) = &decoder.inner else {
            panic!("family 1 did not select the multistream decoder");
        };
        assert!(multistream.streams().len() > 1);
        assert!(
            multistream
                .streams()
                .iter()
                .all(|stream| stream.gain_q8 == i32::from(head.output_gain_q8))
        );
    }

    #[test]
    fn ogg_family_one_rejects_nonstandard_and_custom_layouts() {
        let channels = 6;
        let mut encoder = OpusMSEncoder::new(48_000, channels, 1, Application::Audio).unwrap();
        let head = OpusHead::for_ms_encoder(&encoder, 48_000);
        let packet = encode_multistream_packet(&mut encoder, &signal(960, channels), channels);

        let mut wrong_streams = head.clone();
        wrong_streams.stream_count += 1;
        let mut writer = OggOpusWriter::new(Vec::new(), wrong_streams).unwrap();
        writer.write_packet(&packet).unwrap();
        let stream = writer.finish().unwrap();
        assert!(decode_ogg(&stream, OggOptions::default()).is_err());

        let mut wrong_mapping = head.clone();
        wrong_mapping.channel_mapping.swap(0, 1);
        let mut writer = OggOpusWriter::new(Vec::new(), wrong_mapping).unwrap();
        writer.write_packet(&packet).unwrap();
        let stream = writer.finish().unwrap();
        assert!(decode_ogg(&stream, OggOptions::default()).is_err());

        let mut custom = head.clone();
        custom.mapping_family = 255;
        let mut writer = OggOpusWriter::new(Vec::new(), custom).unwrap();
        writer.write_packet(&packet).unwrap();
        let stream = writer.finish().unwrap();
        assert!(matches!(
            decode_ogg(&stream, OggOptions::default()),
            Err(Error::UnsupportedMapping { family: 255, .. })
        ));
    }

    #[test]
    fn ogg_output_limit_is_enforced_before_allocation() {
        let stream = ogg_stream(2, 960 * 3);
        let error = decode_ogg(&stream, OggOptions::new(48_000, 100)).unwrap_err();
        assert!(matches!(error, Error::OutputLimit { limit: 100 }));
        assert!(decode_ogg(&stream, OggOptions::new(48_000, 0)).is_err());
    }

    #[test]
    fn ogg_resampling_changes_frame_count() {
        for channels in [1, 6] {
            let stream = if channels == 1 {
                ogg_stream(channels, 960 * 2)
            } else {
                ogg_multistream_stream(channels, 960 * 2, 0)
            };
            let decoded = decode_ogg(&stream, OggOptions::new(24_000, 10_000)).unwrap();
            assert_eq!(decoded.sample_rate, 24_000);
            assert_eq!(decoded.channels, channels);
            assert_eq!(decoded.pcm.len(), 960 * 2 / 2 * channels);
        }
    }

    #[test]
    fn malformed_ogg_inputs_return_errors_without_panicking() {
        let valid = ogg_stream(1, 960);
        for cut in 0..valid.len().min(256) {
            let _ = decode_ogg(&valid[..cut], OggOptions::default());
        }
        for len in 0..128 {
            let bytes: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(73).wrapping_add(19))
                .collect();
            assert!(decode_ogg(&bytes, OggOptions::default()).is_err());
        }
        let mut corrupt = valid.clone();
        let middle = corrupt.len() / 2;
        corrupt[middle] ^= 1;
        assert!(decode_ogg(&corrupt, OggOptions::default()).is_err());
    }

    #[test]
    fn empty_ogg_stream_is_rejected() {
        assert!(decode_ogg(&[], OggOptions::default()).is_err());
    }
}
