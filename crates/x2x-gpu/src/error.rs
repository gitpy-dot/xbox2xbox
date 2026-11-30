//! Errors for the CPU-checkable D3D12.X contracts.
//!
//! These errors describe rejected console input. They are not host HRESULTs and
//! do not imply that a D3D12 device exists.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuError {
    InvalidArgument(&'static str),
    OutOfBounds,
    OutOfMemory,
    Unsupported(&'static str),
    Malformed(&'static str),
    DeviceRemoved,
}

impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
            Self::OutOfBounds => f.write_str("range is out of bounds"),
            Self::OutOfMemory => f.write_str("bounded allocation limit exceeded"),
            Self::Unsupported(what) => write!(f, "unsupported D3D12.X contract: {what}"),
            Self::Malformed(what) => write!(f, "malformed D3D12.X data: {what}"),
            Self::DeviceRemoved => f.write_str("host device removed"),
        }
    }
}

impl std::error::Error for GpuError {}

pub type Result<T> = std::result::Result<T, GpuError>;
