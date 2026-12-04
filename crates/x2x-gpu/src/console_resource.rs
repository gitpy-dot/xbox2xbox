//! Console heaps, resources and their CPU-checkable D3D12 descriptions.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI and vtable layouts are ported from VIctory-7900XTX's
//! `victory-gpu::resource` (Marvisak and contributors) under GPL-3.0-or-later.
//! Original authorship and copyright remain with the original authors.
//! This module creates no host heap/resource and executes no GPU work.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr::NonNull;
use std::sync::OnceLock;

use x2x_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

use crate::error::{GpuError, Result};
use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HResult, Iid, Object, ObjectKind, S_OK, Table, This,
};

pub const RESOURCE_DIMENSION_BUFFER: i32 = 1;
pub const RESOURCE_DIMENSION_TEXTURE1D: i32 = 2;
pub const RESOURCE_DIMENSION_TEXTURE2D: i32 = 3;
pub const RESOURCE_DIMENSION_TEXTURE3D: i32 = 4;
pub const TEXTURE_LAYOUT_UNKNOWN: i32 = 0;
pub const TEXTURE_LAYOUT_ROW_MAJOR: i32 = 1;
pub const FORMAT_UNKNOWN: i32 = 0;
const SWIZZLED_LAYOUT: i32 = 0x100;

const HEAP_TYPE_DEFAULT: i32 = 1;
const HEAP_TYPE_UPLOAD: i32 = 2;
const HEAP_TYPE_READBACK: i32 = 3;
const HEAP_TYPE_CUSTOM: i32 = 4;
const HEAP_TYPE_GPU_UPLOAD: i32 = 5;
const DEFAULT_ALIGNMENT: u64 = 64 * 1024;
const MSAA_ALIGNMENT: u64 = 4 * 1024 * 1024;
const SMALL_TEXTURE_ALIGNMENT: u64 = 4 * 1024;

const HEAP_FLAG_SHARED: i32 = 0x1;
const HEAP_FLAG_DENY_BUFFERS: i32 = 0x4;
const HEAP_FLAG_ALLOW_DISPLAY: i32 = 0x8;
const HEAP_FLAG_SHARED_CROSS_ADAPTER: i32 = 0x20;
const HEAP_FLAG_DENY_RT_DS_TEXTURES: i32 = 0x40;
const HEAP_FLAG_DENY_NON_RT_DS_TEXTURES: i32 = 0x80;
const HEAP_FLAG_HARDWARE_PROTECTED: i32 = 0x100;
const HEAP_FLAG_ALLOW_WRITE_WATCH: i32 = 0x200;
const HEAP_FLAG_ALLOW_SHADER_ATOMICS: i32 = 0x400;
const HEAP_FLAG_CREATE_NOT_RESIDENT: i32 = 0x800;
const HEAP_FLAG_CREATE_NOT_ZEROED: i32 = 0x1000;
const HEAP_FLAG_TOOLS_USE_MANUAL_WRITE_TRACKING: i32 = 0x2000;
const KNOWN_HEAP_FLAGS: i32 = HEAP_FLAG_SHARED
    | HEAP_FLAG_DENY_BUFFERS
    | HEAP_FLAG_ALLOW_DISPLAY
    | HEAP_FLAG_SHARED_CROSS_ADAPTER
    | HEAP_FLAG_DENY_RT_DS_TEXTURES
    | HEAP_FLAG_DENY_NON_RT_DS_TEXTURES
    | HEAP_FLAG_HARDWARE_PROTECTED
    | HEAP_FLAG_ALLOW_WRITE_WATCH
    | HEAP_FLAG_ALLOW_SHADER_ATOMICS
    | HEAP_FLAG_CREATE_NOT_RESIDENT
    | HEAP_FLAG_CREATE_NOT_ZEROED
    | HEAP_FLAG_TOOLS_USE_MANUAL_WRITE_TRACKING;

const RESOURCE_FLAG_ALLOW_RENDER_TARGET: i32 = 0x1;
const RESOURCE_FLAG_ALLOW_DEPTH_STENCIL: i32 = 0x2;
const RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS: i32 = 0x4;
const RESOURCE_FLAG_DENY_SHADER_RESOURCE: i32 = 0x8;
const RESOURCE_FLAG_ALLOW_CROSS_ADAPTER: i32 = 0x10;
const RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS: i32 = 0x20;
const RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE: i32 = 0x100;
const RESOURCE_FLAG_VIDEO_DECODE_REFERENCE_ONLY: i32 = 0x40;
const RESOURCE_FLAG_VIDEO_ENCODE_REFERENCE_ONLY: i32 = 0x80;
// Console texture flags retained in the resource description. VIctory's
// texture footprint code does not use them when sizing the CPU backing.
const CONSOLE_TEXTURE_FLAGS: i32 = 0x0030_0000;
// The reference retains console flags in the original description and
// gives the host only standard flags. For borrowed textures the high word
// is opaque to the CPU footprint path. Low flags still receive validation.
const CONSOLE_ADDRESS_TEXTURE_FLAGS: i32 = !0xffff;
const BASIC_BUFFER_FLAGS: i32 = RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
    | RESOURCE_FLAG_DENY_SHADER_RESOURCE
    | RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
const BASIC_TEXTURE_FLAGS: i32 = RESOURCE_FLAG_ALLOW_RENDER_TARGET
    | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
    | RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
    | RESOURCE_FLAG_DENY_SHADER_RESOURCE
    | RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS;
const KNOWN_RESOURCE_FLAGS: i32 = BASIC_TEXTURE_FLAGS
    | RESOURCE_FLAG_ALLOW_CROSS_ADAPTER
    | RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE
    | RESOURCE_FLAG_VIDEO_DECODE_REFERENCE_ONLY
    | RESOURCE_FLAG_VIDEO_ENCODE_REFERENCE_ONLY;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeapProperties {
    pub heap_type: i32,
    pub cpu_page_property: i32,
    pub memory_pool_preference: i32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
}

impl Default for HeapProperties {
    fn default() -> Self {
        Self {
            heap_type: HEAP_TYPE_DEFAULT,
            creation_node_mask: 0,
            visible_node_mask: 0,
            cpu_page_property: 0,
            memory_pool_preference: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct HeapDesc {
    pub size_in_bytes: u64,
    pub properties: HeapProperties,
    pub alignment: u64,
    pub flags: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SampleDesc {
    pub count: u32,
    pub quality: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResourceDesc {
    pub dimension: i32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: i32,
    pub sample: SampleDesc,
    pub layout: i32,
    pub flags: i32,
}

impl Default for ResourceDesc {
    fn default() -> Self {
        Self {
            dimension: RESOURCE_DIMENSION_BUFFER,
            alignment: 0,
            width: 0,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            format: FORMAT_UNKNOWN,
            sample: SampleDesc {
                count: 1,
                quality: 0,
            },
            layout: TEXTURE_LAYOUT_ROW_MAJOR,
            flags: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClearValue {
    pub format: i32,
    pub value: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct AllocationInfo {
    pub size_in_bytes: u64,
    pub alignment: u64,
}

const _: () = assert!(size_of::<HeapProperties>() == 0x14);
const _: () = assert!(size_of::<HeapDesc>() == 0x30);
const _: () = assert!(offset_of!(HeapDesc, properties) == 0x08);
const _: () = assert!(offset_of!(HeapDesc, alignment) == 0x20);
const _: () = assert!(size_of::<ResourceDesc>() == 0x38);
/// The component-shaped description slot 45 forwards to slot 77.
const COMPONENT_DESC_SIZE: usize = 0x40;
/// Aligned so slot 77 can read the plain description out of it.
#[repr(C, align(8))]
struct ComponentDesc([u8; COMPONENT_DESC_SIZE]);
const _: () = assert!(size_of::<ComponentDesc>() == COMPONENT_DESC_SIZE);
const _: () = assert!(COMPONENT_DESC_SIZE > size_of::<ResourceDesc>());
const _: () = assert!(offset_of!(ResourceDesc, alignment) == 0x08);
const _: () = assert!(offset_of!(ResourceDesc, width) == 0x10);
const _: () = assert!(offset_of!(ResourceDesc, sample) == 0x24);
const _: () = assert!(offset_of!(ResourceDesc, layout) == 0x2c);
const _: () = assert!(size_of::<ClearValue>() == 0x14);
const _: () = assert!(size_of::<AllocationInfo>() == 0x10);

pub(crate) fn validate_heap_desc(desc: HeapDesc) -> Result<()> {
    if desc.size_in_bytes == 0 {
        return Err(GpuError::InvalidArgument("heap size is zero"));
    }
    if !matches!(desc.alignment, 0 | DEFAULT_ALIGNMENT | MSAA_ALIGNMENT) {
        return Err(GpuError::InvalidArgument(
            "heap alignment must be zero, 64 KiB, or 4 MiB",
        ));
    }
    validate_heap_properties(desc.properties)?;
    validate_heap_flags(desc.flags)
}

pub(crate) fn validate_heap_properties(properties: HeapProperties) -> Result<()> {
    if !matches!(
        properties.heap_type,
        HEAP_TYPE_DEFAULT
            | HEAP_TYPE_UPLOAD
            | HEAP_TYPE_READBACK
            | HEAP_TYPE_CUSTOM
            | HEAP_TYPE_GPU_UPLOAD
    ) {
        return Err(GpuError::InvalidArgument("unknown heap type"));
    }
    if !(0..=3).contains(&properties.cpu_page_property)
        || !(0..=2).contains(&properties.memory_pool_preference)
    {
        return Err(GpuError::InvalidArgument(
            "unknown heap page or memory-pool property",
        ));
    }
    let custom = properties.heap_type == HEAP_TYPE_CUSTOM;
    let unknown = properties.cpu_page_property == 0 && properties.memory_pool_preference == 0;
    if (custom && unknown) || (!custom && !unknown) {
        return Err(GpuError::InvalidArgument(
            "custom and non-custom heaps require different page and pool properties",
        ));
    }
    let creation = properties.creation_node_mask;
    let visible = properties.visible_node_mask;
    if creation != 0 && !creation.is_power_of_two() {
        return Err(GpuError::InvalidArgument(
            "basic resources support one creation node",
        ));
    }
    if visible != 0 && visible.count_ones() != 1 {
        return Err(GpuError::InvalidArgument(
            "basic resources support one visible node",
        ));
    }
    let creation = if creation == 0 { 1 } else { creation };
    let visible = if visible == 0 { 1 } else { visible };
    if creation & visible == 0 {
        return Err(GpuError::InvalidArgument(
            "creation node is outside the visible-node mask",
        ));
    }
    Ok(())
}

pub(crate) fn validate_heap_flags(flags: i32) -> Result<()> {
    if flags & !KNOWN_HEAP_FLAGS != 0 {
        return Err(GpuError::InvalidArgument("unknown heap flags"));
    }
    if flags & (HEAP_FLAG_SHARED | HEAP_FLAG_SHARED_CROSS_ADAPTER | HEAP_FLAG_HARDWARE_PROTECTED)
        != 0
    {
        return Err(GpuError::Unsupported(
            "shared or protected heaps are outside the basic host backend",
        ));
    }
    let deny_buffers = flags & HEAP_FLAG_DENY_BUFFERS != 0;
    let deny_rt_ds = flags & HEAP_FLAG_DENY_RT_DS_TEXTURES != 0;
    let deny_non_rt_ds = flags & HEAP_FLAG_DENY_NON_RT_DS_TEXTURES != 0;
    if deny_buffers && deny_rt_ds && deny_non_rt_ds {
        return Err(GpuError::InvalidArgument(
            "heap flags deny every resource category",
        ));
    }
    if deny_rt_ds && flags & HEAP_FLAG_ALLOW_DISPLAY != 0 {
        return Err(GpuError::InvalidArgument(
            "display heap cannot deny render-target and depth-stencil textures",
        ));
    }
    Ok(())
}

pub(crate) fn validate_resource_desc(desc: ResourceDesc) -> Result<()> {
    if desc.flags & !KNOWN_RESOURCE_FLAGS != 0 {
        return Err(GpuError::InvalidArgument("unknown resource flags"));
    }
    if desc.flags & RESOURCE_FLAG_ALLOW_RENDER_TARGET != 0
        && desc.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0
    {
        return Err(GpuError::InvalidArgument(
            "resource cannot be both render target and depth stencil",
        ));
    }
    if desc.sample.count == 0 || !desc.sample.count.is_power_of_two() || desc.sample.count > 16 {
        return Err(GpuError::InvalidArgument("invalid MSAA sample count"));
    }
    if desc.sample.count == 1 && desc.sample.quality != 0 {
        return Err(GpuError::InvalidArgument(
            "single-sample resources must have zero quality",
        ));
    }
    match desc.dimension {
        RESOURCE_DIMENSION_BUFFER => validate_buffer_desc(desc)?,
        RESOURCE_DIMENSION_TEXTURE1D
        | RESOURCE_DIMENSION_TEXTURE2D
        | RESOURCE_DIMENSION_TEXTURE3D => {
            validate_texture_desc(desc)?;
        }
        _ => {
            return Err(GpuError::InvalidArgument("unknown resource dimension"));
        }
    }
    Ok(())
}

fn validate_buffer_desc(desc: ResourceDesc) -> Result<()> {
    if desc.width == 0 {
        return Err(GpuError::InvalidArgument("buffer width is zero"));
    }
    if desc.height != 1
        || desc.depth_or_array_size != 1
        || desc.mip_levels != 1
        || desc.format != FORMAT_UNKNOWN
        || desc.layout != TEXTURE_LAYOUT_ROW_MAJOR
    {
        return Err(GpuError::InvalidArgument(
            "buffer dimensions, format, or layout are invalid",
        ));
    }
    if desc.sample.count != 1 {
        return Err(GpuError::InvalidArgument(
            "buffers must have a single sample",
        ));
    }
    if desc.alignment != 0 && desc.alignment != DEFAULT_ALIGNMENT {
        return Err(GpuError::InvalidArgument(
            "buffer alignment must be zero or 64 KiB",
        ));
    }
    if desc.flags & !BASIC_BUFFER_FLAGS != 0 {
        return Err(GpuError::Unsupported(
            "buffer flags are outside the basic host backend",
        ));
    }
    Ok(())
}

fn validate_texture_desc(desc: ResourceDesc) -> Result<()> {
    if desc.width == 0 || desc.height == 0 || desc.depth_or_array_size == 0 {
        return Err(GpuError::InvalidArgument("texture dimensions are zero"));
    }
    if desc.format <= 0 {
        return Err(GpuError::InvalidArgument("texture format is invalid"));
    }
    if !matches!(
        desc.alignment,
        0 | SMALL_TEXTURE_ALIGNMENT | DEFAULT_ALIGNMENT | MSAA_ALIGNMENT
    ) {
        return Err(GpuError::InvalidArgument(
            "texture alignment must be zero, 4 KiB, 64 KiB, or 4 MiB",
        ));
    }
    if desc.flags & !BASIC_TEXTURE_FLAGS != 0 {
        return Err(GpuError::Unsupported(
            "texture flags are outside the basic host backend",
        ));
    }
    if desc.dimension == RESOURCE_DIMENSION_TEXTURE1D && desc.height != 1 {
        return Err(GpuError::InvalidArgument("invalid 1D texture dimensions"));
    }
    let maximum_mips = maximum_mip_levels(desc);
    if desc.mip_levels != 0 && u32::from(desc.mip_levels) > maximum_mips {
        return Err(GpuError::InvalidArgument(
            "texture has more mip levels than its largest extent",
        ));
    }
    checked_dimension_product(desc)?;
    checked_subresource_count(desc)?;
    validate_texture_layout(desc)?;
    if desc.sample.count > 1
        && (desc.dimension != RESOURCE_DIMENSION_TEXTURE2D
            || desc.flags & (RESOURCE_FLAG_ALLOW_RENDER_TARGET | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
                == 0
            || desc.mip_levels != 1
            || matches!(desc.layout, TEXTURE_LAYOUT_ROW_MAJOR)
            || desc.flags & RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS != 0
            || desc.flags & RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS != 0)
    {
        return Err(GpuError::InvalidArgument(
            "multisampled textures must be single-mip 2D render targets or depth-stencil textures",
        ));
    }
    Ok(())
}

fn validate_texture_layout(desc: ResourceDesc) -> Result<()> {
    match desc.layout {
        TEXTURE_LAYOUT_UNKNOWN => {}
        TEXTURE_LAYOUT_ROW_MAJOR => {
            if desc.dimension != RESOURCE_DIMENSION_TEXTURE2D
                || desc.depth_or_array_size != 1
                || desc.mip_levels != 1
                || desc.sample.count != 1
                || desc.alignment != DEFAULT_ALIGNMENT
                || desc.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0
            {
                return Err(GpuError::InvalidArgument(
                    "row-major textures must be single-mip single-slice 2D resources",
                ));
            }
        }
        l if l & !0xff == SWIZZLED_LAYOUT => {
            let mode = Swizzle((l & 0xff) as u32);
            if mode.block_log2().is_none()
                || !matches!(desc.alignment, 0 | DEFAULT_ALIGNMENT)
                || (mode == Swizzle::LINEAR && desc.sample.count != 1)
            {
                return Err(GpuError::InvalidArgument(
                    "explicit swizzle has an unsupported mode, alignment, or resource shape",
                ));
            }
        }
        _ => {
            return Err(GpuError::InvalidArgument("unknown texture layout"));
        }
    }
    Ok(())
}

fn maximum_mip_levels(desc: ResourceDesc) -> u32 {
    let extent = match desc.dimension {
        RESOURCE_DIMENSION_BUFFER => 1,
        RESOURCE_DIMENSION_TEXTURE1D => desc.width,
        RESOURCE_DIMENSION_TEXTURE2D => desc.width.max(u64::from(desc.height)),
        RESOURCE_DIMENSION_TEXTURE3D => desc
            .width
            .max(u64::from(desc.height))
            .max(u64::from(desc.depth_or_array_size)),
        _ => 0,
    };
    if extent == 0 { 0 } else { extent.ilog2() + 1 }
}

pub(crate) fn checked_dimension_product(desc: ResourceDesc) -> Result<u64> {
    let height = if desc.dimension == RESOURCE_DIMENSION_BUFFER {
        1
    } else {
        u64::from(desc.height)
    };
    let depth = if matches!(
        desc.dimension,
        RESOURCE_DIMENSION_BUFFER | RESOURCE_DIMENSION_TEXTURE1D
    ) {
        1
    } else {
        u64::from(desc.depth_or_array_size)
    };
    desc.width
        .checked_mul(height)
        .and_then(|value| value.checked_mul(depth))
        .ok_or(GpuError::OutOfBounds)
}

pub(crate) fn checked_subresource_count(desc: ResourceDesc) -> Result<u32> {
    let mips = if desc.mip_levels == 0 {
        maximum_mip_levels(desc)
    } else {
        u32::from(desc.mip_levels)
    };
    u32::from(desc.depth_or_array_size)
        .checked_mul(mips)
        .ok_or(GpuError::OutOfBounds)
}

pub(crate) fn validate_clear_value(desc: ResourceDesc, clear: Option<ClearValue>) -> Result<()> {
    if let Some(clear) = clear {
        let typed_depth = desc.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0
            && matches!(
                (desc.format, clear.format),
                (19, 20) | (39, 40) | (44, 45) | (53, 55)
            );
        if clear.format != desc.format && !typed_depth {
            return Err(GpuError::InvalidArgument(
                "optimized clear-value format differs from resource format",
            ));
        }
        if desc.flags & (RESOURCE_FLAG_ALLOW_RENDER_TARGET | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) == 0
        {
            return Err(GpuError::InvalidArgument(
                "optimized clear value requires a render-target or depth-stencil flag",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_heap_type_resource(heap_type: i32, resource: ResourceDesc) -> Result<()> {
    if matches!(heap_type, HEAP_TYPE_UPLOAD | HEAP_TYPE_READBACK)
        && resource.dimension != RESOURCE_DIMENSION_BUFFER
    {
        return Err(GpuError::InvalidArgument(
            "upload and readback heaps support only buffers",
        ));
    }
    Ok(())
}

const GENERIC_READ: u32 = 0x0ac3;
const COPY_DEST: u32 = 0x0400;

pub(crate) fn validate_initial_state(heap_type: i32, state: u32) -> Result<()> {
    match heap_type {
        HEAP_TYPE_UPLOAD if state != GENERIC_READ => {
            return Err(GpuError::InvalidArgument(
                "upload-heap resources must start in GENERIC_READ state",
            ));
        }
        HEAP_TYPE_READBACK if state != COPY_DEST => {
            return Err(GpuError::InvalidArgument(
                "readback-heap resources must start in COPY_DEST state",
            ));
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_heap_resource_flags(heap: HeapDesc, resource: ResourceDesc) -> Result<()> {
    if heap.flags & HEAP_FLAG_ALLOW_DISPLAY != 0
        && (resource.mip_levels != 1 || resource.sample.count != 1)
    {
        return Err(GpuError::InvalidArgument(
            "display heaps require single-mip single-sample resources",
        ));
    }
    let buffer = resource.dimension == RESOURCE_DIMENSION_BUFFER;
    let render_target_or_depth = resource.flags
        & (RESOURCE_FLAG_ALLOW_RENDER_TARGET | RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
        != 0;
    if buffer && heap.flags & HEAP_FLAG_DENY_BUFFERS != 0 {
        return Err(GpuError::InvalidArgument("heap denies buffers"));
    }
    if render_target_or_depth && heap.flags & HEAP_FLAG_DENY_RT_DS_TEXTURES != 0 {
        return Err(GpuError::InvalidArgument(
            "heap denies render-target and depth-stencil textures",
        ));
    }
    if !buffer && !render_target_or_depth && heap.flags & HEAP_FLAG_DENY_NON_RT_DS_TEXTURES != 0 {
        return Err(GpuError::InvalidArgument("heap denies ordinary textures"));
    }
    Ok(())
}

pub(crate) fn validate_placement(
    heap: HeapDesc,
    heap_offset: u64,
    allocation: AllocationInfo,
) -> Result<()> {
    if allocation.size_in_bytes == 0 {
        return Err(GpuError::InvalidArgument(
            "resource allocation size is zero",
        ));
    }
    let heap_alignment = if heap.alignment == 0 {
        DEFAULT_ALIGNMENT
    } else {
        heap.alignment
    };
    if !matches!(heap_alignment, DEFAULT_ALIGNMENT | MSAA_ALIGNMENT) {
        return Err(GpuError::InvalidArgument("invalid heap alignment"));
    }
    let alignment = if allocation.alignment == 0 {
        DEFAULT_ALIGNMENT
    } else {
        allocation.alignment
    };
    if alignment < DEFAULT_ALIGNMENT
        || !alignment.is_power_of_two()
        || alignment > heap_alignment
        || !heap_offset.is_multiple_of(alignment)
    {
        return Err(GpuError::InvalidArgument(
            "placed-resource offset or heap alignment does not satisfy allocation alignment",
        ));
    }
    heap_offset
        .checked_add(allocation.size_in_bytes)
        .filter(|end| *end <= heap.size_in_bytes)
        .map(|_| ())
        .ok_or(GpuError::OutOfBounds)
}

pub(crate) const PAGEABLE_IIDS: [Iid; 3] = [
    object::guid(
        0x63ee_58fb,
        0x1268,
        0x4835,
        [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6],
    ),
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

pub(crate) const HEAP_IIDS: [Iid; 4] = [
    object::guid(
        0x6b3b_2502,
        0x6e51,
        0x45b3,
        [0x90, 0xee, 0x98, 0x84, 0x26, 0x5e, 0x8d, 0xf3],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

pub(crate) const RESOURCE_IIDS: [Iid; 4] = [
    object::guid(
        0x6964_42be,
        0xa72e,
        0x4059,
        [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);
static CONSOLE_ALLOCATOR: OnceLock<(AllocRoutine, FreeRoutine)> = OnceLock::new();

/// Installs the runtime allocator used by committed console resources.
///
/// # Safety
///
/// On success, `alloc` must return a writable allocation of the requested
/// size and encoded alignment. `free` must accept that pointer and its
/// original attributes. Both callbacks must remain valid for the process.
pub unsafe fn use_console_resource_allocator(alloc: AllocRoutine, free: FreeRoutine) {
    let _ = CONSOLE_ALLOCATOR.set((alloc, free));
}

struct Memory {
    pointer: NonNull<u8>,
    layout: Layout,
    title_free: Option<(FreeRoutine, u64)>,
}

impl Memory {
    fn zeroed(info: AllocationInfo) -> std::result::Result<Self, HResult> {
        let size = usize::try_from(info.size_in_bytes).map_err(|_| E_OUTOFMEMORY)?;
        let alignment = usize::try_from(info.alignment).map_err(|_| E_OUTOFMEMORY)?;
        let layout = Layout::from_size_align(size, alignment).map_err(|_| E_OUTOFMEMORY)?;
        // SAFETY: `Layout::from_size_align` accepted this non-zero size.
        let pointer = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(E_OUTOFMEMORY)?;
        Ok(Self {
            pointer,
            layout,
            title_free: None,
        })
    }

    fn for_resource(info: AllocationInfo, heap_type: i32) -> std::result::Result<Self, HResult> {
        let Some(&(alloc, free)) = CONSOLE_ALLOCATOR.get() else {
            return Self::zeroed(info);
        };
        let size = usize::try_from(info.size_in_bytes).map_err(|_| E_OUTOFMEMORY)?;
        let align = usize::try_from(info.alignment).map_err(|_| E_OUTOFMEMORY)?;
        let layout = Layout::from_size_align(size, align).map_err(|_| E_OUTOFMEMORY)?;
        // Same graphics allocator ID and attributes as VIctory-7900XTX.
        let page_kind = if size >= 2 << 20 { 2 } else { 1 };
        let cache_kind = if heap_type == HEAP_TYPE_DEFAULT { 1 } else { 3 };
        let attributes = (128 << 16)
            | (page_kind << 14)
            | (u64::from(align.trailing_zeros()) << 24)
            | (cache_kind << 29);
        let pointer = NonNull::new(alloc(size, attributes).cast::<u8>()).ok_or(E_OUTOFMEMORY)?;
        // SAFETY: the installed runtime allocator supplied size writable bytes.
        unsafe { pointer.as_ptr().write_bytes(0, size) };
        Ok(Self {
            pointer,
            layout,
            title_free: Some((free, attributes)),
        })
    }

    fn address(&self) -> u64 {
        self.pointer.as_ptr() as u64
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if let Some((free, attributes)) = self.title_free {
            free(self.pointer.as_ptr().cast(), attributes);
            return;
        }
        // SAFETY: this allocation was made by `Memory::zeroed` with this layout.
        unsafe { dealloc(self.pointer.as_ptr(), self.layout) };
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: HeapDesc,
    memory: Memory,
}

enum Backing {
    Committed(Memory),
    Placed { heap: This, offset: u64 },
    Address(u64),
}

impl Drop for Backing {
    fn drop(&mut self) {
        if let Self::Placed { heap, .. } = *self {
            object::release(heap);
        }
    }
}

#[repr(C)]
struct Resource {
    object: Object,
    desc: ResourceDesc,
    heap: HeapProperties,
    heap_flags: i32,
    backing: Backing,
    #[cfg(windows)]
    serial: u64,
}

impl Resource {
    fn address(&self) -> u64 {
        match self.backing {
            Backing::Committed(ref memory) => memory.address(),
            Backing::Placed { heap, offset } => {
                // SAFETY: the live heap is retained by the placed backing.
                unsafe { (*heap.cast::<Heap>()).memory.address() + offset }
            }
            Backing::Address(address) => address,
        }
    }

    fn data(&self) -> *mut u8 {
        match self.backing {
            Backing::Committed(ref memory) => memory.pointer.as_ptr(),
            Backing::Placed { heap, offset } => {
                // SAFETY: placement validation proved this range lies in the
                // live heap, which the backing keeps referenced.
                unsafe {
                    (*heap.cast::<Heap>())
                        .memory
                        .pointer
                        .as_ptr()
                        .add(offset as usize)
                }
            }
            Backing::Address(address) => address as *mut u8,
        }
    }
}

fn heap(this: This) -> &'static Heap {
    // SAFETY: called only through this heap object's vtable.
    unsafe { &*this.cast::<Heap>() }
}

#[cfg(windows)]
pub(crate) fn plane_info(this: This) -> Option<(u64, ResourceDesc)> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the caller supplies a live resource interface. Check its table
    // before reading the private fields of our own resource implementation.
    if unsafe { this.cast::<*const *const ()>().read() } != RESOURCE_FUNCTIONS.0.as_ptr() {
        return None;
    }
    let r = resource(this);
    Some((r.serial, r.desc))
}

fn resource(this: This) -> &'static Resource {
    // SAFETY: called only through this resource object's vtable.
    unsafe { &*this.cast::<Resource>() }
}

pub(crate) extern "system" fn create_heap(
    _: This,
    desc: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if validate_heap_desc(desc).is_err() {
        return E_INVALIDARG;
    }
    let alignment = desc.alignment.max(DEFAULT_ALIGNMENT);
    let memory = match Memory::zeroed(AllocationInfo {
        size_in_bytes: desc.size_in_bytes,
        alignment,
    }) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    let heap = Box::new(Heap {
        object: Object::new(&HEAP_FUNCTIONS),
        desc,
        memory,
    });
    object::hand_out(ObjectKind::Heap.index(), heap, iid, &HEAP_IIDS, out)
}

pub(crate) extern "system" fn create_committed(
    _: This,
    properties: *const HeapProperties,
    heap_flags: i32,
    desc: *const ResourceDesc,
    initial_state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies both descriptions; null is tolerated.
    let (Some(&properties), Some(&desc)) = (unsafe { (properties.as_ref(), desc.as_ref()) }) else {
        return E_INVALIDARG;
    };
    let clear = read_clear(clear);
    let mut layout = desc;
    // Console display flags do not affect the CPU backing allocation.
    if desc.dimension == RESOURCE_DIMENSION_TEXTURE2D
        && heap_flags & HEAP_FLAG_ALLOW_DISPLAY != 0
        && desc.flags & CONSOLE_TEXTURE_FLAGS == CONSOLE_TEXTURE_FLAGS
    {
        layout.flags &= !CONSOLE_TEXTURE_FLAGS;
    }
    if let Err(error) = validate_creation(properties, heap_flags, layout, initial_state, clear) {
        if std::env::var_os("X2X_RESOURCE_DIAGNOSTICS").is_some() {
            tracing::info!(%error, ?desc, ?properties, ?clear, heap_flags, initial_state, "committed resource rejected");
        }
        return E_INVALIDARG;
    }
    let Some(info) = resource_allocation_info(layout) else {
        return E_INVALIDARG;
    };
    let memory = match Memory::for_resource(info, properties.heap_type) {
        Ok(memory) => memory,
        Err(hr) => return hr,
    };
    hand_out_resource(
        desc,
        properties,
        heap_flags,
        Backing::Committed(memory),
        iid,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "system" fn create_committed3(
    this: This,
    properties: *const HeapProperties,
    heap_flags: i32,
    desc: *const ResourceDesc,
    _layout: u32,
    clear: *const c_void,
    _protected: This,
    castable_count: u32,
    castable: *const i32,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if !_protected.is_null() || castable_count != 0 || !castable.is_null() {
        return object::E_NOTIMPL;
    }
    // This overload takes a barrier layout instead of a legacy state. Use
    // the fixed state of CPU-visible heaps for the shared CPU validation.
    // SAFETY: the title passes a heap description or null.
    let state = match unsafe { properties.as_ref() }.map(|heap| heap.heap_type) {
        Some(HEAP_TYPE_UPLOAD) => GENERIC_READ,
        Some(HEAP_TYPE_READBACK) => COPY_DEST,
        _ => 0,
    };
    create_committed(this, properties, heap_flags, desc, state, clear, iid, out)
}

pub(crate) extern "system" fn create_placed(
    _: This,
    heap_pointer: This,
    offset: u64,
    desc: *const ResourceDesc,
    initial_state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if heap_pointer.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our live heap interfaces.
    let heap_desc = unsafe { &*heap_pointer.cast::<Heap>() }.desc;
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let clear = read_clear(clear);
    if validate_creation(
        heap_desc.properties,
        heap_desc.flags,
        desc,
        initial_state,
        clear,
    )
    .is_err()
    {
        return E_INVALIDARG;
    }
    let Some(info) = resource_allocation_info(desc) else {
        return E_INVALIDARG;
    };
    if validate_heap_resource_flags(heap_desc, desc).is_err()
        || validate_placement(heap_desc, offset, info).is_err()
    {
        return E_INVALIDARG;
    }
    object::add_ref(heap_pointer);
    hand_out_resource(
        desc,
        heap_desc.properties,
        heap_desc.flags,
        Backing::Placed {
            heap: heap_pointer,
            offset,
        },
        iid,
        out,
    )
}

pub(crate) extern "system" fn create_at_address(
    _: This,
    address: u64,
    desc: *const ResourceDesc,
    _layout: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if address == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let properties = HeapProperties {
        creation_node_mask: 1,
        visible_node_mask: 1,
        ..HeapProperties::default()
    };
    let clear = read_clear(clear);
    // The console accepts 0x20000 on address-backed buffers. Preserve it in
    // the console descriptor while validating the common layout and flags.
    let mut validated = desc;
    if desc.dimension == RESOURCE_DIMENSION_BUFFER {
        validated.flags &= !0x0002_0000;
    } else if matches!(
        desc.dimension,
        RESOURCE_DIMENSION_TEXTURE1D | RESOURCE_DIMENSION_TEXTURE2D | RESOURCE_DIMENSION_TEXTURE3D
    ) {
        validated.flags &= !CONSOLE_ADDRESS_TEXTURE_FLAGS;
    }
    if let Err(error) = validate_creation(properties, 0, validated, 0, clear) {
        if std::env::var_os("X2X_RESOURCE_DIAGNOSTICS").is_some() {
            tracing::info!(%error, ?desc, ?clear, "address-backed resource rejected");
        }
        return E_INVALIDARG;
    }
    if resource_allocation_info(validated).is_none() {
        return E_INVALIDARG;
    }
    hand_out_resource(desc, properties, 0, Backing::Address(address), iid, out)
}

/// Device slot 77 (`CreateComponentPlacedResourceX`): the console places a
/// resource over a location triple whose first word is the surface GPU
/// address. The other two words describe compression metadata, which the host
/// driver manages itself and which this layer only records.
pub(crate) extern "system" fn create_component_placed(
    this: This,
    locations: *const u64,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if locations.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes the console's three-word location block.
    let (address, metadata_0, metadata_1) =
        unsafe { (*locations, *locations.add(1), *locations.add(2)) };
    tracing::debug!(
        address,
        state,
        metadata_0,
        metadata_1,
        "component-placed resource"
    );
    create_placed_at_address(this, address, desc, state, clear, iid, out)
}

/// Device slot 45 (`CreatePlacedResourceX2`): the console hands this slot a
/// plain `0x38`-byte description and expects the component-shaped `0x40`-byte
/// one back at slot 77. Only the console's own component fields change: the
/// word after `flags` becomes `!(flags >> 22) & 2` and the trailing word is
/// zeroed when `flags` bit 22 marks a component description. Nothing past the
/// plain description is read from the caller.
pub(crate) extern "system" fn create_placed_resource_x2(
    this: This,
    locations: *const u64,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a plain description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let component = component_desc(&desc);
    create_component_placed(
        this,
        locations,
        component.0.as_ptr().cast::<ResourceDesc>(),
        state,
        clear,
        iid,
        out,
    )
}

/// The console's component description: the plain one plus the two words that
/// follow it, which only change when `flags` bit 22 marks a component.
fn component_desc(desc: &ResourceDesc) -> ComponentDesc {
    let mut component = ComponentDesc([0u8; COMPONENT_DESC_SIZE]);
    // SAFETY: `component` is `COMPONENT_DESC_SIZE` bytes and `desc` is a
    // `ResourceDesc`, whose `size_of` is asserted to be the plain `0x38`.
    unsafe {
        std::ptr::copy_nonoverlapping(
            (&raw const *desc).cast::<u8>(),
            component.0.as_mut_ptr(),
            size_of::<ResourceDesc>(),
        );
    }
    let flags = desc.flags as u32;
    if flags & (1 << 22) != 0 {
        component.0[0x34..0x38].copy_from_slice(&(!(flags >> 22) & 2).to_le_bytes());
        component.0[0x38..0x3c].copy_from_slice(&0u32.to_le_bytes());
    }
    component
}

/// Device slot 44 (`CreatePlacedResourceX`): the console places a resource at
/// a GPU virtual address rather than in a heap. The CPU layer backs the
/// resource with that title address, the same contract as
/// `create_at_address`.
pub(crate) extern "system" fn create_placed_at_address(
    this: This,
    address: u64,
    desc: *const ResourceDesc,
    _state: u32,
    clear: *const c_void,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    create_at_address(this, address, desc, 0, clear, iid, out)
}

fn read_clear(clear: *const c_void) -> Option<ClearValue> {
    if clear.is_null() {
        None
    } else {
        // SAFETY: a non-null optimized clear value has the console five-word layout.
        Some(unsafe { clear.cast::<ClearValue>().read_unaligned() })
    }
}

fn validate_creation(
    properties: HeapProperties,
    heap_flags: i32,
    desc: ResourceDesc,
    initial_state: u32,
    clear: Option<ClearValue>,
) -> Result<()> {
    validate_resource_desc(desc)?;
    validate_heap_properties(properties)?;
    validate_heap_flags(heap_flags)?;
    validate_heap_type_resource(properties.heap_type, desc)?;
    validate_initial_state(properties.heap_type, initial_state)?;
    validate_clear_value(desc, clear)?;
    validate_heap_resource_flags(
        HeapDesc {
            flags: heap_flags,
            ..HeapDesc::default()
        },
        desc,
    )
}

fn hand_out_resource(
    desc: ResourceDesc,
    properties: HeapProperties,
    heap_flags: i32,
    backing: Backing,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    let resource = Box::new(Resource {
        object: Object::new(&RESOURCE_FUNCTIONS),
        desc,
        heap: properties,
        heap_flags,
        backing,
        #[cfg(windows)]
        serial: {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            NEXT.fetch_add(1, Ordering::Relaxed)
        },
    });
    object::hand_out(
        ObjectKind::Resource.index(),
        resource,
        iid,
        &RESOURCE_IIDS,
        out,
    )
}

extern "system" fn heap_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Heap.index(),
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}

extern "system" fn heap_release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

extern "system" fn get_heap_desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: the title supplies room for the description.
        unsafe { out.write(heap(this).desc) };
    }
}

extern "system" fn resource_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Resource.index(),
        iid,
        object::is(iid, &RESOURCE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn resource_release(this: This) -> u32 {
    object::release_boxed::<Resource>(this)
}

extern "system" fn map(
    this: This,
    _subresource: u32,
    _range: *const c_void,
    out: *mut *mut u8,
) -> HResult {
    if !out.is_null() {
        // SAFETY: the title supplies room for the pointer and keeps the resource live.
        unsafe { out.write(resource(this).data()) };
    }
    S_OK
}

/// The CPU mapping needs no upload, so unmapping only reports the written
/// range the title says it changed (`D3D12_RANGE` is two `usize`s; an end of
/// `usize::MAX` means "no writes").
extern "system" fn unmap(_: This, subresource: u32, written: *const c_void) {
    if written.is_null() {
        return;
    }
    // SAFETY: the title passes a D3D12_RANGE when the pointer is non-null.
    let [begin, end] = unsafe { (written as *const [usize; 2]).read() };
    if begin < end && end != usize::MAX {
        tracing::trace!(subresource, begin, end, "resource unmapped with writes");
    }
}

extern "system" fn resource_desc(this: This, out: *mut ResourceDesc) {
    if !out.is_null() {
        // SAFETY: the title supplies room for the description.
        unsafe { out.write(resource(this).desc) };
    }
}

extern "system" fn gpu_address(this: This) -> u64 {
    resource(this).address()
}

extern "system" fn heap_properties(
    this: This,
    properties: *mut HeapProperties,
    flags: *mut i32,
) -> HResult {
    let resource = resource(this);
    // SAFETY: either output is optional; otherwise the title supplies room.
    unsafe {
        if let Some(properties) = properties.as_mut() {
            *properties = resource.heap;
        }
        if let Some(flags) = flags.as_mut() {
            *flags = resource.heap_flags;
        }
    }
    S_OK
}

fn suggested_swizzle(desc: ResourceDesc) -> Swizzle {
    if desc.dimension == RESOURCE_DIMENSION_TEXTURE1D {
        Swizzle::LINEAR
    } else if desc.flags & RESOURCE_FLAG_ALLOW_DEPTH_STENCIL != 0 {
        Swizzle::SW_64KB_Z_X
    } else if desc.flags & RESOURCE_FLAG_ALLOW_RENDER_TARGET != 0 {
        Swizzle::SW_64KB_R_X
    } else {
        Swizzle::SW_4KB_S
    }
}

fn texture_layout(desc: ResourceDesc) -> Option<Texture> {
    let dimension = match desc.dimension {
        RESOURCE_DIMENSION_TEXTURE1D => Dimension::Tex1d,
        RESOURCE_DIMENSION_TEXTURE2D => Dimension::Tex2d,
        RESOURCE_DIMENSION_TEXTURE3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match desc.layout {
        TEXTURE_LAYOUT_UNKNOWN => suggested_swizzle(desc),
        TEXTURE_LAYOUT_ROW_MAJOR => Swizzle::LINEAR,
        layout if layout & !0xff == SWIZZLED_LAYOUT => Swizzle((layout & 0xff) as u32),
        _ => return None,
    };
    Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array_size),
        mips: u32::from(desc.mip_levels),
        format: u32::try_from(desc.format).ok()?,
        samples: desc.sample.count,
        swizzle,
    })
    .ok()
}

fn format_element(format: i32) -> Option<(u64, u64)> {
    Some(match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67 | 87..=93 | 116 | 117 | 189 | 191 => (4, 1),
        118..=120 => (3, 1),
        48..=59 | 68 | 69 | 85 | 86 | 115 => (2, 1),
        60..=65 | 190 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        _ => return None,
    })
}

fn mip_count(desc: ResourceDesc) -> u32 {
    if desc.mip_levels != 0 {
        u32::from(desc.mip_levels)
    } else {
        maximum_mip_levels(desc)
    }
}

fn resource_allocation_info(desc: ResourceDesc) -> Option<AllocationInfo> {
    if let Some(texture) = (desc.dimension != RESOURCE_DIMENSION_BUFFER)
        .then(|| texture_layout(desc))
        .flatten()
    {
        let alignment = desc.alignment.max(texture.alignment);
        if !alignment.is_power_of_two() {
            return None;
        }
        return Some(AllocationInfo {
            size_in_bytes: texture.size.checked_next_multiple_of(alignment)?,
            alignment,
        });
    }
    let bytes = if desc.dimension == RESOURCE_DIMENSION_BUFFER {
        desc.width
    } else {
        let (element, block) = format_element(desc.format)?;
        let (depth, slices) = if desc.dimension == RESOURCE_DIMENSION_TEXTURE3D {
            (u64::from(desc.depth_or_array_size), 1)
        } else {
            (1, u64::from(desc.depth_or_array_size))
        };
        let mut chain = 0u64;
        for mip in 0..mip_count(desc).min(64) {
            let width = (desc.width >> mip).max(1).div_ceil(block);
            let height = (u64::from(desc.height) >> mip).max(1).div_ceil(block);
            let levels = (depth >> mip).max(1);
            chain = chain.checked_add(
                width
                    .checked_mul(height)?
                    .checked_mul(levels)?
                    .checked_mul(element)?,
            )?;
        }
        chain
            .checked_mul(slices)?
            .checked_mul(u64::from(desc.sample.count))?
    };
    if bytes == 0 {
        return None;
    }
    let minimum = if desc.sample.count > 1 {
        MSAA_ALIGNMENT
    } else {
        DEFAULT_ALIGNMENT
    };
    let alignment = desc.alignment.max(minimum);
    Some(AllocationInfo {
        size_in_bytes: bytes.checked_next_multiple_of(alignment)?,
        alignment,
    })
}

#[repr(C)]
pub(crate) struct ResourceDesc1 {
    pub(crate) desc: ResourceDesc,
    _mip_region: [u32; 3],
}
const _: () = assert!(size_of::<ResourceDesc1>() == 72);

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocationInfo1 {
    pub(crate) offset: u64,
    pub(crate) alignment: u64,
    pub(crate) size_in_bytes: u64,
}
const _: () = assert!(size_of::<AllocationInfo1>() == 24);

fn place_resources(
    descs: &[ResourceDesc],
    mut each: impl FnMut(usize, AllocationInfo1),
) -> AllocationInfo {
    let mut total = AllocationInfo {
        size_in_bytes: 0,
        alignment: DEFAULT_ALIGNMENT,
    };
    for (index, &desc) in descs.iter().enumerate() {
        let Some(info) = resource_allocation_info(desc) else {
            each(
                index,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size_in_bytes: u64::MAX,
                },
            );
            return AllocationInfo {
                size_in_bytes: u64::MAX,
                alignment: 0,
            };
        };
        let aligned = total
            .size_in_bytes
            .checked_next_multiple_of(info.alignment)
            .and_then(|offset| offset.checked_add(info.size_in_bytes));
        let Some(end) = aligned else {
            each(
                index,
                AllocationInfo1 {
                    offset: u64::MAX,
                    alignment: 0,
                    size_in_bytes: u64::MAX,
                },
            );
            return AllocationInfo {
                size_in_bytes: u64::MAX,
                alignment: 0,
            };
        };
        each(
            index,
            AllocationInfo1 {
                offset: end - info.size_in_bytes,
                alignment: info.alignment,
                size_in_bytes: info.size_in_bytes,
            },
        );
        total.size_in_bytes = end;
        total.alignment = total.alignment.max(info.alignment);
    }
    total
}

pub(crate) extern "system" fn allocation_info(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc,
) -> *mut AllocationInfo {
    if out.is_null() || (count != 0 && descs.is_null()) {
        return std::ptr::null_mut();
    }
    let descs = if count == 0 {
        &[]
    } else {
        // SAFETY: the title supplies `count` descriptions when the count is nonzero.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    // SAFETY: the caller supplies room for the returned value.
    unsafe {
        out.write(place_resources(descs, |_, _| {}));
    }
    out
}

pub(crate) extern "system" fn allocation_info2(
    out: *mut AllocationInfo,
    _: This,
    _visible: u32,
    count: u32,
    descs: *const ResourceDesc1,
    each: *mut AllocationInfo1,
) -> *mut AllocationInfo {
    if out.is_null() || (count != 0 && descs.is_null()) {
        return std::ptr::null_mut();
    }
    let descs = if count == 0 {
        &[]
    } else {
        // SAFETY: the title supplies `count` descriptions when the count is nonzero.
        unsafe { std::slice::from_raw_parts(descs, count as usize) }
    };
    // SAFETY: the caller supplies room for the returned value.
    unsafe {
        out.write(place_resources(
            &descs.iter().map(|desc| desc.desc).collect::<Vec<_>>(),
            |index, info| {
                if !each.is_null() {
                    // SAFETY: the optional output holds `count` entries.
                    each.add(index).write(info);
                }
            },
        ));
    }
    out
}

/// One subresource's upload footprint. The offset is filled in by
/// [`copyable_footprints`]; the format, texel size and row pitch describe the
/// host layout of that subresource.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacedFootprint {
    pub(crate) offset: u64,
    pub(crate) format: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) row_pitch: u32,
}
const _: () = assert!(size_of::<PlacedFootprint>() == 32);

const NO_FOOTPRINT: PlacedFootprint = PlacedFootprint {
    offset: u64::MAX,
    format: 0,
    width: 0,
    height: 0,
    depth: 0,
    row_pitch: 0,
};

/// One subresource's upload footprint (offset 0), row count and unpadded row
/// size. Depth/stencil copies use separate formats and 512-byte row alignment;
/// every other copy aligns rows to 256 bytes.
fn copy_subresource(desc: &ResourceDesc, index: u32) -> Option<(PlacedFootprint, u32, u64)> {
    const PITCH: u64 = 256;
    if desc.dimension == RESOURCE_DIMENSION_BUFFER {
        let footprint = PlacedFootprint {
            offset: 0,
            format: 0,
            width: u32::try_from(desc.width).ok()?,
            height: 1,
            depth: 1,
            row_pitch: u32::try_from(desc.width.next_multiple_of(PITCH)).ok()?,
        };
        return (index == 0).then_some((footprint, 1, desc.width));
    }
    let mips = mip_count(*desc).max(1);
    let slices = if desc.dimension == RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.depth_or_array_size).max(1)
    };
    let mip = index % mips;
    let plane = index / mips / slices;
    let depth_stencil = matches!(desc.format, 19..=22 | 44..=47);
    let (format, pitch_alignment) = match (depth_stencil, plane) {
        (true, 0) => (39, 512), // DXGI_FORMAT_R32_TYPELESS
        (true, 1) => (60, 512), // DXGI_FORMAT_R8_TYPELESS
        (false, 0) => (u32::try_from(desc.format).ok()?, PITCH),
        _ => return None,
    };
    let (element, block) = format_element(i32::try_from(format).ok()?)?;
    let width = (desc.width >> mip).max(1).next_multiple_of(block);
    let height = (u64::from(desc.height) >> mip)
        .max(1)
        .next_multiple_of(block);
    let depth = if desc.dimension == RESOURCE_DIMENSION_TEXTURE3D {
        (u32::from(desc.depth_or_array_size) >> mip).max(1)
    } else {
        1
    };
    let row_size = width / block * element;
    let footprint = PlacedFootprint {
        offset: 0,
        format,
        width: u32::try_from(width).ok()?,
        height: u32::try_from(height).ok()?,
        depth,
        row_pitch: u32::try_from(row_size.next_multiple_of(pitch_alignment)).ok()?,
    };
    Some((footprint, u32::try_from(height / block).ok()?, row_size))
}

/// Places subresources at 512-byte boundaries in an upload buffer. Unknown
/// sizes give the documented all-ones values; a null description is unknown
/// for every entry.
pub(crate) extern "system" fn copyable_footprints(
    _: This,
    desc: *const ResourceDesc,
    first: u32,
    count: u32,
    base: u64,
    layouts: *mut PlacedFootprint,
    rows: *mut u32,
    row_sizes: *mut u64,
    total: *mut u64,
) {
    const PLACEMENT: u64 = 512;
    // SAFETY: the title passes a description; null is tolerated.
    let desc = unsafe { desc.as_ref() };
    let mut end = base;
    let mut known = desc.is_some();
    for i in 0..count {
        let one = desc.and_then(|d| copy_subresource(d, first.wrapping_add(i)));
        let (layout, row_count, row_size) = match one {
            Some((mut footprint, row_count, row_size)) => {
                footprint.offset = end.next_multiple_of(PLACEMENT);
                let pitch = u64::from(footprint.row_pitch);
                let lines = u64::from(row_count) * u64::from(footprint.depth);
                end = footprint.offset + pitch * lines.saturating_sub(1) + row_size;
                (footprint, row_count, row_size)
            }
            None => {
                known = false;
                (NO_FOOTPRINT, u32::MAX, u64::MAX)
            }
        };
        let i = i as usize;
        // SAFETY: each output is null or holds `count` entries.
        unsafe {
            if !layouts.is_null() {
                layouts.add(i).write(layout);
            }
            if !rows.is_null() {
                rows.add(i).write(row_count);
            }
            if !row_sizes.is_null() {
                row_sizes.add(i).write(row_size);
            }
        }
    }
    if !known {
        tracing::warn!("no copyable footprint for this resource");
    }
    if !total.is_null() {
        // SAFETY: checked non-null; the caller supplies room for one u64.
        unsafe { total.write(if known { end - base } else { u64::MAX }) };
    }
}

pub(crate) extern "system" fn custom_heap_properties(
    out: *mut HeapProperties,
    _: This,
    nodes: u32,
    heap_type: u32,
) -> *mut HeapProperties {
    let nodes = nodes.max(1);
    let cpu_pages = match heap_type {
        1 => 1,
        2 | 3 => 3,
        _ => 0,
    };
    let properties = HeapProperties {
        heap_type: HEAP_TYPE_CUSTOM,
        creation_node_mask: nodes,
        visible_node_mask: nodes,
        cpu_page_property: cpu_pages,
        memory_pool_preference: i32::from(cpu_pages != 0),
    };
    // SAFETY: a non-null output points to one caller-owned properties value.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = properties;
    }
    out
}

/// Registered page pools: `(address, pages)`, indexed by handle minus one.
static PAGE_POOLS: std::sync::Mutex<Vec<Option<(u64, u32)>>> = std::sync::Mutex::new(Vec::new());

const PAGE_POOL_ALIGNMENT: u64 = 64 * 1024;

fn page_pools() -> std::sync::MutexGuard<'static, Vec<Option<(u64, u32)>>> {
    PAGE_POOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Device method 0x250: records a title-managed page pool at `address`.
pub(crate) extern "system" fn register_page_pool(
    _: This,
    address: u64,
    pages: u32,
    out: *mut usize,
) -> HResult {
    if out.is_null() || pages == 0 || !address.is_multiple_of(PAGE_POOL_ALIGNMENT) {
        return E_INVALIDARG;
    }
    let mut pools = page_pools();
    pools.push(Some((address, pages)));
    // SAFETY: checked non-null; the title passes room for one handle.
    unsafe { out.write(pools.len()) };
    S_OK
}

/// Device method 0x258: forgets a pool registered by [`register_page_pool`].
pub(crate) extern "system" fn unregister_page_pool(_: This, handle: usize) -> HResult {
    match page_pools().get_mut(handle.wrapping_sub(1)) {
        Some(pool @ Some(_)) => {
            *pool = None;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// IUnknown 3, object 4, device child 1, heap 1.
static HEAP_FUNCTIONS: Table<24> = {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Heap.index() }, 24>());
    functions[0] = heap_query as *const ();
    functions[2] = heap_release as *const ();
    functions[7] = object::parent_device as *const ();
    functions[8] = get_heap_desc as *const ();
    Table(functions)
};

/// IUnknown 3, object 4, device child 1, resource 10.
static RESOURCE_FUNCTIONS: Table<32> = {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Resource.index() }, 32>());
    functions[0] = resource_query as *const ();
    functions[2] = resource_release as *const ();
    functions[7] = object::parent_device as *const ();
    functions[8] = map as *const ();
    functions[9] = unmap as *const ();
    functions[10] = resource_desc as *const ();
    functions[11] = gpu_address as *const ();
    functions[14] = heap_properties as *const ();
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn heap_desc() -> HeapDesc {
        HeapDesc {
            size_in_bytes: 1024 * 1024,
            ..HeapDesc::default()
        }
    }

    fn buffer(width: u64) -> ResourceDesc {
        ResourceDesc {
            width,
            ..ResourceDesc::default()
        }
    }

    fn texture() -> ResourceDesc {
        ResourceDesc {
            dimension: RESOURCE_DIMENSION_TEXTURE2D,
            width: 256,
            height: 128,
            format: 28,
            layout: TEXTURE_LAYOUT_UNKNOWN,
            ..ResourceDesc::default()
        }
    }

    #[test]
    fn description_layouts_match_the_console_abi() {
        assert_eq!(size_of::<HeapProperties>(), 0x14);
        assert_eq!(offset_of!(HeapProperties, cpu_page_property), 0x04);
        assert_eq!(offset_of!(HeapProperties, creation_node_mask), 0x0c);
        assert_eq!(size_of::<HeapDesc>(), 0x30);
        assert_eq!(size_of::<ResourceDesc>(), 0x38);
        assert_eq!(size_of::<ClearValue>(), 0x14);
        assert_eq!(size_of::<AllocationInfo>(), 0x10);
        assert_eq!(offset_of!(ResourceDesc, sample), 0x24);
    }

    #[test]
    fn heaps_validate_alignment_properties_flags_and_nodes() {
        assert!(validate_heap_desc(heap_desc()).is_ok());
        let mut desc = heap_desc();
        desc.size_in_bytes = 0;
        assert!(validate_heap_desc(desc).is_err());
        desc = heap_desc();
        desc.alignment = 3;
        assert!(validate_heap_desc(desc).is_err());
        desc = heap_desc();
        desc.flags = 0x10000;
        assert!(validate_heap_flags(desc.flags).is_err());
        desc = heap_desc();
        desc.properties.creation_node_mask = 3;
        assert!(validate_heap_properties(desc.properties).is_err());
        desc = heap_desc();
        desc.properties.heap_type = HEAP_TYPE_CUSTOM;
        assert!(validate_heap_properties(desc.properties).is_err());
        desc = heap_desc();
        desc.properties.heap_type = HEAP_TYPE_CUSTOM;
        desc.properties.cpu_page_property = 2;
        desc.properties.memory_pool_preference = 1;
        assert!(validate_heap_properties(desc.properties).is_ok());
    }

    #[test]
    fn buffers_and_textures_validate_their_distinct_shapes() {
        assert!(validate_resource_desc(buffer(256)).is_ok());
        assert!(validate_resource_desc(buffer(0)).is_err());
        let mut desc = buffer(256);
        desc.height = 2;
        assert!(validate_resource_desc(desc).is_err());
        desc = buffer(256);
        desc.flags = RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(validate_resource_desc(desc).is_err());

        assert!(validate_resource_desc(texture()).is_ok());
        desc = texture();
        desc.mip_levels = 10;
        assert!(validate_resource_desc(desc).is_err());
        desc = texture();
        desc.mip_levels = 0;
        assert!(validate_resource_desc(desc).is_ok());
        assert_eq!(checked_subresource_count(desc).unwrap(), 9);
        desc = texture();
        desc.flags = RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc.sample.count = 4;
        assert!(validate_resource_desc(desc).is_ok());
        desc.flags |= RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert!(validate_resource_desc(desc).is_err());
    }

    #[test]
    fn layouts_clear_values_and_heap_states_follow_d3d12_contracts() {
        let swizzled = ResourceDesc {
            layout: SWIZZLED_LAYOUT | Swizzle::SW_256B_D.0 as i32,
            ..texture()
        };
        assert!(validate_resource_desc(swizzled).is_ok());
        assert!(texture_layout(swizzled).is_some());
        let linear_mips = ResourceDesc {
            layout: SWIZZLED_LAYOUT,
            mip_levels: 7,
            ..texture()
        };
        assert!(validate_resource_desc(linear_mips).is_ok());
        assert!(texture_layout(linear_mips).is_some());
        let mut desc = texture();
        desc.layout = TEXTURE_LAYOUT_ROW_MAJOR;
        assert!(validate_resource_desc(desc).is_err());
        desc.alignment = DEFAULT_ALIGNMENT;
        assert!(validate_resource_desc(desc).is_ok());
        desc.mip_levels = 0;
        assert!(validate_resource_desc(desc).is_err());
        desc = texture();
        desc.flags = RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let clear = ClearValue {
            format: desc.format,
            value: [0; 4],
        };
        assert!(validate_clear_value(desc, Some(clear)).is_ok());
        desc.flags = 0;
        assert!(validate_clear_value(desc, Some(clear)).is_err());
        assert!(validate_initial_state(HEAP_TYPE_UPLOAD, 0x0ac3).is_ok());
        assert!(validate_initial_state(HEAP_TYPE_UPLOAD, 0x0400).is_err());
        assert!(validate_initial_state(HEAP_TYPE_READBACK, 0x0400).is_ok());
        assert!(validate_heap_type_resource(HEAP_TYPE_UPLOAD, texture()).is_err());
    }

    #[test]
    fn placement_is_aligned_bounded_and_overflow_checked() {
        let allocation = AllocationInfo {
            size_in_bytes: 256,
            alignment: DEFAULT_ALIGNMENT,
        };
        assert!(validate_placement(heap_desc(), 0, allocation).is_ok());
        assert!(validate_placement(heap_desc(), 1, allocation).is_err());
        assert!(validate_placement(heap_desc(), heap_desc().size_in_bytes, allocation).is_err());
        assert!(
            validate_placement(
                HeapDesc {
                    size_in_bytes: u64::MAX,
                    ..heap_desc()
                },
                u64::MAX - 1,
                allocation,
            )
            .is_err()
        );
        assert!(validate_placement(heap_desc(), 0, AllocationInfo::default()).is_err());
        assert_eq!(checked_dimension_product(texture()).unwrap(), 256 * 128);
        let mut overflow = texture();
        overflow.width = u64::MAX;
        overflow.height = 2;
        assert!(checked_dimension_product(overflow).is_err());
    }

    fn committed_buffer(width: u64) -> This {
        let mut out = std::ptr::null();
        let desc = buffer(width);
        let properties = HeapProperties::default();
        assert_eq!(
            create_committed(
                std::ptr::null(),
                &properties,
                0,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    fn new_heap(size: u64, flags: i32) -> This {
        let mut out = std::ptr::null();
        let desc = HeapDesc {
            size_in_bytes: size,
            flags,
            ..HeapDesc::default()
        };
        assert_eq!(
            create_heap(std::ptr::null(), &desc, &HEAP_IIDS[0], &mut out),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    fn refs(this: This) -> u32 {
        // SAFETY: `this` is a live heap or resource received from a creation call.
        unsafe { &*this }.ref_count()
    }

    #[test]
    fn heap_and_resource_vtables_and_iids_match_the_console_contract() {
        assert_eq!(size_of::<ResourceDesc1>(), 72);
        assert_eq!(offset_of!(ResourceDesc1, desc), 0);
        assert_eq!(offset_of!(ResourceDesc1, _mip_region), 0x38);
        assert_eq!(size_of::<AllocationInfo1>(), 24);
        assert_eq!(HEAP_FUNCTIONS.0.len(), 24);
        assert_eq!(RESOURCE_FUNCTIONS.0.len(), 32);
        assert_eq!(HEAP_FUNCTIONS.0[0], heap_query as *const ());
        assert_eq!(HEAP_FUNCTIONS.0[2], heap_release as *const ());
        assert_eq!(HEAP_FUNCTIONS.0[7], object::parent_device as *const ());
        assert_eq!(HEAP_FUNCTIONS.0[8], get_heap_desc as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[0], resource_query as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[2], resource_release as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[7], object::parent_device as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[8], map as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[9], unmap as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[10], resource_desc as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[11], gpu_address as *const ());
        assert_eq!(RESOURCE_FUNCTIONS.0[14], heap_properties as *const ());
        assert_eq!(HEAP_IIDS[1..], PAGEABLE_IIDS);
        assert_eq!(RESOURCE_IIDS[1..], PAGEABLE_IIDS);
        assert_eq!(
            object::guid_text(&HEAP_IIDS[0]),
            "6b3b2502-6e51-45b3-90ee-9884265e8df3"
        );
        assert_eq!(
            object::guid_text(&RESOURCE_IIDS[0]),
            "696442be-a72e-4059-bc79-5b5c98040fad"
        );
    }

    #[test]
    fn heap_queries_add_references_and_reject_unknown_interfaces() {
        let this = new_heap(DEFAULT_ALIGNMENT, 0);
        assert_eq!(refs(this), 1);
        let mut same = std::ptr::null();
        for iid in [object::IUNKNOWN, HEAP_IIDS[0], HEAP_IIDS[3]] {
            assert_eq!(heap_query(this, &iid, &mut same), S_OK);
            assert_eq!(same, this);
        }
        assert_eq!(refs(this), 4);
        let unknown = object::guid(7, 8, 9, [10; 8]);
        same = this;
        assert_eq!(heap_query(this, &unknown, &mut same), object::E_NOINTERFACE);
        assert!(same.is_null());
        assert_eq!(
            heap_query(this, &unknown, std::ptr::null_mut()),
            object::E_POINTER
        );
        assert_eq!(object::release_boxed::<Heap>(this), 3);
        while object::release_boxed::<Heap>(this) != 0 {}

        let this = new_heap(DEFAULT_ALIGNMENT, 0);
        assert_eq!(
            create_heap(
                std::ptr::null(),
                &heap_desc(),
                &HEAP_IIDS[0],
                std::ptr::null_mut()
            ),
            object::S_FALSE
        );
        assert_eq!(object::release_boxed::<Heap>(this), 0);
    }

    #[test]
    fn heap_descriptions_and_custom_properties_are_reported_exactly() {
        let this = new_heap(2 * DEFAULT_ALIGNMENT, HEAP_FLAG_ALLOW_SHADER_ATOMICS);
        let mut desc = HeapDesc::default();
        get_heap_desc(this, &mut desc);
        assert_eq!(desc.size_in_bytes, 2 * DEFAULT_ALIGNMENT);
        assert_eq!(desc.flags, HEAP_FLAG_ALLOW_SHADER_ATOMICS);
        get_heap_desc(this, std::ptr::null_mut());
        assert_eq!(object::release_boxed::<Heap>(this), 0);

        for (kind, cpu_pages, pool) in [(1, 1, 1), (2, 3, 1), (3, 3, 1), (5, 0, 0)] {
            let mut properties = HeapProperties::default();
            assert_eq!(
                custom_heap_properties(&mut properties, std::ptr::null(), 0, kind),
                &mut properties as *mut _
            );
            assert_eq!(properties.heap_type, HEAP_TYPE_CUSTOM);
            assert_eq!(properties.creation_node_mask, 1);
            assert_eq!(properties.visible_node_mask, 1);
            assert_eq!(properties.cpu_page_property, cpu_pages);
            assert_eq!(properties.memory_pool_preference, pool);
        }
        assert!(custom_heap_properties(std::ptr::null_mut(), std::ptr::null(), 0, 1).is_null());
    }

    #[test]
    fn committed_resources_are_zeroed_mapped_and_address_identical() {
        let this = committed_buffer(123);
        let info = resource_allocation_info(buffer(123)).unwrap();
        assert_eq!(info.size_in_bytes, DEFAULT_ALIGNMENT);
        let mut mapped = std::ptr::null_mut();
        assert_eq!(map(this, 0, std::ptr::null(), &mut mapped), S_OK);
        assert!(!mapped.is_null());
        assert_eq!(gpu_address(this), mapped as u64);
        assert!(
            // SAFETY: the committed allocation contains the full returned size.
            unsafe { std::slice::from_raw_parts(mapped, info.size_in_bytes as usize) }
                .iter()
                .all(|byte| *byte == 0)
        );
        // SAFETY: byte zero is within the requested resource width.
        unsafe { mapped.write(0x5a) };
        assert_eq!(map(this, 0, std::ptr::null(), &mut mapped), S_OK);
        // SAFETY: the allocation remains live and byte zero is in bounds.
        assert_eq!(unsafe { mapped.read() }, 0x5a);
        assert_eq!(map(this, 0, std::ptr::null(), std::ptr::null_mut()), S_OK);
        unmap(this, 0, std::ptr::null());

        let mut desc = ResourceDesc::default();
        resource_desc(this, &mut desc);
        assert_eq!(desc, buffer(123));
        resource_desc(this, std::ptr::null_mut());
        let mut properties = HeapProperties::default();
        let mut flags = -1;
        assert_eq!(heap_properties(this, &mut properties, &mut flags), S_OK);
        assert_eq!(properties, HeapProperties::default());
        assert_eq!(flags, 0);
        assert_eq!(
            heap_properties(this, std::ptr::null_mut(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(object::release_boxed::<Resource>(this), 0);

        let this = committed_buffer(64);
        let mut same = std::ptr::null();
        assert_eq!(resource_query(this, &object::IUNKNOWN, &mut same), S_OK);
        assert_eq!(same, this);
        assert_eq!(resource_query(this, &RESOURCE_IIDS[2], &mut same), S_OK);
        assert_eq!(same, this);
        let unknown = object::guid(11, 12, 13, [14; 8]);
        assert_eq!(
            resource_query(this, &unknown, &mut same),
            object::E_NOINTERFACE
        );
        assert!(same.is_null());
        assert_eq!(object::release_boxed::<Resource>(this), 2);
        while object::release_boxed::<Resource>(this) != 0 {}
    }

    #[test]
    fn placed_resources_share_heap_memory_and_retain_the_heap() {
        let this = new_heap(2 * DEFAULT_ALIGNMENT, 0);
        let mut resource = std::ptr::null();
        let desc = buffer(DEFAULT_ALIGNMENT);
        assert_eq!(
            create_placed(
                std::ptr::null(),
                this,
                DEFAULT_ALIGNMENT,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut resource,
            ),
            S_OK
        );
        assert_eq!(refs(this), 2);
        let mut mapped = std::ptr::null_mut();
        assert_eq!(map(resource, 0, std::ptr::null(), &mut mapped), S_OK);
        assert_eq!(gpu_address(resource), mapped as u64);
        assert_eq!(
            mapped as u64,
            heap(this).memory.address() + DEFAULT_ALIGNMENT
        );
        // SAFETY: the placed range starts one full resource into the heap.
        unsafe { mapped.write(0xa5) };
        assert_eq!(
            // SAFETY: the placed byte lies within the retained heap allocation.
            unsafe {
                *heap(this)
                    .memory
                    .pointer
                    .as_ptr()
                    .add(DEFAULT_ALIGNMENT as usize)
            },
            0xa5
        );
        assert_eq!(object::release_boxed::<Resource>(resource), 0);
        assert_eq!(refs(this), 1);
        assert_eq!(object::release_boxed::<Heap>(this), 0);
    }

    #[test]
    fn placed_creation_rejects_misalignment_bounds_and_null_arguments() {
        let this = new_heap(DEFAULT_ALIGNMENT, 0);
        let desc = buffer(1);
        for (heap_pointer, offset) in [(std::ptr::null(), 0), (this, 1), (this, DEFAULT_ALIGNMENT)]
        {
            let mut out = std::ptr::null();
            assert_eq!(
                create_placed(
                    std::ptr::null(),
                    heap_pointer,
                    offset,
                    &desc,
                    0,
                    std::ptr::null(),
                    &RESOURCE_IIDS[0],
                    &mut out,
                ),
                E_INVALIDARG
            );
            assert!(out.is_null());
        }
        let mut out = std::ptr::null();
        assert_eq!(
            create_placed(
                std::ptr::null(),
                this,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_placed(
                std::ptr::null(),
                this,
                0,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                std::ptr::null_mut(),
            ),
            object::S_FALSE
        );
        assert_eq!(refs(this), 1);
        assert_eq!(object::release_boxed::<Heap>(this), 0);
    }

    #[test]
    fn committed_console_display_texture_preserves_its_description() {
        let desc = ResourceDesc {
            flags: RESOURCE_FLAG_ALLOW_RENDER_TARGET
                | RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                | 0x0030_0000,
            ..texture()
        };
        let properties = HeapProperties {
            creation_node_mask: 1,
            visible_node_mask: 1,
            ..HeapProperties::default()
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_committed3(
                std::ptr::null(),
                &properties,
                HEAP_FLAG_ALLOW_DISPLAY,
                &desc,
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(resource(out).heap, properties);
        #[cfg(windows)]
        {
            let mut slot = [0u64; 14];
            let handle = slot.as_mut_ptr() as u64;
            let id = plane_info(out).expect("live display resource").0;
            assert_ne!(id, 0);
            assert_eq!(crate::warp_output::clear_target(handle), 0);
            crate::console_descriptor::create_rtv(std::ptr::null(), out, std::ptr::null(), handle);
            assert_eq!(crate::warp_output::clear_target(handle), id);
            let other_mip = [28, 4, 1, 0, 0, 0];
            crate::console_descriptor::create_rtv(std::ptr::null(), out, &other_mip, handle);
            assert_eq!(crate::warp_output::clear_target(handle), 0);
        }
        assert_eq!(object::release_boxed::<Resource>(out), 0);
    }

    #[test]
    fn address_backed_render_target_preserves_console_flags() {
        let desc = ResourceDesc {
            flags: RESOURCE_FLAG_ALLOW_RENDER_TARGET | 0x00c0_0000,
            ..texture()
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                DEFAULT_ALIGNMENT,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);
    }

    #[test]
    fn component_placed_resource_uses_the_surface_address() {
        let desc = buffer(0x1000);
        let locations = [DEFAULT_ALIGNMENT, 0x1234, 0x5678];
        let mut out = std::ptr::null();
        assert_eq!(
            create_component_placed(
                std::ptr::null(),
                locations.as_ptr(),
                &desc,
                4,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);

        assert_eq!(
            create_component_placed(
                std::ptr::null(),
                std::ptr::null(),
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        let zero = [0u64; 3];
        assert_eq!(
            create_component_placed(
                std::ptr::null(),
                zero.as_ptr(),
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn placed_resource_x2_forwards_the_plain_description_to_slot_77() {
        let desc = buffer(0x1000);
        let locations = [DEFAULT_ALIGNMENT, 0x1234, 0x5678];
        let mut out = std::ptr::null();
        assert_eq!(
            create_placed_resource_x2(
                std::ptr::null(),
                locations.as_ptr(),
                &desc,
                4,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);

        assert_eq!(
            create_placed_resource_x2(
                std::ptr::null(),
                locations.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_placed_resource_x2(
                std::ptr::null(),
                std::ptr::null(),
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
    }

    #[test]
    fn component_descriptions_carry_the_console_flag_words() {
        fn word(desc: &ComponentDesc, offset: usize) -> u32 {
            u32::from_le_bytes(desc.0[offset..offset + 4].try_into().unwrap())
        }
        let plain = ResourceDesc {
            flags: 0,
            ..buffer(0x1000)
        };
        let expanded = component_desc(&plain);
        let mut expected = [0u8; size_of::<ResourceDesc>()];
        // SAFETY: the source is a live `ResourceDesc` of the asserted size.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const plain).cast::<u8>(),
                expected.as_mut_ptr(),
                expected.len(),
            );
        }
        assert_eq!(&expanded.0[..0x34], &expected[..0x34]);
        assert_eq!((word(&expanded, 0x34), word(&expanded, 0x38)), (0, 0));

        let component = ResourceDesc {
            flags: 1 << 22,
            ..buffer(0x1000)
        };
        let expanded = component_desc(&component);
        assert_eq!(word(&expanded, 0x30), 1 << 22);
        assert_eq!((word(&expanded, 0x34), word(&expanded, 0x38)), (2, 0));

        let both = ResourceDesc {
            flags: (1 << 22) | (1 << 23),
            ..buffer(0x1000)
        };
        let expanded = component_desc(&both);
        assert_eq!((word(&expanded, 0x34), word(&expanded, 0x38)), (0, 0));
    }

    #[test]
    fn address_backed_volume_preserves_console_flags() {
        let desc = ResourceDesc {
            dimension: RESOURCE_DIMENSION_TEXTURE3D,
            depth_or_array_size: 7,
            layout: SWIZZLED_LAYOUT | Swizzle::SW_4KB_S.0 as i32,
            flags: RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | CONSOLE_TEXTURE_FLAGS,
            ..texture()
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                DEFAULT_ALIGNMENT,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);
    }

    #[test]
    fn address_backed_typeless_depth_accepts_its_typed_clear_value() {
        let desc = ResourceDesc {
            format: 19, // R32G8X24_TYPELESS
            flags: RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | 0x0480_0000,
            sample: SampleDesc {
                count: 4,
                quality: 0,
            },
            ..texture()
        };
        let clear = ClearValue {
            format: 20,
            value: [0; 4],
        }; // D32_FLOAT_S8X24_UINT
        let mut out = std::ptr::null();
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                MSAA_ALIGNMENT,
                &desc,
                0,
                (&raw const clear).cast(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);
        assert!(
            validate_clear_value(
                desc,
                Some(ClearValue {
                    format: 45,
                    ..clear
                })
            )
            .is_err()
        );
    }

    #[test]
    fn address_backed_depth_uav_preserves_opaque_console_flags() {
        let desc = ResourceDesc {
            format: 53, // R16_TYPELESS
            flags: RESOURCE_FLAG_ALLOW_DEPTH_STENCIL
                | RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                | (0x81b0_0000_u32 as i32),
            ..texture()
        };
        let clear = ClearValue {
            format: 55,
            value: [0; 4],
        }; // D16_UNORM
        let mut out = std::ptr::null();
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                DEFAULT_ALIGNMENT,
                &desc,
                0,
                (&raw const clear).cast(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert_eq!(resource(out).desc, desc);
        assert_eq!(object::release_boxed::<Resource>(out), 0);
    }

    #[test]
    fn address_backed_resources_borrow_without_freeing_title_memory() {
        let mut bytes = vec![0u8; DEFAULT_ALIGNMENT as usize];
        let address = bytes.as_mut_ptr() as u64;
        let mut this = std::ptr::null();
        let desc = ResourceDesc {
            flags: RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | 0x0002_0000,
            ..buffer(32)
        };
        assert_eq!(
            create_at_address(
                std::ptr::null(),
                address,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut this,
            ),
            S_OK
        );
        let mut mapped = std::ptr::null_mut();
        assert_eq!(map(this, 0, std::ptr::null(), &mut mapped), S_OK);
        assert_eq!(mapped as u64, address);
        assert_eq!(gpu_address(this), address);
        assert_eq!(resource(this).desc.flags, desc.flags);
        // SAFETY: the synthetic title allocation contains this byte.
        unsafe { mapped.write(0x3c) };
        assert_eq!(bytes[0], 0x3c);
        assert_eq!(object::release_boxed::<Resource>(this), 0);
        assert_eq!(bytes[0], 0x3c);
    }

    #[test]
    fn allocation_queries_aggregate_alignment_offsets_and_sizes() {
        let descs = [buffer(DEFAULT_ALIGNMENT), buffer(2 * DEFAULT_ALIGNMENT)];
        let mut total = AllocationInfo::default();
        let mut each = [AllocationInfo1 {
            offset: 0,
            alignment: 0,
            size_in_bytes: 0,
        }; 2];
        let mut enhanced = descs.map(|desc| ResourceDesc1 {
            desc,
            _mip_region: [0; 3],
        });
        assert_eq!(
            allocation_info2(
                &mut total as *mut _,
                std::ptr::null(),
                0,
                2,
                enhanced.as_ptr(),
                each.as_mut_ptr(),
            ),
            &mut total as *mut _
        );
        assert_eq!(total.size_in_bytes, 3 * DEFAULT_ALIGNMENT);
        assert_eq!(total.alignment, DEFAULT_ALIGNMENT);
        assert_eq!(each[0].offset, 0);
        assert_eq!(each[0].size_in_bytes, DEFAULT_ALIGNMENT);
        assert_eq!(each[1].offset, DEFAULT_ALIGNMENT);
        assert_eq!(each[1].size_in_bytes, 2 * DEFAULT_ALIGNMENT);
        assert_eq!(
            allocation_info(&mut total, std::ptr::null(), 0, 2, descs.as_ptr()),
            &mut total as *mut _
        );
        assert_eq!(total.size_in_bytes, 3 * DEFAULT_ALIGNMENT);
        assert_eq!(
            allocation_info(&mut total, std::ptr::null(), 0, 0, std::ptr::null()),
            &mut total as *mut _
        );
        assert_eq!(total.size_in_bytes, 0);
        assert_eq!(total.alignment, DEFAULT_ALIGNMENT);
        assert!(allocation_info(&mut total, std::ptr::null(), 0, 1, std::ptr::null()).is_null());
        assert!(
            allocation_info2(
                std::ptr::null_mut(),
                std::ptr::null(),
                0,
                1,
                enhanced.as_ptr(),
                each.as_mut_ptr(),
            )
            .is_null()
        );

        enhanced[0].desc.width = 0;
        assert_eq!(
            allocation_info2(
                &mut total as *mut _,
                std::ptr::null(),
                0,
                1,
                enhanced.as_ptr(),
                std::ptr::null_mut(),
            ),
            &mut total as *mut _
        );
        assert_eq!(total.size_in_bytes, u64::MAX);
        assert_eq!(total.alignment, 0);
    }

    #[test]
    fn creation_validates_descriptions_and_committed3_capabilities() {
        let properties = HeapProperties::default();
        let desc = buffer(0);
        let mut out = std::ptr::null();
        assert_eq!(
            create_committed(
                std::ptr::null(),
                std::ptr::null(),
                0,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_committed(
                std::ptr::null(),
                &properties,
                0,
                &desc,
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        let desc = buffer(1);
        let readback = HeapProperties {
            heap_type: HEAP_TYPE_READBACK,
            creation_node_mask: 1,
            visible_node_mask: 1,
            ..HeapProperties::default()
        };
        assert_eq!(
            create_committed3(
                std::ptr::null(),
                &readback,
                0,
                &desc,
                0,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            S_OK
        );
        assert!(!out.is_null());
        assert_eq!(resource(out).heap, readback);
        assert_eq!(object::release_boxed::<Resource>(out), 0);
        out = std::ptr::null();
        let format = 28;
        assert_eq!(
            create_committed3(
                std::ptr::null(),
                &properties,
                0,
                &desc,
                0,
                std::ptr::null(),
                std::ptr::null(),
                1,
                &format,
                &RESOURCE_IIDS[0],
                &mut out,
            ),
            object::E_NOTIMPL
        );
        assert!(out.is_null());
    }

    #[test]
    fn page_pools_register_and_unregister_by_handle() {
        let mut handle = 0_usize;
        assert_eq!(
            register_page_pool(std::ptr::null(), 0x1_0000, 0, &mut handle),
            E_INVALIDARG
        );
        assert_eq!(
            register_page_pool(std::ptr::null(), 0x1_8000, 1, &mut handle),
            E_INVALIDARG
        );
        assert_eq!(
            register_page_pool(std::ptr::null(), 0x1_0000, 1, std::ptr::null_mut()),
            E_INVALIDARG
        );

        assert_eq!(
            register_page_pool(std::ptr::null(), 0x1_0000, 2, &mut handle),
            S_OK
        );
        assert!(handle >= 1);
        assert_eq!(page_pools()[handle - 1], Some((0x1_0000, 2)));

        assert_eq!(unregister_page_pool(std::ptr::null(), handle), S_OK);
        assert_eq!(page_pools()[handle - 1], None);
        assert_eq!(unregister_page_pool(std::ptr::null(), handle), E_INVALIDARG);
        assert_eq!(unregister_page_pool(std::ptr::null(), 0), E_INVALIDARG);
    }

    fn footprints(
        desc: &ResourceDesc,
        first: u32,
        count: u32,
    ) -> (Vec<PlacedFootprint>, Vec<u32>, Vec<u64>, u64) {
        let mut layouts = vec![NO_FOOTPRINT; count as usize];
        let mut rows = vec![0_u32; count as usize];
        let mut row_sizes = vec![0_u64; count as usize];
        let mut total = 0_u64;
        copyable_footprints(
            std::ptr::null(),
            desc,
            first,
            count,
            0,
            layouts.as_mut_ptr(),
            rows.as_mut_ptr(),
            row_sizes.as_mut_ptr(),
            &mut total,
        );
        (layouts, rows, row_sizes, total)
    }

    #[test]
    fn buffer_footprints_use_the_row_pitch_and_only_subresource_zero() {
        let desc = buffer(100);
        let (layouts, rows, sizes, total) = footprints(&desc, 0, 1);
        assert_eq!(layouts[0].offset, 0);
        assert_eq!(layouts[0].format, 0);
        assert_eq!(layouts[0].width, 100);
        assert_eq!(layouts[0].height, 1);
        assert_eq!(layouts[0].depth, 1);
        assert_eq!(layouts[0].row_pitch, 256);
        assert_eq!((rows[0], sizes[0], total), (1, 100, 100));
        // A BUFFER has a single subresource; the next index is unknown.
        let (layouts, rows, sizes, total) = footprints(&desc, 0, 2);
        assert_eq!(layouts[1], NO_FOOTPRINT);
        assert_eq!((rows[1], sizes[1]), (u32::MAX, u64::MAX));
        assert_eq!(total, u64::MAX);
    }

    #[test]
    fn texture_footprints_place_mips_and_arrays_at_512_byte_boundaries() {
        // R8G8B8A8 UNORM: 4 bytes per texel.
        let desc = ResourceDesc {
            mip_levels: 2,
            depth_or_array_size: 2,
            ..texture()
        };
        let (layouts, rows, sizes, total) = footprints(&desc, 0, 4);
        // Mip 0 of slice 0: 256x128, rows padded to 256*4 = 1024 bytes.
        assert_eq!(layouts[0].offset, 0);
        assert_eq!((layouts[0].width, layouts[0].height), (256, 128));
        assert_eq!(layouts[0].row_pitch, 1024);
        assert_eq!((rows[0], sizes[0]), (128, 1024));
        // Mip 1: 128x64, also 1024 bytes per row.
        assert_eq!(layouts[1].offset, 131_072); // placed after the 128*1024 mip
        assert_eq!((layouts[1].width, layouts[1].height), (128, 64));
        assert_eq!(layouts[1].row_pitch, 512);
        // Slice 1 repeats both mips at 512-byte placement.
        assert_eq!(layouts[2].offset, 163_840);
        assert_eq!((layouts[2].width, layouts[2].height), (256, 128));
        assert!(layouts[0].offset.is_multiple_of(512));
        assert!(layouts[1].offset.is_multiple_of(512));
        assert!(layouts[2].offset.is_multiple_of(512));
        assert!(layouts[3].offset.is_multiple_of(512));
        assert_ne!(total, u64::MAX);
        assert_eq!(rows.len(), 4);
        assert_eq!(sizes.len(), 4);
    }

    #[test]
    fn depth_stencil_copies_split_into_two_aligned_planes() {
        let desc = ResourceDesc {
            flags: RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            format: 20, // D32_FLOAT
            mip_levels: 1,
            ..texture()
        };
        let (layouts, rows, sizes, total) = footprints(&desc, 0, 2);
        // Depth plane: R32_TYPELESS, rows aligned to 512 bytes.
        assert_eq!(layouts[0].format, 39);
        assert_eq!(layouts[0].row_pitch, 1024);
        assert_eq!((rows[0], sizes[0]), (128, 1024));
        // Stencil plane: R8_TYPELESS, one byte per texel, rows aligned to 512.
        assert_eq!(layouts[1].format, 60);
        assert_eq!(layouts[1].row_pitch, 512);
        assert_eq!((rows[1], sizes[1]), (128, 256));
        assert_eq!(layouts[1].offset, 131_072);
        assert_ne!(total, u64::MAX);
        // The third plane does not exist.
        assert_eq!(copy_subresource(&desc, 2), None);
        // A non-depth texture with a second plane is unknown too.
        assert_eq!(copy_subresource(&texture(), 1), None);
    }

    #[test]
    fn unknown_formats_and_null_descriptions_give_the_all_ones_values() {
        let mut desc = texture();
        desc.format = 0;
        let (layouts, rows, sizes, total) = footprints(&desc, 0, 1);
        assert_eq!(layouts[0], NO_FOOTPRINT);
        assert_eq!((rows[0], sizes[0], total), (u32::MAX, u64::MAX, u64::MAX));

        let mut layouts = [NO_FOOTPRINT; 2];
        let mut total = 0_u64;
        copyable_footprints(
            std::ptr::null(),
            std::ptr::null(),
            0,
            2,
            0,
            layouts.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut total,
        );
        assert_eq!(layouts, [NO_FOOTPRINT; 2]);
        assert_eq!(total, u64::MAX);

        // A null total (and every null output) is tolerated.
        copyable_footprints(
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}
