//! Console shaders to host shaders.
//!
//! A title shader is a DXBC container whose DXIL part may carry console
//! additions around LLVM bitcode; the GFX10 program inside is decoded into
//! one-instruction-per-`Inst` SSA, structured, range-checked, traced to root
//! parameters and emitted as SM 6.6 DXIL. Accuracy is the contract: console
//! float behavior is pinned by tests next to the emitter.
//!
//! The DXBC and DXIL container readers are available now; the GFX10-to-DXIL
//! translator is built out with the Phase 4 GPU work (see AGENTS.md).

pub mod dxbc;
pub mod dxil;

/// The version of the produced host translation. This is part of every
/// translation-cache key and must change with any DXIL or host-binding change.
pub const TRANSLATOR_VERSION: u32 = 1;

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
