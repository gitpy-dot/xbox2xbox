//! zlib, raw DEFLATE and gzip through the pure-Rust `zlib-rs` codec.
//!
//! Decompression is bounded: callers state the largest output they accept, so
//! a corrupt or hostile length stream cannot allocate without a limit. Streams
//! must end exactly at the end of the supplied slice; concatenated members are
//! rejected rather than silently ignoring trailing bytes.

use zlib_rs::{
    DeflateConfig, Inflate, InflateError, InflateFlush, ReturnCode, Status, compress_bound,
    compress_slice,
};

/// Default decompression limit: 64 MiB of output.
pub const DEFAULT_MAX_OUTPUT: usize = 64 << 20;
const SCRATCH_BYTES: usize = 32 << 10;

/// Wrapper carried by a DEFLATE stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Header {
    /// A zlib header and Adler-32 trailer.
    Zlib,
    /// No header or checksum.
    Raw,
    /// A gzip header and CRC-32/ISIZE trailer.
    Gzip,
}

impl Header {
    fn inflate_parameters(self) -> (bool, u8) {
        match self {
            Self::Zlib => (true, 15),
            Self::Raw => (false, 15),
            Self::Gzip => (true, 31),
        }
    }

    fn deflate_window_bits(self) -> i32 {
        match self {
            Self::Zlib => 15,
            Self::Raw => -15,
            Self::Gzip => 31,
        }
    }
}

/// Options for one bounded decompression operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub header: Header,
    /// Maximum decoded bytes. The limit is inclusive.
    pub max_output: usize,
}

impl Options {
    pub const fn new(header: Header, max_output: usize) -> Self {
        Self { header, max_output }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::new(Header::Zlib, DEFAULT_MAX_OUTPUT)
    }
}

/// Errors produced by the zlib wrappers.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("zlib inflate failed: {0:?}")]
    Inflate(InflateError),
    #[error("zlib deflate failed: {0:?}")]
    Deflate(zlib_rs::DeflateError),
    #[error("zlib: {0}")]
    Invalid(&'static str),
    #[error("zlib: decoded output exceeds the {limit}-byte limit")]
    OutputLimit { limit: usize },
    #[error("zlib: stream is truncated or made no progress")]
    Truncated,
    #[error("zlib: {consumed} stream bytes consumed, {total} supplied")]
    Trailing { consumed: usize, total: usize },
    #[error("zlib: cannot allocate {len} bytes")]
    Allocation { len: usize },
}

impl From<InflateError> for Error {
    fn from(error: InflateError) -> Self {
        Self::Inflate(error)
    }
}

impl From<zlib_rs::DeflateError> for Error {
    fn from(error: zlib_rs::DeflateError) -> Self {
        Self::Deflate(error)
    }
}

/// Decompresses one stream, enforcing [`Options::max_output`].
pub fn decompress(input: &[u8], options: Options) -> Result<Vec<u8>, Error> {
    let (expect_header, window_bits) = options.header.inflate_parameters();
    let mut state = Inflate::new(expect_header, window_bits);
    let mut output = Vec::new();
    let mut input_pos = 0usize;
    let mut scratch = [0u8; SCRATCH_BYTES];

    loop {
        let before_in = state.total_in();
        let before_out = state.total_out();
        let remaining = options.max_output.saturating_sub(output.len());
        // A one-byte probe distinguishes an exactly-full valid stream from one
        // that has more output, without growing past the caller's limit.
        let capacity = remaining.clamp(1, SCRATCH_BYTES);
        let status = state.decompress(
            input.get(input_pos..).ok_or(Error::Truncated)?,
            &mut scratch[..capacity],
            InflateFlush::NoFlush,
        )?;
        input_pos = usize::try_from(state.total_in()).map_err(|_| Error::Truncated)?;
        let produced = state
            .total_out()
            .checked_sub(before_out)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(Error::Truncated)?;
        if produced > remaining {
            return Err(Error::OutputLimit {
                limit: options.max_output,
            });
        }
        output
            .try_reserve(produced)
            .map_err(|_| Error::Allocation {
                len: output.len().saturating_add(produced),
            })?;
        output.extend_from_slice(&scratch[..produced]);

        match status {
            Status::StreamEnd => {
                if input_pos != input.len() {
                    return Err(Error::Trailing {
                        consumed: input_pos,
                        total: input.len(),
                    });
                }
                return Ok(output);
            }
            Status::Ok | Status::BufError => {
                let progressed = input_pos
                    != usize::try_from(before_in).map_err(|_| Error::Truncated)?
                    || produced != 0;
                if !progressed {
                    return Err(Error::Truncated);
                }
            }
        }
    }
}

/// Decompresses a zlib-wrapped stream with an explicit output limit.
pub fn decompress_zlib(input: &[u8], max_output: usize) -> Result<Vec<u8>, Error> {
    decompress(input, Options::new(Header::Zlib, max_output))
}

/// Decompresses a raw DEFLATE stream with an explicit output limit.
pub fn decompress_raw(input: &[u8], max_output: usize) -> Result<Vec<u8>, Error> {
    decompress(input, Options::new(Header::Raw, max_output))
}

/// Decompresses a gzip stream with an explicit output limit.
pub fn decompress_gzip(input: &[u8], max_output: usize) -> Result<Vec<u8>, Error> {
    decompress(input, Options::new(Header::Gzip, max_output))
}

/// Compresses bytes with the requested wrapper and compression level.
///
/// Levels are `0..=9`; `-1` selects `zlib-rs`'s default. The result is
/// deterministic for a fixed input, level and wrapper.
pub fn compress(input: &[u8], header: Header, level: i32) -> Result<Vec<u8>, Error> {
    if !(-1..=9).contains(&level) {
        return Err(Error::Invalid("compression level must be -1 or 0..=9"));
    }
    let config = DeflateConfig {
        level,
        window_bits: header.deflate_window_bits(),
        ..DeflateConfig::new(level)
    };
    // `compress_bound` includes a zlib wrapper. The extra bytes cover gzip's
    // larger optional header/trailer and make the bound safe for every wrapper.
    let bound = compress_bound(input.len())
        .checked_add(32)
        .ok_or(Error::Allocation { len: usize::MAX })?;
    if bound < input.len() {
        return Err(Error::Allocation { len: bound });
    }
    let mut storage = Vec::new();
    storage
        .try_reserve_exact(bound)
        .map_err(|_| Error::Allocation { len: bound })?;
    storage.resize(bound, 0);
    let packed_len;
    {
        let (packed, code) = compress_slice(&mut storage, input, config);
        packed_len = packed.len();
        match code {
            ReturnCode::Ok => {}
            ReturnCode::BufError => {
                return Err(Error::Invalid("compression output buffer was too small"));
            }
            other => {
                return Err(Error::Invalid(match other {
                    ReturnCode::StreamError => "compressor entered an invalid state",
                    ReturnCode::DataError => "compressor rejected the input",
                    ReturnCode::MemError => "compressor could not allocate",
                    ReturnCode::NeedDict => "compressor unexpectedly requested a dictionary",
                    ReturnCode::ErrNo => "compressor reported a file error",
                    ReturnCode::VersionError => "compressor library version mismatch",
                    ReturnCode::StreamEnd | ReturnCode::Ok | ReturnCode::BufError => unreachable!(),
                }));
            }
        }
    }
    storage.truncate(packed_len);
    Ok(storage)
}

/// Adler-32 of `input`, starting from the standard initial value.
pub fn adler32(input: &[u8]) -> u32 {
    zlib_rs::adler32::adler32(1, input)
}

/// CRC-32/ISO-HDLC of `input`, starting from the standard initial value.
pub fn crc32(input: &[u8]) -> u32 {
    zlib_rs::crc32::crc32(0, input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, mut state: u64) -> Vec<u8> {
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    #[test]
    fn round_trips_every_wrapper_and_level() {
        let inputs = [
            Vec::new(),
            b"hello".to_vec(),
            (0u8..=255).collect(),
            vec![0xA5; 100_000],
            noise(65_537, 0x9E37_79B9_7F4A_7C15),
        ];
        for header in [Header::Zlib, Header::Raw, Header::Gzip] {
            for level in [-1, 0, 6, 9] {
                for input in &inputs {
                    let packed = compress(input, header, level).unwrap();
                    let unpacked =
                        decompress(&packed, Options::new(header, input.len().max(1))).unwrap();
                    assert_eq!(&unpacked, input, "{header:?}, level {level}");
                    assert_eq!(
                        packed,
                        compress(input, header, level).unwrap(),
                        "compression must be deterministic"
                    );
                }
            }
        }
    }

    #[test]
    fn output_limit_is_inclusive_and_bounded() {
        let input = vec![0u8; 1 << 20];
        for header in [Header::Zlib, Header::Raw, Header::Gzip] {
            let packed = compress(&input, header, 9).unwrap();
            assert_eq!(
                decompress(&packed, Options::new(header, input.len() - 1)),
                Err(Error::OutputLimit {
                    limit: input.len() - 1
                })
            );
            assert_eq!(
                decompress(&packed, Options::new(header, 4096)),
                Err(Error::OutputLimit { limit: 4096 })
            );
            assert_eq!(
                decompress(&packed, Options::new(header, input.len())).unwrap(),
                input
            );
        }
    }

    #[test]
    fn exact_zero_limit_accepts_only_empty_output() {
        for header in [Header::Zlib, Header::Raw, Header::Gzip] {
            let empty = compress(&[], header, 6).unwrap();
            assert!(
                decompress(&empty, Options::new(header, 0))
                    .unwrap()
                    .is_empty()
            );
            let one = compress(b"x", header, 6).unwrap();
            assert!(matches!(
                decompress(&one, Options::new(header, 0)),
                Err(Error::OutputLimit { limit: 0 })
            ));
        }
    }

    #[test]
    fn truncation_and_trailing_bytes_are_rejected() {
        let plain = b"truncation test payload".repeat(32);
        for header in [Header::Zlib, Header::Raw, Header::Gzip] {
            let packed = compress(&plain, header, 6).unwrap();
            for cut in 0..packed.len() {
                assert!(
                    decompress(&packed[..cut], Options::new(header, plain.len())).is_err(),
                    "{header:?} accepted prefix of {cut} bytes"
                );
            }
            let mut trailing = packed.clone();
            trailing.push(0);
            assert!(matches!(
                decompress(&trailing, Options::new(header, plain.len())),
                Err(Error::Trailing { .. })
            ));
        }
    }

    #[test]
    fn checksum_corruption_is_rejected() {
        let plain = b"checksum coverage".repeat(100);
        for header in [Header::Zlib, Header::Gzip] {
            let mut packed = compress(&plain, header, 6).unwrap();
            let last = packed.len() - 1;
            packed[last] ^= 0x40;
            assert!(decompress(&packed, Options::new(header, plain.len())).is_err());
        }
    }

    #[test]
    fn malformed_inputs_return_errors_without_panicking() {
        for len in 0..128 {
            let bytes = noise(len, 0xD1B5_4A32_D192_ED03 ^ len as u64);
            for header in [Header::Zlib, Header::Raw, Header::Gzip] {
                let _ = decompress(&bytes, Options::new(header, 4096));
            }
        }
        for len in [0, 1, 2, 7, 31, 255, 4096] {
            let _ = decompress(
                &noise(len, 0x94D0_49BB_1331_11EB),
                Options::new(Header::Zlib, 1 << 20),
            );
        }
    }

    #[test]
    fn checksums_match_standard_vectors() {
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(b""), 1);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn invalid_compression_settings_are_rejected() {
        for level in [-2, 10, i32::MIN, i32::MAX] {
            assert!(matches!(
                compress(b"x", Header::Zlib, level),
                Err(Error::Invalid(_))
            ));
        }
    }
}
