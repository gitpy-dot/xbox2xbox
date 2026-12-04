//! Portable host-adapter metadata and deterministic adapter selection.
//!
//! Selection never touches DXGI or D3D12. Windows discovery lives behind
//! [`cfg(windows)`] helpers at the bottom of this module, so callers and tests
//! can model adapter ordering without initializing hardware.

use std::env::{VarError, var as env_var, var_os as env_var_os};
use std::fmt;

/// Metadata reported by DXGI for a host graphics adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Raw `EnumAdapters1` index, or `None` when an adapter was obtained
    /// directly (for example WARP through `EnumWarpAdapter`).
    pub dxgi_index: Option<u32>,
    /// Adapter description with its terminating NUL removed.
    pub name: String,
    /// PCI vendor identifier.
    pub vendor_id: u32,
    /// PCI device identifier.
    pub device_id: u32,
    /// PCI subsystem identifier.
    pub subsystem_id: u32,
    /// Adapter revision.
    pub revision: u32,
    /// Dedicated video memory in bytes.
    pub dedicated_video_memory: u64,
    /// Dedicated system memory in bytes.
    pub dedicated_system_memory: u64,
    /// Shared system memory in bytes.
    pub shared_system_memory: u64,
    /// Whether DXGI marks this as a software adapter.
    pub software: bool,
}

impl AdapterInfo {
    /// Logs the selected adapter and its memory capacity.
    #[cfg(windows)]
    pub(crate) fn log_selected(&self) {
        tracing::info!(
            dxgi_index = ?self.dxgi_index,
            adapter = %self.name,
            vendor_id = format_args!("{:#06x}", self.vendor_id),
            device_id = format_args!("{:#06x}", self.device_id),
            subsystem_id = format_args!("{:#06x}", self.subsystem_id),
            revision = format_args!("{:#x}", self.revision),
            vram_bytes = self.dedicated_video_memory,
            vram_mib = self.dedicated_video_memory >> 20,
            dedicated_system_mib = self.dedicated_system_memory >> 20,
            shared_system_mib = self.shared_system_memory >> 20,
            software = self.software,
            "host D3D12 adapter"
        );
    }
}

/// A host adapter requested by configuration or environment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AdapterSelection {
    /// Prefer the first hardware adapter, falling back to the first software
    /// adapter only when no hardware adapter exists.
    #[default]
    Automatic,
    /// A raw `IDXGIFactory1::EnumAdapters1` index.
    Index(u32),
    /// A case-insensitive substring of the adapter description.
    Name(String),
    /// Explicitly use the software adapter returned by `EnumWarpAdapter`.
    Warp,
}

impl AdapterSelection {
    /// Parses a trimmed decimal DXGI index or a name substring.
    ///
    /// Empty values are rejected so an accidentally empty name does not match
    /// every adapter.
    pub fn parse(value: &str) -> Result<Self, crate::GpuError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(crate::GpuError::InvalidArgument(
                "host adapter selection is empty",
            ));
        }
        Ok(match value.parse::<u32>() {
            Ok(index) => Self::Index(index),
            Err(_) => Self::Name(value.to_owned()),
        })
    }

    /// Returns whether this selection matches an adapter description.
    #[must_use]
    pub fn matches(&self, adapter: &AdapterInfo) -> bool {
        match self {
            Self::Automatic => !adapter.software,
            Self::Index(index) => adapter.dxgi_index == Some(*index),
            Self::Name(name) => {
                let name = name.to_lowercase();
                !name.is_empty() && adapter.name.to_lowercase().contains(&name)
            }
            Self::Warp => adapter.software,
        }
    }
}

impl fmt::Display for AdapterSelection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Automatic => formatter.write_str("automatic"),
            Self::Index(index) => write!(formatter, "DXGI index {index}"),
            Self::Name(name) => write!(formatter, "name containing {name:?}"),
            Self::Warp => formatter.write_str("WARP"),
        }
    }
}

/// Explicit options for creating a Windows host device.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostOptions {
    /// Use `EnumWarpAdapter`, taking precedence over [`Self::adapter`].
    pub warp: bool,
    /// Normal adapter selection, used when [`Self::warp`] is false.
    pub adapter: AdapterSelection,
}

impl HostOptions {
    /// Builds options without reading process-global state.
    #[must_use]
    pub fn from_values(requested_adapter: Option<&str>, warp: bool) -> Self {
        let adapter = requested_adapter
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .and_then(|value| AdapterSelection::parse(value).ok())
            .unwrap_or(AdapterSelection::Automatic);
        Self { warp, adapter }
    }

    /// Reads `X2X_D3D12_ADAPTER` and `X2X_D3D12_WARP`.
    ///
    /// WARP is enabled only when `X2X_D3D12_WARP` is exactly `1`.
    pub fn from_env() -> Result<Self, crate::GpuError> {
        let requested = match env_var("X2X_D3D12_ADAPTER") {
            Ok(value) => Some(value),
            Err(VarError::NotPresent) => None,
            Err(VarError::NotUnicode(_)) => {
                return Err(crate::GpuError::InvalidArgument(
                    "X2X_D3D12_ADAPTER is not valid Unicode",
                ));
            }
        };
        let warp = env_var_os("X2X_D3D12_WARP").is_some_and(|value| value == "1");
        Ok(Self::from_values(requested.as_deref(), warp))
    }

    /// Returns the effective selection, with explicit WARP taking precedence.
    #[must_use]
    pub fn effective_selection(&self) -> AdapterSelection {
        if self.warp {
            AdapterSelection::Warp
        } else {
            self.adapter.clone()
        }
    }
}

/// Selects the first adapter matching the request in enumeration order.
///
/// Automatic selection prefers hardware while preserving the relative order
/// of hardware adapters. If there is no hardware adapter, it selects the first
/// adapter so a software-only host remains usable.
#[must_use]
pub fn select_adapter(adapters: &[AdapterInfo], selection: &AdapterSelection) -> Option<usize> {
    adapters
        .iter()
        .position(|adapter| selection.matches(adapter))
        .or_else(|| {
            (matches!(selection, AdapterSelection::Automatic) && !adapters.is_empty()).then_some(0)
        })
}

#[cfg(windows)]
mod windows_backend {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
        DXGI_ERROR_UNSUPPORTED, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory4,
    };
    use windows::core::Error;

    use super::AdapterInfo;

    pub(crate) struct DiscoveredAdapter {
        pub(crate) info: AdapterInfo,
        pub(crate) object: IDXGIAdapter1,
    }

    fn info_from_desc(index: Option<u32>, description: DXGI_ADAPTER_DESC1) -> AdapterInfo {
        let end = description
            .Description
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(description.Description.len());
        let name = String::from_utf16_lossy(&description.Description[..end]);
        AdapterInfo {
            dxgi_index: index,
            name,
            vendor_id: description.VendorId,
            device_id: description.DeviceId,
            subsystem_id: description.SubSysId,
            revision: description.Revision,
            dedicated_video_memory: description.DedicatedVideoMemory as u64,
            dedicated_system_memory: description.DedicatedSystemMemory as u64,
            shared_system_memory: description.SharedSystemMemory as u64,
            software: description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
        }
    }

    pub(crate) fn discover_adapters() -> windows::core::Result<Vec<DiscoveredAdapter>> {
        // SAFETY: factory creation does not require any caller-owned pointer.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut adapters = Vec::new();
        for index in 0..=u32::MAX {
            // SAFETY: `factory` is a live DXGI factory and `index` is the raw
            // enumeration index expected by `EnumAdapters1`.
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error),
            };
            // SAFETY: `adapter` is a live DXGI adapter returned by enumeration.
            let description = unsafe { adapter.GetDesc1()? };
            let info = info_from_desc(Some(index), description);
            tracing::debug!(
                dxgi_index = index,
                adapter = %info.name,
                vendor_id = format_args!("{:#06x}", info.vendor_id),
                device_id = format_args!("{:#06x}", info.device_id),
                vram_mib = info.dedicated_video_memory >> 20,
                software = info.software,
                "DXGI adapter"
            );
            adapters.push(DiscoveredAdapter {
                info,
                object: adapter,
            });
        }
        Ok(adapters)
    }

    /// Discovers host adapters without creating a D3D12 device.
    pub fn enumerate_adapters() -> windows::core::Result<Vec<AdapterInfo>> {
        Ok(discover_adapters()?
            .into_iter()
            .map(|adapter| adapter.info)
            .collect())
    }

    pub(crate) fn discover_warp_adapter() -> windows::core::Result<DiscoveredAdapter> {
        // SAFETY: factory creation does not require any caller-owned pointer.
        let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
        // SAFETY: `factory` is live and supports the DXGI 1.4 WARP query.
        let adapter: IDXGIAdapter1 = unsafe { factory.EnumWarpAdapter()? };
        // SAFETY: `adapter` is a live DXGI adapter returned by DXGI.
        let description = unsafe { adapter.GetDesc1()? };
        let info = info_from_desc(None, description);
        if !info.software {
            return Err(Error::from_hresult(DXGI_ERROR_UNSUPPORTED));
        }
        Ok(DiscoveredAdapter {
            info,
            object: adapter,
        })
    }
}

#[cfg(windows)]
pub use windows_backend::enumerate_adapters;
#[cfg(windows)]
pub(crate) use windows_backend::{discover_adapters, discover_warp_adapter};

/// The console's DXGI side: one adapter with one output, reached from the
/// device by interface query. Tables follow the PC interfaces' order
/// (IUnknown, object methods, then each interface's methods).
///
/// SPDX-License-Identifier: GPL-3.0-or-later
/// Ported from VIctory-7900XTX's `victory-gpu::dxgi` (Marvisak and
/// contributors) under GPL-3.0-or-later. No host DXGI object is created:
/// these are CPU proxies answering the title's identity and enumeration
/// queries.
///
/// shortcut: adapter memory sizes are the console title split, not measured;
/// the output mode list is one fixed 60 Hz mode (`X2X_DISPLAY_MODE=WxH`
/// overrides its size), not the host display's.
pub mod console_objects {
    use crate::object::{
        self, E_INVALIDARG, HResult, Iid, MORE_DATA, NOT_FOUND, Object, ObjectKind, S_OK, Table,
        This, guid,
    };

    /// The DXGI device interfaces, base first (as on PC).
    pub(crate) const DEVICE_IIDS: [Iid; 3] = [
        guid(
            0x54ec_77fa,
            0x1377,
            0x44e6,
            [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
        ),
        guid(
            0x77db_970f,
            0x6276,
            0x48ba,
            [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
        ),
        guid(
            0x0500_8617,
            0xfbfd,
            0x4051,
            [0xa7, 0x90, 0x14, 0x48, 0x84, 0xb4, 0xf6, 0xa9],
        ),
    ];
    const ADAPTER_IIDS: [Iid; 3] = [
        guid(
            0x2411_e7e1,
            0x12ac,
            0x4ccf,
            [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
        ),
        guid(
            0x2903_8f61,
            0x3839,
            0x4626,
            [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
        ),
        guid(
            0x0aa1_ae0a,
            0xfa0e,
            0x4b84,
            [0x86, 0x44, 0xe0, 0x5f, 0xf8, 0xe5, 0xac, 0xb5],
        ),
    ];
    const FACTORY_IIDS: [Iid; 3] = [
        guid(
            0x7b71_66ec,
            0x21c7,
            0x44ae,
            [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
        ),
        guid(
            0x770a_ae78,
            0xf26f,
            0x4dba,
            [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
        ),
        guid(
            0x50c8_3a1c,
            0xe072,
            0x4c48,
            [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
        ),
    ];
    const OUTPUT_IIDS: [Iid; 1] = [guid(
        0xae02_eedb,
        0xc735,
        0x4690,
        [0x8d, 0x52, 0x5a, 0x8d, 0xc2, 0x02, 0x13, 0xaa],
    )];

    static DEVICE: Object = Object::new(&DEVICE_FUNCTIONS);
    static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
    static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
    static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

    /// The console DXGI device object (also answers for the D3D12 device).
    pub(crate) fn device() -> This {
        &DEVICE
    }

    /// Whether `iid` names one of the DXGI device interfaces the console
    /// device is reached through.
    pub(crate) fn is_device_interface(iid: *const Iid) -> bool {
        object::is(iid, &DEVICE_IIDS)
    }

    fn query(kind: usize, iid: *const Iid, known: &[Iid], found: This, out: *mut This) -> HResult {
        object::answer(kind, iid, object::is(iid, known).then_some(found), out)
    }

    fn enumeration_not_found(out: *mut This) -> HResult {
        if !out.is_null() {
            // SAFETY: the caller supplies a writable output slot when non-null.
            unsafe { out.write(std::ptr::null()) };
        }
        NOT_FOUND
    }

    extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
        if crate::device::is_device(iid) {
            return object::answer(
                ObjectKind::DxgiDevice.index(),
                iid,
                Some(crate::device::device()),
                out,
            );
        }
        query(ObjectKind::DxgiDevice.index(), iid, &DEVICE_IIDS, this, out)
    }

    extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HResult {
        query(
            ObjectKind::DxgiDevice.index(),
            iid,
            &ADAPTER_IIDS,
            &ADAPTER_OBJECT,
            out,
        )
    }

    extern "system" fn device_adapter(_: This, out: *mut This) -> HResult {
        object::answer(
            ObjectKind::DxgiDevice.index(),
            &ADAPTER_IIDS[0],
            Some(&ADAPTER_OBJECT),
            out,
        )
    }

    extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
        query(ObjectKind::Adapter.index(), iid, &ADAPTER_IIDS, this, out)
    }

    extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HResult {
        query(
            ObjectKind::Adapter.index(),
            iid,
            &FACTORY_IIDS,
            &FACTORY_OBJECT,
            out,
        )
    }

    extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HResult {
        if index != 0 {
            return enumeration_not_found(out);
        }
        object::answer(
            ObjectKind::Adapter.index(),
            &OUTPUT_IIDS[0],
            Some(&OUTPUT_OBJECT),
            out,
        )
    }

    /// `DXGI_ADAPTER_DESC`: name, ids, memory, LUID.
    #[repr(C)]
    pub struct AdapterDescription {
        pub name: [u16; 128],
        pub vendor: u32,
        pub device: u32,
        pub subsystem: u32,
        pub revision: u32,
        pub dedicated_video_memory: usize,
        pub dedicated_system_memory: usize,
        pub shared_system_memory: usize,
        pub luid: [u32; 2],
    }
    const _: () = assert!(std::mem::size_of::<AdapterDescription>() == 0x130);

    const AMD: u32 = 0x1002;

    /// The one console adapter's LUID, as `DXGI_ADAPTER_DESC` and the device's
    /// `GetAdapterLuid` report it.
    pub const ADAPTER_LUID: [u32; 2] = [1, 0];

    extern "system" fn adapter_description(_: This, out: *mut AdapterDescription) -> HResult {
        if out.is_null() {
            return E_INVALIDARG;
        }
        let mut name = [0_u16; 128];
        for (slot, unit) in name
            .iter_mut()
            .zip("Xbox Series X console GPU".encode_utf16())
        {
            *slot = unit;
        }
        let (gpu_optimal, standard) = crate::console::current().title_memory();
        let description = AdapterDescription {
            name,
            vendor: AMD,
            device: 0,
            subsystem: 0,
            revision: 0,
            dedicated_video_memory: gpu_optimal,
            dedicated_system_memory: 0,
            shared_system_memory: standard,
            luid: ADAPTER_LUID,
        };
        // SAFETY: checked non-null; the title passes room for the description.
        unsafe { out.write(description) };
        S_OK
    }

    extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
        query(ObjectKind::Factory.index(), iid, &FACTORY_IIDS, this, out)
    }

    extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HResult {
        if index != 0 {
            return enumeration_not_found(out);
        }
        object::answer(
            ObjectKind::Factory.index(),
            &ADAPTER_IIDS[0],
            Some(&ADAPTER_OBJECT),
            out,
        )
    }

    extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
        query(ObjectKind::Output.index(), iid, &OUTPUT_IIDS, this, out)
    }

    extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HResult {
        query(
            ObjectKind::Output.index(),
            iid,
            &ADAPTER_IIDS,
            &ADAPTER_OBJECT,
            out,
        )
    }

    /// A display mode as the console lists it: size, refresh rate (numerator,
    /// denominator), format, scanline order, scaling, flags.
    #[repr(C)]
    pub struct Mode {
        pub width: u32,
        pub height: u32,
        pub refresh: [u32; 2],
        pub format: u32,
        pub scanlines: u32,
        pub scaling: u32,
        pub flags: u32,
    }
    const _: () = assert!(std::mem::size_of::<Mode>() == 32);

    /// A `WxH` override within the supported range, or the 3840x2160 default.
    fn parse_display_size(value: Option<&str>) -> (u32, u32) {
        let asked = value.and_then(|value| {
            let (width, height) = value.trim().split_once(['x', 'X'])?;
            Some((
                width.trim().parse::<u32>().ok()?,
                height.trim().parse::<u32>().ok()?,
            ))
        });
        match asked {
            Some((width, height))
                if (640..=7680).contains(&width) && (360..=4320).contains(&height) =>
            {
                (width, height)
            }
            _ => (3840, 2160),
        }
    }

    /// `X2X_DISPLAY_MODE=WxH` (or 3840x2160) is the mode the television is
    /// reported to offer; the console title's split is reported as memory.
    fn display_size() -> (u32, u32) {
        static SIZE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
        *SIZE.get_or_init(|| {
            let asked = std::env::var("X2X_DISPLAY_MODE").ok();
            let size = parse_display_size(asked.as_deref());
            tracing::info!(
                width = size.0,
                height = size.1,
                "display mode reported to the title"
            );
            size
        })
    }

    extern "system" fn modes(
        _: This,
        _format: u32,
        _flags: u32,
        count: *mut u32,
        out: *mut Mode,
    ) -> HResult {
        // SAFETY: the title passes its count; null is tolerated as an error.
        let Some(count) = (unsafe { count.as_mut() }) else {
            return E_INVALIDARG;
        };
        if out.is_null() {
            *count = 1;
            return S_OK;
        }
        if *count < 1 {
            return MORE_DATA;
        }
        *count = 1;
        let (width, height) = display_size();
        let mode = Mode {
            width,
            height,
            refresh: [60, 1],
            format: 0,
            scanlines: 1,
            scaling: 0,
            flags: 0,
        };
        // SAFETY: checked non-null; room for `count` >= 1 modes.
        unsafe { out.write(mode) };
        S_OK
    }

    /// IUnknown 3, object 4, device 5 + 2 + 3.
    static DEVICE_FUNCTIONS: Table<32> = {
        let mut functions = object::dxgi_object(object::missing_table::<
            { ObjectKind::DxgiDevice.index() },
            32,
        >());
        functions[0] = device_query as *const ();
        functions[6] = device_parent as *const (); // 0x30
        functions[7] = device_adapter as *const (); // 0x38
        Table(functions)
    };

    /// IUnknown 3, object 4, adapter 3 + 1 + 1.
    static ADAPTER_FUNCTIONS: Table<24> = {
        let mut functions =
            object::dxgi_object(object::missing_table::<{ ObjectKind::Adapter.index() }, 24>());
        functions[0] = adapter_query as *const ();
        functions[6] = adapter_parent as *const (); // 0x30
        functions[7] = adapter_outputs as *const (); // 0x38
        functions[8] = adapter_description as *const (); // 0x40
        Table(functions)
    };

    /// IUnknown 3, object 4, factory 5 + 2 + 11.
    static FACTORY_FUNCTIONS: Table<32> = {
        let mut functions =
            object::dxgi_object(object::missing_table::<{ ObjectKind::Factory.index() }, 32>());
        functions[0] = factory_query as *const ();
        functions[7] = factory_adapters as *const (); // 0x38
        functions[12] = factory_adapters as *const (); // 0x60, the same for version 1
        Table(functions)
    };

    /// IUnknown 3, object 4, output 15 (12 as on PC, then 3 console ones).
    static OUTPUT_FUNCTIONS: Table<32> = {
        let mut functions =
            object::dxgi_object(object::missing_table::<{ ObjectKind::Output.index() }, 32>());
        functions[0] = output_query as *const ();
        functions[6] = output_parent as *const (); // 0x30
        functions[21] = modes as *const (); // 0xa8
        Table(functions)
    };

    #[cfg(test)]
    mod tests {
        use super::super::AdapterInfo;
        use super::*;
        use crate::object::{E_NOINTERFACE, slot};

        type Query = extern "system" fn(This, *const Iid, *mut This) -> HResult;
        type Get = extern "system" fn(This, *mut This) -> HResult;
        type Indexed = extern "system" fn(This, u32, *mut This) -> HResult;
        type Describe = extern "system" fn(This, *mut AdapterDescription) -> HResult;

        #[test]
        fn startup_walks_from_device_to_output() {
            let d3d = crate::device::device();
            let newest_pc = guid(
                0x6007_896c,
                0x3244,
                0x4afd,
                [0xbf, 0x18, 0xa6, 0xd3, 0xbe, 0xda, 0x50, 0x23],
            );
            let mut dxgi = std::ptr::null();
            let qi = slot::<Query>(d3d, 0);
            assert_eq!(qi(d3d, &newest_pc, &mut dxgi), E_NOINTERFACE);
            assert!(dxgi.is_null());
            assert_eq!(qi(d3d, &DEVICE_IIDS[2], &mut dxgi), S_OK);
            assert_eq!(dxgi, device());

            let mut adapter = std::ptr::null();
            assert_eq!(slot::<Get>(dxgi, 0x38)(dxgi, &mut adapter), S_OK);
            let mut description = std::mem::MaybeUninit::<AdapterDescription>::uninit();
            assert_eq!(
                slot::<Describe>(adapter, 0x40)(adapter, description.as_mut_ptr()),
                S_OK
            );
            // SAFETY: written above.
            let description = unsafe { description.assume_init() };
            assert_eq!(description.vendor, AMD);
            let (gpu_optimal, standard) = crate::console::current().title_memory();
            assert_eq!(description.dedicated_video_memory, gpu_optimal);
            assert_eq!(description.shared_system_memory, standard);

            let mut factory = std::ptr::null();
            let parent = slot::<Query>(adapter, 0x30);
            assert_eq!(parent(adapter, &FACTORY_IIDS[2], &mut factory), S_OK);
            let mut again = std::ptr::null();
            assert_eq!(slot::<Indexed>(factory, 0x38)(factory, 0, &mut again), S_OK);
            assert_eq!(again, adapter);

            let mut output = std::ptr::null();
            let outputs = slot::<Indexed>(adapter, 0x38);
            assert_eq!(outputs(adapter, 0, &mut output), S_OK);
            assert!(!output.is_null());
            assert_eq!(outputs(adapter, 1, &mut output), NOT_FOUND);
        }

        #[test]
        fn out_of_range_enumeration_clears_output() {
            for (object, offset) in [
                (&FACTORY_OBJECT, 0x38),
                (&FACTORY_OBJECT, 0x60),
                (&ADAPTER_OBJECT, 0x38),
            ] {
                let enumerate = slot::<Indexed>(object, offset);
                let mut out = object as This;
                assert_eq!(enumerate(object, 1, &mut out), NOT_FOUND);
                assert!(out.is_null());
            }
        }

        #[test]
        fn output_modes_need_a_count_and_report_one_mode() {
            let modes = slot::<extern "system" fn(This, u32, u32, *mut u32, *mut Mode) -> HResult>(
                &OUTPUT_OBJECT,
                0xa8,
            );
            assert_eq!(
                modes(
                    &OUTPUT_OBJECT,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                E_INVALIDARG
            );
            let mut count = 0_u32;
            assert_eq!(
                modes(&OUTPUT_OBJECT, 0, 0, &mut count, std::ptr::null_mut()),
                S_OK
            );
            assert_eq!(count, 1);
            let mut mode = std::mem::MaybeUninit::<Mode>::uninit();
            assert_eq!(
                modes(&OUTPUT_OBJECT, 0, 0, &mut count, mode.as_mut_ptr()),
                S_OK
            );
            // SAFETY: written above.
            let mode = unsafe { mode.assume_init() };
            assert_eq!(mode.refresh, [60, 1]);
            assert_eq!((mode.width, mode.height), (3840, 2160));
        }

        #[test]
        fn display_size_overrides_are_parsed_and_bounded() {
            assert_eq!(parse_display_size(None), (3840, 2160));
            assert_eq!(parse_display_size(Some("1280x720")), (1280, 720));
            assert_eq!(parse_display_size(Some(" 1920X1080 ")), (1920, 1080));
            assert_eq!(parse_display_size(Some("640x360")), (640, 360));
            assert_eq!(parse_display_size(Some("7680x4320")), (7680, 4320));
            for bad in ["", "1920", "x", "0x0", "639x720", "7681x720", "1920x359"] {
                assert_eq!(parse_display_size(Some(bad)), (3840, 2160), "{bad:?}");
            }
        }

        #[test]
        fn private_data_slots_follow_the_dxgi_order() {
            type SetData = extern "system" fn(This, *const Iid, u32, *const u8) -> HResult;
            type SetInterface = extern "system" fn(This, *const Iid, This) -> HResult;
            type GetData = extern "system" fn(This, *const Iid, *mut u32, *mut u8) -> HResult;

            let object = &FACTORY_OBJECT;
            let id = guid(0x1234_5678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);
            let value = 0x1234_5678_u32.to_ne_bytes();

            assert_eq!(
                slot::<SetInterface>(object, 0x20)(object, &id, std::ptr::null_mut()),
                S_OK
            );
            assert_eq!(
                slot::<SetData>(object, 0x18)(object, &id, 4, value.as_ptr()),
                S_OK
            );
            let mut size = 0_u32;
            let mut out = [0_u8; 4];
            assert_eq!(
                slot::<GetData>(object, 0x28)(object, &id, &mut size, out.as_mut_ptr()),
                MORE_DATA
            );
            assert_eq!(size, 4);
            assert_eq!(
                slot::<GetData>(object, 0x28)(object, &id, &mut size, out.as_mut_ptr()),
                S_OK
            );
            assert_eq!((size, out), (4, value));
            let mut other = 0_u32;
            assert_eq!(
                slot::<GetData>(object, 0x28)(
                    object,
                    &guid(0, 0, 0, [0; 8]),
                    &mut other,
                    std::ptr::null_mut()
                ),
                NOT_FOUND
            );
            assert_eq!(other, 0);
        }

        #[test]
        fn adapter_info_is_still_the_host_side_selection_type() {
            let info = AdapterInfo {
                dxgi_index: None,
                name: String::new(),
                vendor_id: AMD,
                device_id: 0,
                subsystem_id: 0,
                revision: 0,
                dedicated_video_memory: 0,
                dedicated_system_memory: 0,
                shared_system_memory: 0,
                software: false,
            };
            assert_eq!(info.vendor_id, 0x1002);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(index: u32, name: &str, software: bool) -> AdapterInfo {
        AdapterInfo {
            dxgi_index: Some(index),
            name: name.to_owned(),
            vendor_id: 0x1002,
            device_id: 0x1234,
            subsystem_id: 0,
            revision: 0,
            dedicated_video_memory: u64::from(index + 1) * (1 << 20),
            dedicated_system_memory: 0,
            shared_system_memory: 0,
            software,
        }
    }

    #[test]
    fn parses_trimmed_index_and_name_substrings() {
        assert_eq!(
            AdapterSelection::parse("  12\t"),
            Ok(AdapterSelection::Index(12))
        );
        assert_eq!(
            AdapterSelection::parse(" Radeon RX "),
            Ok(AdapterSelection::Name("Radeon RX".to_owned()))
        );
        assert_eq!(
            AdapterSelection::parse("  "),
            Err(crate::GpuError::InvalidArgument(
                "host adapter selection is empty"
            ))
        );
    }

    #[test]
    fn index_selection_uses_raw_enumeration_order() {
        let adapters = vec![
            adapter(0, "first", false),
            adapter(1, "integrated", false),
            adapter(2, "discrete", false),
        ];
        assert_eq!(
            select_adapter(&adapters, &AdapterSelection::Index(2)),
            Some(2)
        );
        assert_eq!(select_adapter(&adapters, &AdapterSelection::Index(3)), None);
    }

    #[test]
    fn automatic_selection_prefers_hardware_in_enumeration_order() {
        let adapters = vec![
            adapter(0, "software", true),
            adapter(1, "integrated", false),
            adapter(2, "discrete", false),
        ];
        assert_eq!(
            select_adapter(&adapters, &AdapterSelection::Automatic),
            Some(1)
        );
    }

    #[test]
    fn automatic_selection_falls_back_to_software_only() {
        let adapters = vec![adapter(0, "software", true)];
        assert_eq!(
            select_adapter(&adapters, &AdapterSelection::Automatic),
            Some(0)
        );
        assert_eq!(select_adapter(&[], &AdapterSelection::Automatic), None);
    }

    #[test]
    fn name_selection_is_case_insensitive_and_takes_first_match() {
        let adapters = vec![
            adapter(0, "Radeon RX 7900", false),
            adapter(1, "radeon rx 7800", false),
        ];
        assert_eq!(
            select_adapter(&adapters, &AdapterSelection::Name("RADEON RX".to_owned())),
            Some(0)
        );
        assert_eq!(
            select_adapter(&adapters, &AdapterSelection::Name(String::new())),
            None
        );
    }

    #[test]
    fn explicit_warp_takes_precedence_over_adapter_selection() {
        let adapters = vec![adapter(0, "hardware", false), adapter(1, "software", true)];
        let options = HostOptions::from_values(Some("0"), true);
        assert_eq!(options.effective_selection(), AdapterSelection::Warp);
        assert_eq!(
            select_adapter(&adapters, &options.effective_selection()),
            Some(1)
        );
    }

    #[test]
    fn empty_environment_value_means_automatic() {
        assert_eq!(
            HostOptions::from_values(Some("  "), false),
            HostOptions::default()
        );
    }
}
