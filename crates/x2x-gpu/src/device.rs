//! The first console-facing D3D12.X device object.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw layout, interface IDs, virtual-memory contract and missing-slot
//! behavior are ported from VIctory-7900XTX's `victory-gpu::device`
//! (Marvisak and contributors) under GPL-3.0-or-later. Upstream authorship and
//! copyright remain with the original authors. This increment deliberately
//! creates no host D3D12 device and executes no GPU work.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::object::{
    self, E_FAIL, E_INVALIDARG, E_NOINTERFACE, HResult, Iid, Object, S_FALSE, S_OK, Table, This,
};

const DEVICE_IID: Iid = crate::object::guid(
    0x1898_19f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

/// `IID_ID3D12Device`, exported by `d3d12_xs.dll` as data.
pub static IID: Iid = DEVICE_IID;

/// `ID3D12Device1` through `ID3D12Device8`, followed by `ID3D12Device11`.
pub const LEVEL_IIDS: [Iid; 9] = [
    crate::object::guid(
        0x77ac_ce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    crate::object::guid(
        0x30ba_a41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    crate::object::guid(
        0x81da_dc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    crate::object::guid(
        0xe865_df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    crate::object::guid(
        0x8b4f_173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    crate::object::guid(
        0xc70b_221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    crate::object::guid(
        0x5c01_4b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    crate::object::guid(
        0x728f_1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    crate::object::guid(
        0x5405_c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

/// Every device interface this raw object answers for, including the base.
pub const DEVICE_IIDS: [Iid; 10] = [
    DEVICE_IID,
    LEVEL_IIDS[0],
    LEVEL_IIDS[1],
    LEVEL_IIDS[2],
    LEVEL_IIDS[3],
    LEVEL_IIDS[4],
    LEVEL_IIDS[5],
    LEVEL_IIDS[6],
    LEVEL_IIDS[7],
    LEVEL_IIDS[8],
];

/// The only parameter layout whose device field offsets are confirmed.
pub const CHECKED_VERSION: u32 = 0x0002_0004;
const UNSUPPORTED: HResult = 0x887a_0004_u32 as i32;
const HIGHEST_FEATURE_LEVEL: u32 = 0xc200;

/// Feature query 2: the highest of the requested feature levels we support.
#[repr(C)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}
const _: () = assert!(size_of::<FeatureLevels>() == 0x18);

/// Feature query 0 for the console's RDNA 2 GPU. Index 11 is console-only.
const OPTIONS: [u32; 16] = [1, 1, 2, 3, 3, 1, 1, 1, 3, 40, 0, 0, 0, 0, 1, 2];

/// The object header followed by the fields read by inlined title code.
#[repr(C)]
pub struct Device {
    object: Object,
    /// GPU address of a null constant buffer; none is allocated yet.
    null_constant_buffer: u64,
    /// Byte 0 is non-zero so title-side inline calls reach the vtable.
    out_of_line: [u32; 16],
}
const _: () = assert!(size_of::<Device>() == 0x58);
const _: () = assert!(size_of::<Object>() == 0x10);

/// Device11 selects the newer queue/list layouts; parameter version 2.4 alone
/// does not distinguish the two title generations.
static NEWER: AtomicBool = AtomicBool::new(false);

pub(crate) fn newer() -> bool {
    NEWER.load(Ordering::Relaxed)
}

/// One immutable device identity per process, as on the console.
static DEVICE: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

pub(crate) fn device() -> This {
    (&raw const DEVICE).cast()
}

pub(crate) fn is_device(iid: *const Iid) -> bool {
    object::is(iid, &DEVICE_IIDS)
}

/// `D3D12XboxCreateDevice`: `(adapter, parameters, iid, out)`.
///
/// A null output is a supported capability query and returns `S_FALSE`.
/// Unsupported parameter versions and interface IDs fail before any object or
/// host resource is created.
pub extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if parameters.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title supplies a parameter block and ID.
    let (version, iid) = unsafe { (parameters.read(), &*iid) };
    tracing::info!(version = format_args!("{version:#x}"), "D3D12.X device");
    if version != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{version:#x}"),
            checked = format_args!("{CHECKED_VERSION:#x}"),
            "unsupported D3D12.X device parameter layout"
        );
        return E_INVALIDARG;
    }
    if !is_device(iid) {
        tracing::warn!(iid = %object::guid_text(iid), "unknown device interface");
        return E_NOINTERFACE;
    }
    if *iid == LEVEL_IIDS[8] {
        NEWER.store(true, Ordering::Relaxed);
    }
    if out.is_null() {
        return S_FALSE;
    }
    // SAFETY: `DEVICE` is the static object with the asserted layout.
    let layout = unsafe { &*std::ptr::addr_of!(DEVICE) };
    debug_assert_eq!(layout.null_constant_buffer, 0);
    debug_assert_eq!(layout.out_of_line[0], 1);

    object::answer(object::DEVICE, iid, Some(device()), out)
}

extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HResult {
    if is_device(iid) {
        return object::answer(object::DEVICE, iid, Some(this), out);
    }
    if crate::dxgi::console_objects::is_device_interface(iid) {
        return object::answer(
            object::ObjectKind::DxgiDevice.index(),
            iid,
            Some(crate::dxgi::console_objects::device()),
            out,
        );
    }
    object::answer(object::DEVICE, iid, None, out)
}

extern "system" fn node_count(_: This) -> u32 {
    1
}

extern "system" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HResult {
    const OPTIONS_QUERY: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const FEATURE_LEVELS: u32 = 2;
    const FORMAT_SUPPORT: u32 = 3;
    const MULTISAMPLE: u32 = 4;
    let expected = match feature {
        OPTIONS_QUERY => size_of_val(&OPTIONS),
        ARCHITECTURE => 16,
        FEATURE_LEVELS => size_of::<FeatureLevels>(),
        FORMAT_SUPPORT => 12,
        MULTISAMPLE => 16,
        _ => {
            tracing::warn!(feature, size, "device feature query not implemented");
            return object::E_NOTIMPL;
        }
    };
    if data.is_null() || size as usize != expected {
        return E_INVALIDARG;
    }
    match feature {
        OPTIONS_QUERY => {
            // SAFETY: checked size and non-null output.
            unsafe { data.cast::<[u32; 16]>().write_unaligned(OPTIONS) };
            S_OK
        }
        ARCHITECTURE => {
            // SAFETY: checked size and non-null in/out block.
            let mut architecture = unsafe { data.cast::<[u32; 4]>().read_unaligned() };
            if architecture[0] != 0 {
                return E_INVALIDARG;
            }
            architecture[1..].copy_from_slice(&[0, 1, 1]);
            // SAFETY: the checked output block remains valid for this write.
            unsafe { data.cast::<[u32; 4]>().write_unaligned(architecture) };
            S_OK
        }
        FEATURE_LEVELS => {
            // SAFETY: checked size and non-null in/out block.
            let mut query = unsafe { data.cast::<FeatureLevels>().read_unaligned() };
            if query.requested.is_null() {
                return E_INVALIDARG;
            }
            // SAFETY: the title supplies `count` readable feature-level values.
            let requested =
                unsafe { std::slice::from_raw_parts(query.requested, query.count as usize) };
            let Some(highest) = requested
                .iter()
                .copied()
                .filter(|&level| level <= HIGHEST_FEATURE_LEVEL)
                .max()
            else {
                return UNSUPPORTED;
            };
            query.highest = highest;
            // SAFETY: the checked output block remains valid for this write.
            unsafe { data.cast::<FeatureLevels>().write_unaligned(query) };
            S_OK
        }
        FORMAT_SUPPORT => {
            // SAFETY: checked size and non-null in/out block.
            let mut query = unsafe { data.cast::<[u32; 3]>().read_unaligned() };
            query[1] = 0x7fff_ffff;
            query[2] = 0xffff;
            // SAFETY: the checked output block remains valid for this write.
            unsafe { data.cast::<[u32; 3]>().write_unaligned(query) };
            S_OK
        }
        MULTISAMPLE => {
            // SAFETY: checked size and non-null in/out block.
            let mut query = unsafe { data.cast::<[u32; 4]>().read_unaligned() };
            query[3] = u32::from(matches!(query[1], 1 | 2 | 4 | 8));
            // SAFETY: the checked output block remains valid for this write.
            unsafe { data.cast::<[u32; 4]>().write_unaligned(query) };
            S_OK
        }
        _ => unreachable!("feature was checked above"),
    }
}

extern "system" fn removed_reason(_: This) -> HResult {
    S_OK
}

/// The exact 0x20-byte in/out block used by the console runtime.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualMemory {
    pub flags: u32,
    /// GPU page-table size in 4 MiB pages.
    pub page_table_pages: u32,
    /// Memory preserved across title processes for the frame buffer.
    pub preserved_bytes: u32,
    /// Out: the inclusive range in which graphics addresses fall.
    pub lowest: u64,
    pub highest: u64,
}
const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// `D3D12ConfigureVirtualMemoryX`, called before graphics allocation.
///
/// Console GPU addresses are CPU addresses, so the reported range is the
/// process's safe user-address range supplied by the host OS.
pub extern "system" fn configure_virtual_memory(config: *mut VirtualMemory) -> HResult {
    // SAFETY: the title passes its configuration; null is tolerated.
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    tracing::info!(
        flags = config.flags,
        page_table_pages = config.page_table_pages,
        preserved_bytes = config.preserved_bytes,
        "graphics virtual memory"
    );
    (config.lowest, config.highest) = user_space();
    S_OK
}

fn user_space() -> (u64, u64) {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
        // SAFETY: plain data, completely filled by the call.
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid output pointer.
        unsafe { GetSystemInfo(&mut info) };
        (
            info.lpMinimumApplicationAddress as u64,
            info.lpMaximumApplicationAddress as u64,
        )
    }
    #[cfg(not(windows))]
    {
        (0x1_0000, 0x7fff_fffe_ffff)
    }
}

/// The 16-byte reply of device slot 68, the console's GPU hardware
/// configuration IOCTL (`0x7900c1fc`) as the runtime reads it: GPU clock in
/// Hz, console type, and — on Xbox One only — compute units, which Scarlett
/// leaves zero.
///
/// Layout and values follow `omonkeyz/xbox-emulator`'s
/// `console_slots_dev2::console_info` and `xgs_kmd_emu::gpu_reply`
/// (GPL-3.0, commit `a618736`); the GPU clocks are that project's model.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareConfiguration {
    pub clock_hz: u64,
    pub console_type: u32,
    pub reserved: u32,
}
const _: () = assert!(size_of::<HardwareConfiguration>() == 0x10);

/// Console type numbers reported at word 2 of the hardware configuration.
const CONSOLE_TYPE_SERIES_S: u32 = 4;
const CONSOLE_TYPE_SERIES_X: u32 = 5;

const fn hardware_configuration(console: crate::console::Console) -> HardwareConfiguration {
    match console {
        crate::console::Console::SeriesX => HardwareConfiguration {
            clock_hz: 1_825_000_000,
            console_type: CONSOLE_TYPE_SERIES_X,
            reserved: 0,
        },
        crate::console::Console::SeriesS => HardwareConfiguration {
            clock_hz: 1_563_000_000,
            console_type: CONSOLE_TYPE_SERIES_S,
            reserved: 0,
        },
    }
}

/// Device slot 68: fill in the console's GPU hardware configuration.
extern "system" fn console_info(_: This, out: *mut HardwareConfiguration) -> HResult {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title supplies a writable 16-byte block.
    unsafe { out.write_unaligned(hardware_configuration(crate::console::current())) };
    S_OK
}

/// The driver level the title last posted through device slot 72.
static DRIVER_LEVEL: AtomicU32 = AtomicU32::new(0);

/// Device slot 72: post the driver level. The console KMD accepts 5..=10 and
/// rejects anything else with `E_INVALIDARG`.
extern "system" fn set_driver_level(_: This, level: u32) -> HResult {
    if !(5..=10).contains(&level) {
        return E_INVALIDARG;
    }
    DRIVER_LEVEL.store(level, Ordering::Release);
    S_OK
}

/// The last accepted driver level, or `None` before the title posts one.
pub fn driver_level() -> Option<u32> {
    let level = DRIVER_LEVEL.load(Ordering::Acquire);
    (level != 0).then_some(level)
}

/// Device slot 43: the LUID of the one console adapter, identical to the one
/// its DXGI adapter description carries.
extern "system" fn adapter_luid(_: This, out: *mut [u32; 2]) {
    if !out.is_null() {
        // SAFETY: the title supplies an 8-byte LUID output.
        unsafe { out.write_unaligned(crate::dxgi::console_objects::ADAPTER_LUID) };
    }
}

/// Device slot 40: `SetStablePowerState`. The console driver has no stable
/// power state to enter and fails the call.
extern "system" fn set_stable_power_state(_: This, _enable: i32) -> HResult {
    E_FAIL
}

/// Slots the console answers with `E_NOTIMPL`: 31..=35 are the methods the
/// Series driver leaves unimplemented, and 83, 85 and 88 are the opaque
/// preview resources and the Xbox One multi-fence entry, which Series consoles
/// do not provide.
extern "system" fn not_implemented(_: This) -> HResult {
    object::E_NOTIMPL
}

/// Room beyond all known device levels makes newer title calls fail safely.
static FUNCTIONS: Table<160> = {
    let mut functions = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    functions[0] = query_interface as *const ();
    functions[7] = node_count as *const ();
    functions[8] = crate::console_queue::create as *const ();
    functions[9] = crate::console_list::create_allocator as *const ();
    functions[10] = crate::console_pipeline::create_graphics as *const (); // 0x50
    functions[11] = crate::console_pipeline::create_compute as *const (); // 0x58
    functions[12] = crate::console_list::create_list as *const ();
    functions[13] = check_feature_support as *const ();
    functions[14] = crate::console_descriptor::create_heap as *const ();
    functions[15] = crate::console_descriptor::increment_size as *const ();
    functions[16] = crate::console_root::create as *const ();
    functions[17] = crate::console_descriptor::create_cbv as *const ();
    functions[18] = crate::console_descriptor::create_srv as *const ();
    functions[19] = crate::console_descriptor::create_uav as *const ();
    functions[20] = crate::console_descriptor::create_rtv as *const ();
    functions[21] = crate::console_descriptor::create_dsv as *const ();
    functions[22] = crate::console_descriptor::create_sampler as *const ();
    functions[23] = crate::console_descriptor::copy as *const ();
    functions[24] = crate::console_descriptor::copy_simple as *const ();
    functions[25] = crate::console_resource::allocation_info as *const ();
    functions[26] = crate::console_resource::custom_heap_properties as *const ();
    functions[27] = crate::console_resource::create_committed as *const ();
    functions[28] = crate::console_resource::create_heap as *const ();
    functions[29] = crate::console_resource::create_placed as *const ();
    functions[31] = not_implemented as *const (); // 0xf8
    functions[32] = not_implemented as *const (); // 0x100
    functions[33] = not_implemented as *const (); // 0x108
    functions[34] = not_implemented as *const (); // 0x110
    functions[35] = not_implemented as *const (); // 0x118
    functions[36] = crate::console_fence::create as *const ();
    functions[37] = removed_reason as *const ();
    functions[38] = crate::console_resource::copyable_footprints as *const ();
    functions[39] = crate::console_query::create as *const ();
    functions[40] = set_stable_power_state as *const (); // 0x140
    functions[41] = crate::console_signature::create as *const ();
    functions[43] = adapter_luid as *const (); // 0x158
    functions[44] = crate::console_resource::create_placed_at_address as *const (); // 0x160
    functions[45] = crate::console_resource::create_placed_resource_x2 as *const (); // 0x168
    functions[48] = crate::console_queue::create_x as *const ();
    functions[61] = crate::console_descriptor::create_sampler_x as *const ();
    functions[62] = crate::console_pipeline::create_compute_x as *const (); // 0x1f0
    functions[68] = console_info as *const (); // 0x220 hardware configuration
    functions[69] = object::ignore as *const (); // 0x228 debug error filter
    functions[70] = crate::console_descriptor::create_placed_srv as *const ();
    functions[71] = crate::console_descriptor::create_placed_uav as *const ();
    functions[72] = set_driver_level as *const (); // 0x240 driver level
    functions[73] = crate::console_list::create_list_x as *const ();
    functions[74] = crate::console_resource::register_page_pool as *const ();
    functions[75] = crate::console_resource::unregister_page_pool as *const ();
    functions[76] = crate::console_resource::create_committed as *const ();
    functions[77] = crate::console_resource::create_component_placed as *const ();
    functions[78] = crate::frame::set_interval as *const (); // 0x270
    functions[79] = crate::frame::schedule as *const (); // 0x278
    functions[80] = crate::frame::wait as *const (); // 0x280
    functions[81] = crate::frame::statistics as *const (); // 0x288
    functions[83] = not_implemented as *const (); // 0x298 opaque committed resource
    functions[84] = crate::console_fence::multi_fence as *const (); // 0x2a0
    functions[85] = not_implemented as *const (); // 0x2a8 opaque allocation info
    functions[88] = not_implemented as *const (); // 0x2c0 Xbox One multi-fence
    functions[86] = crate::console_pipeline::create_stream as *const (); // 0x2b0
    functions[108] = crate::console_resource::allocation_info2 as *const ();
    functions[127] = crate::console_resource::create_committed3 as *const ();
    functions[133] = crate::console_resource::create_at_address as *const ();
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn create_as(iid: &Iid) -> (HResult, This) {
        let version = CHECKED_VERSION;
        let mut device = std::ptr::null();
        let hr = create(std::ptr::null(), &version, iid, &mut device);
        (hr, device)
    }

    #[test]
    fn device_layout_matches_inlined_title_reads() {
        assert_eq!(size_of::<Device>(), 0x58);
        assert_eq!(std::mem::align_of::<Device>(), std::mem::align_of::<u64>());
        // SAFETY: the static device has the asserted complete layout.
        let device = unsafe { &*std::ptr::addr_of!(DEVICE) };
        assert_eq!(device.null_constant_buffer, 0);
        assert_eq!(device.out_of_line[0], 1);
        assert!(FUNCTIONS.0[..7].iter().all(|function| !function.is_null()));
    }

    #[test]
    fn creation_validates_pointers_version_and_iid() {
        let mut out = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &IID, &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create(
                std::ptr::null(),
                &CHECKED_VERSION,
                std::ptr::null(),
                &mut out
            ),
            E_INVALIDARG
        );
        let wrong_version = CHECKED_VERSION + 1;
        assert_eq!(
            create(std::ptr::null(), &wrong_version, &IID, &mut out),
            E_INVALIDARG
        );
        let unknown = crate::object::guid(1, 2, 3, [4; 8]);
        assert_eq!(
            create(std::ptr::null(), &CHECKED_VERSION, &unknown, &mut out),
            E_NOINTERFACE
        );
        assert_eq!(
            create(
                std::ptr::null(),
                &CHECKED_VERSION,
                &IID,
                std::ptr::null_mut()
            ),
            S_FALSE
        );
        assert_eq!(
            object::guid_text(&IID),
            "189819f1-1db6-4b57-be54-1821339b85f7"
        );
    }

    #[test]
    fn creation_and_queries_return_one_identity_at_every_level() {
        for iid in std::iter::once(&IID).chain(&LEVEL_IIDS) {
            let (hr, created) = create_as(iid);
            assert_eq!(hr, S_OK, "{iid:02x?}");
            assert_eq!(created, device());
            object::release(created);

            let mut found = std::ptr::null();
            assert_eq!(
                query_interface(created, iid, &mut found),
                S_OK,
                "{iid:02x?}"
            );
            assert_eq!(found, created);
            object::release(found);
        }
        let mut found = std::ptr::null();
        assert_eq!(
            query_interface(device(), &object::IUNKNOWN, &mut found),
            S_OK
        );
        assert_eq!(found, device());
        object::release(found);
    }

    #[test]
    fn the_device_hands_out_the_dxgi_device_for_dxgi_queries() {
        type Query = extern "system" fn(This, *const Iid, *mut This) -> HResult;
        let query: Query = object::slot(device(), 0);
        for iid in crate::dxgi::console_objects::DEVICE_IIDS {
            let mut out = std::ptr::null();
            assert_eq!(query(device(), &iid, &mut out), S_OK, "{iid:02x?}");
            assert_eq!(out, crate::dxgi::console_objects::device());
            object::release(out);
        }
        let mut dxgi = std::ptr::null();
        assert_eq!(
            query(
                device(),
                &crate::dxgi::console_objects::DEVICE_IIDS[2],
                &mut dxgi
            ),
            S_OK
        );
        let mut back = std::ptr::null();
        let dxgi_query: Query = object::slot(dxgi, 0);
        assert_eq!(dxgi_query(dxgi, &IID, &mut back), S_OK);
        assert_eq!(back, device());
        object::release(back);
    }

    #[test]
    fn create_fence_slot_returns_the_console_fence_contract() {
        type Create = extern "system" fn(This, u64, u32, *const Iid, *mut This) -> HResult;
        type Release = extern "system" fn(This) -> u32;
        type Completed = extern "system" fn(This) -> u64;

        let create: Create = object::slot(device(), 0x120);
        let mut fence = std::ptr::null();
        assert_eq!(
            create(
                device(),
                7,
                2,
                &crate::console_fence::FENCE_IIDS[0],
                &mut fence
            ),
            S_OK
        );
        assert!(!fence.is_null());
        let completed: Completed = object::slot(fence, 0x40);
        assert_eq!(completed(fence), 7);
        let release: Release = object::slot(fence, 0x10);
        assert_eq!(release(fence), 0);
    }

    #[test]
    fn create_root_signature_slot_returns_an_owned_console_object() {
        type Create =
            extern "system" fn(This, u32, *const u8, usize, *const Iid, *mut This) -> HResult;
        type Release = extern "system" fn(This) -> u32;
        let blob = *b"RTS0\x01\x02\x03\x04";
        let create: Create = object::slot(device(), 0x80);
        let mut root = std::ptr::null();
        assert_eq!(
            create(
                device(),
                0,
                blob.as_ptr(),
                blob.len(),
                &crate::console_root::ROOT_SIGNATURE_IIDS[0],
                &mut root,
            ),
            S_OK
        );
        assert!(!root.is_null());
        let release: Release = object::slot(root, 0x10);
        assert_eq!(release(root), 0);
    }

    #[test]
    fn create_descriptor_heap_slot_returns_a_console_heap() {
        #[repr(C)]
        struct Extended {
            desc: crate::console_descriptor::HeapDesc,
            placement: crate::console_descriptor::Placement,
        }
        type Create = extern "system" fn(
            This,
            *const crate::console_descriptor::HeapDesc,
            *const Iid,
            *mut This,
        ) -> HResult;
        type Release = extern "system" fn(This) -> u32;
        type Start = extern "system" fn(This) -> u64;

        let extended = Extended {
            desc: crate::console_descriptor::HeapDesc {
                kind: 0,
                count: 4,
                flags: 0,
                nodes: 0,
            },
            placement: crate::console_descriptor::Placement::default(),
        };
        let create: Create = object::slot(device(), 0x70);
        let mut heap = std::ptr::null();
        assert_eq!(
            create(
                device(),
                &extended.desc,
                &crate::console_descriptor::HEAP_IIDS[0],
                &mut heap,
            ),
            S_OK
        );
        assert!(!heap.is_null());
        let start: Start = object::slot(heap, 0x48);
        assert_ne!(start(heap), 0);
        assert_eq!(start(heap) % 64, 0);
        let release: Release = object::slot(heap, 0x10);
        assert_eq!(release(heap), 0);
    }

    #[test]
    fn page_pool_slots_register_and_unregister() {
        type Register = extern "system" fn(This, u64, u32, *mut usize) -> HResult;
        type Unregister = extern "system" fn(This, usize) -> HResult;
        let register: Register = object::slot(device(), 0x250);
        let unregister: Unregister = object::slot(device(), 0x258);
        let mut handle = 0_usize;
        assert_eq!(register(device(), 0x2_0000, 4, &mut handle), S_OK);
        assert!(handle >= 1);
        assert_eq!(unregister(device(), handle), S_OK);
        assert_eq!(unregister(device(), handle), E_INVALIDARG);
    }

    #[test]
    fn create_query_and_signature_slots_return_live_console_objects() {
        type CreateQuery = extern "system" fn(
            This,
            *const crate::console_query::Desc,
            *const Iid,
            *mut This,
        ) -> HResult;
        type CreateSignature = extern "system" fn(
            This,
            *const crate::console_signature::Desc,
            This,
            *const Iid,
            *mut This,
        ) -> HResult;
        type Release = extern "system" fn(This) -> u32;

        let mut query_heap = std::ptr::null();
        let create_query: CreateQuery = object::slot(device(), 0x138);
        assert_eq!(
            create_query(
                device(),
                &crate::console_query::Desc {
                    kind: 0,
                    count: 8,
                    nodes: 0,
                },
                &crate::console_query::HEAP_IIDS[0],
                &mut query_heap,
            ),
            S_OK
        );
        assert!(!query_heap.is_null());
        let release: Release = object::slot(query_heap, 0x10);
        assert_eq!(release(query_heap), 0);

        let arguments = [[2u32, 4, 1, 1]];
        let mut signature = std::ptr::null();
        let create_signature: CreateSignature = object::slot(device(), 0x148);
        assert_eq!(
            create_signature(
                device(),
                &crate::console_signature::Desc {
                    stride: 16,
                    count: 1,
                    arguments: arguments.as_ptr(),
                    nodes: 0,
                },
                std::ptr::null(),
                &crate::console_signature::SIGNATURE_IIDS[0],
                &mut signature,
            ),
            S_OK
        );
        assert!(!signature.is_null());
        assert_eq!(release(signature), 0);
    }

    #[test]
    fn create_pipeline_slots_retain_console_shader_containers() {
        type CreateCompute = extern "system" fn(
            This,
            *const crate::console_pipeline::ComputeHead,
            *const Iid,
            *mut This,
        ) -> HResult;
        type CreateStream = extern "system" fn(
            This,
            *const crate::console_pipeline::StreamDesc,
            *const Iid,
            *mut This,
        ) -> HResult;
        type Release = extern "system" fn(This) -> u32;

        let code = [0x44, 0x58, 0x42, 0x43];
        let mut pipeline = std::ptr::null();
        let create_compute: CreateCompute = object::slot(device(), 0x58);
        assert_eq!(
            create_compute(
                device(),
                &crate::console_pipeline::ComputeHead {
                    root: std::ptr::null(),
                    stage: crate::console_pipeline::Bytecode {
                        code: code.as_ptr(),
                        size: code.len(),
                    },
                },
                &crate::console_pipeline::PIPELINE_IID,
                &mut pipeline,
            ),
            S_OK
        );
        assert!(!pipeline.is_null());
        let release: Release = object::slot(pipeline, 0x10);
        assert_eq!(release(pipeline), 0);

        let stream = [0_u8; 16];
        let create_stream: CreateStream = object::slot(device(), 0x2b0);
        assert_eq!(
            create_stream(
                device(),
                &crate::console_pipeline::StreamDesc {
                    size: stream.len(),
                    stream: stream.as_ptr(),
                },
                &crate::console_pipeline::PIPELINE_IID,
                &mut pipeline,
            ),
            S_OK
        );
        assert!(!pipeline.is_null());
        assert_eq!(release(pipeline), 0);
    }

    #[test]
    fn create_command_queue_slots_return_live_queue_objects() {
        type Create = extern "system" fn(
            This,
            *const crate::console_queue::QueueDesc,
            *const Iid,
            *mut This,
        ) -> HResult;
        type CreateX = extern "system" fn(
            This,
            *const crate::console_queue::QueueDescX,
            *const Iid,
            *mut This,
        ) -> HResult;
        type Release = extern "system" fn(This) -> u32;
        let desc = crate::console_queue::QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        };
        let mut queue = std::ptr::null();
        let create: Create = object::slot(device(), 0x40);
        assert_eq!(
            create(
                device(),
                &desc,
                &crate::console_queue::QUEUE_IIDS[0],
                &mut queue
            ),
            S_OK
        );
        assert!(!queue.is_null());
        let release: Release = object::slot(queue, 0x10);
        assert_eq!(release(queue), 0);

        let desc = crate::console_queue::QueueDescX {
            kind: 2,
            flags: 0,
            engine_or_pipe: 1,
            queue: 0,
        };
        let create_x: CreateX = object::slot(device(), 0x180);
        assert_eq!(
            create_x(
                device(),
                &desc,
                &crate::console_queue::QUEUE_IIDS[0],
                &mut queue
            ),
            S_OK
        );
        assert!(!queue.is_null());
        assert_eq!(release(queue), 0);
    }

    #[test]
    fn interface_query_null_and_failure_contracts_match_com() {
        let mut found = device();
        assert_eq!(
            query_interface(device(), std::ptr::null(), &mut found),
            E_NOINTERFACE
        );
        assert!(found.is_null());
        let unknown = crate::object::guid(1, 2, 3, [4; 8]);
        found = device();
        assert_eq!(
            query_interface(device(), &unknown, &mut found),
            E_NOINTERFACE
        );
        assert!(found.is_null());
        assert_eq!(
            query_interface(device(), &IID, std::ptr::null_mut()),
            object::E_POINTER
        );
    }

    #[test]
    fn device_object_private_data_and_name_methods_are_live() {
        type Get = extern "system" fn(This, *const Iid, *mut u32, *mut u8) -> HResult;
        type Set = extern "system" fn(This, *const Iid, u32, *const u8) -> HResult;
        type Name = extern "system" fn(This, *const u16) -> HResult;
        let get: Get = object::slot(device(), 0x18);
        let set: Set = object::slot(device(), 0x20);
        let set_name_fn: Name = object::slot(device(), 0x30);
        let tag = crate::object::guid(0xfeed, 0xface, 0xcafe, [0x42; 8]);

        assert_eq!(set(device(), &tag, 3, b"abc".as_ptr()), S_OK);
        let mut size = 0;
        let mut data = [0; 3];
        assert_eq!(get(device(), &tag, &mut size, std::ptr::null_mut()), S_OK);
        assert_eq!(size, 3);
        size = 2;
        assert_eq!(
            get(device(), &tag, &mut size, data.as_mut_ptr()),
            object::MORE_DATA
        );
        assert_eq!(size, 3);
        assert_eq!(data, [0; 3]);
        assert_eq!(get(device(), &tag, &mut size, data.as_mut_ptr()), S_OK);
        assert_eq!(&data, b"abc");
        assert_eq!(set(device(), &tag, 0, std::ptr::null()), S_OK);
        size = 3;
        assert_eq!(
            get(device(), &tag, &mut size, data.as_mut_ptr()),
            object::NOT_FOUND
        );
        assert_eq!(size, 0);
        assert_eq!(set_name_fn(device(), std::ptr::null()), S_OK);
        let name = ['x' as u16, 'y' as u16, 0];
        assert_eq!(set_name_fn(device(), name.as_ptr()), S_OK);
    }

    #[test]
    fn descriptor_creation_and_copy_slots_write_title_memory() {
        type CreateCbv = extern "system" fn(This, *const [u32; 4], u64);
        type CopySimple = extern "system" fn(This, u32, u64, u64, u32);

        let desc = [0x1000, 0, 512, 0];
        let mut slot = [0_u8; 32];
        let handle = slot.as_mut_ptr() as u64;
        let create_cbv: CreateCbv = object::slot(device(), 0x88);
        create_cbv(device(), &desc, handle);
        assert_eq!(
            crate::console_descriptor::view(handle),
            Some(crate::console_descriptor::View::Constant(0x1000, 512))
        );

        let mut destination = [0_u8; 64];
        let copy_simple: CopySimple = object::slot(device(), 0xc0);
        copy_simple(
            device(),
            1,
            destination.as_mut_ptr() as u64,
            slot.as_ptr() as u64,
            0,
        );
        assert_eq!(&destination[..32], &slot[..]);

        let untouched = destination;
        copy_simple(
            device(),
            1,
            destination.as_mut_ptr() as u64,
            slot.as_ptr() as u64,
            7,
        );
        assert_eq!(destination, untouched);
    }

    #[test]
    fn copyable_footprints_slot_places_a_buffer() {
        use crate::console_resource::{PlacedFootprint, ResourceDesc};
        type Copyable = extern "system" fn(
            This,
            *const ResourceDesc,
            u32,
            u32,
            u64,
            *mut PlacedFootprint,
            *mut u32,
            *mut u64,
            *mut u64,
        );
        let copyable: Copyable = object::slot(device(), 0x130);
        let desc = ResourceDesc {
            width: 100,
            ..ResourceDesc::default()
        };
        let mut layout = PlacedFootprint {
            offset: 0,
            format: 0,
            width: 0,
            height: 0,
            depth: 0,
            row_pitch: 0,
        };
        let mut rows = 0_u32;
        let mut row_size = 0_u64;
        let mut total = 0_u64;
        copyable(
            device(),
            &desc,
            0,
            1,
            0,
            &mut layout,
            &mut rows,
            &mut row_size,
            &mut total,
        );
        assert_eq!(layout.offset, 0);
        assert_eq!(layout.row_pitch, 256);
        assert_eq!((rows, row_size, total), (1, 100, 100));
    }

    #[test]
    fn frame_pacing_slots_accept_a_timer_and_keep_a_poll() {
        let _guard = crate::frame::test_guard();
        type SetInterval = extern "system" fn(This, This, u32, u32, u32) -> HResult;
        type Schedule = extern "system" fn(This, u32, u32, *const u8, u32) -> HResult;
        type Wait = extern "system" fn(This, u32, u32, *const u8, u32, *mut u64) -> HResult;
        type Statistics = extern "system" fn(This, u64, u32, *mut u32, *mut u8) -> HResult;

        let this: This = std::ptr::null();
        let list: *const u8 = std::ptr::null();
        let set_interval: SetInterval = object::slot(device(), 0x270);
        let schedule: Schedule = object::slot(device(), 0x278);
        let wait: Wait = object::slot(device(), 0x280);
        let statistics: Statistics = object::slot(device(), 0x288);

        // Length 0 means the console's 60 Hz interval.
        assert_eq!(set_interval(device(), this, 0, 0, 0), S_OK);
        // Do not depend on `X2X_FRAME_INTERVAL_MS` from the environment.
        crate::frame::reset_for_tests(std::time::Duration::from_millis(1));
        assert_eq!(schedule(device(), 1, 0, list, 0), S_OK);

        // A poll for a non-origin kind times out at once and keeps the token.
        let mut token = 0x1234_5678_u64;
        assert_eq!(wait(device(), 1, 0, list, 0, &mut token), S_FALSE);
        assert_eq!(token, 0x1234_5678);

        let mut count = 7_u32;
        let mut out = [0_u8; 8];
        assert_eq!(
            statistics(device(), 0, 0, &mut count, out.as_mut_ptr()),
            S_OK
        );
        assert_eq!(count, 0);
        assert_eq!(out, [0; 8]);
    }

    #[test]
    fn every_unwritten_device_slot_is_a_typed_failure() {
        for index in 5..FUNCTIONS.0.len() {
            if matches!(
                index,
                5 | 6
                    | 7
                    | 8
                    | 9
                    | 10
                    | 11
                    | 12
                    | 13
                    | 14
                    | 15
                    | 16
                    | 17
                    | 18
                    | 19
                    | 20
                    | 21
                    | 22
                    | 23
                    | 24
                    | 25
                    | 26
                    | 27
                    | 28
                    | 29
                    | 31
                    | 32
                    | 33
                    | 34
                    | 35
                    | 36
                    | 37
                    | 38
                    | 39
                    | 40
                    | 41
                    | 43
                    | 44
                    | 45
                    | 48
                    | 61
                    | 62
                    | 68
                    | 69
                    | 70
                    | 71
                    | 72
                    | 73
                    | 74
                    | 75
                    | 76
                    | 77
                    | 78
                    | 79
                    | 80
                    | 81
                    | 83
                    | 84
                    | 85
                    | 86
                    | 88
                    | 108
                    | 127
                    | 133
            ) {
                continue;
            }
            let missing: extern "system" fn() -> HResult = object::slot(device(), index * 8);
            assert_eq!(missing(), object::E_NOTIMPL, "slot {index}");
            assert!(object::missing_reported(object::DEVICE, index));
        }
        assert!(FUNCTIONS.0.iter().all(|function| !function.is_null()));
        // A repeated call still fails and does not change the report-once state.
        let missing: extern "system" fn() -> HResult = object::slot(device(), 30 * 8);
        assert_eq!(missing(), object::E_NOTIMPL);
        assert!(object::missing_reported(object::DEVICE, 30));
    }

    #[test]
    fn stable_power_state_fails_and_console_gaps_answer_not_implemented() {
        let stable: extern "system" fn(This, i32) -> HResult = object::slot(device(), 40 * 8);
        assert_eq!(stable(device(), 1), E_FAIL);
        assert_eq!(stable(device(), 0), E_FAIL);

        for index in [31, 32, 33, 34, 35, 83, 85, 88] {
            let gap: extern "system" fn(This) -> HResult = object::slot(device(), index * 8);
            assert_eq!(gap(device()), object::E_NOTIMPL, "slot {index}");
        }
    }

    #[test]
    fn multi_fence_slot_is_wired_and_validates_its_arguments() {
        type MultiFence =
            extern "system" fn(This, *const This, *const u64, u32, u32, *mut c_void) -> HResult;
        let wait: MultiFence = object::slot(device(), 84 * 8);
        let fences = [device()];
        let values = [1_u64];
        assert_eq!(
            wait(
                device(),
                std::ptr::null(),
                values.as_ptr(),
                1,
                0,
                std::ptr::dangling_mut()
            ),
            E_INVALIDARG
        );
        assert_eq!(
            wait(
                device(),
                fences.as_ptr(),
                values.as_ptr(),
                0,
                0,
                std::ptr::dangling_mut()
            ),
            E_INVALIDARG
        );
        assert_eq!(
            wait(
                device(),
                fences.as_ptr(),
                values.as_ptr(),
                1,
                0,
                std::ptr::null_mut()
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn feature_queries_validate_layouts_and_answer_console_capabilities() {
        type Check = extern "system" fn(This, u32, *mut c_void, u32) -> HResult;
        let check: Check = object::slot(device(), 0x68);

        let mut options = [u32::MAX; 16];
        assert_eq!(
            check(
                device(),
                0,
                options.as_mut_ptr().cast(),
                size_of_val(&options) as u32
            ),
            S_OK
        );
        assert_eq!(options, OPTIONS);
        assert_eq!(
            check(device(), 0, options.as_mut_ptr().cast(), 60),
            E_INVALIDARG
        );
        assert_eq!(check(device(), 0, std::ptr::null_mut(), 64), E_INVALIDARG);
        assert_eq!(
            check(device(), u32::MAX, options.as_mut_ptr().cast(), 64),
            object::E_NOTIMPL
        );

        let mut architecture = [0_u32, 7, 7, 7];
        assert_eq!(
            check(device(), 1, architecture.as_mut_ptr().cast(), 16),
            S_OK
        );
        assert_eq!(architecture, [0, 0, 1, 1]);
        architecture[0] = 1;
        assert_eq!(
            check(device(), 1, architecture.as_mut_ptr().cast(), 16),
            E_INVALIDARG
        );

        let levels = [0xb000, 0xb100, 0xc000, 0xc100, 0xd000];
        let mut query = FeatureLevels {
            count: levels.len() as u32,
            requested: levels.as_ptr(),
            highest: 0,
        };
        assert_eq!(
            check(
                device(),
                2,
                (&raw mut query).cast(),
                size_of::<FeatureLevels>() as u32
            ),
            S_OK
        );
        assert_eq!(query.highest, 0xc100);
        query.highest = 0;
        assert_eq!(
            check(device(), 2, (&raw mut query).cast(), 12),
            E_INVALIDARG
        );
        query.requested = &levels[4];
        query.count = 1;
        assert_eq!(
            check(
                device(),
                2,
                (&raw mut query).cast(),
                size_of::<FeatureLevels>() as u32
            ),
            UNSUPPORTED
        );
        query.requested = std::ptr::null();
        assert_eq!(
            check(
                device(),
                2,
                (&raw mut query).cast(),
                size_of::<FeatureLevels>() as u32
            ),
            E_INVALIDARG
        );

        let mut format = [0x1234_u32; 3];
        assert_eq!(check(device(), 3, format.as_mut_ptr().cast(), 12), S_OK);
        assert_eq!(format, [0x1234, 0x7fff_ffff, 0xffff]);
        for (count, quality) in [(1, 1), (2, 1), (4, 1), (8, 1), (16, 0)] {
            let mut samples = [0x5678_u32, count, 0x9abc, 0];
            assert_eq!(check(device(), 4, samples.as_mut_ptr().cast(), 16), S_OK);
            assert_eq!(samples, [0x5678, count, 0x9abc, quality]);
        }
    }

    #[test]
    fn node_descriptor_increment_and_removal_slots_are_live() {
        type U32Method = extern "system" fn(This) -> u32;
        type DescriptorMethod = extern "system" fn(This, u32) -> u32;
        assert_eq!(object::slot::<U32Method>(device(), 0x38)(device()), 1);
        assert_eq!(
            object::slot::<U32Method>(device(), 0x128)(device()),
            S_OK as u32
        );
        let increment: DescriptorMethod = object::slot(device(), 0x78);
        assert_eq!(
            [0, 1, 2, 3].map(|kind| increment(device(), kind)),
            [32, 16, 128, 128]
        );
        assert_eq!(increment(device(), 4), 0);
        assert_eq!(increment(device(), u32::MAX), 0);
    }

    #[test]
    fn virtual_memory_contract_preserves_inputs_and_reports_user_space() {
        assert_eq!(size_of::<VirtualMemory>(), 0x20);
        assert_eq!(
            std::mem::align_of::<VirtualMemory>(),
            std::mem::align_of::<u64>()
        );
        let mut config = VirtualMemory {
            flags: 0x1234,
            page_table_pages: 7,
            preserved_bytes: 0x5678,
            lowest: u64::MAX,
            highest: 0,
        };
        assert_eq!(configure_virtual_memory(&mut config), S_OK);
        assert_eq!(config.flags, 0x1234);
        assert_eq!(config.page_table_pages, 7);
        assert_eq!(config.preserved_bytes, 0x5678);
        assert!(0 < config.lowest && config.lowest < config.highest);
        let heap = Box::new(0u8);
        assert!((config.lowest..=config.highest).contains(&(&raw const *heap as u64)));
        assert_eq!(
            configure_virtual_memory(std::ptr::null_mut()),
            object::E_INVALIDARG
        );
    }

    #[test]
    fn hardware_configuration_reports_the_selected_console() {
        assert_eq!(
            hardware_configuration(crate::console::Console::SeriesX),
            HardwareConfiguration {
                clock_hz: 1_825_000_000,
                console_type: 5,
                reserved: 0,
            }
        );
        assert_eq!(
            hardware_configuration(crate::console::Console::SeriesS),
            HardwareConfiguration {
                clock_hz: 1_563_000_000,
                console_type: 4,
                reserved: 0,
            }
        );
        type ConsoleInfo = extern "system" fn(This, *mut HardwareConfiguration) -> HResult;
        let info: ConsoleInfo = object::slot(device(), 0x220);
        let mut out = HardwareConfiguration {
            clock_hz: u64::MAX,
            console_type: u32::MAX,
            reserved: u32::MAX,
        };
        assert_eq!(info(device(), &raw mut out), S_OK);
        assert_eq!(out, hardware_configuration(crate::console::current()));
        assert_eq!(info(device(), std::ptr::null_mut()), E_INVALIDARG);
    }

    #[test]
    fn adapter_luid_matches_the_console_dxgi_adapter() {
        type AdapterLuid = extern "system" fn(This, *mut [u32; 2]);
        let luid: AdapterLuid = object::slot(device(), 0x158);
        let mut out = [u32::MAX; 2];
        luid(device(), &mut out);
        assert_eq!(out, crate::dxgi::console_objects::ADAPTER_LUID);
        luid(device(), std::ptr::null_mut());
    }

    #[test]
    fn driver_level_accepts_five_through_ten_and_keeps_the_last_value() {
        type DriverLevel = extern "system" fn(This, u32) -> HResult;
        let post: DriverLevel = object::slot(device(), 0x240);
        for rejected in [0, 4, 11, u32::MAX] {
            assert_eq!(post(device(), rejected), E_INVALIDARG);
        }
        for accepted in 5..=10 {
            assert_eq!(post(device(), accepted), S_OK);
            assert_eq!(driver_level(), Some(accepted));
        }
    }
}
