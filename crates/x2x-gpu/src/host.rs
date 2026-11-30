//! Explicitly owned Windows host D3D12 objects.
//!
//! This module deliberately has no global or lazy hardware state. Hardware is
//! created only by calling [`HostDevice::new`] or [`HostDevice::create`].

#![cfg(windows)]

use thiserror::Error;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_VALUE, D3D12_COMMAND_LIST_TYPE, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES,
    D3D12CreateDevice, ID3D12Device,
};

use crate::dxgi::{self, AdapterInfo, AdapterSelection, HostOptions, select_adapter};
use crate::host_descriptor::HostDescriptorHeap;
use crate::host_pipeline::HostPipelineState;
use crate::host_resource::{HostHeap, HostResource};
use crate::host_root::HostRootSignature;
use crate::{GpuError, fence::HostFence, list::HostCommandList, queue::HostQueue};

/// Errors produced while creating or using host D3D12 objects.
#[derive(Debug, Error)]
pub enum HostError {
    /// A Windows API or COM call failed.
    #[error(transparent)]
    Windows(#[from] windows::core::Error),
    /// No discovered adapter satisfied the requested selection.
    #[error("no host adapter matched {0}")]
    AdapterNotFound(AdapterSelection),
    /// Host environment or options were invalid.
    #[error("invalid host options: {0}")]
    InvalidOptions(#[from] GpuError),
    /// D3D12 accepts at most `u32::MAX` command lists in one call.
    #[error("too many command lists: {0}")]
    TooManyCommandLists(usize),
    /// A command list was submitted before its `Close` call succeeded.
    #[error("command list {0} is still open")]
    CommandListOpen(usize),
    /// A wrapper operation is incompatible with the current object state.
    #[error("invalid host object state: {0}")]
    InvalidState(&'static str),
    /// A known host feature is outside this backend increment.
    #[error("unsupported host D3D12 feature: {0}")]
    Unsupported(&'static str),
    /// Stream output is not implemented by the host pipeline backend.
    #[error("stream output is not supported by the host pipeline backend")]
    UnsupportedStreamOutput,
    /// Geometry shaders are not implemented by the host pipeline backend.
    #[error("geometry shaders are not supported by the host pipeline backend")]
    UnsupportedGeometryShader,
    /// Caller-provided host data failed backend validation.
    #[error("host D3D12 validation failed: {0}")]
    ValidationFailed(&'static str),
    /// A GPU descriptor handle was requested from a CPU-only heap.
    #[error("descriptor heap is not shader visible")]
    DescriptorHeapNotShaderVisible,
    /// A Windows event wait failed or returned an unexpected status.
    #[error("fence wait failed with status {0:#010x}")]
    WaitFailed(u32),
}

/// Result type for the Windows host backend.
pub type HostResult<T> = std::result::Result<T, HostError>;

/// A live host D3D12 device and the metadata of its selected adapter.
pub struct HostDevice {
    device: ID3D12Device,
    adapter: AdapterInfo,
}

impl HostDevice {
    /// Creates a host device using `X2X_D3D12_ADAPTER` and `X2X_D3D12_WARP`.
    ///
    /// This is an explicit hardware-initializing constructor. No function in
    /// this module creates a device as a side effect of module initialization.
    pub fn new() -> HostResult<Self> {
        let options = HostOptions::from_env()?;
        Self::create(options)
    }

    /// Creates a host device from explicit options without reading the
    /// process environment.
    pub fn create(options: HostOptions) -> HostResult<Self> {
        let discovered = if options.warp {
            vec![dxgi::discover_warp_adapter()?]
        } else {
            dxgi::discover_adapters()?
        };
        let infos: Vec<_> = discovered
            .iter()
            .map(|adapter| adapter.info.clone())
            .collect();
        let selection = options.effective_selection();
        let selected = select_adapter(&infos, &selection)
            .and_then(|index| discovered.into_iter().nth(index))
            .ok_or_else(|| HostError::AdapterNotFound(selection))?;

        selected.info.log_selected();
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: `selected.object` is a live DXGI adapter and `device` is a
        // valid output pointer for an optional COM interface.
        unsafe {
            D3D12CreateDevice(&selected.object, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        }
        let device = device.ok_or_else(windows::core::Error::empty)?;
        Ok(Self {
            device,
            adapter: selected.info,
        })
    }

    /// Returns metadata for the adapter on which this device was created.
    #[must_use]
    pub fn adapter(&self) -> &AdapterInfo {
        &self.adapter
    }

    /// Returns the underlying `ID3D12Device` for direct, explicitly unsafe COM
    /// calls by later backend layers.
    #[must_use]
    pub fn raw(&self) -> &ID3D12Device {
        &self.device
    }

    /// Serializes and creates an owned host root signature.
    pub fn create_root_signature(
        &self,
        signature: &crate::root::RootSignature,
    ) -> HostResult<HostRootSignature> {
        HostRootSignature::new(self.raw(), signature)
    }

    /// Creates an owned explicit host heap.
    ///
    /// The description is checked before the COM call. Shared and protected
    /// heaps are outside this basic backend and return [`HostError::Unsupported`].
    ///
    /// The description is checked before the COM call. Shared and protected
    /// heaps are outside this basic backend and return [`HostError::Unsupported`].
    pub fn create_heap(&self, desc: D3D12_HEAP_DESC) -> HostResult<HostHeap> {
        HostHeap::new(self, desc)
    }

    /// Creates an owned buffer or texture together with its implicit heap.
    pub fn create_committed_resource(
        &self,
        properties: D3D12_HEAP_PROPERTIES,
        heap_flags: D3D12_HEAP_FLAGS,
        desc: D3D12_RESOURCE_DESC,
        initial_state: D3D12_RESOURCE_STATES,
        clear_value: Option<D3D12_CLEAR_VALUE>,
    ) -> HostResult<HostResource> {
        HostResource::committed(
            self,
            desc,
            properties,
            heap_flags,
            initial_state,
            clear_value,
        )
    }

    /// Creates an owned resource placed at a checked offset in `heap`.
    ///
    /// The heap must belong to this device. The returned resource retains its
    /// own COM reference to that heap, so dropping the caller's wrapper is safe.
    pub fn create_placed_resource(
        &self,
        heap: &HostHeap,
        heap_offset: u64,
        desc: D3D12_RESOURCE_DESC,
        initial_state: D3D12_RESOURCE_STATES,
        clear_value: Option<D3D12_CLEAR_VALUE>,
    ) -> HostResult<HostResource> {
        HostResource::placed(self, heap, heap_offset, desc, initial_state, clear_value)
    }

    /// Creates an owned host descriptor heap from a D3D12 description.
    pub fn create_descriptor_heap(
        &self,
        desc: D3D12_DESCRIPTOR_HEAP_DESC,
    ) -> HostResult<HostDescriptorHeap> {
        HostDescriptorHeap::new(self, desc)
    }

    /// Creates an owned graphics pipeline from explicitly supplied host shaders.
    ///
    /// `desc` carries host bytecode and fixed-function state; `root_signature`
    /// is an already-created host root signature. No console shader translation
    /// or implicit root-signature construction is performed.
    pub fn create_graphics_pipeline_state(
        &self,
        desc: &crate::pipeline::PipelineStateDesc,
        root_signature: &HostRootSignature,
    ) -> HostResult<HostPipelineState> {
        HostPipelineState::graphics(self, root_signature, desc)
    }

    /// Creates an owned compute pipeline from explicitly supplied host bytecode.
    ///
    /// The description must not carry graphics state. The already-created host
    /// root signature is supplied separately and retained by the returned object.
    pub fn create_compute_pipeline_state(
        &self,
        desc: &crate::pipeline::PipelineStateDesc,
        root_signature: &HostRootSignature,
    ) -> HostResult<HostPipelineState> {
        HostPipelineState::compute(self, root_signature, desc)
    }

    /// Creates a command queue of the requested D3D12 type.
    pub fn create_queue(&self, list_type: D3D12_COMMAND_LIST_TYPE) -> HostResult<HostQueue> {
        HostQueue::new(self.raw(), list_type)
    }

    /// Creates a fence that starts at `initial_value`.
    pub fn create_fence(&self, initial_value: u64) -> HostResult<HostFence> {
        HostFence::new(self.raw(), initial_value)
    }

    /// Creates an open graphics command list with its own command allocator.
    ///
    /// The allocator remains owned by the list. Submission completion is tracked
    /// with a private fence so [`HostCommandList::reset`] cannot reuse an
    /// allocator while the GPU is still recording from it.
    pub fn create_command_list(
        &self,
        list_type: D3D12_COMMAND_LIST_TYPE,
    ) -> HostResult<HostCommandList> {
        HostCommandList::new(self.raw(), list_type)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COMMON,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

    fn buffer_desc() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256,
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

    #[test]
    #[ignore = "hardware smoke test; set X2X_GPU_SMOKE=1 to opt in explicitly"]
    fn resource_and_descriptor_smoke_requires_explicit_opt_in() -> HostResult<()> {
        if std::env::var_os("X2X_GPU_SMOKE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }

        let device = HostDevice::new()?;
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let heap = device.create_heap(D3D12_HEAP_DESC {
            SizeInBytes: 1024 * 1024,
            Properties: properties,
            ..Default::default()
        })?;
        let committed = device.create_committed_resource(
            properties,
            Default::default(),
            buffer_desc(),
            D3D12_RESOURCE_STATE_COMMON,
            None,
        )?;
        assert_eq!(
            committed.origin(),
            crate::host_resource::ResourceOrigin::Committed
        );
        let placed = device.create_placed_resource(
            &heap,
            0,
            buffer_desc(),
            D3D12_RESOURCE_STATE_COMMON,
            None,
        )?;
        assert_eq!(
            placed.origin(),
            crate::host_resource::ResourceOrigin::Placed { heap_offset: 0 }
        );

        let descriptors = device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 3,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        descriptors.create_null_cbv(0)?;
        descriptors.create_null_srv(1)?;
        descriptors.create_null_uav(2)?;
        assert!(descriptors.gpu_handle(2).is_ok());

        let rtv = device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            ..Default::default()
        })?;
        rtv.create_null_rtv(0)?;
        let dsv = device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
            NumDescriptors: 1,
            ..Default::default()
        })?;
        dsv.create_null_dsv(0)?;
        Ok(())
    }
}
