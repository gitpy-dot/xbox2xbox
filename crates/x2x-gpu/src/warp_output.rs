//! Optional WARP-only diagnostic for full clears of the presented base plane.
//! Does not synthesize missing draws or present an unrelated resource.
//! SPDX-License-Identifier: GPL-3.0-or-later

use crate::console_descriptor::{RTV_TAG, RtvRecord};
use crate::console_resource::{ResourceDesc, plane_info};
use crate::dxgi::HostOptions;
use crate::host::{HostDevice, HostError, HostPresenter, HostResult};
use crate::host_resource::HostResource;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};

static WINDOW: AtomicUsize = AtomicUsize::new(0);

/// Track a title window only on explicit opt-in to the software path.
pub fn attach(hwnd: usize) {
    if ["X2X_D3D12_WARP", "X2X_WARP_CLEAR"]
        .iter()
        .all(|key| std::env::var_os(key).as_deref() == Some(std::ffi::OsStr::new("1")))
    {
        WINDOW.store(hwnd, Ordering::Release);
    }
}

/// Ignore destruction of unrelated windows.
pub fn detach(hwnd: usize) {
    let _ = WINDOW.compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    WINDOW.load(Ordering::Acquire) != 0
}

pub(crate) fn clear_target(handle: u64) -> u64 {
    if handle == 0 {
        return 0;
    }
    // SAFETY: ClearRenderTargetView receives a live CPU descriptor slot.
    // Copy it now, before the title may overwrite the descriptor.
    let view = unsafe { (handle as *const RtvRecord).read_unaligned() };
    if view.tag != RTV_TAG {
        return 0;
    }
    let Some((id, desc)) = plane_info(view.resource) else {
        return 0;
    };
    if view.described != 0
        && (view.desc[1] != 4
            || view.desc[2] != 0
            || view.desc[3] != 0
            || (view.desc[0] != 0 && view.desc[0] != desc.format as u32))
    {
        return 0;
    }
    id
}

struct Output {
    window: usize,
    presenter: HostPresenter,
    target: Option<HostResource>,
    device: HostDevice,
}

impl Output {
    fn new(window: usize) -> HostResult<Self> {
        let device = HostDevice::create(HostOptions {
            warp: true,
            ..Default::default()
        })?;
        if !device.adapter().software {
            return Err(HostError::InvalidState("WARP required"));
        }
        let presenter = HostPresenter::new(&device, HWND(window as *mut _))?;
        tracing::info!(adapter=%device.adapter().name,"WARP clear-only output");
        Ok(Self {
            window,
            presenter,
            target: None,
            device,
        })
    }

    fn render(&mut self, desc: ResourceDesc, color: [f32; 4]) -> HostResult<()> {
        let format = DXGI_FORMAT(desc.format);
        if desc.dimension != 3
            || desc.depth_or_array_size != 1
            || desc.mip_levels != 1
            || desc.sample.count != 1
            || desc.sample.quality != 0
            || !(1..=8192).contains(&desc.width)
            || !(1..=8192).contains(&desc.height)
            || !matches!(desc.format, 10 | 24 | 28 | 87)
        {
            return Err(HostError::Unsupported("WARP clear plane shape or format"));
        }
        if self.target.as_ref().is_none_or(|t| {
            let d = t.desc();
            (d.Width, d.Height, d.Format) != (desc.width, desc.height, format)
        }) {
            self.target = Some(self.device.create_committed_resource(
                D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                Default::default(),
                D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: desc.width,
                    Height: desc.height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
            )?);
        }
        let target = self
            .target
            .as_ref()
            .ok_or(HostError::InvalidState("missing WARP target"))?;
        let heap = self
            .device
            .create_descriptor_heap(D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })?;
        heap.create_rtv(0, target, None)?;
        let mut list = self
            .device
            .create_command_list(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        list.clear_render_target_view(&heap, 0, color, None)?;
        list.close()?;
        self.presenter
            .queue()
            .execute_command_lists(std::slice::from_mut(&mut list))?;
        list.wait_for_completion()?;
        self.presenter
            .present(target, D3D12_RESOURCE_STATE_RENDER_TARGET)
    }
}

thread_local! {
    static OUTPUT: RefCell<Option<Output>> = const { RefCell::new(None) };
}

pub(crate) fn show(desc: ResourceDesc, color: [f32; 4]) {
    let window = WINDOW.load(Ordering::Acquire);
    if window == 0 {
        return;
    }
    let result = OUTPUT.with(|slot| -> HostResult<bool> {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return Ok(false);
        };
        if slot.as_ref().is_none_or(|out| out.window != window) {
            *slot = Some(Output::new(window)?);
        }
        if let Some(output) = slot.as_mut() {
            output.render(desc, color)?;
            return Ok(true);
        }
        Ok(false)
    });
    if let Err(error) = result {
        tracing::warn!(%error,"disabling WARP clear output for this window");
        detach(window);
    } else if matches!(result, Ok(true)) {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let frames = COUNT.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if frames.is_power_of_two() {
            tracing::info!(frames, "WARP clear-only DXGI Present completed");
        }
    }
}
