//! `d3d12_xs.dll`: device creation, virtual memory and root signatures.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from VIctory-7900XTX's `victory-hle::modules::d3d12x`
//! (Marvisak and contributors) under GPL-3.0-or-later. Upstream authorship and
//! copyright remain with the original authors.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use x2x_gpu::device::{self, VirtualMemory};
use x2x_gpu::object::{E_INVALIDARG, E_NOTIMPL, HResult, Iid, Object};

use crate::{HleExport, HleModule, hle_export};

/// The title imports this interface ID as data, not as a function.
pub use x2x_gpu::device::IID as IID_ID3D12Device;

type BlobOut = *mut *mut c_void;

/// Shared outer layout of the SDK root signature descriptions (1.0–1.2).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RootDesc {
    parameter_count: u32,
    parameters: *const c_void,
    sampler_count: u32,
    samplers: *const c_void,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionedRootDesc {
    version: u32,
    desc: RootDesc,
}

const _: () = {
    assert!(size_of::<RootDesc>() == 40);
    assert!(std::mem::offset_of!(RootDesc, flags) == 32);
    assert!(size_of::<VersionedRootDesc>() == 48);
};

fn clear_output(out: BlobOut) {
    if !out.is_null() {
        // SAFETY: the title supplies space for one COM output pointer.
        unsafe { out.write(std::ptr::null_mut()) };
    }
}

pub extern "system" fn D3D12SerializeRootSignature(
    desc: *const RootDesc,
    version: u32,
    blob: BlobOut,
    error: BlobOut,
) -> HResult {
    clear_output(blob);
    clear_output(error);
    // SAFETY: the title supplies a descriptor or null.
    let Some(mut desc) = (unsafe { desc.as_ref() })
        .copied()
        .filter(|_| !blob.is_null())
    else {
        return E_INVALIDARG;
    };
    desc.flags &= !0xff00_0000;
    let Some(address) = crate::host::function("d3d12.dll", "D3D12SerializeRootSignature") else {
        return E_NOTIMPL;
    };
    type Serialize = extern "system" fn(*const RootDesc, u32, BlobOut, BlobOut) -> HResult;
    // SAFETY: the System32 export uses this ABI. The title owns the arrays
    // and keeps them alive through the call.
    let serialize: Serialize = unsafe { std::mem::transmute(address) };
    serialize(&desc, version, blob, error)
}

pub extern "system" fn D3D12SerializeVersionedRootSignature(
    desc: *const VersionedRootDesc,
    blob: BlobOut,
    error: BlobOut,
) -> HResult {
    clear_output(blob);
    clear_output(error);
    // SAFETY: the title supplies a descriptor or null.
    let Some(mut desc) = (unsafe { desc.as_ref() })
        .copied()
        .filter(|_| !blob.is_null())
    else {
        return E_INVALIDARG;
    };
    desc.desc.flags &= !0xff00_0000;
    let Some(address) = crate::host::function("d3d12.dll", "D3D12SerializeVersionedRootSignature")
    else {
        return E_NOTIMPL;
    };
    type Serialize = extern "system" fn(*const VersionedRootDesc, BlobOut, BlobOut) -> HResult;
    // SAFETY: the System32 export uses this ABI. Version selects the title's
    // parameter and sampler layouts, which the host reads directly.
    let serialize: Serialize = unsafe { std::mem::transmute(address) };
    serialize(&desc, blob, error)
}

pub extern "system" fn D3D12CreateRootSignatureDeserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: BlobOut,
) -> HResult {
    clear_output(out);
    if blob.is_null() || size == 0 || iid.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let Some(address) = crate::host::function("d3d12.dll", "D3D12CreateRootSignatureDeserializer")
    else {
        return E_NOTIMPL;
    };
    type Deserialize = extern "system" fn(*const u8, usize, *const Iid, BlobOut) -> HResult;
    // SAFETY: the System32 export uses this ABI, and returns a native COM
    // object with the interface layout used by the console.
    let deserialize: Deserialize = unsafe { std::mem::transmute(address) };
    deserialize(blob, size, iid, out)
}

/// `D3D12ConfigureVirtualMemoryX`: the console's 0x20-byte in/out block.
pub extern "system" fn D3D12ConfigureVirtualMemoryX(config: *mut VirtualMemory) -> HResult {
    device::configure_virtual_memory(config)
}

/// `D3D12XboxCreateDevice`: returns the raw console COM identity only.
///
/// This does not construct a host D3D12 device, allocate GPU resources, or
/// execute commands. Unimplemented device methods fail through typed slots.
pub extern "system" fn D3D12XboxCreateDevice(
    adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut *const Object,
) -> HResult {
    #[cfg(windows)]
    // SAFETY: XMemAlloc and XMemFree are the process's paired runtime callbacks.
    unsafe {
        x2x_gpu::use_console_resource_allocator(super::xmem::XMemAlloc, super::xmem::XMemFree);
    }
    device::create(adapter, parameters, iid, out)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            hle_export!(D3D12ConfigureVirtualMemoryX),
            hle_export!(D3D12XboxCreateDevice),
            hle_export!(D3D12SerializeRootSignature),
            hle_export!(D3D12SerializeVersionedRootSignature),
            hle_export!(D3D12CreateRootSignatureDeserializer),
            HleExport {
                name: "IID_ID3D12Device",
                address: (&raw const IID_ID3D12Device) as usize,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use std::mem::transmute_copy;

    use x2x_gpu::object::{E_INVALIDARG, S_FALSE, S_OK};

    use super::*;
    use crate::{HostPolicy, ImportResolver, ImportSymbol, Provenance, Resolution};

    #[test]
    fn only_backed_exports_are_registered_and_the_iid_is_data() {
        let module = module();
        let names: Vec<_> = module.exports.iter().map(|export| export.name).collect();
        assert_eq!(
            names,
            [
                "D3D12ConfigureVirtualMemoryX",
                "D3D12XboxCreateDevice",
                "D3D12SerializeRootSignature",
                "D3D12SerializeVersionedRootSignature",
                "D3D12CreateRootSignatureDeserializer",
                "IID_ID3D12Device"
            ]
        );
        assert_eq!(
            module.exports[0].address,
            D3D12ConfigureVirtualMemoryX as *const () as usize
        );
        assert_eq!(
            module.exports[1].address,
            D3D12XboxCreateDevice as *const () as usize
        );

        let resolver = crate::HleResolver::new(HostPolicy::none());
        let symbol = ImportSymbol::Name {
            hint: 0,
            name: "IID_ID3D12Device".into(),
        };
        let Resolution::Found {
            address,
            provenance,
        } = resolver.resolve("D3D12_XS.DLL", &symbol)
        else {
            panic!("IID data import was not bound");
        };
        assert_eq!(provenance, Provenance::Hle);
        assert_eq!(address, (&raw const IID_ID3D12Device) as usize);
        // SAFETY: the registry address is our static 16-byte interface ID.
        assert_eq!(unsafe { *(address as *const Iid) }, device::IID);
    }

    fn release(device: *const Object) -> u32 {
        // SAFETY: creation returned our raw object, whose first field is its
        // immutable function table.
        let functions = unsafe { *device.cast::<*const *const ()>() };
        let release: extern "system" fn(*const Object) -> u32 =
            // SAFETY: slot 2 is `IUnknown::Release` for this object.
            unsafe { transmute_copy(&*functions.add(2)) };
        release(device)
    }

    #[cfg(windows)]
    #[test]
    fn root_signatures_round_trip_without_a_gpu() {
        let desc = RootDesc {
            parameter_count: 0,
            parameters: std::ptr::null(),
            sampler_count: 0,
            samplers: std::ptr::null(),
            flags: 0x8000_0001,
        };
        let mut blob = std::ptr::null_mut();
        let mut error = std::ptr::null_mut();
        assert_eq!(
            D3D12SerializeRootSignature(&desc, 1, &mut blob, &mut error),
            S_OK
        );
        assert!(error.is_null());
        assert!(!blob.is_null());

        type Buffer = extern "system" fn(*mut c_void) -> *const u8;
        type Size = extern "system" fn(*mut c_void) -> usize;
        // SAFETY: serialization returned an ID3DBlob with the SDK's table.
        let (bytes, len) = unsafe {
            let table = *blob.cast::<*const *const ()>();
            let buffer: Buffer = transmute_copy(&*table.add(3));
            let size: Size = transmute_copy(&*table.add(4));
            (buffer(blob), size(blob))
        };
        let iid = x2x_gpu::object::guid(
            0x34ab_647b,
            0x3cc8,
            0x46ac,
            [0x84, 0x1b, 0xc0, 0x96, 0x56, 0x45, 0xc0, 0x46],
        );
        let mut deserializer = std::ptr::null_mut();
        assert_eq!(
            D3D12CreateRootSignatureDeserializer(bytes, len, &iid, &mut deserializer),
            S_OK
        );
        assert!(!deserializer.is_null());
        type GetDesc = extern "system" fn(*mut c_void) -> *const RootDesc;
        // SAFETY: the live deserializer owns the description returned by slot 3.
        let flags = unsafe {
            let table = *deserializer.cast::<*const *const ()>();
            let get: GetDesc = transmute_copy(&*table.add(3));
            (*get(deserializer)).flags
        };
        assert_eq!(flags, 1);
        assert_eq!(desc.flags, 0x8000_0001);
        release(deserializer.cast());
        release(blob.cast());

        let versioned = VersionedRootDesc { version: 2, desc };
        assert_eq!(
            D3D12SerializeVersionedRootSignature(&versioned, &mut blob, &mut error),
            S_OK
        );
        assert!(error.is_null());
        assert!(!blob.is_null());
        release(blob.cast());
    }

    #[test]
    fn invalid_root_signature_calls_clear_the_outputs() {
        let mut blob = std::ptr::dangling_mut::<c_void>();
        let mut error = blob;
        assert_eq!(
            D3D12SerializeRootSignature(std::ptr::null(), 1, &mut blob, &mut error),
            E_INVALIDARG
        );
        assert!(blob.is_null() && error.is_null());
        blob = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            D3D12SerializeVersionedRootSignature(std::ptr::null(), &mut blob, std::ptr::null_mut()),
            E_INVALIDARG
        );
        assert!(blob.is_null());
        blob = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            D3D12CreateRootSignatureDeserializer(std::ptr::null(), 0, std::ptr::null(), &mut blob),
            E_INVALIDARG
        );
        assert!(blob.is_null());
    }

    #[test]
    fn exported_creation_preserves_null_contracts_without_a_gpu() {
        let mut device = std::ptr::null();
        assert_eq!(
            D3D12XboxCreateDevice(
                std::ptr::null(),
                std::ptr::null(),
                &device::IID,
                &mut device
            ),
            E_INVALIDARG
        );
        assert_eq!(
            D3D12XboxCreateDevice(
                std::ptr::null(),
                &device::CHECKED_VERSION,
                &device::IID,
                std::ptr::null_mut()
            ),
            S_FALSE
        );
        assert_eq!(
            D3D12XboxCreateDevice(
                std::ptr::null(),
                &device::CHECKED_VERSION,
                &device::IID,
                &mut device
            ),
            S_OK
        );
        assert!(!device.is_null());
        assert_eq!(release(device), 0);
    }

    #[test]
    fn exported_virtual_memory_call_keeps_inputs_and_fills_user_range() {
        assert_eq!(std::mem::size_of::<VirtualMemory>(), 0x20);
        let mut config = VirtualMemory {
            flags: 11,
            page_table_pages: 13,
            preserved_bytes: 17,
            lowest: 0,
            highest: 0,
        };
        assert_eq!(D3D12ConfigureVirtualMemoryX(&mut config), S_OK);
        assert_eq!(
            (
                config.flags,
                config.page_table_pages,
                config.preserved_bytes
            ),
            (11, 13, 17)
        );
        assert!(config.lowest > 0 && config.lowest < config.highest);
        assert_eq!(
            D3D12ConfigureVirtualMemoryX(std::ptr::null_mut()),
            E_INVALIDARG
        );
    }
}
