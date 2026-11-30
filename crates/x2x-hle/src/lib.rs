//! Xbox system API implementations for xbox2xbox.
//!
//! Resolution order is our registry, an allow-listed host function, then a
//! missing import. Console DLLs are never passed through to same-named host
//! DLLs. Network-facing host imports are guarded by [`modules::net`].
//!
//! # Provenance
//!
//! The phase-2 implementation and its synthetic contracts are adapted from
//! `VIctory-7900XTX/crates/victory-hle` (Marvisak and contributors), which is
//! GPL-3.0-or-later. xbox2xbox is distributed under the same license. No game
//! files or game-derived data are included.

pub mod gpu_compat;
pub mod loader_compat;
pub mod log;
pub mod pe_compat;
pub mod tempfile;
pub mod tracing;
pub mod windows_sys;

mod host;
pub mod modules;
pub mod registry;
pub mod runtime;

pub use host::HostPolicy;
pub use pe_compat::ImportSymbol;
pub use registry::{HleExport, HleModule, registry};

/// Where a resolved title import came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
    Hle,
    Host,
    Title,
}

/// Result of resolving one title import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Found {
        address: usize,
        provenance: Provenance,
    },
    Missing,
}

/// The loader-facing resolver contract. The loader adapter is deliberately
/// separate from `x2x_pe::ImportSymbol` while the lockfile is frozen.
pub trait ImportResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution;
}

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        Self { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: n.into(),
        }
    }

    #[test]
    fn console_api_resolves_to_hle() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("XGameRuntime.dll", &name("XGameRuntimeInitialize")),
            Some(Provenance::Hle)
        );
    }

    #[test]
    fn strict_policy_reports_missing() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("api-ms-win-core-synch-l1-1-0.dll", &name("Sleep")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn shared_api_sets_pass_through_to_host() {
        let r = HleResolver::default();
        assert_eq!(
            r.classify("api-ms-win-core-synch-l1-2-0.dll", &name("Sleep")),
            Some(Provenance::Host)
        );
        assert_eq!(
            r.classify("xmem.dll", &name("XMemSetAllocationHooks")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn overrides_win_over_host() {
        let r = HleResolver::default();
        assert_eq!(
            r.classify(
                "api-ms-win-core-libraryloader-l1-2-0.dll",
                &name("GetModuleHandleW")
            ),
            Some(Provenance::Hle)
        );
    }

    #[test]
    fn the_rpc_runtime_is_implemented_here() {
        let r = HleResolver::new(HostPolicy::none());
        for call in [
            "UuidCreate",
            "UuidCreateSequential",
            "UuidFromStringA",
            "UuidFromStringW",
            "UuidToStringA",
            "UuidToStringW",
            "RpcStringFreeA",
            "RpcStringFreeW",
        ] {
            assert_eq!(r.classify("rpcrt4.dll", &name(call)), Some(Provenance::Hle));
        }
        assert_eq!(r.classify("rpcrt4.dll", &name("RpcServerListen")), None);
        assert!(!HostPolicy::default().allows("rpcrt4.dll"));
    }
}
