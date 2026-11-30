//! A minimal owned host D3D12 fence with CPU waiting.

#![cfg(windows)]

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Device, ID3D12Fence};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use crate::host::{HostError, HostResult};

struct Event(HANDLE);

impl Event {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: default security attributes and an unnamed event require no
        // caller-owned buffers; the returned handle is owned by this guard.
        let handle = unsafe { CreateEventW(None, true, false, None)? };
        Ok(Self(handle))
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: this guard owns a valid event handle and drops it exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A live host D3D12 fence.
pub struct HostFence {
    device: ID3D12Device,
    fence: ID3D12Fence,
}

impl HostFence {
    pub(crate) fn new(device: &ID3D12Device, initial_value: u64) -> HostResult<Self> {
        // SAFETY: `device` is live and the initial value/flags are plain data.
        let fence: ID3D12Fence =
            unsafe { device.CreateFence(initial_value, D3D12_FENCE_FLAG_NONE)? };
        Ok(Self {
            device: device.clone(),
            fence,
        })
    }

    pub(crate) fn is_from_device(&self, device: &ID3D12Device) -> bool {
        self.device.as_raw() == device.as_raw()
    }

    /// Returns the underlying `ID3D12Fence`.
    #[must_use]
    pub fn raw(&self) -> &ID3D12Fence {
        &self.fence
    }

    /// Returns the fence's latest completed value.
    #[must_use]
    pub fn completed_value(&self) -> u64 {
        // SAFETY: the fence interface is live.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// Signals the fence from the CPU.
    pub fn signal(&self, value: u64) -> HostResult<()> {
        // SAFETY: the fence interface is live.
        unsafe { self.fence.Signal(value)? };
        Ok(())
    }

    /// Blocks the calling CPU thread until the fence reaches `value`.
    ///
    /// Each wait owns a separate event, so concurrent waits on the same fence
    /// do not share event state. A wait whose value is already complete returns
    /// immediately.
    pub fn wait(&self, value: u64) -> HostResult<()> {
        if self.completed_value() >= value {
            return Ok(());
        }
        let event = Event::new()?;
        // SAFETY: the fence is live and the event handle remains valid until
        // this call registers it; the event guard owns the handle afterward.
        unsafe { self.fence.SetEventOnCompletion(value, event.0)? };
        // SAFETY: the event is live and `INFINITE` waits without a timeout.
        let status = unsafe { WaitForSingleObject(event.0, INFINITE) };
        if status != WAIT_OBJECT_0 {
            return Err(HostError::WaitFailed(status.0));
        }
        Ok(())
    }
}
