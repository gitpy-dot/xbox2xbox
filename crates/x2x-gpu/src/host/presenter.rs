//! Single-plane copy presentation. Format families and buffer rotation follow
//! VIctory-7900XTX, victory-gpu/src/host.rs (Marvisak and contributors).
//! SPDX-License-Identifier: GPL-3.0-or-later

use super::{HostCommandList, HostDevice, HostError, HostQueue, HostResource, HostResult};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::{
    Direct3D12::*,
    Dxgi::{Common::*, *},
};
use windows::core::Interface;

type Shape = (u32, u32, DXGI_FORMAT);

fn shape(d: &D3D12_RESOURCE_DESC) -> HostResult<Shape> {
    if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.DepthOrArraySize != 1
        || d.MipLevels != 1
        || d.SampleDesc.Count != 1
        || d.SampleDesc.Quality != 0
        || d.Width == 0
        || d.Height == 0
        || d.Width > u64::from(u32::MAX)
    {
        return Err(HostError::Unsupported(
            "presentation requires one non-MSAA 2D subresource",
        ));
    }
    let format = match d.Format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return Err(HostError::Unsupported("unsupported swap-chain format")),
    };
    Ok((d.Width as u32, d.Height, format))
}

/// Synchronous single-plane presenter. Submit rendering to its direct queue
/// or synchronize the producing queue before presenting a texture.
pub struct HostPresenter {
    chain: Option<(IDXGISwapChain3, Shape)>,
    queue: HostQueue,
    device: ID3D12Device,
    hwnd: HWND,
    retry: Option<Instant>,
}

impl HostPresenter {
    /// Bind to a window owned by the caller, which must outlive this presenter.
    pub fn new(device: &HostDevice, hwnd: HWND) -> HostResult<Self> {
        if hwnd.0.is_null() {
            return Err(HostError::ValidationFailed("null presentation window"));
        }
        Ok(Self {
            chain: None,
            queue: device.create_queue(D3D12_COMMAND_LIST_TYPE_DIRECT)?,
            device: device.raw().clone(),
            hwnd,
            retry: None,
        })
    }

    /// Direct queue used for the final copy and DXGI presentation.
    pub fn queue(&self) -> &HostQueue {
        &self.queue
    }

    fn configure(&mut self, requested: Shape) -> HostResult<()> {
        let (width, height, format) = requested;
        if let Some((chain, current)) = &mut self.chain {
            if *current == requested {
                return Ok(());
            }
            // SAFETY: each copy completes and drops its buffer before returning.
            unsafe {
                chain.ResizeBuffers(2, width, height, format, DXGI_SWAP_CHAIN_FLAG(0))?;
            }
            *current = requested;
        } else {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            // SAFETY: live direct queue and caller-owned HWND, descriptor borrowed synchronously.
            let chain: IDXGISwapChain3 = unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
                factory
                    .CreateSwapChainForHwnd(
                        self.queue.raw(),
                        self.hwnd,
                        &desc,
                        None,
                        None::<&IDXGIOutput>,
                    )?
                    .cast()?
            };
            self.chain = Some((chain, requested));
        }
        Ok(())
    }

    /// Copy an available texture and restore its caller-supplied current state.
    pub fn present(
        &mut self,
        source: &HostResource,
        state: D3D12_RESOURCE_STATES,
    ) -> HostResult<()> {
        if !source.is_from_device(&self.device) {
            return Err(HostError::ValidationFailed("presentation device mismatch"));
        }
        let requested = shape(source.desc())?;
        if self.retry.is_some_and(|t| Instant::now() < t) {
            return Err(HostError::InvalidState("swap chain retry deferred"));
        }
        if let Err(err) = self.configure(requested) {
            self.retry = Some(Instant::now() + Duration::from_secs(1));
            return Err(err);
        }
        self.retry = None;
        let (chain, _) = self
            .chain
            .as_ref()
            .ok_or(HostError::InvalidState("missing swap chain"))?;
        // SAFETY: the configured chain owns its current back buffer.
        let back: ID3D12Resource = unsafe { chain.GetBuffer(chain.GetCurrentBackBufferIndex())? };
        let mut list = HostCommandList::new(&self.device, D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let transition = |resource: &ID3D12Resource, before, after| {
            if before == after {
                return;
            }
            let barrier = present_transition_barrier(resource, before, after);
            // SAFETY: both resources remain live until the submitted copy completes.
            unsafe {
                list.raw().ResourceBarrier(std::slice::from_ref(&barrier));
            }
            release_present_transition_barrier(barrier);
        };
        transition(source.raw(), state, D3D12_RESOURCE_STATE_COPY_SOURCE);
        transition(
            &back,
            D3D12_RESOURCE_STATE_PRESENT,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        // SAFETY: shape validation and swap-chain configuration guarantee compatible
        // resources, matching extents and exactly one subresource on both sides.
        unsafe {
            list.raw().CopyResource(&back, source.raw());
        }
        transition(
            &back,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_PRESENT,
        );
        transition(source.raw(), D3D12_RESOURCE_STATE_COPY_SOURCE, state);
        list.close()?;
        self.queue
            .execute_command_lists(std::slice::from_mut(&mut list))?;
        list.wait_for_completion()?;
        // SAFETY: the current back buffer is in PRESENT and its copy completed.
        unsafe {
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}
pub(super) fn present_transition_barrier(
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

pub(super) fn release_present_transition_barrier(barrier: D3D12_RESOURCE_BARRIER) {
    // SAFETY: the union contains the transition variant created above, and
    // extracting it once releases the cloned COM reference after recording.
    let transition = unsafe { std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition) };
    drop(std::mem::ManuallyDrop::into_inner(transition.pResource));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_requires_a_copy_compatible_single_plane() {
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 320,
            Height: 180,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Format: DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            ..Default::default()
        };
        assert_eq!(
            shape(&desc).expect("compatible format"),
            (320, 180, DXGI_FORMAT_R8G8B8A8_UNORM)
        );
        desc.SampleDesc.Count = 4;
        assert!(shape(&desc).is_err());
        desc.SampleDesc.Count = 1;
        desc.MipLevels = 2;
        assert!(shape(&desc).is_err());
        desc.MipLevels = 1;
        desc.Format = DXGI_FORMAT_D32_FLOAT;
        assert!(shape(&desc).is_err());
    }
}
