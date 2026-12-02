//! DirectStorage's factory and read-only files on mounted title drives.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use super::xasync::E_NOTIMPL;
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, put};
use crate::{HleModule, hle_export};

#[cfg(windows)]
mod file;
#[cfg(windows)]
mod queue;
#[cfg(windows)]
pub use file::StorageFile;

const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const IUNKNOWN: Guid = Guid::new(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;

type Out = *mut *mut c_void;
type This = *const Object;

static STAGING_BYTES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

extern "system" fn query_interface(this: This, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title supplies a GUID or null; the output was checked.
    let found = unsafe { iid.as_ref() }.is_some_and(|iid| *iid == FACTORY || *iid == IUNKNOWN);
    if !found {
        put(out, std::ptr::null_mut());
        return E_NOINTERFACE;
    }
    add_ref(this);
    // SAFETY: QI methods receive our static factory object.
    let object = unsafe { &*this };
    put(out, std::ptr::from_ref(object).cast_mut().cast())
}

extern "system" fn unsupported(_: This) -> HRESULT {
    E_NOTIMPL
}

extern "system" fn set_staging_buffer_size(_: This, size: u32) -> HRESULT {
    STAGING_BYTES.store(size, Ordering::Relaxed);
    S_OK
}

#[cfg(windows)]
const OPEN_FILE: *const () = file::open as *const ();
#[cfg(not(windows))]
const OPEN_FILE: *const () = unsupported as *const ();
#[cfg(windows)]
const CREATE_STATUS: *const () = queue::create_status as *const ();
#[cfg(not(windows))]
const CREATE_STATUS: *const () = unsupported as *const ();
#[cfg(windows)]
const CREATE_QUEUE: *const () = queue::create_queue as *const ();
#[cfg(not(windows))]
const CREATE_QUEUE: *const () = unsupported as *const ();

/// The factory interface observed in the reference's title call sites.
static FACTORY_VTABLE: Methods<16> = Methods([
    query_interface as *const (),
    add_ref as *const (),
    add_ref as *const (),
    unsupported as *const (),
    OPEN_FILE,
    CREATE_STATUS,
    unsupported as *const (),
    unsupported as *const (),
    set_staging_buffer_size as *const (),
    unsupported as *const (),
    CREATE_QUEUE,
    unsupported as *const (),
    unsupported as *const (),
    unsupported as *const (),
    unsupported as *const (),
    unsupported as *const (),
]);

/// Returns the process-wide factory, which has static lifetime.
pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title supplies a GUID or null; `out` follows the COM contract.
    match unsafe { iid.as_ref() } {
        Some(iid) if *iid == FACTORY || *iid == IUNKNOWN => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            if !out.is_null() {
                // SAFETY: the output pointer may be null or point to one pointer.
                unsafe { out.write(std::ptr::null_mut()) };
            }
            crate::tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// Retained for `xmem`'s mapping diagnostics.
pub mod stream_log {
    use std::sync::OnceLock;

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("X2X_DSTORAGE_LOG").is_some())
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::xasync::E_INVALIDARG;

    #[test]
    fn factory_query_interface_has_real_com_semantics() {
        let mut out = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut out), S_OK);
        assert_eq!(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast());
        let qi: extern "system" fn(This, *const Guid, Out) -> HRESULT =
            // SAFETY: slot 0 is QueryInterface with this signature.
            unsafe { std::mem::transmute(FACTORY_VTABLE.0[0]) };
        assert_eq!(qi(&FACTORY_OBJECT, &IUNKNOWN, &mut out), S_OK);
        assert_eq!(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast());
        assert_eq!(
            qi(
                &FACTORY_OBJECT,
                &Guid::new(0xAAAA_AAAA, 0xAAAA, 0xAAAA, [0xAA; 8]),
                &mut out
            ),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            qi(&FACTORY_OBJECT, &FACTORY, std::ptr::null_mut()),
            E_POINTER
        );
        let add: extern "system" fn(This) -> u32 =
            // SAFETY: slot 1 is AddRef with this signature.
            unsafe { std::mem::transmute(FACTORY_VTABLE.0[1]) };
        let release: extern "system" fn(This) -> u32 =
            // SAFETY: slot 2 is Release with this signature.
            unsafe { std::mem::transmute(FACTORY_VTABLE.0[2]) };
        assert_eq!((add(&FACTORY_OBJECT), release(&FACTORY_OBJECT)), (1, 1));
    }

    #[test]
    fn factory_refuses_bad_interfaces_and_invalid_queue_creation() {
        let mut out = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            DStorageGetFactory(&Guid::new(0xAAAA_AAAA, 0xAAAA, 0xAAAA, [0xAA; 8]), &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            DStorageGetFactory(std::ptr::null(), &mut out),
            E_NOINTERFACE
        );
        assert_eq!(
            DStorageGetFactory(&FACTORY, std::ptr::null_mut()),
            E_INVALIDARG
        );
        assert_eq!(set_staging_buffer_size(&FACTORY_OBJECT, 32 << 20), S_OK);
        assert_eq!(STAGING_BYTES.load(Ordering::Relaxed), 32 << 20);
        let queue: extern "system" fn(This, *const c_void, *const Guid, Out) -> HRESULT =
            // SAFETY: slot 10 is CreateCommandQueue with this signature.
            unsafe { std::mem::transmute(FACTORY_VTABLE.0[10]) };
        assert_eq!(
            queue(
                &FACTORY_OBJECT,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut()
            ),
            if cfg!(windows) { E_POINTER } else { E_NOTIMPL }
        );
        assert_eq!(module().exports.len(), 1);
    }
}
