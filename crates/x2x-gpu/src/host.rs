//! Explicitly owned Windows host D3D12 objects.
//!
//! This module deliberately has no global or lazy hardware state. Hardware is
//! created only by calling [`HostDevice::new`] or [`HostDevice::create`].

#![cfg(windows)]

use std::sync::Arc;
use thiserror::Error;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CLEAR_VALUE, D3D12_COMMAND_LIST_TYPE, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES,
    D3D12CreateDevice, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3,
};
use windows::core::Interface;

use crate::dxgi::{self, AdapterInfo, AdapterSelection, HostOptions, select_adapter};
use crate::host_descriptor::HostDescriptorHeap;
use crate::host_pipeline::HostPipelineState;
use crate::host_resource::{HostHeap, HostResource};
use crate::host_root::HostRootSignature;
use crate::memory_telemetry::{BudgetQuery, MemoryTelemetry};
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

/// DXGI's current process budget and usage for a memory segment, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMemorySegment {
    pub budget_bytes: u64,
    pub usage_bytes: u64,
}

impl VideoMemorySegment {
    /// Bytes available within the current budget, or zero when over budget.
    #[must_use]
    pub fn headroom_bytes(self) -> u64 {
        self.budget_bytes.saturating_sub(self.usage_bytes)
    }
}

/// A point-in-time DXGI memory budget sample for one D3D12 node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMemoryBudget {
    pub local: VideoMemorySegment,
    pub non_local: VideoMemorySegment,
}

/// A live host D3D12 device and the metadata of its selected adapter.
pub struct HostDevice {
    device: ID3D12Device,
    adapter: AdapterInfo,
    dxgi_adapter: IDXGIAdapter1,
    telemetry: Arc<MemoryTelemetry>,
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
        let host = Self {
            device,
            adapter: selected.info,
            dxgi_adapter: selected.object,
            telemetry: Arc::new(MemoryTelemetry::from_env()),
        };
        match host.video_memory_budget(0) {
            Ok(budget) => tracing::info!(
                local_budget_bytes = budget.local.budget_bytes,
                local_usage_bytes = budget.local.usage_bytes,
                non_local_budget_bytes = budget.non_local.budget_bytes,
                non_local_usage_bytes = budget.non_local.usage_bytes,
                telemetry = host.telemetry.cadence().is_some(),
                "initial host video memory budget"
            ),
            Err(error) => tracing::debug!(%error, "host video memory budget unavailable"),
        }
        host.telemetry
            .log_probe("device created", || host.video_memory_budget(0).ok());
        Ok(host)
    }

    /// Returns metadata for the adapter on which this device was created.
    #[must_use]
    pub fn adapter(&self) -> &AdapterInfo {
        &self.adapter
    }

    /// Returns the shared per-category memory ledger for this device.
    #[must_use]
    pub fn telemetry(&self) -> &Arc<MemoryTelemetry> {
        &self.telemetry
    }

    /// Returns a device-independent DXGI budget provider for telemetry probes.
    pub(crate) fn budget_query(&self) -> BudgetQuery {
        let adapter = self.dxgi_adapter.cast::<IDXGIAdapter3>().ok();
        Box::new(move || {
            let adapter = adapter.as_ref()?;
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: the adapter is live and both output pointers refer to
            // valid writable DXGI structures.
            unsafe {
                adapter
                    .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                    .ok()?;
                adapter
                    .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local)
                    .ok()?;
            }
            Some(VideoMemoryBudget {
                local: VideoMemorySegment {
                    budget_bytes: local.Budget,
                    usage_bytes: local.CurrentUsage,
                },
                non_local: VideoMemorySegment {
                    budget_bytes: non_local.Budget,
                    usage_bytes: non_local.CurrentUsage,
                },
            })
        })
    }

    /// Queries the selected adapter for the process's current local and
    /// non-local budgets and usage. Use node zero for a single-node device.
    /// Call again when making a new allocation decision because budgets change.
    pub fn video_memory_budget(&self, node: u32) -> HostResult<VideoMemoryBudget> {
        let adapter = self.dxgi_adapter.cast::<IDXGIAdapter3>()?;
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: Both output pointers refer to valid writable DXGI structures.
        unsafe {
            adapter.QueryVideoMemoryInfo(node, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)?;
            adapter.QueryVideoMemoryInfo(
                node,
                DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                &mut non_local,
            )?;
        }
        Ok(VideoMemoryBudget {
            local: VideoMemorySegment {
                budget_bytes: local.Budget,
                usage_bytes: local.CurrentUsage,
            },
            non_local: VideoMemorySegment {
                budget_bytes: non_local.Budget,
                usage_bytes: non_local.CurrentUsage,
            },
        })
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
        HostQueue::new(
            self.raw(),
            list_type,
            self.telemetry.clone(),
            self.budget_query(),
        )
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
    #[test]
    fn video_memory_headroom_uses_current_budget_and_saturates() {
        let gib = 1_u64 << 30;
        for (budget, usage, expected) in [(6, 5, 1), (8, 6, 2), (6, 6, 0), (6, 7, 0)] {
            let segment = super::VideoMemorySegment {
                budget_bytes: budget * gib,
                usage_bytes: usage * gib,
            };
            assert_eq!(segment.headroom_bytes(), expected * gib);
        }
    }

    use super::*;
    use crate::list::{HostResourceBarrier, HostTextureCopyLocation, HostVertexBufferView};
    use crate::pipeline::{
        GraphicsStateDesc, InputElementDesc, PipelineStateDesc, RasterizerDesc, Shader, ShaderKind,
    };
    use crate::root::RootSignature;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{
        D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob, ID3DInclude,
    };
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BUFFER_UAV, D3D12_COMMAND_LIST_TYPE_DIRECT,
        D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        D3D12_DESCRIPTOR_HEAP_TYPE_DSV, D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
        D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SUBRESOURCE_FOOTPRINT,
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12_UAV_DIMENSION_BUFFER,
        D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC_0, D3D12_VIEWPORT,
        ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT,
        DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN,
        DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
        DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory4, IDXGIOutput,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, GetMessageW, MSG, PostQuitMessage, RegisterClassW, SW_SHOW, ShowWindow,
        UnregisterClassW, WM_CLOSE, WM_DESTROY, WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX,
        WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
    };
    use windows::core::{PCSTR, PCWSTR, w};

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

    fn compile_smoke_shader(source: &str, entry: PCSTR, target: PCSTR) -> HostResult<Vec<u8>> {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let name = PCSTR(c"smoke.hlsl".as_ptr().cast());
        // SAFETY: `source` and all C strings remain live for the synchronous
        // compiler call, and both output pointers address local optional blobs.
        let result = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                name,
                None,
                None::<&ID3DInclude>,
                entry,
                target,
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(error) = result {
            let detail = errors.as_ref().map_or_else(String::new, |blob| {
                // SAFETY: the compiler-owned error blob stays alive here and its
                // buffer is valid for exactly the reported size.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    )
                };
                String::from_utf8_lossy(bytes).into_owned()
            });
            panic!("synthetic shader compilation failed: {error}: {detail}");
        }
        let blob = code.ok_or_else(windows::core::Error::empty)?;
        // SAFETY: the compiler-owned code blob stays alive while its bytes are
        // copied into the returned buffer.
        let bytes = unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
        };
        Ok(bytes.to_vec())
    }

    unsafe extern "system" fn smoke_window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_CLOSE => {
                // SAFETY: `hwnd` is the live window receiving the message.
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: called synchronously while handling this window's destruction.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => {
                // SAFETY: the window and message parameters are forwarded unchanged.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }

    fn create_smoke_window() -> HostResult<(HWND, HINSTANCE)> {
        // SAFETY: querying the current module does not require caller-owned memory.
        let module = unsafe { GetModuleHandleW(None)? };
        let instance = HINSTANCE(module.0);
        let class_name = w!("x2x-gpu-draw-smoke");
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(smoke_window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: class_name,
        };
        // SAFETY: `class` stays alive for this synchronous registration call.
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        // SAFETY: the class is registered, and all wide strings remain live for
        // this synchronous window-creation call.
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                w!("xbox2xbox - synthetic D3D12 draw"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                560,
                580,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        // SAFETY: `hwnd` is the newly created live window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        Ok((hwnd, instance))
    }

    fn run_smoke_message_loop() -> HostResult<()> {
        loop {
            let mut message = MSG::default();
            // SAFETY: `message` is a valid output buffer for the synchronous call.
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 == 0 {
                return Ok(());
            }
            if result.0 == -1 {
                return Err(windows::core::Error::from_thread().into());
            }
            // SAFETY: `message` was initialized by the successful `GetMessageW`.
            let _ = unsafe { DispatchMessageW(&message) };
        }
    }

    fn present_transition_barrier(
        resource: &ID3D12Resource,
        state_before: D3D12_RESOURCE_STATES,
        state_after: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: state_before,
                    StateAfter: state_after,
                }),
            },
        }
    }

    fn release_present_transition_barrier(barrier: D3D12_RESOURCE_BARRIER) {
        // SAFETY: the union contains the transition variant created above, and
        // extracting it once releases the cloned COM reference after recording.
        let transition =
            unsafe { std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition) };
        drop(std::mem::ManuallyDrop::into_inner(transition.pResource));
    }

    macro_rules! smoke_stage {
        ($stage:literal, $result:expr) => {{
            eprintln!("GPU smoke: {}", $stage);
            $result
        }};
    }

    #[test]
    #[ignore = "hardware smoke test; set X2X_GPU_SMOKE=1 to opt in explicitly"]
    fn resource_and_descriptor_smoke_requires_explicit_opt_in() -> HostResult<()> {
        if std::env::var_os("X2X_GPU_SMOKE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }

        let device = smoke_stage!("create host device", HostDevice::new())?;
        eprintln!("GPU smoke: adapter {}", device.adapter().name);
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let heap = smoke_stage!(
            "create heap",
            device.create_heap(D3D12_HEAP_DESC {
                SizeInBytes: 1024 * 1024,
                Properties: properties,
                ..Default::default()
            })
        )?;
        let committed = smoke_stage!(
            "create committed buffer",
            device.create_committed_resource(
                properties,
                Default::default(),
                buffer_desc(),
                D3D12_RESOURCE_STATE_COMMON,
                None,
            )
        )?;
        assert_eq!(
            committed.origin(),
            crate::host_resource::ResourceOrigin::Committed
        );
        let placed = smoke_stage!(
            "create placed buffer",
            device.create_placed_resource(
                &heap,
                0,
                buffer_desc(),
                D3D12_RESOURCE_STATE_COMMON,
                None,
            )
        )?;
        assert_eq!(
            placed.origin(),
            crate::host_resource::ResourceOrigin::Placed { heap_offset: 0 }
        );

        let descriptors = smoke_stage!(
            "create shader-visible descriptor heap",
            device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 3,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        )?;
        smoke_stage!("create null CBV", descriptors.create_null_cbv(0))?;
        smoke_stage!("create null SRV", descriptors.create_null_srv(1))?;
        smoke_stage!("create null UAV", descriptors.create_null_uav(2))?;
        assert!(descriptors.gpu_handle(2).is_ok());

        let rtv = smoke_stage!(
            "create RTV heap",
            device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
        )?;
        smoke_stage!("create null RTV", rtv.create_null_rtv(0))?;
        let dsv = smoke_stage!(
            "create DSV heap",
            device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 1,
                ..Default::default()
            })
        )?;
        smoke_stage!("create null DSV", dsv.create_null_dsv(0))?;
        Ok(())
    }

    #[test]
    #[ignore = "hardware smoke test; set X2X_GPU_SMOKE=1 to opt in explicitly"]
    fn command_queue_and_fence_smoke_requires_explicit_opt_in() -> HostResult<()> {
        if std::env::var_os("X2X_GPU_SMOKE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }

        let device = smoke_stage!("create host device", HostDevice::new())?;
        let queue = smoke_stage!(
            "create graphics queue",
            device.create_queue(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        let fence = smoke_stage!("create fence", device.create_fence(0))?;
        let mut list = smoke_stage!(
            "create graphics command list",
            device.create_command_list(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        smoke_stage!("close empty command list", list.close())?;
        smoke_stage!(
            "execute empty command list",
            queue.execute_command_lists(std::slice::from_mut(&mut list))
        )?;
        smoke_stage!("signal fence", queue.signal(&fence, 1))?;
        smoke_stage!("wait for fence", fence.wait(1))?;
        assert_eq!(fence.completed_value(), 1);
        smoke_stage!("reset command list", list.reset())?;
        Ok(())
    }

    #[test]
    #[ignore = "WARP smoke test; set X2X_GPU_SMOKE=1 to opt in explicitly"]
    fn buffer_clear_and_readback_smoke_uses_warp() -> HostResult<()> {
        if std::env::var_os("X2X_GPU_SMOKE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }

        let device = smoke_stage!(
            "create WARP host device",
            HostDevice::create(HostOptions {
                warp: true,
                ..Default::default()
            })
        )?;
        assert!(device.adapter().software);
        let _budget = device.video_memory_budget(0)?;
        eprintln!("GPU smoke: adapter {}", device.adapter().name);

        const BUFFER_SIZE: usize = 256;
        const CLEAR: [u32; 4] = [0x1122_3344, 0x5566_7788, 0x99aa_bbcc, 0xddee_ff00];
        let default_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let readback_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let mut uav_desc = buffer_desc();
        uav_desc.Width = BUFFER_SIZE as u64;
        uav_desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let buffer = smoke_stage!(
            "create default UAV buffer",
            device.create_committed_resource(
                default_properties,
                Default::default(),
                uav_desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
            )
        )?;
        let mut readback_desc = buffer_desc();
        readback_desc.Width = BUFFER_SIZE as u64;
        let readback = smoke_stage!(
            "create readback buffer",
            device.create_committed_resource(
                readback_properties,
                Default::default(),
                readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
            )
        )?;
        let descriptors = smoke_stage!(
            "create shader-visible descriptor heap",
            device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        )?;
        smoke_stage!(
            "create buffer UAV",
            descriptors.create_uav(
                0,
                &buffer,
                None,
                D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: (BUFFER_SIZE / 4) as u32,
                            ..Default::default()
                        },
                    },
                },
            )
        )?;
        let queue = smoke_stage!(
            "create graphics queue",
            device.create_queue(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        let fence = smoke_stage!("create fence", device.create_fence(0))?;
        let mut list = smoke_stage!(
            "create graphics command list",
            device.create_command_list(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        let gpu_handle = smoke_stage!("read UAV GPU handle", descriptors.gpu_handle(0))?;
        let cpu_handle = smoke_stage!("read UAV CPU handle", descriptors.cpu_handle(0))?;
        // SAFETY: the list is open, the checked handles address this live UAV
        // heap, and the buffer and clear values remain live for this call.
        unsafe {
            list.raw().ClearUnorderedAccessViewUint(
                gpu_handle,
                cpu_handle,
                buffer.raw(),
                &CLEAR,
                &[],
            )
        };
        list.resource_barrier(&[crate::list::HostResourceBarrier::transition(
            &buffer,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )?])?;
        list.copy_buffer_region(&readback, 0, &buffer, 0, BUFFER_SIZE as u64)?;
        list.close()?;
        queue.execute_command_lists(std::slice::from_mut(&mut list))?;
        queue.signal(&fence, 1)?;
        fence.wait(1)?;

        let mut mapped = std::ptr::null_mut();
        // SAFETY: GPU completion includes the copy into the readback buffer;
        // `mapped` is a valid output pointer and remains live until unmap.
        unsafe {
            readback.raw().Map(0, None, Some(&mut mapped))?;
        }
        assert!(!mapped.is_null());
        // SAFETY: the completed readback mapping covers exactly `BUFFER_SIZE`
        // contiguous bytes and stays live until the following unmap.
        let bytes =
            unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), BUFFER_SIZE).to_vec() };
        // SAFETY: this subresource was successfully mapped above and has not
        // yet been unmapped; no written range is needed for a read-only mapping.
        unsafe {
            readback.raw().Unmap(0, None);
        }
        // A 1D buffer clear uses the x coordinate, so the first component is
        // repeated while the y/z components remain zero.
        let expected = vec![CLEAR[0].to_le_bytes(); BUFFER_SIZE / 4].concat();
        assert_eq!(bytes, expected);
        smoke_stage!("reset command list", list.reset())?;
        Ok(())
    }

    #[test]
    #[ignore = "real-GPU draw smoke; set X2X_GPU_DRAW=1 to opt in explicitly"]
    fn offscreen_draw_smoke_requires_real_gpu() -> HostResult<()> {
        if std::env::var_os("X2X_GPU_DRAW").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }

        let device = smoke_stage!("create real-GPU host device", HostDevice::new())?;
        if device.adapter().software {
            return Err(HostError::ValidationFailed(
                "offscreen draw smoke requires a real GPU, not WARP",
            ));
        }
        eprintln!("GPU smoke: adapter {}", device.adapter().name);

        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 64;
        const ROW_PITCH: u32 = WIDTH * 4;
        const READBACK_SIZE: usize = (ROW_PITCH * HEIGHT) as usize;
        let default_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let readback_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let target = smoke_stage!(
            "create 64x64 render target",
            device.create_committed_resource(
                default_properties,
                Default::default(),
                D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(WIDTH),
                    Height: HEIGHT,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
            )
        )?;
        let rtv_heap = smoke_stage!(
            "create RTV heap",
            device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
        )?;
        smoke_stage!(
            "create render-target view",
            rtv_heap.create_rtv(0, &target, None)
        )?;
        let mut readback_desc = buffer_desc();
        readback_desc.Width = READBACK_SIZE as u64;
        let readback = smoke_stage!(
            "create pixel readback buffer",
            device.create_committed_resource(
                readback_properties,
                Default::default(),
                readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
            )
        )?;

        const VERTEX_SHADER: &str = r#"
struct VertexOut {
    float4 position : SV_Position;
};

VertexOut vs_main(uint vertex_id : SV_VertexID) {
    VertexOut output;
    float2 position = float2((vertex_id << 1) & 2, vertex_id & 2);
    output.position = float4(position * 2.0 - 1.0, 0.0, 1.0);
    return output;
}
"#;
        const PIXEL_SHADER: &str = r#"
float4 ps_main() : SV_Target0 {
    return float4(1.0, 0.5, 0.25, 1.0);
}
"#;
        let vertex = smoke_stage!(
            "compile synthetic vertex shader",
            compile_smoke_shader(
                VERTEX_SHADER,
                PCSTR(c"vs_main".as_ptr().cast()),
                PCSTR(c"vs_5_0".as_ptr().cast()),
            )
        )?;
        let pixel = smoke_stage!(
            "compile synthetic pixel shader",
            compile_smoke_shader(
                PIXEL_SHADER,
                PCSTR(c"ps_main".as_ptr().cast()),
                PCSTR(c"ps_5_0".as_ptr().cast()),
            )
        )?;
        let root = smoke_stage!(
            "create empty root signature",
            device.create_root_signature(&RootSignature {
                version: 1,
                parameters: Vec::new(),
                samplers: Vec::new(),
                flags: 0,
            })
        )?;
        let graphics = GraphicsStateDesc {
            render_target_formats: vec![DXGI_FORMAT_R8G8B8A8_UNORM.0],
            rasterizer: RasterizerDesc {
                cull_mode: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let pipeline = smoke_stage!(
            "create graphics pipeline",
            device.create_graphics_pipeline_state(
                &PipelineStateDesc {
                    shaders: vec![
                        Shader {
                            kind: ShaderKind::Vertex,
                            bytecode: vertex,
                        },
                        Shader {
                            kind: ShaderKind::Pixel,
                            bytecode: pixel.clone(),
                        },
                    ],
                    graphics: Some(graphics.clone()),
                    ..Default::default()
                },
                &root,
            )
        )?;
        let queue = smoke_stage!(
            "create graphics queue",
            device.create_queue(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        let fence = smoke_stage!("create fence", device.create_fence(0))?;
        let mut list = smoke_stage!(
            "create graphics command list",
            device.create_command_list(D3D12_COMMAND_LIST_TYPE_DIRECT)
        )?;
        let rtv = rtv_heap.cpu_handle(0)?;
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: WIDTH as f32,
            Height: HEIGHT as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let scissor = RECT {
            left: 0,
            top: 0,
            right: WIDTH as i32,
            bottom: HEIGHT as i32,
        };
        // SAFETY: the direct list is open, the checked RTV handle belongs to its
        // live heap, and the viewport and scissor values live through recording.
        unsafe {
            list.raw().OMSetRenderTargets(1, Some(&rtv), false, None);
            list.raw().RSSetViewports(std::slice::from_ref(&viewport));
            list.raw().RSSetScissorRects(std::slice::from_ref(&scissor));
            list.raw()
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        list.set_graphics_root_signature(&root)?;
        list.set_pipeline_state(&pipeline)?;
        list.clear_render_target_view(&rtv_heap, 0, [0.0, 0.0, 0.0, 1.0], None)?;
        smoke_stage!("record three-vertex draw", list.draw_instanced(3, 1, 0, 0))?;
        list.resource_barrier(&[HostResourceBarrier::transition(
            &target,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )?])?;
        let source = HostTextureCopyLocation::subresource(&target, 0)?;
        let destination = HostTextureCopyLocation::placed(
            &readback,
            D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: WIDTH,
                    Height: HEIGHT,
                    Depth: 1,
                    RowPitch: ROW_PITCH,
                },
            },
        )?;
        smoke_stage!(
            "record render-target readback copy",
            list.copy_texture_region(&destination, [0, 0, 0], &source, None)
        )?;
        list.close()?;
        queue.execute_command_lists(std::slice::from_mut(&mut list))?;
        queue.signal(&fence, 1)?;
        fence.wait(1)?;

        let mut mapped = std::ptr::null_mut();
        // SAFETY: GPU completion includes the texture-to-buffer copy; `mapped`
        // is a valid output pointer and remains live until unmap.
        unsafe {
            readback.raw().Map(0, None, Some(&mut mapped))?;
        }
        assert!(!mapped.is_null());
        // SAFETY: the completed readback mapping covers exactly `READBACK_SIZE`
        // contiguous bytes and stays live until the following unmap.
        let bytes =
            unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), READBACK_SIZE).to_vec() };
        // SAFETY: this subresource was successfully mapped above and has not
        // yet been unmapped; no written range is needed for a read-only mapping.
        unsafe {
            readback.raw().Unmap(0, None);
        }
        let expected_pixel = [255, 128, 64, 255];
        let expected_pixels = (WIDTH * HEIGHT) as usize;
        let mut rendered_pixels = 0;
        for pixel in bytes.as_chunks::<4>().0 {
            if *pixel == expected_pixel {
                rendered_pixels += 1;
            } else {
                assert_eq!(*pixel, [0, 0, 0, 255], "unexpected rendered pixel");
            }
        }
        assert_eq!(rendered_pixels, expected_pixels);
        eprintln!("GPU smoke: verified {} rendered pixels", rendered_pixels);

        const VERTEX_STRIDE: u32 = 20;
        const VERTEX_BYTES: usize = VERTEX_STRIDE as usize * 3;
        #[repr(C)]
        struct SmokeVertex {
            position: [f32; 2],
            color: [f32; 3],
        }
        let vertices = [
            SmokeVertex {
                position: [-1.0, -1.0],
                color: [1.0, 0.5, 0.25],
            },
            SmokeVertex {
                position: [3.0, -1.0],
                color: [1.0, 0.5, 0.25],
            },
            SmokeVertex {
                position: [-1.0, 3.0],
                color: [1.0, 0.5, 0.25],
            },
        ];
        assert_eq!(std::mem::size_of::<SmokeVertex>(), VERTEX_STRIDE as usize);
        let mut vertex_payload = Vec::with_capacity(VERTEX_BYTES);
        for vertex in vertices {
            for value in vertex.position.into_iter().chain(vertex.color) {
                vertex_payload.extend_from_slice(&value.to_le_bytes());
            }
        }
        assert_eq!(vertex_payload.len(), VERTEX_BYTES);
        let upload_properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let mut vertex_desc = buffer_desc();
        vertex_desc.Width = VERTEX_BYTES as u64;
        let upload = smoke_stage!(
            "create 60-byte vertex upload buffer",
            device.create_committed_resource(
                upload_properties,
                Default::default(),
                vertex_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
            )
        )?;
        let vertex_buffer = smoke_stage!(
            "create 60-byte default vertex buffer",
            device.create_committed_resource(
                default_properties,
                Default::default(),
                vertex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
            )
        )?;
        let mut vertex_mapped = std::ptr::null_mut();
        // SAFETY: the upload resource is live and mapped for the full 60-byte
        // buffer; the output pointer remains valid until the matching unmap.
        unsafe {
            upload.raw().Map(0, None, Some(&mut vertex_mapped))?;
        }
        assert!(!vertex_mapped.is_null());
        // SAFETY: the mapping covers `VERTEX_BYTES`, the payload has that exact
        // length, and the nonoverlapping copy finishes before unmap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                vertex_payload.as_ptr(),
                vertex_mapped.cast::<u8>(),
                VERTEX_BYTES,
            );
            upload.raw().Unmap(0, None);
        }

        const INPUT_VERTEX_SHADER: &str = r#"
struct VertexIn {
    float2 position : POSITION;
    float3 color : COLOR;
};

struct VertexOut {
    float4 position : SV_Position;
    float3 color : COLOR;
};

VertexOut vs_main(VertexIn input) {
    VertexOut output;
    output.position = float4(input.position, 0.0, 1.0);
    output.color = input.color;
    return output;
}
"#;
        const INPUT_PIXEL_SHADER: &str = r#"
struct PixelIn {
    float4 position : SV_Position;
    float3 color : COLOR;
};

float4 ps_main(PixelIn input) : SV_Target0 {
    return float4(input.color, 1.0);
}
"#;
        let input_vertex = smoke_stage!(
            "compile input-layout vertex shader",
            compile_smoke_shader(
                INPUT_VERTEX_SHADER,
                PCSTR(c"vs_main".as_ptr().cast()),
                PCSTR(c"vs_5_0".as_ptr().cast()),
            )
        )?;
        let input_pixel = smoke_stage!(
            "compile input-layout pixel shader",
            compile_smoke_shader(
                INPUT_PIXEL_SHADER,
                PCSTR(c"ps_main".as_ptr().cast()),
                PCSTR(c"ps_5_0".as_ptr().cast()),
            )
        )?;
        let input_root = smoke_stage!(
            "create input-layout root signature",
            device.create_root_signature(&RootSignature {
                version: 1,
                parameters: Vec::new(),
                samplers: Vec::new(),
                flags: crate::root::ALLOW_INPUT_ASSEMBLER,
            })
        )?;
        let mut input_graphics = graphics.clone();
        input_graphics.input_layout = vec![
            InputElementDesc {
                semantic_name: "POSITION".into(),
                semantic_index: 0,
                format: DXGI_FORMAT_R32G32_FLOAT.0,
                input_slot: 0,
                aligned_byte_offset: 0,
                input_slot_class: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA.0,
                instance_data_step_rate: 0,
            },
            InputElementDesc {
                semantic_name: "COLOR".into(),
                semantic_index: 0,
                format: DXGI_FORMAT_R32G32B32_FLOAT.0,
                input_slot: 0,
                aligned_byte_offset: 8,
                input_slot_class: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA.0,
                instance_data_step_rate: 0,
            },
        ];
        let input_pipeline = smoke_stage!(
            "create input-layout graphics pipeline",
            device.create_graphics_pipeline_state(
                &PipelineStateDesc {
                    shaders: vec![
                        Shader {
                            kind: ShaderKind::Vertex,
                            bytecode: input_vertex,
                        },
                        Shader {
                            kind: ShaderKind::Pixel,
                            bytecode: input_pixel,
                        },
                    ],
                    graphics: Some(input_graphics),
                    ..Default::default()
                },
                &input_root,
            )
        )?;

        smoke_stage!("reset command list for vertex draw", list.reset())?;
        list.resource_barrier(&[HostResourceBarrier::transition(
            &target,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )?])?;
        smoke_stage!(
            "record vertex-buffer upload copy",
            list.copy_buffer_region(&vertex_buffer, 0, &upload, 0, VERTEX_BYTES as u64)
        )?;
        list.resource_barrier(&[HostResourceBarrier::transition(
            &vertex_buffer,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        )?])?;
        // SAFETY: the direct list is open, the checked RTV handle belongs to its
        // live heap, and the viewport and scissor values live through recording.
        unsafe {
            list.raw().OMSetRenderTargets(1, Some(&rtv), false, None);
            list.raw().RSSetViewports(std::slice::from_ref(&viewport));
            list.raw().RSSetScissorRects(std::slice::from_ref(&scissor));
            list.raw()
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        list.set_graphics_root_signature(&input_root)?;
        list.set_pipeline_state(&input_pipeline)?;
        list.clear_render_target_view(&rtv_heap, 0, [0.0, 0.0, 0.0, 1.0], None)?;
        smoke_stage!(
            "bind 60-byte vertex buffer",
            list.set_vertex_buffers(
                0,
                &[HostVertexBufferView::new(
                    &vertex_buffer,
                    0,
                    VERTEX_STRIDE * 3,
                    VERTEX_STRIDE,
                )],
            )
        )?;
        smoke_stage!("record vertex-buffer draw", list.draw_instanced(3, 1, 0, 0))?;
        list.resource_barrier(&[HostResourceBarrier::transition(
            &target,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )?])?;
        smoke_stage!(
            "record vertex-buffer readback copy",
            list.copy_texture_region(&destination, [0, 0, 0], &source, None)
        )?;
        list.close()?;
        queue.execute_command_lists(std::slice::from_mut(&mut list))?;
        queue.signal(&fence, 2)?;
        fence.wait(2)?;

        let mut vertex_readback = std::ptr::null_mut();
        // SAFETY: GPU completion includes the second readback copy; the output
        // pointer remains valid until the matching unmap.
        unsafe {
            readback.raw().Map(0, None, Some(&mut vertex_readback))?;
        }
        assert!(!vertex_readback.is_null());
        // SAFETY: the completed readback mapping covers exactly `READBACK_SIZE`
        // contiguous bytes and stays live until the following unmap.
        let vertex_pixels = unsafe {
            std::slice::from_raw_parts(vertex_readback.cast::<u8>(), READBACK_SIZE).to_vec()
        };
        // SAFETY: this subresource was successfully mapped above and has not
        // yet been unmapped; no written range is needed for a read-only mapping.
        unsafe {
            readback.raw().Unmap(0, None);
        }
        assert_eq!(vertex_pixels.len(), READBACK_SIZE);
        for pixel in vertex_pixels.as_chunks::<4>().0 {
            assert_eq!(*pixel, expected_pixel, "unexpected vertex-buffer pixel");
        }
        eprintln!(
            "GPU smoke: verified {} vertex-buffer rendered pixels",
            vertex_pixels.len() / 4
        );

        if std::env::var_os("X2X_GPU_DRAW_VISIBLE").as_deref() == Some(std::ffi::OsStr::new("1")) {
            let (hwnd, instance) = smoke_stage!("create preview window", create_smoke_window())?;
            // SAFETY: factory creation does not require caller-owned pointers.
            let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
            const PREVIEW_SIZE: u32 = 512;
            let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: PREVIEW_SIZE,
                Height: PREVIEW_SIZE,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swap_chain = smoke_stage!(
                "create preview swap chain",
                // SAFETY: the queue, window and description stay live for this
                // synchronous call, and the null output pointer is valid.
                unsafe {
                    factory.CreateSwapChainForHwnd(
                        queue.raw(),
                        hwnd,
                        &swap_desc,
                        None,
                        None::<&IDXGIOutput>,
                    )
                }
            )?;
            // SAFETY: the swap chain is live and buffer zero exists.
            let back_buffer: ID3D12Resource = unsafe { swap_chain.GetBuffer(0)? };
            let present_heap = smoke_stage!(
                "create preview RTV heap",
                device.create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
            )?;
            let present_rtv = present_heap.cpu_handle(0)?;
            // SAFETY: the device and back buffer are live, the handle belongs to
            // `present_heap`, and the null description selects the resource format.
            unsafe {
                device
                    .raw()
                    .CreateRenderTargetView(Some(&back_buffer), None, present_rtv);
            }
            const PREVIEW_VERTEX_SHADER: &str = r#"
struct VertexOut {
    float4 position : SV_Position;
};

VertexOut vs_main(uint vertex_id : SV_VertexID) {
    VertexOut output;
    float2 position = vertex_id == 0
        ? float2(-0.55, -0.55)
        : (vertex_id == 1 ? float2(0.55, -0.55) : float2(0.0, 0.55));
    output.position = float4(position, 0.0, 1.0);
    return output;
}
"#;
            let preview_vertex = smoke_stage!(
                "compile preview vertex shader",
                compile_smoke_shader(
                    PREVIEW_VERTEX_SHADER,
                    PCSTR(c"vs_main".as_ptr().cast()),
                    PCSTR(c"vs_5_0".as_ptr().cast()),
                )
            )?;
            let preview_pipeline = smoke_stage!(
                "create preview pipeline",
                device.create_graphics_pipeline_state(
                    &PipelineStateDesc {
                        shaders: vec![
                            Shader {
                                kind: ShaderKind::Vertex,
                                bytecode: preview_vertex,
                            },
                            Shader {
                                kind: ShaderKind::Pixel,
                                bytecode: pixel,
                            },
                        ],
                        graphics: Some(graphics),
                        ..Default::default()
                    },
                    &root,
                )
            )?;

            smoke_stage!("reset command list for preview", list.reset())?;
            let viewport = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: PREVIEW_SIZE as f32,
                Height: PREVIEW_SIZE as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT {
                left: 0,
                top: 0,
                right: PREVIEW_SIZE as i32,
                bottom: PREVIEW_SIZE as i32,
            };
            let to_render = present_transition_barrier(
                &back_buffer,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            );
            // SAFETY: the list is open, and the barrier and all referenced
            // resources stay alive through this synchronous recording call.
            unsafe {
                list.raw().ResourceBarrier(std::slice::from_ref(&to_render));
            }
            release_present_transition_barrier(to_render);
            // SAFETY: the list is open, the RTV belongs to its live heap, and
            // the viewport and scissor values live through recording.
            unsafe {
                list.raw()
                    .OMSetRenderTargets(1, Some(&present_rtv), false, None);
                list.raw().RSSetViewports(std::slice::from_ref(&viewport));
                list.raw().RSSetScissorRects(std::slice::from_ref(&scissor));
                list.raw()
                    .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            }
            list.set_graphics_root_signature(&root)?;
            list.set_pipeline_state(&preview_pipeline)?;
            list.clear_render_target_view(&present_heap, 0, [0.0, 0.0, 0.0, 1.0], None)?;
            smoke_stage!("record preview draw", list.draw_instanced(3, 1, 0, 0))?;
            let to_present = present_transition_barrier(
                &back_buffer,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            );
            // SAFETY: the list is open, and the barrier and referenced resource
            // stay alive through this synchronous recording call.
            unsafe {
                list.raw()
                    .ResourceBarrier(std::slice::from_ref(&to_present));
            }
            release_present_transition_barrier(to_present);
            list.close()?;
            queue.execute_command_lists(std::slice::from_mut(&mut list))?;
            queue.signal(&fence, 2)?;
            fence.wait(2)?;
            // SAFETY: GPU completion includes the transition to PRESENT, and the
            // live swap chain and window are ready for presentation.
            unsafe {
                swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
            }
            eprintln!("GPU smoke: preview window open; close it to finish");
            smoke_stage!("wait for preview window", run_smoke_message_loop())?;
            // SAFETY: the window has been destroyed by the message loop, and the
            // class name and instance match the earlier registration.
            unsafe {
                UnregisterClassW(w!("x2x-gpu-draw-smoke"), Some(instance))?;
            }
        }

        smoke_stage!("reset command list", list.reset())?;
        Ok(())
    }
}
