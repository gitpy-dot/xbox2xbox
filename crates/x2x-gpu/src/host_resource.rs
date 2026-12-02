//! Owned host D3D12 heaps and ordinary buffer/texture resources.
//!
//! Construction always goes through an explicit [`crate::host::HostDevice`].
//! The pure validation helpers reject malformed dimensions, unsupported basic
//! layouts/flags, and checked-arithmetic failures before a COM call is made.

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_VALUE, D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    D3D12_DEFAULT_MSAA_RESOURCE_PLACEMENT_ALIGNMENT, D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT,
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_DISPLAY, D3D12_HEAP_FLAG_ALLOW_SHADER_ATOMICS,
    D3D12_HEAP_FLAG_ALLOW_WRITE_WATCH, D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT,
    D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, D3D12_HEAP_FLAG_DENY_BUFFERS,
    D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES,
    D3D12_HEAP_FLAG_HARDWARE_PROTECTED, D3D12_HEAP_FLAG_SHARED,
    D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER, D3D12_HEAP_FLAG_TOOLS_USE_MANUAL_WRITE_TRACKING,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE, D3D12_HEAP_TYPE_CUSTOM,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_READBACK,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_MEMORY_POOL_UNKNOWN, D3D12_RESOURCE_ALLOCATION_INFO,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
    D3D12_RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_RESOURCE_FLAG_VIDEO_DECODE_REFERENCE_ONLY,
    D3D12_RESOURCE_FLAG_VIDEO_ENCODE_REFERENCE_ONLY, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATES,
    D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE, D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Heap,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN;
use windows::core::Interface;

use std::sync::Arc;

use crate::host::{HostDevice, HostError, HostResult};
use crate::memory_telemetry::{MemoryCategory, MemoryTelemetry};

const KNOWN_HEAP_FLAGS: i32 = D3D12_HEAP_FLAG_SHARED.0
    | D3D12_HEAP_FLAG_DENY_BUFFERS.0
    | D3D12_HEAP_FLAG_ALLOW_DISPLAY.0
    | D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER.0
    | D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES.0
    | D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES.0
    | D3D12_HEAP_FLAG_HARDWARE_PROTECTED.0
    | D3D12_HEAP_FLAG_ALLOW_WRITE_WATCH.0
    | D3D12_HEAP_FLAG_ALLOW_SHADER_ATOMICS.0
    | D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT.0
    | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED.0
    | D3D12_HEAP_FLAG_TOOLS_USE_MANUAL_WRITE_TRACKING.0;

const BASIC_BUFFER_FLAGS: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0
    | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0
    | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0;
const BASIC_TEXTURE_FLAGS: i32 = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
    | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0
    | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0
    | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0
    | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS.0;
const KNOWN_RESOURCE_FLAGS: i32 = BASIC_TEXTURE_FLAGS
    | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER.0
    | D3D12_RESOURCE_FLAG_RAYTRACING_ACCELERATION_STRUCTURE.0
    | D3D12_RESOURCE_FLAG_VIDEO_DECODE_REFERENCE_ONLY.0
    | D3D12_RESOURCE_FLAG_VIDEO_ENCODE_REFERENCE_ONLY.0;
const DEFAULT_ALIGNMENT: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
const MSAA_ALIGNMENT: u64 = D3D12_DEFAULT_MSAA_RESOURCE_PLACEMENT_ALIGNMENT as u64;
const SMALL_TEXTURE_ALIGNMENT: u64 = 4 * 1024;

/// Whether a resource owns an implicit committed heap or occupies an explicit
/// heap at a checked offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceOrigin {
    Committed,
    Placed { heap_offset: u64 },
}

/// An owned explicit host heap suitable for placed resources.
pub struct HostHeap {
    device: ID3D12Device,
    heap: ID3D12Heap,
    desc: D3D12_HEAP_DESC,
    telemetry: Arc<MemoryTelemetry>,
}

impl HostHeap {
    pub(crate) fn new(device: &HostDevice, desc: D3D12_HEAP_DESC) -> HostResult<Self> {
        validate_heap_desc(desc)?;
        let mut heap = None;
        // SAFETY: the explicit device is live and `desc` stays valid for the
        // synchronous creation call; `heap` is our optional COM output.
        unsafe { device.raw().CreateHeap(&desc, &mut heap)? };
        let heap = heap.ok_or_else(windows::core::Error::empty)?;
        let telemetry = device.telemetry().clone();
        telemetry
            .ledger
            .charge(MemoryCategory::Heaps, desc.SizeInBytes);
        Ok(Self {
            device: device.raw().clone(),
            heap,
            desc,
            telemetry,
        })
    }

    /// Returns whether this heap was created by `device`.
    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    /// Returns the description accepted at creation time.
    #[must_use]
    pub const fn desc(&self) -> &D3D12_HEAP_DESC {
        &self.desc
    }

    /// Returns the underlying `ID3D12Heap`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12Heap {
        &self.heap
    }
}

impl Drop for HostHeap {
    fn drop(&mut self) {
        self.telemetry
            .ledger
            .release(MemoryCategory::Heaps, self.desc.SizeInBytes);
    }
}

/// An owned host buffer or texture resource.
pub struct HostResource {
    device: ID3D12Device,
    resource: ID3D12Resource,
    _heap: Option<ID3D12Heap>,
    desc: D3D12_RESOURCE_DESC,
    origin: ResourceOrigin,
    telemetry: Arc<MemoryTelemetry>,
    charged: (MemoryCategory, u64),
}

impl HostResource {
    pub(crate) fn committed(
        device: &HostDevice,
        desc: D3D12_RESOURCE_DESC,
        properties: D3D12_HEAP_PROPERTIES,
        heap_flags: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_FLAGS,
        initial_state: D3D12_RESOURCE_STATES,
        clear_value: Option<D3D12_CLEAR_VALUE>,
    ) -> HostResult<Self> {
        validate_resource_desc(desc)?;
        validate_heap_properties(properties)?;
        validate_heap_type_resource(properties.Type, desc)?;
        validate_heap_flags(heap_flags)?;
        validate_heap_resource_flags(
            D3D12_HEAP_DESC {
                Flags: heap_flags,
                ..Default::default()
            },
            desc,
        )?;
        validate_initial_state(properties.Type, initial_state)?;
        validate_clear_value(desc, clear_value)?;
        // SAFETY: the explicit device is live and the one-element descriptor
        // slice remains valid for the synchronous allocation query.
        let allocation = unsafe {
            device
                .raw()
                .GetResourceAllocationInfo(properties.VisibleNodeMask, &[desc])
        };
        let category = if matches!(
            properties.Type,
            D3D12_HEAP_TYPE_UPLOAD | D3D12_HEAP_TYPE_READBACK | D3D12_HEAP_TYPE_GPU_UPLOAD
        ) {
            MemoryCategory::Staging
        } else {
            MemoryCategory::Committed
        };
        let mut resource = None;
        // SAFETY: the explicit device is live, all input structs remain valid
        // for the synchronous call, and `resource` is our COM output pointer.
        unsafe {
            device.raw().CreateCommittedResource(
                &properties,
                heap_flags,
                &desc,
                initial_state,
                clear_value
                    .as_ref()
                    .map(|value| value as *const D3D12_CLEAR_VALUE),
                &mut resource,
            )?;
        }
        let resource = resource.ok_or_else(windows::core::Error::empty)?;
        let telemetry = device.telemetry().clone();
        telemetry.ledger.charge(category, allocation.SizeInBytes);
        Ok(Self {
            device: device.raw().clone(),
            resource,
            _heap: None,
            desc,
            origin: ResourceOrigin::Committed,
            telemetry,
            charged: (category, allocation.SizeInBytes),
        })
    }

    pub(crate) fn placed(
        device: &HostDevice,
        heap: &HostHeap,
        heap_offset: u64,
        desc: D3D12_RESOURCE_DESC,
        initial_state: D3D12_RESOURCE_STATES,
        clear_value: Option<D3D12_CLEAR_VALUE>,
    ) -> HostResult<Self> {
        if !heap.is_from_device(device.raw()) {
            return Err(HostError::InvalidState(
                "placed-resource heap belongs to another device",
            ));
        }
        validate_resource_desc(desc)?;
        validate_heap_type_resource(heap.desc.Properties.Type, desc)?;
        validate_clear_value(desc, clear_value)?;
        validate_initial_state(heap.desc.Properties.Type, initial_state)?;
        validate_heap_resource_flags(heap.desc, desc)?;
        // SAFETY: the explicit device is live and the one-element descriptor
        // slice remains valid for the synchronous allocation query.
        let allocation = unsafe {
            device
                .raw()
                .GetResourceAllocationInfo(heap.desc.Properties.VisibleNodeMask, &[desc])
        };
        validate_placement(heap.desc, heap_offset, allocation)?;
        let mut resource = None;
        // SAFETY: the device and owned heap are live, the offset passed checked
        // placement validation, and all inputs live through this synchronous call.
        unsafe {
            device.raw().CreatePlacedResource(
                &heap.heap,
                heap_offset,
                &desc,
                initial_state,
                clear_value
                    .as_ref()
                    .map(|value| value as *const D3D12_CLEAR_VALUE),
                &mut resource,
            )?;
        }
        let resource = resource.ok_or_else(windows::core::Error::empty)?;
        let telemetry = device.telemetry().clone();
        telemetry
            .ledger
            .charge(MemoryCategory::PlacedInHeaps, allocation.SizeInBytes);
        Ok(Self {
            device: device.raw().clone(),
            resource,
            _heap: Some(heap.heap.clone()),
            desc,
            origin: ResourceOrigin::Placed { heap_offset },
            telemetry,
            charged: (MemoryCategory::PlacedInHeaps, allocation.SizeInBytes),
        })
    }

    /// Returns the description accepted at creation time.
    #[must_use]
    pub const fn desc(&self) -> &D3D12_RESOURCE_DESC {
        &self.desc
    }

    /// Returns whether this resource is committed or placed.
    #[must_use]
    pub const fn origin(&self) -> ResourceOrigin {
        self.origin
    }

    /// Returns the underlying `ID3D12Resource`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// Returns the GPU virtual address. Textures return zero.
    #[must_use]
    pub fn gpu_virtual_address(&self) -> u64 {
        // SAFETY: this wrapper owns a live resource interface.
        unsafe { self.resource.GetGPUVirtualAddress() }
    }

    /// Returns the device that created this resource.
    pub(crate) fn device(&self) -> &ID3D12Device {
        &self.device
    }

    /// Returns whether this resource was created by `device`.
    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    /// Returns whether both resources were created by the same device.
    pub(crate) fn is_same_device(&self, other: &Self) -> bool {
        self.device.as_raw() == other.device.as_raw()
    }
}

impl Drop for HostResource {
    fn drop(&mut self) {
        self.telemetry
            .ledger
            .release(self.charged.0, self.charged.1);
    }
}

fn validate_heap_desc(desc: D3D12_HEAP_DESC) -> HostResult<()> {
    if desc.SizeInBytes == 0 {
        return Err(HostError::ValidationFailed("heap size is zero"));
    }
    validate_heap_alignment(desc.Alignment)?;
    validate_heap_properties(desc.Properties)?;
    validate_heap_flags(desc.Flags)
}

fn validate_heap_alignment(alignment: u64) -> HostResult<()> {
    if !matches!(alignment, 0 | DEFAULT_ALIGNMENT | MSAA_ALIGNMENT) {
        return Err(HostError::ValidationFailed(
            "heap alignment must be zero, 64 KiB, or 4 MiB",
        ));
    }
    Ok(())
}

fn validate_heap_flags(flags: D3D12_HEAP_FLAGS) -> HostResult<()> {
    if flags.0 & !KNOWN_HEAP_FLAGS != 0 {
        return Err(HostError::ValidationFailed("unknown heap flags"));
    }
    if flags.contains(D3D12_HEAP_FLAG_SHARED)
        || flags.contains(D3D12_HEAP_FLAG_SHARED_CROSS_ADAPTER)
        || flags.contains(D3D12_HEAP_FLAG_HARDWARE_PROTECTED)
    {
        return Err(HostError::Unsupported(
            "shared or protected heaps are outside the basic host backend",
        ));
    }
    let deny_buffers = flags.contains(D3D12_HEAP_FLAG_DENY_BUFFERS);
    let deny_rt_ds = flags.contains(D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES);
    let deny_non_rt_ds = flags.contains(D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES);
    if deny_buffers && deny_rt_ds && deny_non_rt_ds {
        return Err(HostError::ValidationFailed(
            "heap flags deny every resource category",
        ));
    }
    if deny_rt_ds && flags.contains(D3D12_HEAP_FLAG_ALLOW_DISPLAY) {
        return Err(HostError::ValidationFailed(
            "display heap cannot deny render-target and depth-stencil textures",
        ));
    }
    Ok(())
}

fn validate_heap_properties(properties: D3D12_HEAP_PROPERTIES) -> HostResult<()> {
    if !matches!(
        properties.Type,
        D3D12_HEAP_TYPE_DEFAULT
            | D3D12_HEAP_TYPE_UPLOAD
            | D3D12_HEAP_TYPE_READBACK
            | D3D12_HEAP_TYPE_CUSTOM
            | D3D12_HEAP_TYPE_GPU_UPLOAD
    ) {
        return Err(HostError::ValidationFailed("unknown heap type"));
    }
    if !(0..=3).contains(&properties.CPUPageProperty.0)
        || !(0..=2).contains(&properties.MemoryPoolPreference.0)
    {
        return Err(HostError::ValidationFailed(
            "unknown heap page or memory-pool property",
        ));
    }
    let custom = properties.Type == D3D12_HEAP_TYPE_CUSTOM;
    let unknown_page_and_pool = properties.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_UNKNOWN
        && properties.MemoryPoolPreference == D3D12_MEMORY_POOL_UNKNOWN;
    if (custom && unknown_page_and_pool) || (!custom && !unknown_page_and_pool) {
        return Err(HostError::ValidationFailed(
            "custom and non-custom heaps require different page and pool properties",
        ));
    }
    let creation = properties.CreationNodeMask;
    let visible = properties.VisibleNodeMask;
    if creation != 0 && !creation.is_power_of_two() {
        return Err(HostError::Unsupported(
            "basic host resources support one creation node",
        ));
    }
    if visible != 0 && visible.count_ones() != 1 {
        return Err(HostError::Unsupported(
            "basic host resources support one visible node",
        ));
    }
    let creation = if creation == 0 { 1 } else { creation };
    let visible = if visible == 0 { 1 } else { visible };
    if creation & visible == 0 {
        return Err(HostError::ValidationFailed(
            "creation node is outside the visible-node mask",
        ));
    }
    Ok(())
}

pub(crate) fn validate_resource_desc(desc: D3D12_RESOURCE_DESC) -> HostResult<()> {
    if desc.Flags.0 & !KNOWN_RESOURCE_FLAGS != 0 {
        return Err(HostError::ValidationFailed("unknown resource flags"));
    }
    if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        && desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
    {
        return Err(HostError::ValidationFailed(
            "resource cannot be both render target and depth stencil",
        ));
    }
    if desc.SampleDesc.Count == 0
        || !desc.SampleDesc.Count.is_power_of_two()
        || desc.SampleDesc.Count > 16
    {
        return Err(HostError::ValidationFailed("invalid MSAA sample count"));
    }
    if desc.SampleDesc.Count == 1 && desc.SampleDesc.Quality != 0 {
        return Err(HostError::ValidationFailed(
            "single-sample resources must have zero quality",
        ));
    }
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_BUFFER => {
            validate_buffer_desc(desc)?;
        }
        D3D12_RESOURCE_DIMENSION_TEXTURE1D
        | D3D12_RESOURCE_DIMENSION_TEXTURE2D
        | D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
            validate_texture_desc(desc)?;
        }
        _ => {
            return Err(HostError::ValidationFailed("unknown resource dimension"));
        }
    }
    Ok(())
}

fn validate_buffer_desc(desc: D3D12_RESOURCE_DESC) -> HostResult<()> {
    if desc.Width == 0 {
        return Err(HostError::ValidationFailed("buffer width is zero"));
    }
    if desc.Height != 1
        || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1
        || desc.Format != DXGI_FORMAT_UNKNOWN
        || desc.Layout != D3D12_TEXTURE_LAYOUT_ROW_MAJOR
    {
        return Err(HostError::ValidationFailed(
            "buffer dimensions, format, or layout are invalid",
        ));
    }
    if desc.SampleDesc.Count != 1 {
        return Err(HostError::ValidationFailed(
            "buffers must have a single sample",
        ));
    }
    if desc.Alignment != 0 && desc.Alignment != DEFAULT_ALIGNMENT {
        return Err(HostError::ValidationFailed(
            "buffer alignment must be zero or 64 KiB",
        ));
    }
    if desc.Flags.0 & !BASIC_BUFFER_FLAGS != 0 {
        return Err(HostError::Unsupported(
            "buffer flags are outside the basic host backend",
        ));
    }
    Ok(())
}

fn validate_texture_desc(desc: D3D12_RESOURCE_DESC) -> HostResult<()> {
    if desc.Width == 0 || desc.Height == 0 || desc.DepthOrArraySize == 0 {
        return Err(HostError::ValidationFailed("texture dimensions are zero"));
    }
    if desc.Format == DXGI_FORMAT_UNKNOWN {
        return Err(HostError::ValidationFailed("texture format is unknown"));
    }
    if !matches!(
        desc.Alignment,
        0 | SMALL_TEXTURE_ALIGNMENT | DEFAULT_ALIGNMENT | MSAA_ALIGNMENT
    ) {
        return Err(HostError::ValidationFailed(
            "texture alignment must be zero, 4 KiB, 64 KiB, or 4 MiB",
        ));
    }
    if desc.Flags.0 & !BASIC_TEXTURE_FLAGS != 0 {
        return Err(HostError::Unsupported(
            "texture flags are outside the basic host backend",
        ));
    }
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => {
            if desc.Height != 1 {
                return Err(HostError::ValidationFailed("invalid 1D texture dimensions"));
            }
        }
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => {}
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => {}
        _ => unreachable!("validated texture dimension"),
    }
    let maximum_mips = maximum_mip_levels(desc);
    if desc.MipLevels != 0 && u32::from(desc.MipLevels) > maximum_mips {
        return Err(HostError::ValidationFailed(
            "texture has more mip levels than its largest extent",
        ));
    }
    checked_dimension_product(desc)?;
    checked_subresource_count(desc)?;
    validate_texture_layout(desc)?;
    if desc.SampleDesc.Count > 1
        && (desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || !(desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
                || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL))
            || desc.MipLevels != 1
            || desc.Layout == D3D12_TEXTURE_LAYOUT_ROW_MAJOR
            || desc.Layout == D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE
            || desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            || desc
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS))
    {
        return Err(HostError::ValidationFailed(
            "multisampled textures must be single-mip 2D render targets or depth-stencil textures",
        ));
    }
    Ok(())
}

fn validate_texture_layout(desc: D3D12_RESOURCE_DESC) -> HostResult<()> {
    match desc.Layout {
        D3D12_TEXTURE_LAYOUT_UNKNOWN => {}
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR => {
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || desc.DepthOrArraySize != 1
                || desc.MipLevels != 1
                || desc.SampleDesc.Count != 1
                || desc.Alignment != DEFAULT_ALIGNMENT
                || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
            {
                return Err(HostError::ValidationFailed(
                    "row-major textures must be single-mip single-slice 2D resources",
                ));
            }
        }
        D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE => {
            if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D
                || desc.Alignment != DEFAULT_ALIGNMENT
            {
                return Err(HostError::ValidationFailed(
                    "undefined-swizzle textures require 64 KiB alignment and 2D or 3D dimensions",
                ));
            }
        }
        D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE => {
            if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D
                || desc.Alignment != DEFAULT_ALIGNMENT
                || desc.SampleDesc.Count != 1
                || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
            {
                return Err(HostError::ValidationFailed(
                    "standard-swizzle textures require 64 KiB alignment and exclude 1D, MSAA, and depth-stencil",
                ));
            }
        }
        _ => {
            return Err(HostError::ValidationFailed("unknown texture layout"));
        }
    }
    Ok(())
}

fn maximum_mip_levels(desc: D3D12_RESOURCE_DESC) -> u32 {
    let extent = match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_BUFFER => 1,
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => desc.Width,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => desc.Width.max(u64::from(desc.Height)),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => desc
            .Width
            .max(u64::from(desc.Height))
            .max(u64::from(desc.DepthOrArraySize)),
        _ => 0,
    };
    if extent == 0 { 0 } else { extent.ilog2() + 1 }
}

pub(crate) fn checked_dimension_product(desc: D3D12_RESOURCE_DESC) -> HostResult<u64> {
    let height = if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        1
    } else {
        u64::from(desc.Height)
    };
    let depth = if matches!(
        desc.Dimension,
        D3D12_RESOURCE_DIMENSION_BUFFER | D3D12_RESOURCE_DIMENSION_TEXTURE1D
    ) {
        1
    } else {
        u64::from(desc.DepthOrArraySize)
    };
    desc.Width
        .checked_mul(height)
        .and_then(|value| value.checked_mul(depth))
        .ok_or(HostError::ValidationFailed(
            "resource dimension product overflows u64",
        ))
}

pub(crate) fn checked_subresource_count(desc: D3D12_RESOURCE_DESC) -> HostResult<u32> {
    let mips = if desc.MipLevels == 0 {
        maximum_mip_levels(desc)
    } else {
        u32::from(desc.MipLevels)
    };
    u32::from(desc.DepthOrArraySize)
        .checked_mul(mips)
        .ok_or(HostError::ValidationFailed(
            "resource subresource count overflows u32",
        ))
}

fn validate_clear_value(
    desc: D3D12_RESOURCE_DESC,
    clear_value: Option<D3D12_CLEAR_VALUE>,
) -> HostResult<()> {
    if let Some(clear) = clear_value {
        if clear.Format != desc.Format {
            return Err(HostError::ValidationFailed(
                "optimized clear-value format differs from resource format",
            ));
        }
        let render_target = desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let depth_stencil = desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        if !render_target && !depth_stencil {
            return Err(HostError::ValidationFailed(
                "optimized clear value requires a render-target or depth-stencil flag",
            ));
        }
    }
    Ok(())
}

fn validate_heap_type_resource(
    heap_type: D3D12_HEAP_TYPE,
    resource: D3D12_RESOURCE_DESC,
) -> HostResult<()> {
    if matches!(heap_type, D3D12_HEAP_TYPE_UPLOAD | D3D12_HEAP_TYPE_READBACK)
        && resource.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
    {
        return Err(HostError::ValidationFailed(
            "upload and readback heaps support only buffers",
        ));
    }
    Ok(())
}

fn validate_initial_state(
    heap_type: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> HostResult<()> {
    match heap_type {
        D3D12_HEAP_TYPE_UPLOAD if state != D3D12_RESOURCE_STATE_GENERIC_READ => {
            return Err(HostError::ValidationFailed(
                "upload-heap resources must start in GENERIC_READ state",
            ));
        }
        D3D12_HEAP_TYPE_READBACK if state != D3D12_RESOURCE_STATE_COPY_DEST => {
            return Err(HostError::ValidationFailed(
                "readback-heap resources must start in COPY_DEST state",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn validate_heap_resource_flags(
    heap: D3D12_HEAP_DESC,
    resource: D3D12_RESOURCE_DESC,
) -> HostResult<()> {
    if heap.Flags.contains(D3D12_HEAP_FLAG_ALLOW_DISPLAY)
        && (resource.MipLevels != 1 || resource.SampleDesc.Count != 1)
    {
        return Err(HostError::ValidationFailed(
            "display heaps require single-mip single-sample resources",
        ));
    }
    let buffer = resource.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER;
    let render_target_or_depth = resource
        .Flags
        .contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        || resource
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    if buffer && heap.Flags.contains(D3D12_HEAP_FLAG_DENY_BUFFERS) {
        return Err(HostError::ValidationFailed("heap denies buffers"));
    }
    if render_target_or_depth && heap.Flags.contains(D3D12_HEAP_FLAG_DENY_RT_DS_TEXTURES) {
        return Err(HostError::ValidationFailed(
            "heap denies render-target and depth-stencil textures",
        ));
    }
    if !buffer
        && !render_target_or_depth
        && heap.Flags.contains(D3D12_HEAP_FLAG_DENY_NON_RT_DS_TEXTURES)
    {
        return Err(HostError::ValidationFailed("heap denies ordinary textures"));
    }
    Ok(())
}

pub(crate) fn validate_placement(
    heap: D3D12_HEAP_DESC,
    heap_offset: u64,
    allocation: D3D12_RESOURCE_ALLOCATION_INFO,
) -> HostResult<()> {
    if allocation.SizeInBytes == 0 {
        return Err(HostError::ValidationFailed(
            "resource allocation size is zero",
        ));
    }
    let heap_alignment = if heap.Alignment == 0 {
        DEFAULT_ALIGNMENT
    } else {
        heap.Alignment
    };
    if !matches!(heap_alignment, DEFAULT_ALIGNMENT | MSAA_ALIGNMENT) {
        return Err(HostError::ValidationFailed("invalid heap alignment"));
    }
    let alignment = if allocation.Alignment == 0 {
        DEFAULT_ALIGNMENT
    } else {
        allocation.Alignment
    };
    if alignment < DEFAULT_ALIGNMENT
        || !alignment.is_power_of_two()
        || alignment > heap_alignment
        || !heap_offset.is_multiple_of(alignment)
    {
        return Err(HostError::ValidationFailed(
            "placed-resource offset or heap alignment does not satisfy allocation alignment",
        ));
    }
    heap_offset
        .checked_add(allocation.SizeInBytes)
        .filter(|end| *end <= heap.SizeInBytes)
        .map(|_| ())
        .ok_or(HostError::ValidationFailed(
            "placed resource overflows or exceeds its heap",
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};

    fn buffer(width: u64) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn texture() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 128,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    fn heap_desc() -> D3D12_HEAP_DESC {
        D3D12_HEAP_DESC {
            SizeInBytes: 1024 * 1024,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn buffers_validate_shape_layout_and_flags() {
        assert!(validate_resource_desc(buffer(256)).is_ok());
        assert!(matches!(
            validate_resource_desc(buffer(0)),
            Err(HostError::ValidationFailed("buffer width is zero"))
        ));

        let mut desc = buffer(256);
        desc.Height = 2;
        assert!(validate_resource_desc(desc).is_err());
        desc = buffer(256);
        desc.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
        assert!(validate_resource_desc(desc).is_err());
        desc = buffer(256);
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(matches!(
            validate_resource_desc(desc),
            Err(HostError::Unsupported(_))
        ));
        desc = buffer(256);
        desc.SampleDesc.Count = 4;
        assert!(validate_resource_desc(desc).is_err());
        desc = buffer(256);
        desc.Alignment = 4 * 1024;
        assert!(validate_resource_desc(desc).is_err());
        desc.Alignment = DEFAULT_ALIGNMENT;
        assert!(validate_resource_desc(desc).is_ok());
    }

    #[test]
    fn textures_validate_dimensions_mips_msaa_and_products() {
        assert!(validate_resource_desc(texture()).is_ok());
        assert_eq!(checked_dimension_product(texture()).unwrap(), 256 * 128);
        assert_eq!(checked_subresource_count(texture()).unwrap(), 1);

        let mut desc = texture();
        desc.DepthOrArraySize = 0;
        assert!(validate_resource_desc(desc).is_err());
        desc = texture();
        desc.MipLevels = 10;
        assert!(validate_resource_desc(desc).is_err());
        desc = texture();
        desc.MipLevels = 0;
        assert!(validate_resource_desc(desc).is_ok());
        assert_eq!(checked_subresource_count(desc).unwrap(), 9);
        desc = texture();
        desc.SampleDesc.Count = 4;
        assert!(validate_resource_desc(desc).is_err());
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(validate_resource_desc(desc).is_ok());
        desc.MipLevels = 2;
        assert!(validate_resource_desc(desc).is_err());
        desc = texture();
        desc.SampleDesc.Count = 4;
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        assert!(validate_resource_desc(desc).is_ok());

        desc = texture();
        desc.Width = u64::MAX;
        desc.Height = 2;
        assert!(matches!(
            checked_dimension_product(desc),
            Err(HostError::ValidationFailed(
                "resource dimension product overflows u64"
            ))
        ));
    }

    #[test]
    fn texture_layouts_enforce_their_static_restrictions() {
        let mut desc = texture();
        desc.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
        desc.Alignment = DEFAULT_ALIGNMENT;
        assert!(validate_resource_desc(desc).is_ok());
        desc.Alignment = 0;
        assert!(validate_resource_desc(desc).is_err());

        desc = texture();
        desc.Layout = D3D12_TEXTURE_LAYOUT_64KB_STANDARD_SWIZZLE;
        desc.Alignment = DEFAULT_ALIGNMENT;
        assert!(validate_resource_desc(desc).is_ok());
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        assert!(validate_resource_desc(desc).is_err());

        desc = texture();
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Alignment = DEFAULT_ALIGNMENT;
        assert!(validate_resource_desc(desc).is_ok());
        desc.MipLevels = 0;
        assert!(validate_resource_desc(desc).is_err());

        desc = texture();
        desc.Layout = D3D12_TEXTURE_LAYOUT(99);
        assert!(validate_resource_desc(desc).is_err());
    }

    #[test]
    fn heap_and_placed_resource_arithmetic_is_checked() {
        assert!(validate_heap_desc(heap_desc()).is_ok());
        let mut heap = heap_desc();
        heap.SizeInBytes = 0;
        assert!(validate_heap_desc(heap).is_err());
        heap = heap_desc();
        heap.Alignment = 3;
        assert!(validate_heap_desc(heap).is_err());
        heap = heap_desc();
        heap.Alignment = MSAA_ALIGNMENT;
        assert!(validate_heap_desc(heap).is_ok());

        let allocation = D3D12_RESOURCE_ALLOCATION_INFO {
            SizeInBytes: 256,
            Alignment: DEFAULT_ALIGNMENT,
        };
        assert!(validate_placement(heap_desc(), 0, allocation).is_ok());
        assert!(validate_placement(heap_desc(), 1, allocation).is_err());
        assert!(
            validate_placement(
                D3D12_HEAP_DESC {
                    SizeInBytes: 255,
                    ..heap_desc()
                },
                0,
                allocation,
            )
            .is_err()
        );
        assert!(
            validate_placement(
                D3D12_HEAP_DESC {
                    SizeInBytes: u64::MAX,
                    ..heap_desc()
                },
                u64::MAX - 1,
                allocation,
            )
            .is_err()
        );
        assert!(
            validate_placement(
                heap_desc(),
                0,
                D3D12_RESOURCE_ALLOCATION_INFO {
                    SizeInBytes: 0,
                    Alignment: DEFAULT_ALIGNMENT,
                },
            )
            .is_err()
        );
        assert!(
            validate_placement(
                heap_desc(),
                0,
                D3D12_RESOURCE_ALLOCATION_INFO {
                    SizeInBytes: 256,
                    Alignment: 3,
                },
            )
            .is_err()
        );
        assert!(
            validate_placement(
                heap_desc(),
                0,
                D3D12_RESOURCE_ALLOCATION_INFO {
                    SizeInBytes: 256,
                    Alignment: MSAA_ALIGNMENT,
                },
            )
            .is_err()
        );
        assert!(
            validate_placement(
                D3D12_HEAP_DESC {
                    Alignment: MSAA_ALIGNMENT,
                    ..heap_desc()
                },
                0,
                D3D12_RESOURCE_ALLOCATION_INFO {
                    SizeInBytes: 256,
                    Alignment: MSAA_ALIGNMENT,
                },
            )
            .is_ok()
        );

        let heap = D3D12_HEAP_DESC {
            Flags: D3D12_HEAP_FLAG_DENY_BUFFERS,
            ..heap_desc()
        };
        assert!(validate_heap_resource_flags(heap, buffer(16)).is_err());
    }

    #[test]
    fn heap_properties_and_initial_states_follow_d3d12_contracts() {
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
            ..Default::default()
        };
        assert!(validate_heap_properties(properties).is_ok());
        assert!(validate_heap_type_resource(properties.Type, buffer(256)).is_ok());
        assert!(validate_heap_type_resource(properties.Type, texture()).is_ok());
        assert!(validate_heap_type_resource(D3D12_HEAP_TYPE_UPLOAD, buffer(256)).is_ok());
        assert!(validate_heap_type_resource(D3D12_HEAP_TYPE_UPLOAD, texture()).is_err());
        assert!(validate_heap_type_resource(D3D12_HEAP_TYPE_READBACK, buffer(256)).is_ok());
        assert!(validate_heap_type_resource(D3D12_HEAP_TYPE_READBACK, texture()).is_err());
        let mut invalid = properties;
        invalid.CreationNodeMask = 3;
        assert!(validate_heap_properties(invalid).is_err());
        invalid = properties;
        invalid.VisibleNodeMask = 2;
        assert!(validate_heap_properties(invalid).is_err());
        invalid = properties;
        invalid.Type = D3D12_HEAP_TYPE_CUSTOM;
        assert!(validate_heap_properties(invalid).is_err());
        invalid = properties;
        invalid.Type = D3D12_HEAP_TYPE_UPLOAD;
        invalid.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
        invalid.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
        assert!(validate_heap_properties(invalid).is_ok());

        assert!(
            validate_initial_state(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,)
                .is_ok()
        );
        assert!(
            validate_initial_state(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_COPY_DEST).is_err()
        );
        assert!(
            validate_initial_state(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)
                .is_ok()
        );
        assert!(
            validate_initial_state(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_GENERIC_READ)
                .is_err()
        );
    }

    #[test]
    fn clear_values_match_format_and_binding_flags() {
        let clear = D3D12_CLEAR_VALUE {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ..Default::default()
        };
        let mut desc = texture();
        assert!(validate_clear_value(desc, Some(clear)).is_err());
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(validate_clear_value(desc, Some(clear)).is_ok());
        assert!(validate_clear_value(buffer(16), Some(clear)).is_err());
    }

    #[test]
    fn unsupported_heap_flags_are_typed() {
        let mut desc = heap_desc();
        desc.Flags = D3D12_HEAP_FLAGS(KNOWN_HEAP_FLAGS | 2);
        assert!(matches!(
            validate_heap_desc(desc),
            Err(HostError::ValidationFailed("unknown heap flags"))
        ));
        desc.Flags = D3D12_HEAP_FLAG_SHARED;
        assert!(matches!(
            validate_heap_desc(desc),
            Err(HostError::Unsupported(_))
        ));
        desc.Flags = D3D12_HEAP_FLAGS(0);
        assert!(validate_heap_desc(desc).is_ok());
    }
}
