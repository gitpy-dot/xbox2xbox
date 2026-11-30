//! Platform data formats shared by all Xbox Series titles.
//!
//! Every module is pure: bytes in, bytes out, no I/O. The texture, BCPack and
//! XMA2 implementations are ported from the GPL-3.0-or-later
//! VIctory-7900XTX `victory-formats` crate; their upstream notices are kept in
//! the modules. zlib and Opus use the pure-Rust `zlib-rs` and `opus-pure`
//! crates. The committed BCPack table blob is the sole owner-approved binary
//! exception documented in `docs/asset-policy.md`.

pub mod bcpack;
pub mod opus;
pub mod texture;
pub mod xma;
pub mod zlib;
