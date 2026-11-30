//! Maps, binds and starts an Xbox title's original x86-64 image.
//!
//! Preparation and the resolver contract are portable. Windows mapping,
//! import binding, TLS redirection, thread notifications and crash reporting
//! are compiled only on Windows.
//!
//! The Windows implementation is adapted from VIctory-7900XTX's
//! `victory-loader` under GPL-3.0-or-later. It has no dependency on `x2x-hle`;
//! callers provide import overrides and the host-DLL policy.

pub mod prepare;
pub mod resolve;

#[cfg(windows)]
pub mod crash;
#[cfg(windows)]
pub mod publish;
#[cfg(windows)]
pub mod threads;
#[cfg(windows)]
pub mod thunks;
#[cfg(windows)]
pub mod tls;
#[cfg(windows)]
pub mod windows;

pub use prepare::{PrepareError, PreparedImage, prepare};
pub use resolve::{ImportResolver, Provenance, Resolution};

#[cfg(windows)]
pub use threads::{disable_thread_calls, set_before_thread_shutdown};
#[cfg(windows)]
pub use thunks::{UnimplementedPolicy, unimplemented_call_count};
#[cfg(windows)]
pub use windows::{
    BindReport, HostPolicy, LoadedImage, MissingImport, load, load_title_dll, load_title_dlls,
    resolve_import,
};

#[cfg(windows)]
pub const DLL_PROCESS_ATTACH: u32 = 1;
#[cfg(windows)]
pub const DLL_THREAD_ATTACH: u32 = 2;
#[cfg(windows)]
pub const DLL_THREAD_DETACH: u32 = 3;
#[cfg(windows)]
pub const DLL_PROCESS_DETACH: u32 = 0;
