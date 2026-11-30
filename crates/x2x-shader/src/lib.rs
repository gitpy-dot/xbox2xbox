//! Console shaders to host shaders.
//!
//! This crate implements the CPU-checkable front end of translation: DXBC and
//! DXIL/XDAT/xbop container inspection, bounded native-program extraction,
//! GFX10 decoding, one-to-one SSA construction, per-lane EXEC structurisation,
//! resource tracing and host-binding plans. [`emit`] adds deterministic SM 6.6
//! DXIL for an explicitly bounded, resourceless wave32 pixel/compute subset.
//! The emitter lowers uniform SSA control flow, integer vector comparisons,
//! 32-bit shifts and integer min/max; synthetic tests inspect the emitted LLVM
//! records for value types and complete block termination. Unsupported
//! operations return typed errors. No host D3D12 device, GPU, DXC or LLVM
//! library is needed to build or inspect that output.
//!
//! The DXBC/DXIL container readers originated in Phase 1. The GFX10 decoder,
//! operand fields, opcode tables, SP3 printer, SSA builder, EXEC structuring,
//! bitstream writer and container helpers are ported from VIctory-7900XTX's
//! `victory-shader` under GPL-3.0-or-later. Mesa/Valve-derived opcode tables
//! retain their MIT notice in `gfx10/opcodes.rs`.

pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
mod inflate;
pub mod ir;
pub mod native;
pub mod resource;
pub mod structure;
pub mod xbox;

/// The version of the produced host translation. This is part of every
/// translation-cache key and must change with any DXIL or host-binding change.
/// Version 4 adds typed vector integer comparison, shift and min/max lowering.
pub const TRANSLATOR_VERSION: u32 = 4;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}
