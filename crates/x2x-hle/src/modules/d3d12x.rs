//! `d3d12_xs.dll`: console device creation and virtual-memory setup.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from VIctory-7900XTX's `victory-hle::modules::d3d12x`
//! (Marvisak and contributors) under GPL-3.0-or-later. Upstream authorship and
//! copyright remain with the original authors. Only backed exports are
//! registered; root-signature serialization is not exposed by this increment.
#![allow(non_snake_case)]

use std::ffi::c_void;

use x2x_gpu::device::{self, VirtualMemory};
use x2x_gpu::object::{HResult, Iid, Object};

use crate::{HleExport, HleModule, hle_export};

/// The title imports this interface ID as data, not as a function.
pub use x2x_gpu::device::IID as IID_ID3D12Device;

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
    device::create(adapter, parameters, iid, out)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "d3d12x",
        dlls: &["d3d12_xs.dll"],
        exports: vec![
            hle_export!(D3D12ConfigureVirtualMemoryX),
            hle_export!(D3D12XboxCreateDevice),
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
