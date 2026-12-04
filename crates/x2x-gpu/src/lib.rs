//! CPU-checkable D3D12.X contracts and explicit Windows host primitives.
//!
//! This crate models object identities/vtables, console budgets, descriptor
//! heaps/views, root signatures, indirect bounds, command memory, sparse title
//! memory, renderer-port aliases/marks, relay/landing and shader cache entries.
//! Those contract models are CPU-only and use synthetic data in their tests.
//! In particular [`port::SectionAlias`] is an address translation/identity
//! model; [`port_view`] supplies the real Windows second view of a section,
//! but opening it as a D3D12 heap remains host-resource work.
//!
//! On Windows, [`dxgi`] provides adapter discovery and selection, while
//! [`host::HostDevice`] explicitly creates a host `ID3D12Device` with owned
//! [`queue::HostQueue`], [`list::HostCommandList`], [`fence::HostFence`],
//! [`host_resource::HostHeap`], [`host_resource::HostResource`],
//! [`host_descriptor::HostDescriptorHeap`] and [`host_pipeline::HostPipelineState`]
//! wrappers. Constructing those objects is opt-in; no module initialization
//! touches hardware. CPU tests exercise only synthetic descriptions and
//! arithmetic. An ignored smoke test additionally requires `X2X_GPU_SMOKE=1`
//! before it will create a device.
//!
//! Host pipeline states accept explicitly supplied host bytecode and an
//! already-created root signature; this layer does not translate console
//! shaders. [`device`] supplies the raw console COM device identity, base
//! object methods and typed missing slots without constructing a host device.
//! World rendering and hardware behavior are neither executed nor claimed by
//! default tests.
//!
//! The raw COM ABI and CPU contracts are ported from VIctory-7900XTX's
//! `victory-gpu` under GPL-3.0-or-later. Original authorship and provenance are
//! retained in the corresponding modules; synthetic tests use no game data.

pub mod budget_gate;
pub mod cache;
pub(crate) mod clock;
pub mod command_memory;
pub mod console;
pub(crate) mod console_descriptor;
pub(crate) mod console_fence;
pub(crate) mod console_list;
pub(crate) mod console_pipeline;
pub(crate) mod console_query;
pub(crate) mod console_queue;
pub(crate) mod console_resource;
pub use console_resource::use_console_resource_allocator;
pub mod console_root;
pub(crate) mod console_signature;
pub mod descriptor;
pub mod device;
pub mod dxgi;
pub mod error;
pub(crate) mod frame;
pub mod indirect;
pub mod memory_telemetry;
pub mod object;
pub mod pipeline;
pub mod port;
pub mod port_view;
pub mod relay;
pub mod root;
pub mod small_pool;
pub mod title_memory;

#[cfg(windows)]
pub mod fence;
#[cfg(windows)]
pub mod host;
#[cfg(windows)]
pub mod host_descriptor;
#[cfg(windows)]
pub mod host_pipeline;
#[cfg(windows)]
pub mod host_resource;
#[cfg(windows)]
pub mod host_root;
#[cfg(windows)]
pub mod list;
#[cfg(windows)]
pub mod queue;
#[cfg(windows)]
pub mod warp_output;

#[cfg(windows)]
pub use dxgi::enumerate_adapters;
pub use dxgi::{AdapterInfo, AdapterSelection, HostOptions, select_adapter};
pub use error::{GpuError, Result};
#[cfg(windows)]
pub use fence::HostFence;
#[cfg(windows)]
pub use host::{HostDevice, HostError, HostResult};
#[cfg(windows)]
pub use host_descriptor::{HostDescriptorHeap, HostDescriptorKind, HostDescriptorLayout};
#[cfg(windows)]
pub use host_pipeline::HostPipelineState;
#[cfg(windows)]
pub use host_resource::{HostHeap, HostResource, ResourceOrigin};
#[cfg(windows)]
pub use host_root::{HostRootSignature, serialize_root_signature};
#[cfg(windows)]
pub use list::{HostCommandList, HostResourceBarrier, HostTextureCopyLocation};
#[cfg(windows)]
pub use queue::HostQueue;
