//! Console command allocators and command-list ABI contracts.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI and vtable layouts are ported from VIctory-7900XTX's
//! `victory-gpu::list` (Marvisak and contributors) under GPL-3.0-or-later.
//! Original authorship and copyright remain with the original authors.
//! Lists retain the console layout and list-owned upload memory.
//!
//! Command recording here is CPU-only: each accepted call is validated the way
//! the reference validates it and appended to a bounded per-list log of
//! opcode, name and scalar arguments. Queue submissions retain a generation
//! across reset. The WARP diagnostic consumes full base-plane clears only.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::console_resource::PlacedFootprint;
use crate::object::{self, E_INVALIDARG, HResult, Iid, Object, ObjectKind, S_OK, Table, This};

const PAGEABLE_IIDS: [Iid; 3] = [
    object::guid(
        0x63ee_58fb,
        0x1268,
        0x4835,
        [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6],
    ),
    object::guid(
        0x905d_b94b,
        0xa00c,
        0x4140,
        [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57],
    ),
    object::guid(
        0xc4fe_c28f,
        0x7966,
        0x4e95,
        [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8],
    ),
];

pub(crate) const ALLOCATOR_IIDS: [Iid; 4] = [
    object::guid(
        0x6102_dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

pub(crate) const LIST_IIDS: [Iid; 10] = [
    object::guid(
        0x7116_d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    object::guid(
        0x5b16_0d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    object::guid(
        0x5531_03fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    object::guid(
        0x38c3_e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    object::guid(
        0x6fda_83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    object::guid(
        0x8754_318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    object::guid(
        0x5505_0859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    object::guid(
        0xc382_7890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// Scalar words a recorded command keeps. Larger shapes only lose detail,
/// never validity: every accepted call fits its scalars in this many words.
const ARGS: usize = 8;

/// Commands one recording keeps before it stops recording (a frame of the
/// title is ~36 000 calls). The cap bounds a list that the title never
/// resets; the overflow is logged once.
const RECORD_LIMIT: usize = 1 << 16;

/// One command a list (or allocator) accepted: its slot in the older list
/// layout (the canonical console numbering), the reference method name, and
/// its scalar arguments in argument order.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Command {
    pub(crate) slot: u16,
    pub(crate) name: &'static str,
    pub(crate) args: [u64; ARGS],
}

/// Set by the first recording that hits [`RECORD_LIMIT`], so the warning is
/// not repeated for every further call of the same run.
static RECORDING_FULL: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
    commands: Mutex<Arc<Vec<Command>>>,
}

/// The prefix read by the title's inlined command checks.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    put: [u64; 5],
    reserved: [u32; 64],
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    newer: [u32; 256],
    uploads: Mutex<Vec<Vec<u8>>>,
    /// The recording of the current open list, cleared by `Reset`.
    commands: Mutex<Arc<Vec<Command>>>,
    closed: AtomicBool,
}

const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);
const _: () = assert!(offset_of!(List, uploads) >= 0x960);

fn list_ref(this: This) -> &'static List {
    // SAFETY: called only through this object's vtable with its live pointer.
    unsafe { &*this.cast::<List>() }
}

/// Snapshot scalar arguments while the submitting caller still owns the list.
/// Pointer-valued words are opaque identifiers, never deferred borrows.
pub(crate) fn submitted(this: This) -> Option<Arc<Vec<Command>>> {
    if this.is_null() {
        return None;
    }
    // SAFETY: ExecuteCommandLists supplies live COM interfaces. Check the
    // vtable before accessing fields beyond their common pointer prefix.
    let table = unsafe { this.cast::<*const *const ()>().read() };
    if table != LIST_FUNCTIONS.0.as_ptr() && table != NEWER_LIST_FUNCTIONS.0.as_ptr() {
        return None;
    }
    Some(
        list_ref(this)
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone(),
    )
}

fn clear_recording(log: &Mutex<Arc<Vec<Command>>>) {
    let mut commands = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(unique) = Arc::get_mut(&mut commands) {
        unique.clear();
    } else {
        // A queue behind a fence still owns the previous generation.
        *commands = Arc::default();
    }
}

/// Appends one accepted command to a recording, or reports the cap once.
fn push(log: &Mutex<Arc<Vec<Command>>>, slot: usize, name: &'static str, args: [u64; ARGS]) {
    let mut commands = log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if commands.len() >= RECORD_LIMIT {
        if !RECORDING_FULL.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                limit = RECORD_LIMIT,
                "a command recording is full; further commands are not recorded"
            );
        }
        return;
    }
    Arc::make_mut(&mut commands).push(Command {
        slot: slot as u16,
        name,
        args,
    });
}

fn record(this: This, slot: usize, name: &'static str, args: [u64; ARGS]) {
    if this.is_null() {
        return;
    }
    push(&list_ref(this).commands, slot, name, args);
}

/// A command whose required argument is absent: the reference would do
/// nothing for it, and recording it would claim work that never happened.
fn rejected(name: &'static str, argument: &'static str) {
    tracing::warn!(
        command = name,
        argument,
        "command not recorded: a required argument is missing"
    );
}

/// Two 32-bit values in one recorded word, low half first.
fn pair(low: u32, high: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}
const _: () = assert!(std::mem::size_of::<Barrier>() == 32);

/// A rectangle as titles pass it (`D3D12_RECT`).
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// An index buffer view as titles pass it.
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// A vertex buffer view as titles pass it.
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

/// A viewport as titles pass it (`D3D12_VIEWPORT`).
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct Viewport {
    top_left_x: f32,
    top_left_y: f32,
    width: f32,
    height: f32,
    min_depth: f32,
    max_depth: f32,
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: PlacedFootprint,
}
const _: () =
    assert!(std::mem::size_of::<CopyLocation>() == std::mem::size_of::<PlacedFootprint>() + 16);

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
        commands: Mutex::default(),
    });
    object::hand_out(
        ObjectKind::Allocator.index(),
        allocator,
        iid,
        &ALLOCATOR_IIDS,
        out,
    )
}

pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    new_list(kind, allocator, pipeline, iid, out)
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListDesc {
    pub kind: u32,
    pub flags: u32,
    pub nodes: u32,
    pub barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    new_list(desc.kind, allocator, pipeline, iid, out)
}

fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let _ = pipeline;
    let list = boxed(kind, crate::device::newer());
    object::hand_out(ObjectKind::List.index(), list, iid, &LIST_IIDS, out)
}

fn boxed(kind: u32, newer: bool) -> Box<List> {
    let table = if newer {
        &NEWER_LIST_FUNCTIONS
    } else {
        &LIST_FUNCTIONS
    };
    Box::new(List {
        object: Object::new(table),
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Mutex::new(Vec::new()),
        commands: Mutex::default(),
        closed: AtomicBool::new(false),
    })
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Allocator.index(),
        iid,
        object::is(iid, &ALLOCATOR_IIDS).then_some(this),
        out,
    )
}

extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}

extern "system" fn allocator_reset(this: This) -> HResult {
    // SAFETY: `this` is one of our allocators.
    let allocator = unsafe { &*this.cast::<Allocator>() };
    tracing::debug!(kind = allocator.kind, "command allocator reset");
    clear_recording(&allocator.commands);
    S_OK
}

/// The console allocator's slot 9: the allocation callback, which the layer
/// does not need. Accepting it records the call so the run's shape is visible.
extern "system" fn ignore(this: This) -> HResult {
    if this.is_null() {
        return S_OK;
    }
    // SAFETY: `this` is one of our allocators when non-null.
    push(
        &unsafe { &*this.cast::<Allocator>() }.commands,
        9,
        "ignore",
        [0; ARGS],
    );
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::List.index(),
        iid,
        object::is(iid, &LIST_IIDS).then_some(this),
        out,
    )
}

extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}

extern "system" fn list_type(this: This) -> u32 {
    list_ref(this).kind
}

extern "system" fn close(this: This) -> HResult {
    list_ref(this).closed.store(true, Ordering::Release);
    S_OK
}

/// `Reset` starts a new recording: upload memory and the command log of the
/// previous recording go, as the console's allocator would free its memory.
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HResult {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let list = list_ref(this);
    let _ = pipeline;
    list.uploads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    clear_recording(&list.commands);
    let was_closed = list.closed.load(Ordering::Acquire);
    list.closed.store(false, Ordering::Release);
    tracing::debug!(was_closed, "command list reset");
    S_OK
}

extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HResult {
    reset(this, allocator, pipeline)
}

extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    if this.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(alignment) = usize::try_from(alignment) else {
        return std::ptr::null_mut();
    };
    let alignment = alignment.max(16);
    if !alignment.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Ok(size) = usize::try_from(size) else {
        return std::ptr::null_mut();
    };
    let Some(capacity) = size.max(1).checked_add(alignment) else {
        return std::ptr::null_mut();
    };
    let mut block = Vec::new();
    if block.try_reserve_exact(capacity).is_err() {
        return std::ptr::null_mut();
    }
    block.resize(capacity, 0);
    let start = block.as_mut_ptr();
    // SAFETY: capacity includes up to `alignment - 1` bytes before `size`.
    let at = unsafe { start.add(start.align_offset(alignment)) };
    list_ref(this)
        .uploads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(block);
    at
}

/// Resource barriers: kind 0 transitions (subresource, state before and
/// after), kind 1 aliases two resources, kind 2 is a UAV barrier without a
/// resource. The return value is the console's "actions" count (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if this.is_null() {
        return 0;
    }
    if count == 0 {
        record(this, 26, "barrier", [0; ARGS]);
        return 0;
    }
    if barriers.is_null() {
        rejected("barrier", "barriers");
        return 0;
    }
    // SAFETY: the title passes `count` barrier descriptions.
    let entries = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
    for entry in entries {
        record(
            this,
            26,
            "barrier",
            [
                u64::from(entry.kind),
                u64::from(entry.flags),
                entry.first as usize as u64,
                entry.second,
                entry.last,
                0,
                0,
                0,
            ],
        );
    }
    0
}

/// Enhanced barriers `(group count, groups)`: a count of 16-byte groups,
/// each `(type, count, barriers)`. Only the count is observable without a
/// host list.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    if count > 0 && groups.is_null() {
        rejected("barrier_groups", "groups");
        return;
    }
    record(
        this,
        146,
        "barrier_groups",
        [u64::from(count), groups as usize as u64, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    // SAFETY: the title passes four floats or null; null clears the factor.
    let args = match unsafe { factor.as_ref() } {
        Some([a, b, c, d]) => [
            pair(a.to_bits(), b.to_bits()),
            pair(c.to_bits(), d.to_bits()),
            1,
            0,
            0,
            0,
            0,
            0,
        ],
        None => [0; ARGS],
    };
    record(this, 23, "blend_factor", args);
}

extern "system" fn stencil_ref(this: This, reference: u32) {
    record(
        this,
        24,
        "stencil_ref",
        [u64::from(reference), 0, 0, 0, 0, 0, 0, 0],
    );
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil. Rectangles are optional (null clears all).
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    record(
        this,
        51,
        "clear_dsv",
        [
            handle,
            u64::from(flags),
            u64::from(depth.to_bits()),
            pair(u32::from(stencil), count),
            rects as usize as u64,
            0,
            0,
            0,
        ],
    );
}

/// `ClearRenderTargetView(handle, color, count, rects)`: the colour is
/// required by the reference, which returns early without it.
extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    // SAFETY: the title passes four floats or null.
    let Some([a, b, c, d]) = (unsafe { color.as_ref() }) else {
        rejected("clear_rtv", "color");
        return;
    };
    record(
        this,
        52,
        "clear_rtv",
        [
            handle,
            pair(a.to_bits(), b.to_bits()),
            pair(c.to_bits(), d.to_bits()),
            u64::from(count),
            rects as usize as u64,
            {
                #[cfg(windows)]
                if count == 0 && crate::warp_output::enabled() {
                    crate::warp_output::clear_target(handle)
                } else {
                    0
                }
                #[cfg(not(windows))]
                {
                    0
                }
            },
            0,
            0,
        ],
    );
}

/// `ClearUnorderedAccessViewUint(gpu handle, cpu handle, values, count,
/// rects)`. The sample leaves slots 53 and 54 unwired; the console order is
/// the PC vtable's, after the depth and render-target clears.
extern "system" fn clear_unordered_uint(
    this: This,
    gpu: u64,
    cpu: u64,
    values: *const [u32; 4],
    count: u32,
    rects: *const Rect,
) {
    // SAFETY: the title passes four values or null.
    let Some([a, b, c, d]) = (unsafe { values.as_ref() }) else {
        rejected("clear_unordered_uint", "values");
        return;
    };
    record(
        this,
        53,
        "clear_unordered_uint",
        [
            gpu,
            cpu,
            pair(*a, *b),
            pair(*c, *d),
            u64::from(count),
            rects as usize as u64,
            0,
            0,
        ],
    );
}

/// `ClearUnorderedAccessViewFloat`: the float form of the clear above.
extern "system" fn clear_unordered_float(
    this: This,
    gpu: u64,
    cpu: u64,
    values: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    // SAFETY: the title passes four floats or null.
    let Some([a, b, c, d]) = (unsafe { values.as_ref() }) else {
        rejected("clear_unordered_float", "values");
        return;
    };
    record(
        this,
        54,
        "clear_unordered_float",
        [
            gpu,
            cpu,
            pair(a.to_bits(), b.to_bits()),
            pair(c.to_bits(), d.to_bits()),
            u64::from(count),
            rects as usize as u64,
            0,
            0,
        ],
    );
}

extern "system" fn set_pipeline(this: This, pipeline: This) {
    record(
        this,
        25,
        "set_pipeline",
        [pipeline as usize as u64, 0, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
    record(
        this,
        32,
        "heaps",
        [u64::from(count), heaps as usize as u64, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    record(
        this,
        35,
        "compute_table",
        [u64::from(slot), handle, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    record(
        this,
        36,
        "graphics_table",
        [u64::from(slot), handle, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
    record(
        this,
        37,
        "compute_constant",
        [
            u64::from(slot),
            u64::from(value),
            u64::from(offset),
            0,
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn graphics_constant(this: This, slot: u32, value: u32, offset: u32) {
    record(
        this,
        38,
        "graphics_constant",
        [
            u64::from(slot),
            u64::from(value),
            u64::from(offset),
            0,
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn compute_constants(
    this: This,
    slot: u32,
    count: u32,
    values: *const u32,
    offset: u32,
) {
    record(
        this,
        39,
        "compute_constants",
        [
            u64::from(slot),
            u64::from(count),
            values as usize as u64,
            u64::from(offset),
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn graphics_constants(
    this: This,
    slot: u32,
    count: u32,
    values: *const u32,
    offset: u32,
) {
    record(
        this,
        40,
        "graphics_constants",
        [
            u64::from(slot),
            u64::from(count),
            values as usize as u64,
            u64::from(offset),
            0,
            0,
            0,
            0,
        ],
    );
}

/// Root constant buffer, shader resource and unordered access views: all
/// three take a root slot and a GPU address.
extern "system" fn compute_view(this: This, slot: u32, address: u64) {
    record(
        this,
        41,
        "compute_view",
        [u64::from(slot), address, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
    record(
        this,
        42,
        "graphics_view",
        [u64::from(slot), address, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    // SAFETY: the title passes a view or null; null clears the binding.
    let args = match unsafe { view.as_ref() } {
        Some(view) => [
            view.address,
            u64::from(view.size),
            u64::from(view.format),
            1,
            0,
            0,
            0,
            0,
        ],
        None => [0; ARGS],
    };
    record(this, 47, "index_buffer", args);
}

extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    if views.is_null() && count > 0 {
        // The reference treats a null array as "no views" and clears them.
        tracing::debug!(start, count, "vertex buffers cleared with no views");
    }
    record(
        this,
        48,
        "vertex_buffers",
        [
            u64::from(start),
            u64::from(count),
            views as usize as u64,
            0,
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn targets(
    this: This,
    count: u32,
    handles: *const u64,
    one_range: i32,
    depth: *const u64,
) {
    record(
        this,
        50,
        "targets",
        [
            u64::from(count),
            handles as usize as u64,
            u64::from(one_range as u32),
            depth as usize as u64,
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn topology(this: This, topology: u32) {
    record(
        this,
        20,
        "topology",
        [u64::from(topology), 0, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn viewports(this: This, count: u32, viewports: *const Viewport) {
    record(
        this,
        21,
        "viewports",
        [
            u64::from(count),
            viewports as usize as u64,
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn scissors(this: This, count: u32, rects: *const Rect) {
    record(
        this,
        22,
        "scissors",
        [u64::from(count), rects as usize as u64, 0, 0, 0, 0, 0, 0],
    );
}

/// Draw state the console layer has no use for (root signatures come with
/// the pipeline; depth order and shading-rate hints are host policy): any
/// arguments are accepted and recorded, nothing is returned.
extern "system" fn ignored_state(this: This) {
    record(this, 33, "ignored_state", [0; ARGS]);
}

extern "system" fn draw(
    this: This,
    vertices: u32,
    instances: u32,
    first: u32,
    first_instance: u32,
) {
    record(
        this,
        12,
        "draw",
        [
            u64::from(vertices),
            u64::from(instances),
            u64::from(first),
            u64::from(first_instance),
            0,
            0,
            0,
            0,
        ],
    );
}

extern "system" fn draw_indexed(
    this: This,
    indices: u32,
    instances: u32,
    first: u32,
    base: i32,
    first_instance: u32,
) {
    record(
        this,
        13,
        "draw_indexed",
        [
            u64::from(indices),
            u64::from(instances),
            u64::from(first),
            base as i64 as u64,
            u64::from(first_instance),
            0,
            0,
            0,
        ],
    );
}

extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    record(
        this,
        14,
        "dispatch",
        [u64::from(x), u64::from(y), u64::from(z), 0, 0, 0, 0, 0],
    );
}

/// `DispatchX(x, y, z, flags)`: the counts are threads, not groups; the
/// flags only tune console scheduling.
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    record(
        this,
        78,
        "dispatch_x",
        [
            u64::from(x),
            u64::from(y),
            u64::from(z),
            u64::from(flags),
            0,
            0,
            0,
            0,
        ],
    );
}

/// `DispatchMesh(x, y, z)` (the PC method of List6).
extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
    record(
        this,
        127,
        "dispatch_mesh",
        [u64::from(x), u64::from(y), u64::from(z), 0, 0, 0, 0, 0],
    );
}

/// `DispatchMeshX(x, flags, indirect arguments, payload)`: the arguments may
/// live in GPU memory (`indirect` != 0), which a CPU-only layer cannot read.
extern "system" fn dispatch_mesh_x(this: This, x: u32, flags: u64, indirect: u64, payload: u64) {
    if indirect != 0 {
        tracing::warn!(x, "indirect mesh dispatch recorded without its arguments");
    }
    record(
        this,
        98,
        "dispatch_mesh_x",
        [u64::from(x), flags, indirect, payload, 0, 0, 0, 0],
    );
}

extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    if dst.is_null() || src.is_null() {
        rejected("copy_buffer_region", "resource");
        return;
    }
    if dst_offset.checked_add(len).is_none() || src_offset.checked_add(len).is_none() {
        rejected("copy_buffer_region", "range");
        return;
    }
    record(
        this,
        15,
        "copy_buffer_region",
        [
            dst as usize as u64,
            dst_offset,
            src as usize as u64,
            src_offset,
            len,
            0,
            0,
            0,
        ],
    );
}

fn copy_resource_at(this: This, slot: usize, name: &'static str, dst: This, src: This) {
    if dst.is_null() || src.is_null() {
        rejected(name, "resource");
        return;
    }
    record(
        this,
        slot,
        name,
        [dst as usize as u64, src as usize as u64, 0, 0, 0, 0, 0, 0],
    );
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    copy_resource_at(this, 17, "copy_resource", dst, src);
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource_at(this, 84, "copy_resource_x", dst, src);
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    copy_texture_region_at(
        this,
        16,
        "copy_texture_region",
        dst,
        x,
        y,
        z,
        src,
        source_box,
    );
}

#[allow(clippy::too_many_arguments)] // one argument per ABI operand
fn copy_texture_region_at(
    this: This,
    slot: usize,
    name: &'static str,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    // SAFETY: the title passes both locations; null is rejected here as it
    // is by the reference, which returns without recording anything.
    let (Some(dst), Some(src)) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }) else {
        rejected(name, "location");
        return;
    };
    record(
        this,
        slot,
        name,
        [
            dst.resource as usize as u64,
            u64::from(dst.kind),
            dst.footprint.offset,
            src.resource as usize as u64,
            u64::from(src.kind),
            src.footprint.offset,
            pair(x, y),
            u64::from(z) | (u64::from(!source_box.is_null()) << 32),
        ],
    );
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region_at(
        this,
        83,
        "copy_texture_region_x",
        dst,
        x,
        y,
        z,
        src,
        source_box,
    );
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title addresses; a zero address names nothing.
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, flags: u32) {
    if dst == 0 || src == 0 {
        rejected("copy_memory", "address");
        return;
    }
    record(
        this,
        60,
        "copy_memory",
        [dst, src, len, u64::from(flags), 0, 0, 0, 0],
    );
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    if dst.is_null() || src.is_null() {
        rejected("resolve", "resource");
        return;
    }
    record(
        this,
        19,
        "resolve",
        [
            dst as usize as u64,
            u64::from(dst_sub),
            src as usize as u64,
            u64::from(src_sub),
            u64::from(format),
            0,
            0,
            0,
        ],
    );
}

extern "system" fn query_mark(this: This, heap: This, kind: u32, index: u32) {
    record(
        this,
        28,
        "query_mark",
        [
            heap as usize as u64,
            u64::from(kind),
            u64::from(index),
            0,
            0,
            0,
            0,
            0,
        ],
    );
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: results are
/// written into title memory once the list runs, so the offset must stay
/// inside the buffer (checked here even though this layer writes nothing).
extern "system" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    if buffer.is_null() {
        rejected("resolve_queries", "buffer");
        return;
    }
    let bytes = match kind {
        3 => 88,
        _ => 8,
    };
    let Some(end) = u64::from(count)
        .checked_mul(bytes)
        .and_then(|size| offset.checked_add(size))
    else {
        rejected("resolve_queries", "range");
        return;
    };
    record(
        this,
        30,
        "resolve_queries",
        [
            heap as usize as u64,
            u64::from(kind),
            pair(first, count),
            buffer as usize as u64,
            offset,
            end,
            0,
            0,
        ],
    );
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`: a CPU-only layer can name the signature and the record address,
/// but cannot run the records.
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    if signature.is_null() {
        rejected("execute_indirect", "signature");
        return;
    }
    if arguments.is_null() {
        rejected("execute_indirect", "arguments");
        return;
    }
    record(
        this,
        59,
        "execute_indirect",
        [
            signature as usize as u64,
            u64::from(max),
            arguments as usize as u64,
            offset,
            count as usize as u64,
            count_offset,
            0,
            0,
        ],
    );
}

/// `DriverHintX(feature, value)`: no hints for the host, and the console
/// returns zero for every hint the title asks about.
extern "system" fn driver_hint(this: This, feature: u64, value: u64) -> u64 {
    record(this, 99, "driver_hint", [feature, value, 0, 0, 0, 0, 0, 0]);
    0
}

/// Pipeline syncs: waits for earlier work and cache flushes, at the top or
/// bottom of the pipe `(flags, control, address, size)`.
extern "system" fn sync(this: This, flags: u32, control: u32, address: u64, size: u64) {
    record(
        this,
        129,
        "sync",
        [
            u64::from(flags),
            u64::from(control),
            address,
            size,
            0,
            0,
            0,
            0,
        ],
    );
}

/// A GPU wait for a memory value: 32 or 64 bits at `address`, compared with
/// `reference` through the console comparison code.
extern "system" fn wait_value(this: This, address: u64, comparison: u32, reference: u64) {
    record(
        this,
        71,
        "wait_value",
        [address, u64::from(comparison), reference, 0, 0, 0, 0, 0],
    );
}

extern "system" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64) {
    record(
        this,
        72,
        "wait_value64",
        [address, u64::from(comparison), reference, 1, 0, 0, 0, 0],
    );
}

/// Bottom-of-pipe `(address, value, flush, flags)` 32-bit value writes.
extern "system" fn write32(this: This, address: u64, value: u32, flush: u32, flags: u32) {
    record(
        this,
        69,
        "write32",
        [
            address,
            u64::from(value),
            u64::from(flush),
            u64::from(flags),
            0,
            0,
            0,
            0,
        ],
    );
}

/// The 64-bit form; flags 1 and 2 write a GPU or system timestamp instead.
extern "system" fn write64(this: This, address: u64, value: u64, flush: u32, flags: u32) {
    record(
        this,
        70,
        "write64",
        [
            address,
            value,
            u64::from(flush),
            u64::from(flags),
            0,
            0,
            0,
            0,
        ],
    );
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96,
/// then versions 1-6.
const METHODS: [(usize, *const ()); 55] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),
    (8, list_type as *const ()),
    (9, close as *const ()),
    (10, reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (32, heaps as *const ()),
    (33, ignored_state as *const ()),
    (34, ignored_state as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (53, clear_unordered_uint as *const ()),
    (54, clear_unordered_float as *const ()),
    (55, ignored_state as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, ignored_state as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (73, ignored_state as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (124, ignored_state as *const ()),
    (127, dispatch_mesh as *const ()),
];

/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, query_mark as *const ()),
    (29, query_mark as *const ()),
    (30, resolve_queries as *const ()),
    (78, dispatch_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (99, driver_hint as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()),
];

/// Newer titles' lists have two more methods in the console part of the base
/// list, after the clears and before `ExecuteIndirect`: every slot from
/// 59 (0x1d8) on is two later (ResetX is 139, 0x458).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have: 142 is an unknown `(u64)` call the
/// title's state flush makes with its result unused, 146 is the enhanced
/// barrier `(count, groups)`, 148 hands out list-owned upload memory.
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, ignored_state as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

pub(crate) const fn list_table(newer: bool) -> [*const (); 160] {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::List.index() }, 160>());
    let mut index = 0;
    while index < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if index < METHODS.len() {
            METHODS[index]
        } else {
            MORE_METHODS[index - METHODS.len()]
        };
        functions[if newer { newer_slot(slot) } else { slot }] = method;
        index += 1;
    }
    let mut index = 0;
    while newer && index < NEWER_METHODS.len() {
        functions[NEWER_METHODS[index].0] = NEWER_METHODS[index].1;
        index += 1;
    }
    functions
}

static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));

static ALLOCATOR_FUNCTIONS: Table<12> = Table({
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Allocator.index() }, 12>());
    functions[0] = allocator_query as *const ();
    functions[2] = allocator_release as *const ();
    functions[7] = object::parent_device as *const ();
    functions[8] = allocator_reset as *const ();
    functions[9] = ignore as *const ();
    functions
});

#[cfg(test)]
mod tests {
    use super::*;

    /// Every list slot this module ports. Slots at or past 59 move by two in
    /// newer titles' tables.
    const WIRED: [usize; 55] = [
        0, 2, 7, 8, 9, 10, 12, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 26, 28, 29, 30, 32,
        33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 50, 51, 52, 53, 54, 55, 59,
        60, 68, 69, 70, 71, 72, 73, 137,
    ];

    fn allocator_for_test() -> This {
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        allocator
    }

    fn list_for_test(newer: bool) -> This {
        let list = Box::into_raw(boxed(0, newer)).cast::<Object>();
        object::add_ref(list);
        list
    }

    fn allocator_recorded(allocator: This) -> Vec<Command> {
        // SAFETY: `allocator` is an allocator this test created.
        let allocator = unsafe { &*allocator.cast::<Allocator>() };
        allocator
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_vec()
    }

    fn recorded(list: This) -> Vec<Command> {
        list_ref(list)
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .to_vec()
    }

    #[test]
    fn inline_command_checks_always_fall_back_to_the_vtable() {
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = std::ptr::null();
        assert_eq!(
            create_list(
                std::ptr::null(),
                0,
                0,
                allocator,
                std::ptr::null(),
                &LIST_IIDS[1],
                &mut list
            ),
            S_OK
        );
        // SAFETY: the asserted console prefix includes these inline fields.
        let (put, draw_limit, api_limit) = unsafe {
            let at = |offset| list.cast::<u8>().add(offset).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        let get_type: extern "system" fn(This) -> u32 = object::slot(list, 0x40);
        assert_eq!(get_type(list), 0);
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }

    #[test]
    fn allocator_and_list_creation_validate_arguments_and_identity() {
        let desc = ListDesc {
            kind: 2,
            flags: 5,
            nodes: 1,
            barrier_batch: 8,
        };
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 2, &ALLOCATOR_IIDS[2], &mut allocator),
            S_OK
        );
        let mut list = std::ptr::null();
        assert_eq!(
            create_list_x(
                std::ptr::null(),
                std::ptr::null(),
                allocator,
                std::ptr::null(),
                &LIST_IIDS[7],
                &mut list
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_list_x(
                std::ptr::null(),
                &desc,
                std::ptr::null(),
                std::ptr::null(),
                &LIST_IIDS[7],
                &mut list
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_list_x(
                std::ptr::null(),
                &desc,
                allocator,
                std::ptr::null(),
                &LIST_IIDS[7],
                &mut list
            ),
            S_OK
        );
        let mut found = std::ptr::null();
        let query: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(list, 0);
        assert_eq!(query(list, &LIST_IIDS[7], &mut found), S_OK);
        assert_eq!(found, list);
        let get_type: extern "system" fn(This) -> u32 = object::slot(list, 0x40);
        assert_eq!(get_type(list), 2);
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(found), 1);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }

    #[test]
    fn reset_reopens_the_list_and_releases_upload_blocks() {
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = std::ptr::null();
        assert_eq!(
            create_list(
                std::ptr::null(),
                0,
                0,
                allocator,
                std::ptr::null(),
                &LIST_IIDS[0],
                &mut list
            ),
            S_OK
        );
        let close: extern "system" fn(This) -> HResult = object::slot(list, 0x48);
        let reset: extern "system" fn(This, This, This) -> HResult = object::slot(list, 0x50);
        assert_eq!(close(list), S_OK);
        assert!(list_ref(list).closed.load(Ordering::Acquire));
        assert_eq!(
            reset(list, std::ptr::null(), std::ptr::null()),
            E_INVALIDARG
        );
        assert_eq!(reset(list, allocator, std::ptr::null()), S_OK);
        assert!(!list_ref(list).closed.load(Ordering::Acquire));
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }

    #[test]
    fn upload_allocation_is_aligned_bounded_and_owned_until_reset() {
        let mut allocator = std::ptr::null();
        assert_eq!(
            create_allocator(std::ptr::null(), 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let list = Box::into_raw(boxed(0, true)).cast();
        object::add_ref(list);
        let allocate: extern "system" fn(This, u64, u64) -> *mut u8 = object::slot(list, 0x4a0);
        let memory = allocate(list, 40, 0x100);
        assert!(!memory.is_null());
        assert!((memory as usize).is_multiple_of(0x100));
        // SAFETY: the allocation returned exactly 40 writable bytes.
        unsafe { memory.write_bytes(0xab, 40) };
        assert!(allocate(list, 8, 0x30).is_null());
        assert!(allocate(list, u64::MAX, 16).is_null());
        assert_eq!(
            list_ref(list)
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            1
        );
        let reset: extern "system" fn(This, This, This) -> HResult = object::slot(list, 0x50);
        assert_eq!(reset(list, allocator, std::ptr::null()), S_OK);
        assert!(
            list_ref(list)
                .uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }

    #[test]
    fn device_creation_slots_and_newer_list_layout_are_wired() {
        let mut allocator = std::ptr::null();
        let create_allocator: extern "system" fn(This, u32, *const Iid, *mut This) -> HResult =
            object::slot(crate::device::device(), 9 * 8);
        assert_eq!(
            create_allocator(
                crate::device::device(),
                0,
                &ALLOCATOR_IIDS[0],
                &mut allocator
            ),
            S_OK
        );
        let mut list = std::ptr::null();
        type CreateList =
            extern "system" fn(This, u32, u32, This, This, *const Iid, *mut This) -> HResult;
        let create: CreateList = object::slot(crate::device::device(), 12 * 8);
        assert_eq!(
            create(
                crate::device::device(),
                0,
                0,
                allocator,
                std::ptr::null(),
                &LIST_IIDS[0],
                &mut list
            ),
            S_OK
        );
        let old = list_table(false);
        let new = list_table(true);
        assert_eq!(old[9], new[9]);
        assert_eq!(old[10], new[10]);
        // ResetX follows the console part: 0x448 older, 0x458 newer.
        assert_eq!(old[137], reset_x as *const ());
        assert_eq!(new[139], reset_x as *const ());
        assert_eq!(new[148], allocate_upload as *const ());
        assert!(old.iter().all(|function| !function.is_null()));
        assert!(new.iter().all(|function| !function.is_null()));
        assert_eq!(offset_of!(List, uploads), 0x960);
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }

    #[test]
    fn every_ported_slot_is_wired_and_not_the_missing_fallback() {
        let fallback = object::missing_table::<{ ObjectKind::List.index() }, 160>();
        for (newer, table) in [(false, list_table(false)), (true, list_table(true))] {
            for slot in WIRED {
                let at = if newer { newer_slot(slot) } else { slot };
                assert!(!table[at].is_null(), "slot {at} is null (newer: {newer})");
                assert_ne!(
                    table[at], fallback[at],
                    "slot {at} still points at the typed-missing fallback"
                );
            }
            let newer_only: &[usize] = if newer { &[142, 146, 148] } else { &[] };
            for &slot in newer_only {
                assert!(!table[slot].is_null(), "newer slot {slot} is null");
                assert_ne!(
                    table[slot], fallback[slot],
                    "newer slot {slot} is the typed-missing fallback"
                );
            }
        }
        let old = list_table(false);
        let new = list_table(true);
        assert_eq!(old[12], draw as *const ());
        assert_eq!(old[16], copy_texture_region as *const ());
        assert_eq!(old[23], blend_factor as *const ());
        assert_eq!(old[26], barrier as *const ());
        assert_eq!(old[53], clear_unordered_uint as *const ());
        assert_eq!(old[54], clear_unordered_float as *const ());
        assert_eq!(old[99], driver_hint as *const ());
        assert_eq!(new[85], copy_texture_region_x as *const ());
        assert_eq!(new[100], dispatch_mesh_x as *const ());
        assert_eq!(new[129], dispatch_mesh as *const ());
        assert_eq!(new[131], sync as *const ());
        assert_eq!(new[146], barrier_groups as *const ());
        assert_eq!(ALLOCATOR_FUNCTIONS.0[9], ignore as *const ());
    }

    #[test]
    fn representative_commands_record_and_reject_missing_arguments() {
        let list = list_for_test(false);

        draw(list, 3, 1, 4, 2);
        draw_indexed(list, 6, 1, 0, -1, 0);
        dispatch(list, 8, 1, 1);
        topology(list, 4);
        stencil_ref(list, 7);
        blend_factor(list, &[0.5, 0.25, 1.0, 0.0]);
        blend_factor(list, std::ptr::null());
        index_buffer(list, std::ptr::null());
        let color = [1.0f32, 0.0, 0.0, 1.0];
        clear_rtv(list, 0x1234, &color, 0, std::ptr::null());
        let clears = [1u32, 2, 3, 4];
        clear_unordered_uint(list, 0x10, 0x20, &clears, 1, std::ptr::null());
        let barriers = [Barrier {
            kind: 0,
            flags: 0,
            first: std::ptr::null(),
            second: 0,
            last: 0x4,
        }];
        assert_eq!(barrier(list, 1, barriers.as_ptr()), 0);
        assert_eq!(driver_hint(list, 7, 9), 0);
        wait_value(list, 0x1000, 3, 5);
        write32(list, 0x1000, 1, 0, 0);

        let commands = recorded(list);
        assert_eq!(commands.len(), 14);
        assert_eq!(commands[0].slot, 12);
        assert_eq!(commands[0].name, "draw");
        assert_eq!(&commands[0].args[..4], &[3, 1, 4, 2]);
        assert_eq!(commands[1].name, "draw_indexed");
        assert_eq!(commands[1].args[3], i64::from(-1) as u64);
        assert_eq!(commands[2].args[..3], [8, 1, 1]);
        assert_eq!(commands[3].name, "topology");
        assert_eq!(commands[3].args[0], 4);
        assert_eq!(commands[5].name, "blend_factor");
        assert_eq!(
            commands[5].args[0],
            pair(0.5f32.to_bits(), 0.25f32.to_bits())
        );
        assert_eq!(commands[6].args[0], 0);
        assert_eq!(commands[7].name, "index_buffer");
        assert_eq!(commands[8].name, "clear_rtv");
        assert_eq!(commands[8].args[0], 0x1234);
        assert_eq!(commands[9].name, "clear_unordered_uint");
        assert_eq!(commands[9].args[2], pair(1, 2));
        assert_eq!(commands[10].name, "barrier");
        assert_eq!(commands[10].args[4], 0x4);
        assert_eq!(commands[11].name, "driver_hint");
        assert_eq!(commands[12].slot, 71);
        assert_eq!(commands[13].slot, 69);
        assert_eq!(commands[13].args[..2], [0x1000, 1]);

        // Missing required arguments are reported, not recorded.
        clear_rtv(list, 0x1234, std::ptr::null(), 0, std::ptr::null());
        clear_unordered_float(list, 0, 0, std::ptr::null(), 0, std::ptr::null());
        assert_eq!(barrier(list, 2, std::ptr::null()), 0);
        copy_buffer_region(list, std::ptr::null(), 0, std::ptr::null(), 0, 4);
        copy_resource(list, std::ptr::null(), std::ptr::null());
        copy_texture_region(
            list,
            std::ptr::null(),
            0,
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
        );
        copy_memory(list, 0, 0x1000, 4, 0);
        resolve(list, std::ptr::null(), 0, std::ptr::null(), 0, 0);
        execute_indirect(
            list,
            std::ptr::null(),
            1,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
        );
        resolve_queries(list, std::ptr::null(), 0, 0, 2, std::ptr::null(), 0);
        assert_eq!(recorded(list).len(), 14);

        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
    }

    #[test]
    fn copy_and_indirect_shapes_record_their_scalars() {
        let list = list_for_test(true);
        let location = CopyLocation {
            resource: std::ptr::null(),
            kind: 0,
            footprint: PlacedFootprint {
                offset: 0x40,
                format: 0,
                width: 0,
                height: 0,
                depth: 0,
                row_pitch: 0,
            },
        };
        copy_texture_region(list, &location, 1, 2, 3, &location, std::ptr::null());
        let source_box = [0u32, 0, 0, 4, 4, 1];
        copy_texture_region_x(list, &location, 0, 0, 0, &location, &source_box, 1);
        let surface = 0x5au8;
        execute_indirect(
            list,
            0x2000 as This,
            4,
            0x3000 as This,
            0x10,
            0x4000 as This,
            0x20,
        );
        barrier_groups(list, 1, &surface);
        sync(list, 0x40, 1, 0x5000, 0x80);
        let commands = recorded(list);
        assert_eq!(commands.len(), 5);
        assert_eq!(commands[0].slot, 16);
        assert_eq!(commands[0].args[2], 0x40);
        assert_eq!(commands[0].args[6], (2 << 32) | 1);
        assert_eq!(commands[0].args[7], 3);
        assert_eq!(commands[1].args[6], 0);
        assert_eq!(commands[1].args[7], 1 << 32);
        assert_eq!(commands[2].slot, 59);
        assert_eq!(commands[2].args[1], 4);
        assert_eq!(commands[2].args[5], 0x20);
        assert_eq!(commands[3].name, "barrier_groups");
        assert_eq!(commands[3].args[0], 1);
        assert_eq!(commands[4].slot, 129);
        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
    }

    #[test]
    fn reset_clears_the_recording_and_allocator_ignore_is_recorded() {
        let allocator = allocator_for_test();
        let mut list = std::ptr::null();
        assert_eq!(
            create_list(
                std::ptr::null(),
                0,
                0,
                allocator,
                std::ptr::null(),
                &LIST_IIDS[0],
                &mut list
            ),
            S_OK
        );
        draw(list, 3, 1, 0, 0);
        let prior = submitted(list).expect("known list");
        assert_eq!(prior.len(), 1);
        assert_eq!(reset(list, allocator, std::ptr::null()), S_OK);
        assert!(recorded(list).is_empty());
        draw(list, 6, 1, 0, 0);
        assert_eq!(prior[0].args[0], 3);
        assert_eq!(submitted(list).expect("known list")[0].args[0], 6);

        let ignore_slot: extern "system" fn(This) -> HResult = object::slot(allocator, 9 * 8);
        assert_eq!(ignore_slot(allocator), S_OK);
        assert_eq!(allocator_recorded(allocator).len(), 1);
        let reset_allocator: extern "system" fn(This) -> HResult = object::slot(allocator, 0x40);
        assert_eq!(reset_allocator(allocator), S_OK);
        assert!(allocator_recorded(allocator).is_empty());

        let release: extern "system" fn(This) -> u32 = object::slot(list, 0x10);
        assert_eq!(release(list), 0);
        assert_eq!(object::release_boxed::<Allocator>(allocator), 0);
    }
}
