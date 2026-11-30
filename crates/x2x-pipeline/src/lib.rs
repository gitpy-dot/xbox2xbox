//! Offline conversion of the user's game data into host formats.
//!
//! The unit of work is [`Converter`]: bytes in, bytes out, deterministic.
//! Results live in a content-addressed [`Cache`] keyed by converter id,
//! converter version and input bytes. Cache roots and every destination are
//! checked with [`x2x_core::ensure_outside_repo`], and completed outputs are
//! published atomically so readers never observe a partial file.

mod cache;

pub use cache::{Cache, CacheKey};

/// A deterministic transformation of one input into one output.
pub trait Converter: Send + Sync {
    /// Stable identifier, for example `texture.detile`. Part of the cache key.
    fn id(&self) -> &'static str;
    /// Bump whenever the output for a given input changes.
    fn version(&self) -> u32;
    /// Convert the input. Equal keys must always produce equal output bytes.
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>>;
}
