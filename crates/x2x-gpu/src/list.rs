//! Owned host D3D12 command-list recording and checked copy/barrier inputs.
//!
//! Recording methods borrow host root signatures and pipeline states only for
//! the synchronous D3D12 call; the command list retains them internally. A
//! private completion fence prevents allocator reuse while submitted work is
//! still in flight.

#![cfg(windows)]

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_CLEAR_FLAG_DEPTH, D3D12_CLEAR_FLAG_STENCIL, D3D12_CLEAR_FLAGS,
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_BUNDLE, D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_ALIASING, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_VERTEX_BUFFER_VIEW, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN};
use windows::core::Interface;

use crate::fence::HostFence;
use crate::host::{HostError, HostResult};
use crate::host_descriptor::{HostDescriptorHeap, HostDescriptorKind};
use crate::host_pipeline::HostPipelineState;
use crate::host_resource::{HostResource, checked_subresource_count};
use crate::host_root::HostRootSignature;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordingState {
    Open,
    Closed,
}

impl RecordingState {
    const fn new() -> Self {
        Self::Open
    }

    fn require_open(self) -> HostResult<()> {
        match self {
            Self::Open => Ok(()),
            Self::Closed => Err(HostError::InvalidState("command list is closed")),
        }
    }

    fn require_closed(self) -> HostResult<()> {
        match self {
            Self::Closed => Ok(()),
            Self::Open => Err(HostError::InvalidState("command list is still open")),
        }
    }
}

fn validate_allocator_reset(
    recording: RecordingState,
    completion: Option<bool>,
    completion_unknown: bool,
) -> HostResult<()> {
    recording.require_closed()?;
    if completion_unknown {
        return Err(HostError::InvalidState(
            "command allocator completion is unknown",
        ));
    }
    if completion == Some(false) {
        return Err(HostError::InvalidState(
            "command allocator is still in use by the GPU",
        ));
    }
    Ok(())
}

/// A checked range within a host buffer, bound as one input-assembler vertex stream.
pub struct HostVertexBufferView<'a> {
    resource: &'a HostResource,
    offset: u64,
    size: u32,
    stride: u32,
}

impl<'a> HostVertexBufferView<'a> {
    /// Creates a view description; bounds and alignment are checked when recorded.
    pub const fn new(resource: &'a HostResource, offset: u64, size: u32, stride: u32) -> Self {
        Self {
            resource,
            offset,
            size,
            stride,
        }
    }
}

/// An owned host command list together with its allocator and completion state.
///
/// The list starts open. [`Self::close`] makes it executable, and
/// [`crate::queue::HostQueue::execute_command_lists`] records a private fence
/// signal after submission. [`Self::reset`] succeeds only after the list is
/// closed and every submission using its allocator has completed.
pub struct HostCommandList {
    device: ID3D12Device,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    command_list: ID3D12CommandList,
    list_type: D3D12_COMMAND_LIST_TYPE,
    recording: RecordingState,
    fence: Option<HostFence>,
    next_fence_value: u64,
    pending_fence_value: Option<u64>,
    completion_unknown: bool,
}

impl HostCommandList {
    pub(crate) fn new(
        device: &ID3D12Device,
        list_type: D3D12_COMMAND_LIST_TYPE,
    ) -> HostResult<Self> {
        // SAFETY: `device` is live, and `list_type` is a valid D3D12 command
        // list type supplied by the caller.
        let allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(list_type)? };
        // SAFETY: `device` and `allocator` are live, node zero is valid, and
        // the list starts open with no initial pipeline state.
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, list_type, &allocator, None)? };
        let command_list = list.cast()?;
        Ok(Self {
            device: device.clone(),
            allocator,
            list,
            command_list,
            list_type,
            recording: RecordingState::new(),
            fence: None,
            next_fence_value: 1,
            pending_fence_value: None,
            completion_unknown: false,
        })
    }

    /// Returns the owned command allocator.
    #[must_use]
    pub fn allocator(&self) -> &ID3D12CommandAllocator {
        &self.allocator
    }

    /// Returns the underlying graphics command list.
    #[must_use]
    pub fn raw(&self) -> &ID3D12GraphicsCommandList {
        &self.list
    }

    /// Returns the base command-list interface used by queue execution.
    #[must_use]
    pub fn as_command_list(&self) -> &ID3D12CommandList {
        &self.command_list
    }

    /// Returns whether [`Self::close`] has succeeded.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.recording == RecordingState::Closed
    }

    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    pub(crate) const fn list_type(&self) -> D3D12_COMMAND_LIST_TYPE {
        self.list_type
    }

    /// Returns whether the GPU no longer uses this list's allocator.
    ///
    /// This is a nonblocking query. A list whose submission could not be
    /// signaled is never reported ready.
    #[must_use]
    pub fn is_allocator_ready(&self) -> bool {
        !self.completion_unknown
            && self.pending_fence_value.is_none_or(|value| {
                self.fence
                    .as_ref()
                    .is_some_and(|fence| fence.completed_value() >= value)
            })
    }

    /// Closes the command list so a queue can execute it.
    pub fn close(&mut self) -> HostResult<()> {
        self.recording.require_open()?;
        // SAFETY: the COM interface is live and recording is open. `Close`
        // mutates D3D12 recording state rather than borrowing caller memory.
        unsafe { self.list.Close()? };
        self.recording = RecordingState::Closed;
        Ok(())
    }

    /// Waits for all submissions using this allocator to complete.
    ///
    /// This does not close or reset the list. It returns immediately before the
    /// first submission or after completion.
    pub fn wait_for_completion(&self) -> HostResult<()> {
        if self.completion_unknown {
            return Err(HostError::InvalidState(
                "command allocator completion is unknown",
            ));
        }
        if let Some(value) = self.pending_fence_value {
            let fence = self.fence.as_ref().ok_or(HostError::InvalidState(
                "submitted command list has no completion fence",
            ))?;
            fence.wait(value)?;
        }
        Ok(())
    }

    /// Resets the owned allocator and reopens the list for recording.
    ///
    /// The list must be closed and its latest submission fence must have
    /// completed. Failure leaves the previous recording state untouched.
    pub fn reset(&mut self) -> HostResult<()> {
        let completion = self.pending_fence_value.map(|value| {
            self.fence
                .as_ref()
                .is_some_and(|fence| fence.completed_value() >= value)
        });
        validate_allocator_reset(self.recording, completion, self.completion_unknown)?;

        // SAFETY: the list is closed and the completion check proves that no
        // submitted GPU work still references this owned allocator.
        unsafe { self.allocator.Reset()? };
        // SAFETY: the allocator was just reset and belongs to this list. A null
        // initial pipeline state explicitly clears the previous binding state.
        unsafe {
            self.list
                .Reset(&self.allocator, None::<&ID3D12PipelineState>)?
        };
        self.recording = RecordingState::Open;
        self.pending_fence_value = None;
        Ok(())
    }

    /// Sets the graphics root signature for subsequent graphics commands.
    ///
    /// D3D12 retains the root signature internally; this wrapper deliberately
    /// does not retain a Rust reference beyond the synchronous call.
    pub fn set_graphics_root_signature(&mut self, root: &HostRootSignature) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        self.require_root_device(root)?;
        // SAFETY: the list is open, both objects belong to the same live device,
        // and D3D12 retains the root signature for the recorded commands.
        unsafe { self.list.SetGraphicsRootSignature(root.raw()) };
        Ok(())
    }

    /// Sets the compute root signature for subsequent compute commands.
    ///
    /// D3D12 retains the root signature internally; this wrapper deliberately
    /// does not retain a Rust reference beyond the synchronous call.
    pub fn set_compute_root_signature(&mut self, root: &HostRootSignature) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[D3D12_COMMAND_LIST_TYPE_DIRECT])?;
        self.require_root_device(root)?;
        // SAFETY: the list is open, both objects belong to the same live device,
        // and D3D12 retains the root signature for the recorded commands.
        unsafe { self.list.SetComputeRootSignature(root.raw()) };
        Ok(())
    }

    /// Binds a host pipeline state for subsequent draw or dispatch commands.
    pub fn set_pipeline_state(&mut self, pipeline: &HostPipelineState) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        if !pipeline.is_from_device(&self.device) {
            return Err(HostError::InvalidState(
                "pipeline state belongs to another device",
            ));
        }
        // SAFETY: the list is open and the borrowed pipeline belongs to the same
        // live device. D3D12 retains it internally for the recorded commands.
        unsafe { self.list.SetPipelineState(pipeline.raw()) };
        Ok(())
    }

    /// Records resource barriers built from owned resource references.
    pub fn resource_barrier(&mut self, barriers: &[HostResourceBarrier]) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        if barriers.is_empty() {
            return Err(HostError::ValidationFailed(
                "resource barrier list is empty",
            ));
        }
        u32::try_from(barriers.len())
            .map_err(|_| HostError::ValidationFailed("resource barrier count exceeds u32"))?;
        if barriers
            .iter()
            .any(|barrier| !barrier.is_from_device(&self.device))
        {
            return Err(HostError::InvalidState(
                "barrier resource belongs to another device",
            ));
        }
        let raw: Vec<_> = barriers.iter().map(HostResourceBarrier::raw).collect();
        // SAFETY: the list is open, every resource belongs to its device, and
        // the owned raw barriers and their cloned COM references live through
        // this synchronous recording call.
        unsafe { self.list.ResourceBarrier(&raw) };
        for barrier in raw {
            release_raw_barrier(barrier);
        }
        Ok(())
    }

    /// Clears a render-target descriptor previously written into `heap`.
    pub fn clear_render_target_view(
        &mut self,
        heap: &HostDescriptorHeap,
        index: u32,
        color: [f32; 4],
        rects: Option<&[RECT]>,
    ) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        self.require_descriptor_heap(heap, HostDescriptorKind::Rtv)?;
        let handle = checked_descriptor_handle(heap.cpu_handle(index)?)?;
        let rects = checked_clear_rects(rects)?;
        // SAFETY: the list is open, the checked CPU handle addresses an RTV in
        // this live heap, and the color/rectangle slices live through the call.
        unsafe { self.list.ClearRenderTargetView(handle, &color, rects) };
        Ok(())
    }

    /// Clears a depth-stencil descriptor previously written into `heap`.
    pub fn clear_depth_stencil_view(
        &mut self,
        heap: &HostDescriptorHeap,
        index: u32,
        flags: D3D12_CLEAR_FLAGS,
        depth: f32,
        stencil: u8,
        rects: Option<&[RECT]>,
    ) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        self.require_descriptor_heap(heap, HostDescriptorKind::Dsv)?;
        validate_clear_flags(flags)?;
        let handle = checked_descriptor_handle(heap.cpu_handle(index)?)?;
        let rects = checked_clear_rects(rects)?;
        // SAFETY: the list is open, the checked CPU handle addresses a DSV in
        // this live heap, and the optional rectangle slice lives through the call.
        unsafe {
            self.list
                .ClearDepthStencilView(handle, flags, depth, stencil, rects)
        };
        Ok(())
    }

    /// Records a checked buffer-to-buffer copy.
    pub fn copy_buffer_region(
        &mut self,
        dst: &HostResource,
        dst_offset: u64,
        src: &HostResource,
        src_offset: u64,
        num_bytes: u64,
    ) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_COPY,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        self.require_resource_device(dst)?;
        self.require_resource_device(src)?;
        if dst.desc().Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
            || src.desc().Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        {
            return Err(HostError::ValidationFailed(
                "buffer copy requires two buffer resources",
            ));
        }
        validate_buffer_copy(
            dst.desc().Width,
            src.desc().Width,
            dst_offset,
            src_offset,
            num_bytes,
        )?;
        // SAFETY: the list is open, both owned buffers belong to its device, and
        // all offsets and sizes passed checked range and alignment validation.
        unsafe {
            self.list
                .CopyBufferRegion(dst.raw(), dst_offset, src.raw(), src_offset, num_bytes)
        };
        Ok(())
    }

    /// Records a checked texture or buffer/texture copy.
    ///
    /// `dst_xyz` is `[x, y, z]`. `src_box` selects a source subregion; `None`
    /// copies the complete source subresource or placed footprint.
    pub fn copy_texture_region(
        &mut self,
        dst: &HostTextureCopyLocation,
        dst_xyz: [u32; 3],
        src: &HostTextureCopyLocation,
        src_box: Option<D3D12_BOX>,
    ) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_COPY,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])?;
        if !dst.is_from_device(&self.device) || !src.is_from_device(&self.device) {
            return Err(HostError::InvalidState(
                "copy resource belongs to another device",
            ));
        }
        validate_texture_copy(dst.desc, dst.kind, dst_xyz, src.desc, src.kind, src_box)?;
        let raw_dst = dst.raw();
        let raw_src = src.raw();
        // SAFETY: the list is open, both checked locations own live resources
        // from its device, and all location structs live through this synchronous
        // recording call. D3D12 does not release their `pResource` fields.
        unsafe {
            self.list.CopyTextureRegion(
                &raw_dst,
                dst_xyz[0],
                dst_xyz[1],
                dst_xyz[2],
                &raw_src,
                src_box.as_ref().map(|value| value as *const D3D12_BOX),
            )
        };
        release_raw_copy_location(raw_dst);
        release_raw_copy_location(raw_src);
        Ok(())
    }

    /// Binds a consecutive range of input-assembler vertex-buffer slots.
    ///
    /// An empty slice clears the requested slot range. Every nonempty view must
    /// name a checked buffer range from this list's device.
    pub fn set_vertex_buffers(
        &mut self,
        start_slot: u32,
        views: &[HostVertexBufferView<'_>],
    ) -> HostResult<()> {
        self.require_draw_list()?;
        validate_vertex_buffer_slots(start_slot, views.len())?;
        let mut raw = Vec::with_capacity(views.len());
        for view in views {
            self.require_resource_device(view.resource)?;
            if view.resource.desc().Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
                return Err(HostError::ValidationFailed(
                    "vertex buffers require buffer resources",
                ));
            }
            validate_vertex_buffer_view(
                view.resource.desc().Width,
                view.offset,
                view.size,
                view.stride,
            )?;
            let location = view
                .resource
                .gpu_virtual_address()
                .checked_add(view.offset)
                .filter(|address| *address != 0)
                .ok_or(HostError::ValidationFailed(
                    "vertex-buffer GPU address overflows or is null",
                ))?;
            raw.push(D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: location,
                SizeInBytes: view.size,
                StrideInBytes: view.stride,
            });
        }
        // SAFETY: the graphics list is open, the slot range and every view passed
        // validation, all resources belong to its device, and `raw` stays alive
        // for this synchronous call. D3D12 retains resource references it records.
        unsafe {
            self.list
                .IASetVertexBuffers(start_slot, (!raw.is_empty()).then_some(raw.as_slice()));
        }
        Ok(())
    }

    /// Records a non-indexed instanced draw.
    pub fn draw_instanced(
        &mut self,
        vertex_count_per_instance: u32,
        instance_count: u32,
        start_vertex_location: u32,
        start_instance_location: u32,
    ) -> HostResult<()> {
        self.require_draw_list()?;
        // SAFETY: the graphics list is open and all arguments are plain values.
        unsafe {
            self.list.DrawInstanced(
                vertex_count_per_instance,
                instance_count,
                start_vertex_location,
                start_instance_location,
            )
        };
        Ok(())
    }

    /// Records an indexed instanced draw.
    pub fn draw_indexed_instanced(
        &mut self,
        index_count_per_instance: u32,
        instance_count: u32,
        start_index_location: u32,
        base_vertex_location: i32,
        start_instance_location: u32,
    ) -> HostResult<()> {
        self.require_draw_list()?;
        // SAFETY: the graphics list is open and all arguments are plain values.
        unsafe {
            self.list.DrawIndexedInstanced(
                index_count_per_instance,
                instance_count,
                start_index_location,
                base_vertex_location,
                start_instance_location,
            )
        };
        Ok(())
    }

    /// Records a compute dispatch.
    pub fn dispatch(
        &mut self,
        thread_group_count_x: u32,
        thread_group_count_y: u32,
        thread_group_count_z: u32,
    ) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[D3D12_COMMAND_LIST_TYPE_DIRECT])?;
        validate_dispatch([
            thread_group_count_x,
            thread_group_count_y,
            thread_group_count_z,
        ])?;
        // SAFETY: the direct list is open and all group counts are nonzero.
        unsafe {
            self.list.Dispatch(
                thread_group_count_x,
                thread_group_count_y,
                thread_group_count_z,
            )
        };
        Ok(())
    }

    pub(crate) fn prepare_submission(&mut self) -> HostResult<u64> {
        self.recording.require_closed()?;
        if self.completion_unknown {
            return Err(HostError::InvalidState(
                "command allocator completion is unknown",
            ));
        }
        if self.fence.is_none() {
            self.fence = Some(HostFence::new(&self.device, 0)?);
        }
        let value = self.next_fence_value;
        self.next_fence_value = value.checked_add(1).ok_or(HostError::InvalidState(
            "command-list fence value exhausted",
        ))?;
        Ok(value)
    }

    pub(crate) fn finish_submission(
        &mut self,
        queue: &ID3D12CommandQueue,
        value: u64,
    ) -> HostResult<()> {
        let fence = self.fence.as_ref().ok_or(HostError::InvalidState(
            "submitted command list has no completion fence",
        ))?;
        // SAFETY: the queue and owned fence are live. The signal is enqueued
        // after this list's execution on the same queue.
        if let Err(error) = unsafe { queue.Signal(fence.raw(), value) } {
            self.completion_unknown = true;
            return Err(error.into());
        }
        self.pending_fence_value = Some(value);
        Ok(())
    }

    pub(crate) fn abandon_submission(&mut self) {
        self.completion_unknown = true;
    }

    fn require_open(&self) -> HostResult<()> {
        self.recording.require_open()
    }

    fn require_draw_list(&self) -> HostResult<()> {
        self.require_open()?;
        self.require_list_type(&[
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            D3D12_COMMAND_LIST_TYPE_BUNDLE,
        ])
    }

    fn require_list_type(&self, allowed: &[D3D12_COMMAND_LIST_TYPE]) -> HostResult<()> {
        if allowed.contains(&self.list_type) {
            Ok(())
        } else {
            Err(HostError::InvalidState(
                "command is incompatible with the command-list type",
            ))
        }
    }

    fn require_root_device(&self, root: &HostRootSignature) -> HostResult<()> {
        if root.is_from_device(&self.device) {
            Ok(())
        } else {
            Err(HostError::InvalidState(
                "root signature belongs to another device",
            ))
        }
    }

    fn require_resource_device(&self, resource: &HostResource) -> HostResult<()> {
        if resource.is_from_device(&self.device) {
            Ok(())
        } else {
            Err(HostError::InvalidState(
                "resource belongs to another device",
            ))
        }
    }

    fn require_descriptor_heap(
        &self,
        heap: &HostDescriptorHeap,
        kind: HostDescriptorKind,
    ) -> HostResult<()> {
        if !heap.is_from_device(&self.device) {
            return Err(HostError::InvalidState(
                "descriptor heap belongs to another device",
            ));
        }
        heap.require_kind(kind)
    }
}

/// An owned, typed D3D12 resource barrier.
///
/// Constructing a barrier clones the resource COM references. Converting it for
/// recording clones them again only for the synchronous D3D12 call.
pub struct HostResourceBarrier {
    device: ID3D12Device,
    before: ID3D12Resource,
    after: Option<ID3D12Resource>,
    kind: HostResourceBarrierKind,
}

enum HostResourceBarrierKind {
    Transition {
        subresource: u32,
        state_before: D3D12_RESOURCE_STATES,
        state_after: D3D12_RESOURCE_STATES,
    },
    Uav,
    Aliasing,
}

impl HostResourceBarrier {
    /// Creates a transition for one subresource or all subresources.
    pub fn transition(
        resource: &HostResource,
        subresource: u32,
        state_before: D3D12_RESOURCE_STATES,
        state_after: D3D12_RESOURCE_STATES,
    ) -> HostResult<Self> {
        validate_transition_subresource(checked_subresource_count(*resource.desc())?, subresource)?;
        Ok(Self {
            device: resource_device(resource),
            before: resource.raw().clone(),
            after: None,
            kind: HostResourceBarrierKind::Transition {
                subresource,
                state_before,
                state_after,
            },
        })
    }

    /// Creates a UAV dependency barrier for `resource`.
    pub fn uav(resource: &HostResource) -> Self {
        Self {
            device: resource_device(resource),
            before: resource.raw().clone(),
            after: None,
            kind: HostResourceBarrierKind::Uav,
        }
    }

    /// Creates an aliasing barrier between resources on the same device.
    pub fn aliasing(before: &HostResource, after: &HostResource) -> HostResult<Self> {
        if !before.is_same_device(after) {
            return Err(HostError::InvalidState(
                "aliasing resources belong to different devices",
            ));
        }
        Ok(Self {
            device: resource_device(before),
            before: before.raw().clone(),
            after: Some(after.raw().clone()),
            kind: HostResourceBarrierKind::Aliasing,
        })
    }

    fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    fn raw(&self) -> D3D12_RESOURCE_BARRIER {
        let before = ManuallyDrop::new(Some(self.before.clone()));
        match self.kind {
            HostResourceBarrierKind::Transition {
                subresource,
                state_before,
                state_after,
            } => D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: before,
                        Subresource: subresource,
                        StateBefore: state_before,
                        StateAfter: state_after,
                    }),
                },
            },
            HostResourceBarrierKind::Uav => D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(
                        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_UAV_BARRIER {
                            pResource: before,
                        },
                    ),
                },
            },
            HostResourceBarrierKind::Aliasing => D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Aliasing: ManuallyDrop::new(
                        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: before,
                            pResourceAfter: ManuallyDrop::new(self.after.clone()),
                        },
                    ),
                },
            },
        }
    }
}

fn resource_device(resource: &HostResource) -> ID3D12Device {
    resource.device().clone()
}

#[derive(Clone, Copy)]
enum HostTextureCopyKind {
    Subresource(u32),
    Placed(D3D12_PLACED_SUBRESOURCE_FOOTPRINT),
}

/// An owned resource and checked subresource/placed-footprint copy location.
pub struct HostTextureCopyLocation {
    device: ID3D12Device,
    resource: ID3D12Resource,
    desc: D3D12_RESOURCE_DESC,
    kind: HostTextureCopyKind,
}

impl HostTextureCopyLocation {
    /// Creates a texture subresource copy location.
    pub fn subresource(resource: &HostResource, subresource: u32) -> HostResult<Self> {
        let desc = *resource.desc();
        if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            return Err(HostError::ValidationFailed(
                "buffers require a placed-footprint copy location",
            ));
        }
        if subresource >= checked_subresource_count(desc)? {
            return Err(HostError::ValidationFailed(
                "copy subresource is outside the resource",
            ));
        }
        Ok(Self {
            device: resource_device(resource),
            resource: resource.raw().clone(),
            desc,
            kind: HostTextureCopyKind::Subresource(subresource),
        })
    }

    /// Creates a placed-footprint copy location and checks its arithmetic.
    pub fn placed(
        resource: &HostResource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) -> HostResult<Self> {
        let desc = *resource.desc();
        validate_placed_footprint(&desc, footprint)?;
        Ok(Self {
            device: resource_device(resource),
            resource: resource.raw().clone(),
            desc,
            kind: HostTextureCopyKind::Placed(footprint),
        })
    }

    fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    fn raw(&self) -> D3D12_TEXTURE_COPY_LOCATION {
        let (location_type, anonymous) = match self.kind {
            HostTextureCopyKind::Subresource(index) => (
                D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: index,
                },
            ),
            HostTextureCopyKind::Placed(footprint) => (
                D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            ),
        };
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.resource.clone())),
            Type: location_type,
            Anonymous: anonymous,
        }
    }
}

fn release_raw_barrier(barrier: D3D12_RESOURCE_BARRIER) {
    let (before, after) = match barrier.Type {
        D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
            // SAFETY: this raw barrier was created only for the transition
            // variant, so the active union member is a transition barrier.
            let transition = ManuallyDrop::into_inner(unsafe { barrier.Anonymous.Transition });
            (ManuallyDrop::into_inner(transition.pResource), None)
        }
        D3D12_RESOURCE_BARRIER_TYPE_UAV => {
            // SAFETY: this raw barrier was created only for the UAV variant, so
            // the active union member is a UAV barrier.
            let uav = ManuallyDrop::into_inner(unsafe { barrier.Anonymous.UAV });
            (ManuallyDrop::into_inner(uav.pResource), None)
        }
        D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
            // SAFETY: this raw barrier was created only for the aliasing
            // variant, so the active union member is an aliasing barrier.
            let aliasing = ManuallyDrop::into_inner(unsafe { barrier.Anonymous.Aliasing });
            (
                ManuallyDrop::into_inner(aliasing.pResourceBefore),
                ManuallyDrop::into_inner(aliasing.pResourceAfter),
            )
        }
        _ => unreachable!("raw barrier type comes from HostResourceBarrier"),
    };
    drop(before);
    drop(after);
}

fn release_raw_copy_location(location: D3D12_TEXTURE_COPY_LOCATION) {
    drop(ManuallyDrop::into_inner(location.pResource));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextureExtent {
    width: u32,
    height: u32,
    depth: u32,
}

fn validate_transition_subresource(count: u32, subresource: u32) -> HostResult<()> {
    if count == 0 {
        return Err(HostError::ValidationFailed("resource has no subresources"));
    }
    if subresource != D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES && subresource >= count {
        return Err(HostError::ValidationFailed(
            "barrier subresource is outside the resource",
        ));
    }
    Ok(())
}

fn validate_buffer_copy(
    dst_width: u64,
    src_width: u64,
    dst_offset: u64,
    src_offset: u64,
    num_bytes: u64,
) -> HostResult<()> {
    if num_bytes == 0 {
        return Err(HostError::ValidationFailed("buffer copy size is zero"));
    }
    if !dst_offset.is_multiple_of(4)
        || !src_offset.is_multiple_of(4)
        || !num_bytes.is_multiple_of(4)
    {
        return Err(HostError::ValidationFailed(
            "buffer copy offsets and size require four-byte alignment",
        ));
    }
    validate_buffer_range(dst_width, dst_offset, num_bytes)?;
    validate_buffer_range(src_width, src_offset, num_bytes)?;
    Ok(())
}

fn validate_buffer_range(width: u64, offset: u64, size: u64) -> HostResult<()> {
    offset
        .checked_add(size)
        .filter(|end| *end <= width)
        .map(|_| ())
        .ok_or(HostError::ValidationFailed(
            "buffer range is outside the resource",
        ))
}

fn validate_vertex_buffer_slots(start_slot: u32, count: usize) -> HostResult<()> {
    const SLOT_COUNT: u32 = 32;
    if start_slot >= SLOT_COUNT || count > usize::try_from(SLOT_COUNT - start_slot).unwrap_or(0) {
        return Err(HostError::ValidationFailed(
            "vertex-buffer slot range exceeds the input assembler",
        ));
    }
    Ok(())
}

fn validate_vertex_buffer_view(width: u64, offset: u64, size: u32, stride: u32) -> HostResult<()> {
    if size == 0 || stride == 0 {
        return Err(HostError::ValidationFailed(
            "vertex-buffer size and stride must be nonzero",
        ));
    }
    if !offset.is_multiple_of(4) {
        return Err(HostError::ValidationFailed(
            "vertex-buffer offset requires four-byte alignment",
        ));
    }
    validate_buffer_range(width, offset, u64::from(size))
}

fn validate_placed_footprint(
    desc: &D3D12_RESOURCE_DESC,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> HostResult<()> {
    let format = footprint.Footprint;
    if format.Format == DXGI_FORMAT_UNKNOWN {
        return Err(HostError::ValidationFailed(
            "placed footprint format cannot be typeless",
        ));
    }
    if format.Width == 0 || format.Height == 0 || format.Depth == 0 || format.RowPitch == 0 {
        return Err(HostError::ValidationFailed(
            "placed footprint dimensions and row pitch must be nonzero",
        ));
    }
    let size = u64::from(format.RowPitch)
        .checked_mul(u64::from(format.Height))
        .and_then(|value| value.checked_mul(u64::from(format.Depth)))
        .ok_or(HostError::ValidationFailed(
            "placed footprint size overflows u64",
        ))?;
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        validate_buffer_range(desc.Width, footprint.Offset, size)?;
    } else {
        footprint
            .Offset
            .checked_add(size)
            .ok_or(HostError::ValidationFailed(
                "placed footprint end overflows u64",
            ))?;
    }
    Ok(())
}

fn validate_texture_copy(
    dst_desc: D3D12_RESOURCE_DESC,
    dst_kind: HostTextureCopyKind,
    dst_xyz: [u32; 3],
    src_desc: D3D12_RESOURCE_DESC,
    src_kind: HostTextureCopyKind,
    src_box: Option<D3D12_BOX>,
) -> HostResult<()> {
    if dst_desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && !matches!(dst_kind, HostTextureCopyKind::Placed(_))
    {
        return Err(HostError::ValidationFailed(
            "buffer destination requires a placed footprint",
        ));
    }
    if src_desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && !matches!(src_kind, HostTextureCopyKind::Placed(_))
    {
        return Err(HostError::ValidationFailed(
            "buffer source requires a placed footprint",
        ));
    }
    if dst_desc.SampleDesc != src_desc.SampleDesc {
        return Err(HostError::ValidationFailed(
            "copy source and destination sample descriptions differ",
        ));
    }
    if dst_desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        && src_desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER
        && dst_desc.Dimension != src_desc.Dimension
    {
        return Err(HostError::ValidationFailed(
            "texture copy dimensions differ",
        ));
    }
    if !formats_compatible(
        copy_format(dst_desc, dst_kind),
        copy_format(src_desc, src_kind),
    ) {
        return Err(HostError::ValidationFailed(
            "copy source and destination formats are incompatible",
        ));
    }
    let src_extent = copy_extent(src_desc, src_kind)?;
    let dst_extent = copy_extent(dst_desc, dst_kind)?;
    validate_copy_box(src_extent, dst_extent, dst_xyz, src_box)
}

fn copy_format(desc: D3D12_RESOURCE_DESC, kind: HostTextureCopyKind) -> DXGI_FORMAT {
    match kind {
        HostTextureCopyKind::Subresource(_) => desc.Format,
        HostTextureCopyKind::Placed(footprint) => footprint.Footprint.Format,
    }
}

fn formats_compatible(dst: DXGI_FORMAT, src: DXGI_FORMAT) -> bool {
    dst == src || dst == DXGI_FORMAT_UNKNOWN || src == DXGI_FORMAT_UNKNOWN
}

fn copy_extent(desc: D3D12_RESOURCE_DESC, kind: HostTextureCopyKind) -> HostResult<TextureExtent> {
    match kind {
        HostTextureCopyKind::Placed(footprint) => Ok(TextureExtent {
            width: footprint.Footprint.Width,
            height: footprint.Footprint.Height,
            depth: footprint.Footprint.Depth,
        }),
        HostTextureCopyKind::Subresource(index) => subresource_extent(desc, index),
    }
}

fn subresource_extent(desc: D3D12_RESOURCE_DESC, index: u32) -> HostResult<TextureExtent> {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return Err(HostError::ValidationFailed(
            "buffers do not have texture subresources",
        ));
    }
    let mips = if desc.MipLevels == 0 {
        largest_extent(desc).ilog2() + 1
    } else {
        u32::from(desc.MipLevels)
    };
    let slices = u32::from(desc.DepthOrArraySize);
    let count = mips.checked_mul(slices).ok_or(HostError::ValidationFailed(
        "copy subresource count overflows u32",
    ))?;
    if mips == 0 || slices == 0 || index >= count {
        return Err(HostError::ValidationFailed(
            "copy subresource is outside the resource",
        ));
    }
    let mip = index % mips;
    let width = u32::try_from((desc.Width >> mip).max(1))
        .map_err(|_| HostError::ValidationFailed("copy width exceeds u32"))?;
    let height = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D {
        1
    } else {
        u32::try_from((u64::from(desc.Height) >> mip).max(1))
            .map_err(|_| HostError::ValidationFailed("copy height exceeds u32"))?
    };
    let depth = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        u32::try_from((u64::from(slices) >> mip).max(1))
            .map_err(|_| HostError::ValidationFailed("copy depth exceeds u32"))?
    } else {
        1
    };
    Ok(TextureExtent {
        width,
        height,
        depth,
    })
}

fn largest_extent(desc: D3D12_RESOURCE_DESC) -> u64 {
    match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => desc.Width,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => desc.Width.max(u64::from(desc.Height)),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => desc
            .Width
            .max(u64::from(desc.Height))
            .max(u64::from(desc.DepthOrArraySize)),
        _ => 1,
    }
}

fn validate_copy_box(
    src_extent: TextureExtent,
    dst_extent: TextureExtent,
    dst_xyz: [u32; 3],
    src_box: Option<D3D12_BOX>,
) -> HostResult<()> {
    let selected = src_box.unwrap_or(D3D12_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: src_extent.width,
        bottom: src_extent.height,
        back: src_extent.depth,
    });
    if selected.left >= selected.right
        || selected.top >= selected.bottom
        || selected.front >= selected.back
    {
        return Err(HostError::ValidationFailed("copy source box is empty"));
    }
    if selected.right > src_extent.width
        || selected.bottom > src_extent.height
        || selected.back > src_extent.depth
    {
        return Err(HostError::ValidationFailed(
            "copy source box exceeds the source extent",
        ));
    }
    let width = selected.right - selected.left;
    let height = selected.bottom - selected.top;
    let depth = selected.back - selected.front;
    if dst_xyz[0]
        .checked_add(width)
        .is_none_or(|end| end > dst_extent.width)
        || dst_xyz[1]
            .checked_add(height)
            .is_none_or(|end| end > dst_extent.height)
        || dst_xyz[2]
            .checked_add(depth)
            .is_none_or(|end| end > dst_extent.depth)
    {
        return Err(HostError::ValidationFailed(
            "copy region exceeds the destination extent",
        ));
    }
    Ok(())
}

fn checked_descriptor_handle(
    handle: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> HostResult<D3D12_CPU_DESCRIPTOR_HANDLE> {
    if handle.ptr == 0 {
        Err(HostError::ValidationFailed("descriptor CPU handle is null"))
    } else {
        Ok(handle)
    }
}

fn checked_clear_rects(rects: Option<&[RECT]>) -> HostResult<Option<&[RECT]>> {
    let Some(rects) = rects else {
        return Ok(None);
    };
    u32::try_from(rects.len())
        .map_err(|_| HostError::ValidationFailed("clear rectangle count exceeds u32"))?;
    for rect in rects {
        if rect.left >= rect.right || rect.top >= rect.bottom {
            return Err(HostError::ValidationFailed("clear rectangle is empty"));
        }
    }
    Ok((!rects.is_empty()).then_some(rects))
}

fn validate_clear_flags(flags: D3D12_CLEAR_FLAGS) -> HostResult<()> {
    let known = D3D12_CLEAR_FLAG_DEPTH.0 | D3D12_CLEAR_FLAG_STENCIL.0;
    if flags.0 == 0 || flags.0 & !known != 0 {
        return Err(HostError::ValidationFailed(
            "depth-stencil clear flags are invalid",
        ));
    }
    Ok(())
}

fn validate_dispatch(counts: [u32; 3]) -> HostResult<()> {
    if counts.contains(&0) {
        return Err(HostError::ValidationFailed(
            "dispatch thread-group counts must be nonzero",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_FLOAT, DXGI_SAMPLE_DESC,
    };

    #[test]
    fn recording_state_guards_open_and_closed_lists() {
        assert!(RecordingState::new().require_open().is_ok());
        assert!(RecordingState::new().require_closed().is_err());

        let closed = RecordingState::Closed;
        assert!(closed.require_closed().is_ok());
        assert!(matches!(
            closed.require_open(),
            Err(HostError::InvalidState("command list is closed"))
        ));
    }

    #[test]
    fn allocator_reset_requires_closure_and_completed_gpu_work() {
        assert!(validate_allocator_reset(RecordingState::Open, None, false).is_err());
        assert!(validate_allocator_reset(RecordingState::Closed, None, false).is_ok());
        assert!(validate_allocator_reset(RecordingState::Closed, Some(true), false).is_ok());
        assert!(matches!(
            validate_allocator_reset(RecordingState::Closed, Some(false), false),
            Err(HostError::InvalidState(
                "command allocator is still in use by the GPU"
            ))
        ));
        assert!(validate_allocator_reset(RecordingState::Closed, None, true).is_err());
    }

    #[test]
    fn buffer_copy_validation_checks_alignment_ranges_and_overflow() {
        assert!(validate_buffer_copy(256, 256, 0, 0, 256).is_ok());
        assert!(validate_buffer_copy(256, 256, 4, 8, 16).is_ok());
        assert!(validate_buffer_copy(256, 256, 1, 0, 4).is_err());
        assert!(validate_buffer_copy(256, 256, 0, 0, 2).is_err());
        assert!(validate_buffer_copy(256, 256, 0, 0, 0).is_err());
        assert!(validate_buffer_copy(256, 256, 252, 0, 8).is_err());
        assert!(validate_buffer_copy(u64::MAX, u64::MAX, u64::MAX - 4, 0, 8).is_err());
    }

    #[test]
    fn vertex_buffer_validation_checks_slots_alignment_bounds_and_zero_values() {
        assert!(validate_vertex_buffer_slots(0, 0).is_ok());
        assert!(validate_vertex_buffer_slots(31, 1).is_ok());
        assert!(validate_vertex_buffer_slots(31, 2).is_err());
        assert!(validate_vertex_buffer_slots(32, 0).is_err());
        assert!(validate_vertex_buffer_slots(u32::MAX, 0).is_err());

        assert!(validate_vertex_buffer_view(256, 0, 60, 20).is_ok());
        assert!(validate_vertex_buffer_view(256, 4, 60, 20).is_ok());
        assert!(validate_vertex_buffer_view(256, 0, 0, 20).is_err());
        assert!(validate_vertex_buffer_view(256, 0, 60, 0).is_err());
        assert!(validate_vertex_buffer_view(256, 2, 60, 20).is_err());
        assert!(validate_vertex_buffer_view(256, 252, 8, 20).is_err());
        assert!(validate_vertex_buffer_view(u64::MAX, u64::MAX - 3, 8, 20).is_err());
    }

    #[test]
    fn transition_validation_checks_subresource_bounds() {
        assert!(validate_transition_subresource(4, 0).is_ok());
        assert!(validate_transition_subresource(4, 3).is_ok());
        assert!(validate_transition_subresource(4, 4).is_err());
        assert!(validate_transition_subresource(0, 0).is_err());
        assert!(
            validate_transition_subresource(4, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES).is_ok()
        );
    }

    #[test]
    fn placed_footprint_validation_checks_buffer_bounds_and_overflow() {
        let desc = buffer_desc(256);
        let footprint = placed_footprint(256);
        assert!(validate_placed_footprint(&desc, footprint).is_ok());

        let mut invalid = footprint;
        invalid.Offset = 2;
        invalid.Footprint.RowPitch = 255;
        assert!(validate_placed_footprint(&desc, invalid).is_err());

        let mut invalid = footprint;
        invalid.Footprint.Format = DXGI_FORMAT_UNKNOWN;
        assert!(validate_placed_footprint(&desc, invalid).is_err());

        let mut invalid = footprint;
        invalid.Footprint.Depth = 2;
        assert!(validate_placed_footprint(&desc, invalid).is_err());

        let mut invalid = footprint;
        invalid.Footprint.RowPitch = u32::MAX;
        invalid.Footprint.Height = u32::MAX;
        invalid.Footprint.Depth = u32::MAX;
        assert!(validate_placed_footprint(&desc, invalid).is_err());
    }

    #[test]
    fn placed_buffer_footprint_can_describe_a_texture_copy() {
        let desc = buffer_desc(256 * 128 * 4);
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 256,
                Height: 128,
                Depth: 1,
                RowPitch: 256 * 4,
            },
        };
        assert!(validate_placed_footprint(&desc, footprint).is_ok());
        assert!(
            validate_texture_copy(
                desc,
                HostTextureCopyKind::Placed(footprint),
                [0, 0, 0],
                texture_desc(),
                HostTextureCopyKind::Subresource(0),
                None,
            )
            .is_ok()
        );

        let mut invalid = footprint;
        invalid.Footprint.Height = 129;
        assert!(validate_placed_footprint(&desc, invalid).is_err());
    }

    #[test]
    fn texture_copy_validation_uses_mip_extents_and_destination_offsets() {
        let desc = texture_desc();
        let location = HostTextureCopyKind::Subresource(0);
        assert_eq!(
            copy_extent(desc, location).unwrap(),
            TextureExtent {
                width: 256,
                height: 128,
                depth: 1
            }
        );
        assert_eq!(
            copy_extent(desc, HostTextureCopyKind::Subresource(1)).unwrap(),
            TextureExtent {
                width: 128,
                height: 64,
                depth: 1
            }
        );
        assert!(validate_texture_copy(desc, location, [0, 0, 0], desc, location, None).is_ok());
        assert!(validate_texture_copy(desc, location, [1, 0, 0], desc, location, None).is_err());
        assert!(
            validate_texture_copy(
                desc,
                location,
                [225, 0, 0],
                desc,
                location,
                Some(D3D12_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: 32,
                    bottom: 32,
                    back: 1,
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn texture_copy_validation_rejects_bad_locations_and_boxes() {
        let desc = texture_desc();
        let location = HostTextureCopyKind::Subresource(0);
        let empty = D3D12_BOX {
            left: 1,
            top: 0,
            front: 0,
            right: 1,
            bottom: 1,
            back: 1,
        };
        assert!(
            validate_texture_copy(desc, location, [0, 0, 0], desc, location, Some(empty)).is_err()
        );
        assert!(copy_extent(buffer_desc(256), location).is_err());

        let mut incompatible = texture_desc();
        incompatible.Format = DXGI_FORMAT_R32_FLOAT;
        assert!(
            validate_texture_copy(desc, location, [0, 0, 0], incompatible, location, None).is_err()
        );
    }

    #[test]
    fn clear_dispatch_and_descriptor_validation_is_cpu_only() {
        assert!(validate_clear_flags(D3D12_CLEAR_FLAG_DEPTH).is_ok());
        assert!(validate_clear_flags(D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL).is_ok());
        assert!(validate_clear_flags(D3D12_CLEAR_FLAGS(0)).is_err());
        assert!(validate_clear_flags(D3D12_CLEAR_FLAGS(4)).is_err());
        assert!(validate_dispatch([1, 1, 1]).is_ok());
        assert!(validate_dispatch([1, 0, 1]).is_err());
        assert!(checked_descriptor_handle(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0 }).is_err());
        assert!(
            checked_clear_rects(Some(&[RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 1,
            }]))
            .is_err()
        );
        assert!(checked_clear_rects(Some(&[])).unwrap().is_none());
    }

    fn buffer_desc(width: u64) -> D3D12_RESOURCE_DESC {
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

    fn texture_desc() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 128,
            DepthOrArraySize: 1,
            MipLevels: 0,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    fn placed_footprint(row_pitch: u32) -> D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: windows::Win32::Graphics::Direct3D12::D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 256,
                Height: 1,
                Depth: 1,
                RowPitch: row_pitch,
            },
        }
    }
}
