//! Everything specific to one title: build identifiers, engine shader
//! databases, and the per-build sites our hooks and renderer ports are
//! placed at.
//!
//! This is the only crate allowed to contain title-specific knowledge;
//! platform crates receive site descriptions and never check a title name.
//! What may be stored here is bounded by the asset policy: hashes, our own
//! labels, offsets and byte signatures -- never game code, assets or data.
//!
//! Built out with the title (see AGENTS.md).
