//! Platform data formats shared by all Xbox Series titles.
//!
//! Every module is pure: bytes in, bytes out, no I/O. Tiling and detiling,
//! BCPack decoding (with the one committed constant-table exception), XMA2
//! voice decoding; zlib and Opus live in the audio and pipeline paths.
//!
//! Built out in phase 3 (see AGENTS.md).
