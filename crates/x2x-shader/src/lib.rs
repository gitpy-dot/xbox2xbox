//! Console shaders to host shaders.
//!
//! This crate implements translation from DXBC/DXIL containers and their
//! GFX10 programs to SM 6.6 DXIL containers the host D3D12 accepts: DXBC and
//! DXIL/XDAT/xbop container inspection, native-program extraction, GFX10
//! decoding, one-to-one SSA construction, per-lane EXEC structurisation,
//! resource tracing, I/O raising and [`emit`] (vertex, pixel, compute and
//! mesh programs, root bindings, samplers, wave64-on-wave32 and BVH ray
//! tests). CPU tests use synthetic programs; the optional `host` feature
//! adds host-pipeline checks, and `emit::validator` uses `dxil.dll` when
//! present. No DXC or LLVM library is needed.
//!
//! The DXBC/DXIL container readers originated in Phase 1. The GFX10 decoder,
//! operand fields, opcode tables, SP3 printer, SSA builder, EXEC structuring,
//! bitstream writer and container helpers are ported from VIctory-7900XTX's
//! `victory-shader` under GPL-3.0-or-later. Mesa/Valve-derived opcode tables
//! retain their MIT notice in `gfx10/opcodes.rs`. The I/O raising, spilled
//! user-data table, BVH reference and the full `emit` tree (lowering, wave and
//! lane masks, samplers, rectangle lists, threading, validator) are ports of
//! the same crate's `io.rs`, `spill.rs`, `bvh.rs` and `emit/`; see
//! `docs/porting.md`.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
mod inflate;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;
pub mod xbox;

/// The version of the produced host translation. This is part of every
/// translation-cache key and must change with any DXIL or host-binding change.
/// Version 5 replaces the bounded pixel/compute emitter with the full
/// VIctory-7900XTX emitter (vertex, pixel, compute, mesh, resources).
pub const TRANSLATOR_VERSION: u32 = 5;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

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
