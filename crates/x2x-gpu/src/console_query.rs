//! CPU-only console query-heap COM objects.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI, interface IDs and vtable layout are ported from
//! VIctory-7900XTX's `victory-gpu::query` (Marvisak and contributors) under
//! GPL-3.0-or-later. Original authorship and copyright remain with the
//! original authors.
//!
//! This module owns the title's query-heap description and implements the
//! console object identity. It creates no host query heap and executes no GPU
//! queries.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::size_of;

use crate::object::{self, E_INVALIDARG, HResult, Iid, Object, ObjectKind, Table, This};

pub(crate) const HEAP_IIDS: [Iid; 4] = [
    object::guid(
        0x0d96_58ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    crate::console_resource::PAGEABLE_IIDS[0],
    crate::console_resource::PAGEABLE_IIDS[1],
    crate::console_resource::PAGEABLE_IIDS[2],
];

/// `D3D12_QUERY_HEAP_DESC`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub kind: u32,
    pub count: u32,
    pub nodes: u32,
}
const _: () = assert!(size_of::<Desc>() == 12);

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
}

/// `ID3D12Device::CreateQueryHeap`: `(device, desc, iid, out)`.
pub extern "system" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title passes a description; null is rejected.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console query heap");
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
    });
    object::hand_out(ObjectKind::QueryHeap.index(), heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::QueryHeap.index(),
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::QueryHeap.index() }, 24>());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const ();
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK, slot};

    const DESC: Desc = Desc {
        kind: 1,
        count: 64,
        nodes: 0,
    };

    fn created(iid: &Iid) -> This {
        let mut out = std::ptr::null();
        assert_eq!(create(std::ptr::null(), &DESC, iid, &mut out), S_OK);
        assert!(!out.is_null());
        out
    }

    #[test]
    fn description_shape_and_interface_ids_match_the_console_contract() {
        assert_eq!(size_of::<Desc>(), 12);
        assert_eq!(
            object::guid_text(&HEAP_IIDS[0]),
            "0d9658ae-ed45-469e-a61d-970ec583cab4"
        );
        assert_eq!(HEAP_IIDS[1..], crate::console_resource::PAGEABLE_IIDS);
        assert_eq!(FUNCTIONS.0.len(), 24);
        assert_eq!(FUNCTIONS.0[0], query as *const ());
        assert_eq!(FUNCTIONS.0[2], release as *const ());
    }

    #[test]
    fn creation_validates_description_probe_and_interface() {
        let mut out = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &HEAP_IIDS[0], &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());
        assert_eq!(
            create(std::ptr::null(), &DESC, &HEAP_IIDS[0], std::ptr::null_mut()),
            S_FALSE
        );
        assert_eq!(
            create(std::ptr::null(), &DESC, std::ptr::null(), &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
    }

    #[test]
    fn queries_preserve_identity_and_reference_lifetime() {
        let this = created(&HEAP_IIDS[0]);
        let mut out = std::ptr::null();
        for iid in std::iter::once(&object::IUNKNOWN).chain(&HEAP_IIDS) {
            assert_eq!(query(this, iid, &mut out), S_OK);
            assert_eq!(out, this);
        }
        let unknown = object::guid(1, 2, 3, [4; 8]);
        out = this;
        assert_eq!(query(this, &unknown, &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        assert_eq!(query(this, &unknown, std::ptr::null_mut()), E_POINTER);
        let release: extern "system" fn(This) -> u32 = slot(this, 0x10);
        for left in [5, 4, 3, 2, 1, 0] {
            assert_eq!(release(this), left);
        }
    }
}
