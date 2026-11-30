//! Everything specific to one title: build identifiers, engine container
//! foundations, synthetic replay, and the per-build sites our hooks and
//! renderer ports are placed at.
//!
//! This is the only crate allowed to contain title-specific knowledge;
//! platform crates receive site descriptions and never check a title name.
//! What may be stored here is bounded by the asset policy: hashes, our own
//! labels, offsets and byte signatures -- never game code, assets or data.
//!
//! The build registry is empty until the user supplies an executable. Known
//! builds can require a sibling startup-archive header gate before execution.
//! SGD5 records support bounded raw-DEFLATE inflation; the synthetic replay model
//! is deliberately not a GPU or D3D12 replay engine.

mod build;
mod replay;
mod sgd5;
mod sites;

pub use build::{
    BuildError, KNOWN_BUILDS, KnownBuild, StartupArchive, check_startup_archive, hash_image,
    identify, identify_in, is_blake3_hex, validate_known_builds,
};
pub use replay::{Command, Frame, Recording, ReplayError};
pub use sgd5::{MAGIC, RECORD_MARKER, Record, Sgd5Error, is_sgd5, records};
pub use sites::{
    DESCRIPTOR_STORE_COUNT, Patch, ResolvedSite, Signature, Site, SiteError, SiteKind, SiteLocator,
    SiteSet,
};
