//! CPU-only console command-signature COM objects.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI, interface IDs and vtable layout are ported from
//! VIctory-7900XTX's `victory-gpu::signature` (Marvisak and contributors)
//! under GPL-3.0-or-later. Original authorship and copyright remain with the
//! original authors.
//!
//! A signature owns its record stride and a copy of the argument layout, so
//! later indirect execution does not depend on title memory. It creates no
//! host command signature and executes no GPU work.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::size_of;

use crate::object::{self, E_INVALIDARG, HResult, Iid, Object, ObjectKind, Table, This};

pub(crate) const SIGNATURE_IIDS: [Iid; 4] = [
    object::guid(
        0xc36a_797c,
        0xec80,
        0x4f0a,
        [0x89, 0x85, 0xa7, 0xb2, 0x47, 0x50, 0x82, 0xd1],
    ),
    crate::console_resource::PAGEABLE_IIDS[0],
    crate::console_resource::PAGEABLE_IIDS[1],
    crate::console_resource::PAGEABLE_IIDS[2],
];

/// `D3D12_COMMAND_SIGNATURE_DESC`: each argument is a type plus three words.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Desc {
    pub stride: u32,
    pub count: u32,
    pub arguments: *const [u32; 4],
    pub nodes: u32,
}
const _: () = assert!(size_of::<Desc>() == 24);

#[repr(C)]
struct Signature {
    object: Object,
    stride: u32,
    arguments: Vec<[u32; 4]>,
}

/// `ID3D12Device::CreateCommandSignature`.
pub extern "system" fn create(
    _: This,
    desc: *const Desc,
    _root: This,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title passes a description; null is rejected.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.arguments.is_null() && desc.count > 0 {
        return E_INVALIDARG;
    }
    let arguments = if desc.count == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `count` argument descriptions.
        unsafe { std::slice::from_raw_parts(desc.arguments, desc.count as usize) }.to_vec()
    };
    tracing::debug!(
        stride = desc.stride,
        ?arguments,
        "console command signature"
    );
    let signature = Box::new(Signature {
        object: Object::new(&FUNCTIONS),
        stride: desc.stride,
        arguments,
    });
    object::hand_out(
        ObjectKind::CommandSignature.index(),
        signature,
        iid,
        &SIGNATURE_IIDS,
        out,
    )
}

/// A signature's record stride and owned argument descriptions.
#[cfg(test)]
pub(crate) fn layout<'a>(this: This) -> Option<(u32, &'a [[u32; 4]])> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our live signatures.
    let signature = unsafe { &*this.cast::<Signature>() };
    Some((signature.stride, &signature.arguments))
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::CommandSignature.index(),
        iid,
        object::is(iid, &SIGNATURE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Signature>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut functions = object::d3d12_object(object::missing_table::<
        { ObjectKind::CommandSignature.index() },
        24,
    >());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const ();
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK, slot};

    fn created(desc: &Desc, iid: &Iid) -> This {
        let mut out = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), desc, std::ptr::null(), iid, &mut out),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    #[test]
    fn description_shape_and_interface_ids_match_the_console_contract() {
        assert_eq!(size_of::<Desc>(), 24);
        assert_eq!(
            object::guid_text(&SIGNATURE_IIDS[0]),
            "c36a797c-ec80-4f0a-8985-a7b2475082d1"
        );
        assert_eq!(SIGNATURE_IIDS[1..], crate::console_resource::PAGEABLE_IIDS);
        assert_eq!(FUNCTIONS.0.len(), 24);
        assert_eq!(FUNCTIONS.0[0], query as *const ());
        assert_eq!(FUNCTIONS.0[2], release as *const ());
    }

    #[test]
    fn creation_rejects_missing_description_and_arguments() {
        let mut out = std::ptr::null();
        assert_eq!(
            create(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                &SIGNATURE_IIDS[0],
                &mut out
            ),
            E_INVALIDARG
        );
        let missing = Desc {
            stride: 16,
            count: 2,
            arguments: std::ptr::null(),
            nodes: 0,
        };
        assert_eq!(
            create(
                std::ptr::null(),
                &missing,
                std::ptr::null(),
                &SIGNATURE_IIDS[0],
                &mut out
            ),
            E_INVALIDARG
        );
        assert!(out.is_null());
        assert_eq!(
            create(
                std::ptr::null(),
                &Desc {
                    stride: 16,
                    count: 0,
                    arguments: std::ptr::null(),
                    nodes: 0,
                },
                std::ptr::null(),
                &SIGNATURE_IIDS[0],
                std::ptr::null_mut()
            ),
            S_FALSE
        );
        assert_eq!(
            create(
                std::ptr::null(),
                &missing,
                std::ptr::null(),
                std::ptr::null(),
                &mut out
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn arguments_are_copied_out_of_title_memory() {
        let expected = [[0u32, 3, 1, 0], [2u32, 4, 1, 1]];
        let mut source = expected;
        let desc = Desc {
            stride: 20,
            count: source.len() as u32,
            arguments: source.as_ptr(),
            nodes: 0,
        };
        let this = created(&desc, &SIGNATURE_IIDS[2]);
        source.fill([9; 4]);
        let (stride, arguments) = layout(this).expect("our signature");
        assert_eq!(stride, 20);
        assert_eq!(arguments, &expected[..]);
        assert!(layout(std::ptr::null()).is_none());
        let release: extern "system" fn(This) -> u32 = slot(this, 0x10);
        assert_eq!(release(this), 0);
    }

    #[test]
    fn empty_signatures_do_not_read_the_argument_pointer() {
        let none: [[u32; 4]; 0] = [];
        let desc = Desc {
            stride: 16,
            count: 0,
            arguments: none.as_ptr(),
            nodes: 0,
        };
        let this = created(&desc, &SIGNATURE_IIDS[1]);
        assert!(layout(this).is_some_and(|(_, arguments)| arguments.is_empty()));
        let release: extern "system" fn(This) -> u32 = slot(this, 0x10);
        assert_eq!(release(this), 0);
    }

    #[test]
    fn queries_preserve_identity_and_reference_lifetime() {
        let arguments = [[2u32, 4, 1, 1]];
        let desc = Desc {
            stride: 12,
            count: 1,
            arguments: arguments.as_ptr(),
            nodes: 0,
        };
        let this = created(&desc, &SIGNATURE_IIDS[0]);
        let mut out = std::ptr::null();
        for iid in std::iter::once(&object::IUNKNOWN).chain(&SIGNATURE_IIDS) {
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
