//! FidelityFX loader API surface, without a GPU provider.
//!
//! The description header and five function ABIs come from the FidelityFX SDK
//! usage in VIctory-7900XTX (GPL-3.0-or-later,
//! `victory-hle/src/modules/fidelityfx.rs`). This build deliberately does not
//! load a PC DLL or claim a console backend: `serving()` remains false so the
//! loader falls back to the title-supplied console DLL. Direct callers get
//! validated SDK error codes and `NO_PROVIDER`, never a fake context.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use crate::{HleModule, hle_export};

const UNKNOWN_TYPE: u32 = 2;
const NO_PROVIDER: u32 = 4;
const PARAMETER: u32 = 6;

const CREATE_UPSCALE: u64 = 0x1_0000;
const DISPATCH_UPSCALE: u64 = 0x1_0001;
const GET_VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const GET_PROVIDER_VERSION: u64 = 6;
const MEMORY_USAGE_WITH_DEVICE: u64 = 0x1_0009;
const GET_RENDER_RESOLUTION: u64 = 0x1_0003;

#[repr(C)]
#[derive(Clone, Copy)]
struct Header {
    kind: u64,
    next: *mut Header,
}

fn kind(desc: *mut Header) -> Option<u64> {
    if desc.is_null() {
        return None;
    }
    // SAFETY: callers supply a live description header or null.
    Some(unsafe { (*desc).kind })
}

/// No host provider is selected, so the loader must not intercept the title's
/// own console DLL. Kept as an explicit decision point for a future GPU port.
pub fn serving() -> bool {
    false
}

extern "C" fn ffxCreateContext(
    context: *mut *mut c_void,
    desc: *mut Header,
    _memory: *const c_void,
) -> u32 {
    if context.is_null() {
        return PARAMETER;
    }
    match kind(desc) {
        None => PARAMETER,
        Some(CREATE_UPSCALE) => NO_PROVIDER,
        Some(_) => UNKNOWN_TYPE,
    }
}

extern "C" fn ffxDestroyContext(context: *mut *mut c_void, _memory: *const c_void) -> u32 {
    if context.is_null() {
        return PARAMETER;
    }
    // SAFETY: the caller supplies a context slot.
    if unsafe { *context }.is_null() {
        return PARAMETER;
    }
    NO_PROVIDER
}

extern "C" fn ffxConfigure(_context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if desc.is_null() {
        PARAMETER
    } else {
        NO_PROVIDER
    }
}

extern "C" fn ffxQuery(_context: *mut *mut c_void, desc: *mut Header) -> u32 {
    match kind(desc) {
        None => PARAMETER,
        Some(
            GET_VERSIONS
            | OVERRIDE_VERSION
            | GET_PROVIDER_VERSION
            | MEMORY_USAGE_WITH_DEVICE
            | GET_RENDER_RESOLUTION,
        ) => NO_PROVIDER,
        Some(_) => UNKNOWN_TYPE,
    }
}

extern "C" fn ffxDispatch(context: *mut *mut c_void, desc: *mut Header) -> u32 {
    if context.is_null() {
        return PARAMETER;
    }
    match kind(desc) {
        None => PARAMETER,
        Some(DISPATCH_UPSCALE) => NO_PROVIDER,
        Some(_) => UNKNOWN_TYPE,
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "fidelityfx",
        dlls: &["amd_fidelityfx_loader_xbox.dll"],
        exports: vec![
            hle_export!(ffxConfigure),
            hle_export!(ffxCreateContext),
            hle_export!(ffxDestroyContext),
            hle_export!(ffxDispatch),
            hle_export!(ffxQuery),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_has_the_five_sdk_exports_and_does_not_shadow_the_title_dll() {
        assert!(!serving());
        let exports = module().exports;
        assert_eq!(exports.len(), 5);
        let names: Vec<_> = exports.iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "ffxConfigure",
                "ffxCreateContext",
                "ffxDestroyContext",
                "ffxDispatch",
                "ffxQuery"
            ]
        );
    }

    #[test]
    fn unsupported_provider_returns_sdk_errors_not_fake_contexts() {
        let sentinel = std::ptr::dangling_mut::<c_void>();
        let mut context = sentinel;
        let mut create = Header {
            kind: CREATE_UPSCALE,
            next: std::ptr::null_mut(),
        };
        assert_eq!(
            ffxCreateContext(&mut context, &raw mut create, std::ptr::null()),
            NO_PROVIDER
        );
        assert_eq!(context, sentinel);
        let mut dispatch = Header {
            kind: DISPATCH_UPSCALE,
            next: std::ptr::null_mut(),
        };
        assert_eq!(ffxDispatch(&mut context, &raw mut dispatch), NO_PROVIDER);
        assert_eq!(
            ffxDestroyContext(&mut context, std::ptr::null()),
            NO_PROVIDER
        );
        let mut query = Header {
            kind: GET_VERSIONS,
            next: std::ptr::null_mut(),
        };
        assert_eq!(ffxQuery(std::ptr::null_mut(), &raw mut query), NO_PROVIDER);
        assert_eq!(
            ffxConfigure(std::ptr::null_mut(), &raw mut query),
            NO_PROVIDER
        );

        let mut unknown = Header {
            kind: u64::MAX,
            next: std::ptr::null_mut(),
        };
        assert_eq!(
            ffxCreateContext(&mut context, &raw mut unknown, std::ptr::null()),
            UNKNOWN_TYPE
        );
        assert_eq!(ffxDispatch(&mut context, &raw mut unknown), UNKNOWN_TYPE);
        assert_eq!(
            ffxQuery(std::ptr::null_mut(), &raw mut unknown),
            UNKNOWN_TYPE
        );
        assert_eq!(
            ffxCreateContext(std::ptr::null_mut(), &raw mut create, std::ptr::null()),
            PARAMETER
        );
        assert_eq!(
            ffxCreateContext(&mut context, std::ptr::null_mut(), std::ptr::null()),
            PARAMETER
        );
        assert_eq!(
            ffxConfigure(std::ptr::null_mut(), std::ptr::null_mut()),
            PARAMETER
        );
    }
}
