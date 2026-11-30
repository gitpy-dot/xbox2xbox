//! Import resolution contract, independent of the HLE crate.
//!
//! The trait and its value types mirror VIctory-7900XTX's
//! `victory-loader/src/resolve.rs` under GPL-3.0-or-later.

use x2x_pe::ImportSymbol;

/// Who supplied a resolved import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// An override supplied by our runtime.
    Hle,
    /// A host Windows API allowed by the caller's policy.
    Host,
    /// An export of a DLL shipped by the title.
    Title,
}

/// A function address, or an import nobody supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Found {
        address: usize,
        provenance: Provenance,
    },
    Missing,
}

/// Runtime-owned import overrides.
///
/// DLL names arrive exactly as written in the image; implementations should
/// compare them case-insensitively. Returning [`Resolution::Missing`] lets the
/// Windows binder continue to the host policy and then title-shipped DLLs.
pub trait ImportResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution;
}
