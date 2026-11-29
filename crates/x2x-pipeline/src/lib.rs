//! Offline conversion of the user's game data into host formats.
//!
//! The unit of work is `Converter`: bytes in, bytes out, deterministic.
//! Results live in a content-addressed cache keyed by converter id, converter
//! version and input bytes, so a rerun after a game or converter change only
//! redoes what changed.
//!
//! Built out in phase 3 (see AGENTS.md).
