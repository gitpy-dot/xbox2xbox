//! A minimal owned host D3D12 command queue.

#![cfg(windows)]

use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_QUEUE_DESC, ID3D12CommandList, ID3D12CommandQueue,
    ID3D12Device,
};

use crate::fence::HostFence;
use crate::host::{HostError, HostResult};
use crate::list::HostCommandList;
use crate::memory_telemetry::{BudgetQuery, MemoryTelemetry, QueueKind};

/// A live host D3D12 command queue.
pub struct HostQueue {
    device: ID3D12Device,
    list_type: D3D12_COMMAND_LIST_TYPE,
    queue: ID3D12CommandQueue,
    telemetry: Arc<MemoryTelemetry>,
    budget: BudgetQuery,
}

impl HostQueue {
    pub(crate) fn new(
        device: &ID3D12Device,
        list_type: D3D12_COMMAND_LIST_TYPE,
        telemetry: Arc<MemoryTelemetry>,
        budget: BudgetQuery,
    ) -> HostResult<Self> {
        let description = D3D12_COMMAND_QUEUE_DESC {
            Type: list_type,
            ..Default::default()
        };
        // SAFETY: `device` is live and `description` remains valid for the
        // synchronous `CreateCommandQueue` call.
        let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&description)? };
        Ok(Self {
            device: device.clone(),
            list_type,
            queue,
            telemetry,
            budget,
        })
    }

    /// Returns the underlying `ID3D12CommandQueue`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// Submits closed command lists and records their GPU completion fences.
    ///
    /// Every list must have been created by the same [`crate::host::HostDevice`]
    /// and have a type compatible with this queue. Mutable access lets the queue
    /// associate each allocator with the fence signal that follows execution;
    /// callers can then wait or reset without guessing whether the GPU is done.
    pub fn execute_command_lists(&self, lists: &mut [HostCommandList]) -> HostResult<()> {
        if lists.is_empty() {
            return Ok(());
        }
        u32::try_from(lists.len()).map_err(|_| HostError::TooManyCommandLists(lists.len()))?;
        for (index, list) in lists.iter().enumerate() {
            if !list.is_from_device(&self.device) {
                return Err(HostError::ValidationFailed(
                    "command list belongs to another device",
                ));
            }
            if list.list_type() != self.list_type {
                return Err(HostError::ValidationFailed(
                    "command list type does not match the queue",
                ));
            }
            if !list.is_closed() {
                return Err(HostError::CommandListOpen(index));
            }
        }
        let values: Vec<_> = lists
            .iter_mut()
            .map(HostCommandList::prepare_submission)
            .collect::<HostResult<_>>()?;
        let commands: Vec<Option<ID3D12CommandList>> = lists
            .iter()
            .map(|list| Some(list.as_command_list().clone()))
            .collect();

        // SAFETY: the queue is live, every command list was closed, and the
        // slice and cloned COM references remain alive for the synchronous call.
        unsafe { self.queue.ExecuteCommandLists(&commands) };
        for index in 0..lists.len() {
            if let Err(error) = lists[index].finish_submission(&self.queue, values[index]) {
                // Execution already included every remaining list. Without a
                // signal, their allocator completion can never be proven.
                for remaining in &mut lists[index + 1..] {
                    remaining.abandon_submission();
                }
                return Err(error);
            }
        }
        let kind = QueueKind::from_list_type(self.list_type);
        self.telemetry
            .log_probe_if_due(&format!("submit {}", kind.name()), || (self.budget)());
        Ok(())
    }

    /// Enqueues a GPU-side fence signal at `value`.
    pub fn signal(&self, fence: &HostFence, value: u64) -> HostResult<()> {
        if !fence.is_from_device(&self.device) {
            return Err(HostError::ValidationFailed(
                "fence belongs to another device",
            ));
        }
        // SAFETY: both the queue and fence are live host objects.
        unsafe { self.queue.Signal(fence.raw(), value)? };
        Ok(())
    }

    /// Enqueues a GPU-side wait until `fence` reaches `value`.
    pub fn wait(&self, fence: &HostFence, value: u64) -> HostResult<()> {
        if !fence.is_from_device(&self.device) {
            return Err(HostError::ValidationFailed(
                "fence belongs to another device",
            ));
        }
        // SAFETY: both the queue and fence are live host objects.
        unsafe { self.queue.Wait(fence.raw(), value)? };
        Ok(())
    }
}
