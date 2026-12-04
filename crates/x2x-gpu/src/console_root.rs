//! CPU-only console root-signature COM objects.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI, interface IDs and vtable layout are ported from
//! VIctory-7900XTX's `victory-gpu::root` (Marvisak and contributors) under
//! GPL-3.0-or-later. Original authorship and copyright remain with the
//! original authors.
//!
//! This module deliberately performs no host D3D12 work. It owns the title's
//! serialized root-signature bytes for later pipeline use, but does not parse,
//! validate, serialize or deserialize the blob and does not create a host root
//! signature. The separate CPU [`crate::root::RootSignature`] model remains the
//! place for description validation and host-binding requirements.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::mem::{offset_of, size_of};

use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HResult, Iid, Object, ObjectKind, Table, This,
};

const PAGEABLE_IIDS: [Iid; 2] = [
    object::guid(
        0x905d_b94b,
        0xa00c,
        0x4140,
        [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57],
    ),
    object::guid(
        0xc4fe_c28f,
        0x7966,
        0x4e95,
        [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8],
    ),
];

/// Console root-signature interfaces: the base interface followed by the two
/// pageable/device-child interfaces exposed by the reference ABI.
pub const ROOT_SIGNATURE_IIDS: [Iid; 3] = [
    object::guid(
        0xc54a_6b66,
        0x72df,
        0x4ee8,
        [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
];

/// Console-only root-signature flag bits, which host D3D12 does not accept.
pub const CONSOLE_FLAGS: u32 = 0xff00_0000;

/// The 40-byte console/PC root-signature description on x86-64.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub parameter_count: u32,
    pub parameters: *const c_void,
    pub sampler_count: u32,
    pub samplers: *const c_void,
    pub flags: u32,
}

/// Every versioned description starts with the fields of [`Desc`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionedDesc {
    pub version: u32,
    pub desc: Desc,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Desc>() == crate::root::ROOT_SIGNATURE_DESC_SIZE);
    assert!(size_of::<VersionedDesc>() == crate::root::VERSIONED_DESC_SIZE);
    assert!(offset_of!(Desc, parameter_count) == 0);
    assert!(offset_of!(Desc, parameters) == 8);
    assert!(offset_of!(Desc, sampler_count) == 16);
    assert!(offset_of!(Desc, samplers) == 24);
    assert!(offset_of!(Desc, flags) == 32);
    assert!(offset_of!(VersionedDesc, version) == 0);
    assert!(offset_of!(VersionedDesc, desc) == 8);
};

/// Removes console-only flag bits while preserving every other description
/// field. This is a pure normalization helper; it does not serialize anything.
pub const fn without_console_flags(desc: Desc) -> Desc {
    Desc {
        flags: desc.flags & !CONSOLE_FLAGS,
        ..desc
    }
}

/// Versioned counterpart of [`without_console_flags`].
pub const fn without_console_flags_versioned(desc: VersionedDesc) -> VersionedDesc {
    VersionedDesc {
        version: desc.version,
        desc: without_console_flags(desc.desc),
    }
}

#[repr(C)]
struct RootSignature {
    object: Object,
    /// Owned serialized bytes, retained for later pipeline translation.
    blob: Vec<u8>,
}

#[cfg(test)]
fn root(this: This) -> &'static RootSignature {
    // SAFETY: called only through this root-signature object's live vtable or
    // with a pointer returned by `create` while its reference is still held.
    unsafe { &*this.cast::<RootSignature>() }
}

/// `ID3D12Device::CreateRootSignature`: `(this, node_mask, blob, size, iid,
/// out)`. The blob is copied synchronously and remains owned by the object.
///
/// The serialized blob is opaque in this CPU-only layer. A non-empty blob is
/// accepted without claiming that a host driver would accept it.
pub extern "system" fn create(
    _: This,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if blob.is_null() || size == 0 || size > isize::MAX as usize {
        return E_INVALIDARG;
    }
    let mut owned = Vec::new();
    if owned.try_reserve_exact(size).is_err() {
        return E_OUTOFMEMORY;
    }
    // SAFETY: the non-null blob names `size` readable bytes, and `size` is
    // bounded by `isize::MAX` as required by `from_raw_parts`.
    unsafe { owned.extend_from_slice(std::slice::from_raw_parts(blob, size)) };
    tracing::debug!(size, "console root signature bytes retained");
    let root = Box::new(RootSignature {
        object: Object::new(&FUNCTIONS),
        blob: owned,
    });
    object::hand_out(
        ObjectKind::RootSignature.index(),
        root,
        iid,
        &ROOT_SIGNATURE_IIDS,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::RootSignature.index(),
        iid,
        object::is(iid, &ROOT_SIGNATURE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<RootSignature>(this)
}

/// IUnknown 3, object 4, device child 1. Slots 0, 2 and 7 are the root
/// signature's query, release and parent-device methods respectively.
static FUNCTIONS: Table<24> = {
    let mut functions = object::d3d12_object(object::missing_table::<
        { ObjectKind::RootSignature.index() },
        24,
    >());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const (); // 0x38
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::S_OK;
    use crate::root::RootSignature as CpuRootSignature;

    const OTHER_IID: Iid = object::guid(0x5a5a_5a5a, 0x5a5a, 0x5a5a, [0x5a; 8]);
    const BLOB: [u8; 8] = [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, 0x42, 0x99];

    fn created_from(bytes: &[u8], iid: &Iid) -> This {
        let mut out = std::ptr::null();
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                bytes.as_ptr(),
                bytes.len(),
                iid,
                &mut out
            ),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    fn created(iid: &Iid) -> This {
        created_from(&BLOB, iid)
    }

    fn refs(this: This) -> u32 {
        // SAFETY: `this` is a live root signature returned by `create`.
        unsafe { &*this }.ref_count()
    }

    fn release_all(this: This, count: u32) {
        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        for remaining in (0..count).rev() {
            assert_eq!(release(this), remaining);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn description_layouts_match_the_console_abi() {
        assert_eq!(size_of::<Desc>(), 40);
        assert_eq!(size_of::<VersionedDesc>(), 48);
        assert_eq!(offset_of!(Desc, parameter_count), 0);
        assert_eq!(offset_of!(Desc, parameters), 8);
        assert_eq!(offset_of!(Desc, sampler_count), 16);
        assert_eq!(offset_of!(Desc, samplers), 24);
        assert_eq!(offset_of!(Desc, flags), 32);
        assert_eq!(offset_of!(VersionedDesc, version), 0);
        assert_eq!(offset_of!(VersionedDesc, desc), 8);
    }

    #[test]
    fn interface_guids_match_the_console_contract() {
        assert_eq!(ROOT_SIGNATURE_IIDS.len(), 3);
        assert_eq!(
            object::guid_text(&ROOT_SIGNATURE_IIDS[0]),
            "c54a6b66-72df-4ee8-8be5-a946a1429214"
        );
        assert_eq!(
            object::guid_text(&ROOT_SIGNATURE_IIDS[1]),
            "905db94b-a00c-4140-9df5-2b64ca9ea357"
        );
        assert_eq!(
            object::guid_text(&ROOT_SIGNATURE_IIDS[2]),
            "c4fec28f-7966-4e95-9f94-f431cb56c3b8"
        );
    }

    #[test]
    fn vtable_slots_match_the_console_contract() {
        assert_eq!(FUNCTIONS.0.len(), 24);
        assert_eq!(FUNCTIONS.0[0], query as *const ());
        assert_eq!(FUNCTIONS.0[1], object::add_ref as *const ());
        assert_eq!(FUNCTIONS.0[2], release as *const ());
        assert_eq!(FUNCTIONS.0[7], object::parent_device as *const ());

        let this = created(&ROOT_SIGNATURE_IIDS[0]);
        let set_interface: extern "system" fn(This, *const Iid, This) -> HResult =
            object::slot(this, 0x28);
        assert_eq!(
            set_interface(this, std::ptr::null(), std::ptr::null_mut()),
            S_OK
        );
        let set_name: extern "system" fn(This, *const u16) -> HResult = object::slot(this, 0x30);
        assert_eq!(set_name(this, std::ptr::null()), S_OK);
        let get_device: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0x38);
        let mut device = std::ptr::null();
        assert_eq!(
            get_device(this, std::ptr::null(), &mut device),
            object::E_NOINTERFACE
        );
        assert!(device.is_null());
        release_all(this, 1);
    }

    #[test]
    fn creation_rejects_invalid_null_and_oversized_arguments() {
        let iid = ROOT_SIGNATURE_IIDS[0];
        let mut out = std::ptr::null();
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                std::ptr::null(),
                BLOB.len(),
                &iid,
                &mut out
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create(std::ptr::null(), 0, BLOB.as_ptr(), 0, &iid, &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                usize::MAX,
                &iid,
                &mut out
            ),
            E_INVALIDARG
        );
        assert!(out.is_null());

        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                &OTHER_IID,
                &mut out
            ),
            object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                std::ptr::null(),
                &mut out,
            ),
            object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create(
                std::ptr::null(),
                0,
                BLOB.as_ptr(),
                BLOB.len(),
                &iid,
                std::ptr::null_mut(),
            ),
            object::S_FALSE
        );
    }

    #[test]
    fn queries_preserve_identity_and_reference_lifetime() {
        let this = created(&ROOT_SIGNATURE_IIDS[0]);
        assert_eq!(refs(this), 1);
        let query_fn: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0);
        let mut found = std::ptr::null();
        for iid in std::iter::once(&object::IUNKNOWN).chain(&ROOT_SIGNATURE_IIDS) {
            assert_eq!(query_fn(this, iid, &mut found), S_OK);
            assert_eq!(found, this);
        }
        assert_eq!(refs(this), 5);

        found = this;
        assert_eq!(
            query_fn(this, &OTHER_IID, &mut found),
            object::E_NOINTERFACE
        );
        assert!(found.is_null());
        found = this;
        assert_eq!(
            query_fn(this, std::ptr::null(), &mut found),
            object::E_NOINTERFACE
        );
        assert!(found.is_null());
        assert_eq!(
            query_fn(this, &ROOT_SIGNATURE_IIDS[0], std::ptr::null_mut()),
            object::E_POINTER
        );
        assert_eq!(refs(this), 5);
        release_all(this, 5);
    }

    #[test]
    fn add_ref_and_release_follow_com_lifetime_rules() {
        let this = created(&ROOT_SIGNATURE_IIDS[1]);
        let add_ref: extern "system" fn(This) -> u32 = object::slot(this, 0x08);
        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        assert_eq!(refs(this), 1);
        assert_eq!(add_ref(this), 2);
        assert_eq!(refs(this), 2);
        assert_eq!(release(this), 1);
        assert_eq!(refs(this), 1);
        assert_eq!(release(this), 0);
    }

    #[test]
    fn versioned_console_flags_are_masked_without_changing_other_fields() {
        let parameters = [1_u32, 2_u32];
        let samplers = [3_u32, 4_u32];
        let desc = Desc {
            parameter_count: parameters.len() as u32,
            parameters: parameters.as_ptr().cast(),
            sampler_count: samplers.len() as u32,
            samplers: samplers.as_ptr().cast(),
            flags: 0xffab_cdef,
        };
        let versioned = VersionedDesc { version: 2, desc };
        let masked = without_console_flags_versioned(versioned);
        assert_eq!(masked.version, 2);
        assert_eq!(masked.desc.flags, 0x00ab_cdef);
        assert_eq!(masked.desc.parameter_count, desc.parameter_count);
        assert_eq!(masked.desc.sampler_count, desc.sampler_count);
        assert!(std::ptr::eq(masked.desc.parameters, desc.parameters));
        assert!(std::ptr::eq(masked.desc.samplers, desc.samplers));

        let cpu = CpuRootSignature {
            version: 2,
            parameters: Vec::new(),
            samplers: Vec::new(),
            flags: desc.flags,
        };
        assert_eq!(masked.desc.flags, cpu.host_flags());
        assert_eq!(CONSOLE_FLAGS, 0xff00_0000);
        assert_eq!(without_console_flags(desc).flags, 0x00ab_cdef);
    }

    #[test]
    fn created_objects_own_their_serialized_bytes() {
        let expected = BLOB.to_vec();
        let mut source = expected.clone();
        let this = created_from(&source, &ROOT_SIGNATURE_IIDS[2]);
        source.fill(0xa5);
        drop(source);
        assert_eq!(root(this).blob, expected);
        release_all(this, 1);
    }
}
