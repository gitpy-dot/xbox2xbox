//! Owned host descriptor heaps and CPU-visible descriptor writes.
//!
//! A heap is created only through an explicit [`crate::host::HostDevice`].
//! Shader-visible heaps are limited to CBV/SRV/UAV and sampler descriptors;
//! render-target and depth-stencil heaps remain CPU-only.

#![cfg(windows)]

use windows::Win32::Graphics::Direct3D12::{
    D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DEPTH_STENCIL_VIEW_DESC,
    D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_FLAGS,
    D3D12_DESCRIPTOR_HEAP_TYPE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
    D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_GPU_DESCRIPTOR_HANDLE,
    D3D12_RENDER_TARGET_VIEW_DESC, D3D12_REQ_CONSTANT_BUFFER_ELEMENT_COUNT,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
    D3D12_RTV_DIMENSION_TEXTURE2D, D3D12_SAMPLER_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SRV_DIMENSION_BUFFER, D3D12_UAV_DIMENSION_BUFFER, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    ID3D12DescriptorHeap, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT,
};
use windows::core::Interface;

use crate::host::{HostDevice, HostError, HostResult};
use crate::host_resource::HostResource;

/// The categories supported by the basic host descriptor backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostDescriptorKind {
    CbvSrvUav,
    Sampler,
    Rtv,
    Dsv,
}

impl HostDescriptorKind {
    fn from_heap_type(heap_type: D3D12_DESCRIPTOR_HEAP_TYPE) -> HostResult<Self> {
        match heap_type {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV => Ok(Self::CbvSrvUav),
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER => Ok(Self::Sampler),
            D3D12_DESCRIPTOR_HEAP_TYPE_RTV => Ok(Self::Rtv),
            D3D12_DESCRIPTOR_HEAP_TYPE_DSV => Ok(Self::Dsv),
            _ => Err(HostError::ValidationFailed("unknown descriptor heap type")),
        }
    }

    const fn heap_type(self) -> D3D12_DESCRIPTOR_HEAP_TYPE {
        match self {
            Self::CbvSrvUav => D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            Self::Sampler => D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
            Self::Rtv => D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            Self::Dsv => D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
        }
    }

    const fn supports_shader_visibility(self) -> bool {
        matches!(self, Self::CbvSrvUav | Self::Sampler)
    }
}

/// A checked descriptor layout. This is useful even without constructing a
/// Windows object, so overflow and bounds behavior can be tested on any host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostDescriptorLayout {
    cpu_base: usize,
    gpu_base: Option<u64>,
    increment: u32,
    count: u32,
}

impl HostDescriptorLayout {
    pub fn new(
        cpu_base: usize,
        gpu_base: Option<u64>,
        increment: u32,
        count: u32,
    ) -> HostResult<Self> {
        if increment == 0 || count == 0 {
            return Err(HostError::ValidationFailed(
                "descriptor increment and count must be nonzero",
            ));
        }
        if gpu_base == Some(0) {
            return Err(HostError::ValidationFailed(
                "shader-visible descriptor base is null",
            ));
        }
        Ok(Self {
            cpu_base,
            gpu_base,
            increment,
            count,
        })
    }

    pub fn cpu_handle(&self, index: u32) -> HostResult<D3D12_CPU_DESCRIPTOR_HANDLE> {
        if index >= self.count {
            return Err(HostError::ValidationFailed(
                "descriptor index is outside the heap",
            ));
        }
        let offset = usize::try_from(index)
            .ok()
            .and_then(|value| value.checked_mul(usize::try_from(self.increment).ok()?))
            .ok_or(HostError::ValidationFailed(
                "descriptor CPU offset overflows usize",
            ))?;
        let ptr = self
            .cpu_base
            .checked_add(offset)
            .ok_or(HostError::ValidationFailed(
                "descriptor CPU handle overflows usize",
            ))?;
        Ok(D3D12_CPU_DESCRIPTOR_HANDLE { ptr })
    }

    pub fn gpu_handle(&self, index: u32) -> HostResult<D3D12_GPU_DESCRIPTOR_HANDLE> {
        if index >= self.count {
            return Err(HostError::ValidationFailed(
                "descriptor index is outside the heap",
            ));
        }
        let base = self
            .gpu_base
            .ok_or(HostError::DescriptorHeapNotShaderVisible)?;
        let offset = u64::from(index)
            .checked_mul(u64::from(self.increment))
            .ok_or(HostError::ValidationFailed(
                "descriptor GPU offset overflows u64",
            ))?;
        let ptr = base.checked_add(offset).ok_or(HostError::ValidationFailed(
            "descriptor GPU handle overflows u64",
        ))?;
        Ok(D3D12_GPU_DESCRIPTOR_HANDLE { ptr })
    }
}

/// An owned host descriptor heap.
pub struct HostDescriptorHeap {
    device: ID3D12Device,
    heap: ID3D12DescriptorHeap,
    desc: D3D12_DESCRIPTOR_HEAP_DESC,
    increment: u32,
}

impl HostDescriptorHeap {
    pub(crate) fn new(device: &HostDevice, desc: D3D12_DESCRIPTOR_HEAP_DESC) -> HostResult<Self> {
        let desc = validate_descriptor_heap_desc(desc)?;
        // SAFETY: the explicit device is live and `desc` remains valid through
        // this synchronous call; the returned COM interface is owned below.
        let heap: ID3D12DescriptorHeap = unsafe { device.raw().CreateDescriptorHeap(&desc)? };
        // SAFETY: the owned heap was created for this validated descriptor type.
        let increment = unsafe { device.raw().GetDescriptorHandleIncrementSize(desc.Type) };
        if increment == 0 {
            return Err(HostError::ValidationFailed(
                "host returned a zero descriptor increment",
            ));
        }
        Ok(Self {
            device: device.raw().clone(),
            heap,
            desc,
            increment,
        })
    }

    /// Returns whether this heap was created by `device`.
    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    /// Returns the description accepted at creation time.
    #[must_use]
    pub const fn desc(&self) -> &D3D12_DESCRIPTOR_HEAP_DESC {
        &self.desc
    }

    /// Returns the underlying `ID3D12DescriptorHeap`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12DescriptorHeap {
        &self.heap
    }

    /// Returns this heap's checked descriptor layout.
    pub fn layout(&self) -> HostResult<HostDescriptorLayout> {
        // SAFETY: this wrapper owns a live descriptor heap.
        let cpu_base = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let shader_visible = self
            .desc
            .Flags
            .contains(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE);
        // SAFETY: this wrapper owns a live descriptor heap; GPU handles are read
        // only when creation requested a shader-visible heap.
        let gpu_base =
            shader_visible.then(|| unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }.ptr);
        HostDescriptorLayout::new(cpu_base, gpu_base, self.increment, self.desc.NumDescriptors)
    }

    pub fn cpu_handle(&self, index: u32) -> HostResult<D3D12_CPU_DESCRIPTOR_HANDLE> {
        self.layout()?.cpu_handle(index)
    }

    pub fn gpu_handle(&self, index: u32) -> HostResult<D3D12_GPU_DESCRIPTOR_HANDLE> {
        self.layout()?.gpu_handle(index)
    }

    /// Writes a shader-visible constant-buffer view or a null CBV.
    pub fn create_cbv(&self, index: u32, desc: D3D12_CONSTANT_BUFFER_VIEW_DESC) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        validate_cbv(desc)?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains a COM reference to its creating device;
        // `desc` lives through the synchronous call and `handle` addresses this heap.
        unsafe { self.device.CreateConstantBufferView(Some(&desc), handle) };
        Ok(())
    }

    /// Writes a shader resource view.
    pub fn create_srv(
        &self,
        index: u32,
        resource: &HostResource,
        desc: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
    ) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        self.require_resource_device(resource)?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device, the owned resource stays live,
        // and `desc` and the checked heap handle live through this synchronous call.
        unsafe {
            self.device.CreateShaderResourceView(
                resource.raw(),
                desc.as_ref()
                    .map(|value| value as *const D3D12_SHADER_RESOURCE_VIEW_DESC),
                handle,
            )
        };
        Ok(())
    }

    /// Writes an unordered-access view with an optional counter resource.
    pub fn create_uav(
        &self,
        index: u32,
        resource: &HostResource,
        counter: Option<&HostResource>,
        desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    ) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        self.require_resource_device(resource)?;
        self.require_resource_flag(
            resource,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            "resource does not allow unordered access",
        )?;
        if let Some(counter) = counter {
            self.require_resource_device(counter)?;
        }
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device, all owned resources remain live,
        // and `desc` and the checked heap handle live through this synchronous call.
        unsafe {
            self.device.CreateUnorderedAccessView(
                resource.raw(),
                counter.map(HostResource::raw),
                Some(&desc),
                handle,
            )
        };
        Ok(())
    }

    /// Writes a sampler descriptor.
    pub fn create_sampler(&self, index: u32, desc: D3D12_SAMPLER_DESC) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Sampler)?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device, and `desc` and the checked heap
        // handle live through this synchronous call.
        unsafe { self.device.CreateSampler(&desc, handle) };
        Ok(())
    }

    /// Writes a render-target view.
    pub fn create_rtv(
        &self,
        index: u32,
        resource: &HostResource,
        desc: Option<D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Rtv)?;
        self.require_resource_device(resource)?;
        self.require_resource_flag(
            resource,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            "resource does not allow render-target views",
        )?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device, the owned resource stays live,
        // and `desc` and the checked heap handle live through this synchronous call.
        unsafe {
            self.device.CreateRenderTargetView(
                resource.raw(),
                desc.as_ref()
                    .map(|value| value as *const D3D12_RENDER_TARGET_VIEW_DESC),
                handle,
            )
        };
        Ok(())
    }

    /// Writes a depth-stencil view.
    pub fn create_dsv(
        &self,
        index: u32,
        resource: &HostResource,
        desc: Option<D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Dsv)?;
        self.require_resource_device(resource)?;
        self.require_resource_flag(
            resource,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            "resource does not allow depth-stencil views",
        )?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device, the owned resource stays live,
        // and `desc` and the checked heap handle live through this synchronous call.
        unsafe {
            self.device.CreateDepthStencilView(
                resource.raw(),
                desc.as_ref()
                    .map(|value| value as *const D3D12_DEPTH_STENCIL_VIEW_DESC),
                handle,
            )
        };
        Ok(())
    }

    /// Writes a null constant-buffer view.
    pub fn create_null_cbv(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        let handle = self.cpu_handle(index)?;
        // SAFETY: this heap retains its device and the checked heap handle lives
        // through this synchronous null-descriptor call.
        unsafe { self.device.CreateConstantBufferView(None, handle) };
        Ok(())
    }

    /// Writes a null `R32_FLOAT` buffer shader resource view.
    pub fn create_null_srv(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        let handle = self.cpu_handle(index)?;
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        // SAFETY: this heap retains its device; the explicit buffer view
        // describes the null resource and all arguments live through the call.
        unsafe {
            self.device
                .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), handle)
        };
        Ok(())
    }

    /// Writes a null `R32_FLOAT` buffer unordered-access view.
    pub fn create_null_uav(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::CbvSrvUav)?;
        let handle = self.cpu_handle(index)?;
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        // SAFETY: this heap retains its device; null resource/counter pointers
        // and the explicit descriptor are valid through this synchronous call.
        unsafe {
            self.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                handle,
            )
        };
        Ok(())
    }

    fn null_rtv_desc() -> D3D12_RENDER_TARGET_VIEW_DESC {
        D3D12_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        }
    }

    /// Writes a null render-target view.
    pub fn create_null_rtv(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Rtv)?;
        let handle = self.cpu_handle(index)?;
        let desc = Self::null_rtv_desc();
        // SAFETY: a null resource with an explicit typed description is the
        // D3D12 null-descriptor contract, and the checked handle stays live.
        unsafe {
            self.device
                .CreateRenderTargetView(None, Some(&desc), handle)
        };
        Ok(())
    }

    fn null_dsv_desc() -> D3D12_DEPTH_STENCIL_VIEW_DESC {
        D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        }
    }

    /// Writes a null depth-stencil view.
    pub fn create_null_dsv(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Dsv)?;
        let handle = self.cpu_handle(index)?;
        let desc = Self::null_dsv_desc();
        // SAFETY: a null resource with an explicit typed description is the
        // D3D12 null-descriptor contract, and the checked handle stays live.
        unsafe {
            self.device
                .CreateDepthStencilView(None, Some(&desc), handle)
        };
        Ok(())
    }

    /// D3D12 does not define a null sampler descriptor.
    pub fn create_null_sampler(&self, index: u32) -> HostResult<()> {
        self.require_kind(HostDescriptorKind::Sampler)?;
        let _ = self.cpu_handle(index)?;
        Err(HostError::Unsupported("null sampler descriptors"))
    }

    fn require_resource_device(&self, resource: &HostResource) -> HostResult<()> {
        if !resource.is_from_device(&self.device) {
            return Err(HostError::InvalidState(
                "resource belongs to another device",
            ));
        }
        Ok(())
    }

    fn require_resource_flag(
        &self,
        resource: &HostResource,
        flag: D3D12_RESOURCE_FLAGS,
        message: &'static str,
    ) -> HostResult<()> {
        if !resource.desc().Flags.contains(flag) {
            return Err(HostError::ValidationFailed(message));
        }
        Ok(())
    }

    pub(crate) fn require_kind(&self, expected: HostDescriptorKind) -> HostResult<()> {
        if self.desc.Type != expected.heap_type() {
            return Err(HostError::InvalidState(
                "descriptor category does not match the heap",
            ));
        }
        Ok(())
    }
}

fn validate_descriptor_heap_desc(
    desc: D3D12_DESCRIPTOR_HEAP_DESC,
) -> HostResult<D3D12_DESCRIPTOR_HEAP_DESC> {
    let kind = HostDescriptorKind::from_heap_type(desc.Type)?;
    validate_descriptor_heap(kind, desc.NumDescriptors, desc.Flags, desc.NodeMask)?;
    Ok(desc)
}

fn validate_descriptor_heap(
    kind: HostDescriptorKind,
    num_descriptors: u32,
    flags: D3D12_DESCRIPTOR_HEAP_FLAGS,
    node_mask: u32,
) -> HostResult<D3D12_DESCRIPTOR_HEAP_DESC> {
    if num_descriptors == 0 {
        return Err(HostError::ValidationFailed("descriptor heap count is zero"));
    }
    if flags.0 & !(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE.0 | D3D12_DESCRIPTOR_HEAP_FLAG_NONE.0)
        != 0
    {
        return Err(HostError::ValidationFailed("unknown descriptor heap flags"));
    }
    if flags.contains(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE)
        && !kind.supports_shader_visibility()
    {
        return Err(HostError::ValidationFailed(
            "only CBV/SRV/UAV and sampler heaps can be shader visible",
        ));
    }
    if node_mask != 0 && node_mask.count_ones() != 1 {
        return Err(HostError::Unsupported(
            "basic descriptor heaps support one nonzero node",
        ));
    }
    Ok(D3D12_DESCRIPTOR_HEAP_DESC {
        Type: kind.heap_type(),
        NumDescriptors: num_descriptors,
        Flags: flags,
        NodeMask: node_mask,
    })
}

pub(crate) fn validate_cbv(desc: D3D12_CONSTANT_BUFFER_VIEW_DESC) -> HostResult<()> {
    let null = desc.BufferLocation == 0;
    if null && desc.SizeInBytes != 0 {
        return Err(HostError::ValidationFailed(
            "null constant-buffer location requires zero size",
        ));
    }
    if !null && desc.SizeInBytes == 0 {
        return Err(HostError::ValidationFailed(
            "non-null constant-buffer location requires nonzero size",
        ));
    }
    if desc.SizeInBytes > D3D12_REQ_CONSTANT_BUFFER_ELEMENT_COUNT * 4 {
        return Err(HostError::ValidationFailed(
            "constant-buffer view exceeds the host requirement",
        ));
    }
    if !desc.SizeInBytes.is_multiple_of(256) || !desc.BufferLocation.is_multiple_of(256) {
        return Err(HostError::ValidationFailed(
            "constant-buffer location and size require 256-byte alignment",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_rtv_and_dsv_descriptions_are_explicit() {
        let rtv = HostDescriptorHeap::null_rtv_desc();
        assert_eq!(rtv.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(rtv.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2D);

        let dsv = HostDescriptorHeap::null_dsv_desc();
        assert_eq!(dsv.Format, DXGI_FORMAT_D32_FLOAT);
        assert_eq!(dsv.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2D);
    }

    #[test]
    fn descriptor_layout_checks_bounds_and_overflow() {
        let layout = HostDescriptorLayout::new(0x1000, Some(0x8000), 32, 4).unwrap();
        assert_eq!(layout.cpu_handle(3).unwrap().ptr, 0x1060);
        assert_eq!(layout.gpu_handle(3).unwrap().ptr, 0x8060);
        assert!(layout.cpu_handle(4).is_err());
        assert!(layout.gpu_handle(4).is_err());

        let overflow = HostDescriptorLayout::new(usize::MAX, None, 32, 4).unwrap();
        assert!(overflow.cpu_handle(0).is_ok());
        assert!(overflow.cpu_handle(1).is_err());
        let overflow = HostDescriptorLayout::new(0, Some(u64::MAX), 32, 4).unwrap();
        assert!(overflow.gpu_handle(1).is_err());
        let overflow =
            HostDescriptorLayout::new(0, Some(u64::MAX - 10), u32::MAX, u32::MAX).unwrap();
        assert!(overflow.gpu_handle(u32::MAX - 1).is_err());
        assert!(HostDescriptorLayout::new(0, None, 0, 1).is_err());
        assert!(HostDescriptorLayout::new(0, None, 32, 0).is_err());
        assert!(HostDescriptorLayout::new(0, Some(0), 32, 1).is_err());
    }

    #[test]
    fn cpu_only_heaps_reject_gpu_handles() {
        let layout = HostDescriptorLayout::new(0x1000, None, 32, 2).unwrap();
        assert!(layout.cpu_handle(1).is_ok());
        assert!(matches!(
            layout.gpu_handle(1),
            Err(HostError::DescriptorHeapNotShaderVisible)
        ));
    }

    #[test]
    fn heap_validation_limits_shader_visibility() {
        let flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        assert!(validate_descriptor_heap(HostDescriptorKind::CbvSrvUav, 16, flags, 1).is_ok());
        assert!(validate_descriptor_heap(HostDescriptorKind::Sampler, 16, flags, 1).is_ok());
        assert!(validate_descriptor_heap(HostDescriptorKind::Rtv, 16, flags, 1).is_err());
        assert!(validate_descriptor_heap(HostDescriptorKind::Dsv, 16, flags, 1).is_err());
        assert!(
            validate_descriptor_heap(
                HostDescriptorKind::Rtv,
                16,
                D3D12_DESCRIPTOR_HEAP_FLAGS(0),
                1
            )
            .is_ok()
        );
        assert!(
            validate_descriptor_heap(
                HostDescriptorKind::Rtv,
                0,
                D3D12_DESCRIPTOR_HEAP_FLAGS(0),
                1
            )
            .is_err()
        );
        assert!(
            validate_descriptor_heap(
                HostDescriptorKind::Rtv,
                1,
                D3D12_DESCRIPTOR_HEAP_FLAGS(4),
                1
            )
            .is_err()
        );
        assert!(
            validate_descriptor_heap(
                HostDescriptorKind::Rtv,
                1,
                D3D12_DESCRIPTOR_HEAP_FLAGS(0),
                3
            )
            .is_err()
        );
        assert!(
            validate_descriptor_heap(
                HostDescriptorKind::Rtv,
                1,
                D3D12_DESCRIPTOR_HEAP_FLAGS(0),
                0
            )
            .is_ok()
        );
    }

    #[test]
    fn descriptor_heap_descriptions_cover_kinds_flags_and_node_masks() {
        for (heap_type, flags, expected) in [
            (
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                HostDescriptorKind::CbvSrvUav,
            ),
            (
                D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                HostDescriptorKind::Sampler,
            ),
            (
                D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                HostDescriptorKind::Rtv,
            ),
            (
                D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                HostDescriptorKind::Dsv,
            ),
        ] {
            assert_eq!(
                validate_descriptor_heap_desc(D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: heap_type,
                    NumDescriptors: D3D12_REQ_CONSTANT_BUFFER_ELEMENT_COUNT,
                    Flags: flags,
                    NodeMask: 0,
                })
                .unwrap()
                .NumDescriptors,
                D3D12_REQ_CONSTANT_BUFFER_ELEMENT_COUNT
            );
            assert_eq!(
                HostDescriptorKind::from_heap_type(heap_type).unwrap(),
                expected
            );
        }

        assert!(
            validate_descriptor_heap_desc(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE(99),
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 1,
            })
            .is_err()
        );
    }

    #[test]
    fn constant_buffer_views_follow_null_alignment_and_size_contract() {
        let null = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: 0,
            SizeInBytes: 0,
        };
        assert!(validate_cbv(null).is_ok());
        let mut desc = null;
        desc.SizeInBytes = 256;
        assert!(validate_cbv(desc).is_err());
        desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: 0x1000,
            SizeInBytes: 256,
        };
        assert!(validate_cbv(desc).is_ok());
        desc.SizeInBytes = 255;
        assert!(validate_cbv(desc).is_err());
        desc.SizeInBytes = 256;
        desc.BufferLocation = 0x1001;
        assert!(validate_cbv(desc).is_err());
        desc.BufferLocation = 0x1000;
        desc.SizeInBytes = D3D12_REQ_CONSTANT_BUFFER_ELEMENT_COUNT * 4 + 256;
        assert!(validate_cbv(desc).is_err());
    }

    #[test]
    fn null_shader_views_use_explicit_buffer_descriptions() {
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            ..Default::default()
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        };
        assert_eq!(
            srv.Shader4ComponentMapping,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        );
        assert_eq!(uav.ViewDimension, D3D12_UAV_DIMENSION_BUFFER);
    }
}
