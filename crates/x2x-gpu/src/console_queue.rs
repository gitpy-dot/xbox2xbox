//! Console command queues and their CPU-checkable ordering contracts.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI and vtable layouts are ported from VIctory-7900XTX's
//! `victory-gpu::queue` (Marvisak and contributors) under GPL-3.0-or-later.
//! Original authorship and copyright remain with the original authors.
//! Only full base-plane clears reach the optional WARP presenter.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::object::{self, E_INVALIDARG, HResult, Iid, Object, ObjectKind, S_OK, Table, This};

pub(crate) const QUEUE_IIDS: [Iid; 4] = [
    object::guid(
        0x0ec8_70a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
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

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct QueueDesc {
    pub kind: u32,
    pub priority: i32,
    pub flags: u32,
    pub nodes: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    pub kind: u32,
    pub flags: u32,
    pub engine_or_pipe: u32,
    pub queue: u32,
}

#[derive(Debug)]
enum Held {
    Wait(usize, u64),
    Submit(Submission),
    Signal(usize, u64),
}

#[derive(Debug)]
struct Submission {
    lists: Vec<usize>,
    commands: Vec<Arc<Vec<crate::console_list::Command>>>,
}

impl Submission {
    fn capture(lists: &[This]) -> Self {
        Self {
            lists: lists.iter().map(|list| *list as usize).collect(),
            commands: lists
                .iter()
                .filter_map(|list| crate::console_list::submitted(*list))
                .collect(),
        }
    }

    fn run(self, state: &QueueState) {
        state.unknown.fetch_add(
            (self.lists.len() - self.commands.len()) as u64,
            Ordering::Relaxed,
        );
        for commands in &self.commands {
            if commands.is_empty() {
                state.empty.fetch_add(1, Ordering::Relaxed);
            }
            state
                .commands
                .fetch_add(commands.len() as u64, Ordering::Relaxed);
            let draws = commands
                .iter()
                .filter(|c| matches!(c.name, "draw" | "draw_indexed"))
                .count();
            state.draws.fetch_add(draws as u64, Ordering::Relaxed);
            #[cfg(windows)]
            if crate::warp_output::enabled() {
                let mut clears = lock(&state.clears);
                for c in commands.iter().filter(|c| c.slot == 52 && c.args[5] != 0) {
                    let [_, ab, cd, _, _, id, ..] = c.args;
                    clears.insert(
                        id,
                        [ab as u32, (ab >> 32) as u32, cd as u32, (cd >> 32) as u32],
                    );
                }
            }
            if tracing::enabled!(tracing::Level::DEBUG) && !commands.is_empty() {
                let mut counts = BTreeMap::new();
                for command in commands.iter() {
                    *counts.entry(command.name).or_insert(0usize) += 1;
                }
                tracing::debug!(?counts, "submitted command mix");
            }
        }
        *lock(&state.last_submission) = self.lists;
        state.submissions.fetch_add(1, Ordering::Release);
    }
}

#[derive(Debug, Default)]
struct QueueState {
    desc: QueueDesc,
    held: Mutex<Vec<Held>>,
    /// Set by the console `Suspend` and cleared by `Resume`. Submission is
    /// recording-only and runs on the title's thread, so the flag records the
    /// title's intent without deferring work (docs/shortcuts.md).
    suspended: AtomicBool,
    submissions: AtomicU64,
    empty: AtomicU64,
    unknown: AtomicU64,
    commands: AtomicU64,
    draws: AtomicU64,
    #[cfg(windows)]
    clears: Mutex<BTreeMap<u64, [u32; 4]>>,
    last_submission: Mutex<Vec<usize>>,
}

/// The title reads the list type at offset 0x10.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    state: Arc<QueueState>,
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

static WAITING: Mutex<BTreeMap<usize, Weak<QueueState>>> = Mutex::new(BTreeMap::new());
static RELEASING: Mutex<()> = Mutex::new(());
static WAKEUPS: AtomicU64 = AtomicU64::new(0);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn queue(this: This) -> &'static Queue {
    // SAFETY: called only through this object's vtable with its live pointer.
    unsafe { &*this.cast::<Queue>() }
}

fn remember_waiting(this: This, state: &Arc<QueueState>) {
    let mut waiting = lock(&WAITING);
    waiting.retain(|_, weak| weak.strong_count() != 0);
    waiting.insert(this as usize, Arc::downgrade(state));
    WAKEUPS.fetch_add(1, Ordering::Release);
}

/// Drains ready FIFO entries after a fence signal or queue operation.
pub(crate) fn release_held(force: bool) {
    let Ok(_one) = RELEASING.try_lock() else {
        return;
    };
    loop {
        let seen = WAKEUPS.load(Ordering::Acquire);
        let snapshot: Vec<_> = lock(&WAITING)
            .iter()
            .map(|(&address, weak)| (address, weak.clone()))
            .collect();
        for (address, weak) in snapshot {
            let Some(state) = weak.upgrade() else {
                lock(&WAITING).remove(&address);
                continue;
            };
            loop {
                let action = {
                    let mut held = lock(&state.held);
                    match held.first() {
                        Some(Held::Wait(fence, value))
                            if !force
                                && crate::console_fence::completed(*fence as This) < *value =>
                        {
                            break;
                        }
                        None => break,
                        _ => held.remove(0),
                    }
                };
                match action {
                    Held::Wait(..) => {}
                    Held::Submit(lists) => {
                        lists.run(&state);
                    }
                    Held::Signal(fence, value) => {
                        let _ = crate::console_fence::signal(fence as This, value);
                    }
                }
            }
            if lock(&state.held).is_empty() {
                lock(&WAITING).remove(&address);
            }
        }
        if WAKEUPS.load(Ordering::Acquire) == seen {
            break;
        }
    }
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let state = Arc::new(QueueState {
        desc,
        ..QueueState::default()
    });
    let queue = Box::new(Queue {
        object: Object::new(if crate::device::newer() {
            &NEWER_FUNCTIONS
        } else {
            &FUNCTIONS
        }),
        kind: desc.kind,
        state,
    });
    object::hand_out(ObjectKind::Queue.index(), queue, iid, &QUEUE_IIDS, out)
}

/// `ID3D12Device::CreateCommandQueueX` uses engine/pipe fields in place of
/// PC priority and node-mask fields.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    create(
        this,
        &QueueDesc {
            kind: desc.kind,
            priority: 0,
            flags: desc.flags,
            nodes: 1,
        },
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Queue.index(),
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    let left = object::release_boxed::<Queue>(this);
    if left == 0 {
        lock(&WAITING).remove(&(this as usize));
    }
    left
}

extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    // SAFETY: a non-null array supplied by the title holds `count` pointers.
    let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
    if lists.iter().any(|list| list.is_null()) {
        tracing::warn!(count, "null command list in a queue submission");
        return;
    }
    static WARNED: AtomicBool = AtomicBool::new(false);
    if count != 0 && !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "command submission entered the CPU queue");
    }
    let state = &queue(this).state;
    let mut held = lock(&state.held);
    if held.is_empty() {
        Submission::capture(lists).run(state);
    } else {
        held.push(Held::Submit(Submission::capture(lists)));
        drop(held);
        remember_waiting(this, state);
        release_held(false);
    }
}

extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}

extern "system" fn marker(_: This) {
    tracing::trace!("queue marker or event");
}

/// One range of a page-mapping batch: `kind` 0 copies whole pages, 1 copies
/// one source page repeatedly, 2 maps zeros and 3 maps nothing.
#[repr(C)]
struct PageRange {
    kind: u32,
    start: u32,
    count: u32,
}

/// The ranges mapped from a destination address on.
#[repr(C)]
struct PageBatch {
    destination: u64,
    count: u32,
    ranges: *const PageRange,
}

/// `CopyPageMappingsBatchX(count, batches, pool, pool pages, flags)`: maps
/// pool pages at the batches' addresses. The layer keeps title memory on the
/// CPU, so a valid batch is accepted after checking its ranges; no host page
/// table exists to update.
extern "system" fn copy_page_mappings(
    _: This,
    count: u32,
    batches: *const PageBatch,
    pool: u64,
    pool_pages: u32,
    _flags: u32,
) -> HResult {
    if batches.is_null() && count > 0 {
        return E_INVALIDARG;
    }
    let batches = if count == 0 {
        &[][..]
    } else {
        // SAFETY: checked non-null above; the title passes `count` batches.
        unsafe { std::slice::from_raw_parts(batches, count as usize) }
    };
    for batch in batches {
        if batch.ranges.is_null() {
            continue;
        }
        // SAFETY: each batch holds `count` ranges.
        let ranges = unsafe { std::slice::from_raw_parts(batch.ranges, batch.count as usize) };
        for range in ranges {
            if range.kind > 3
                || range
                    .start
                    .checked_add(range.count)
                    .is_none_or(|end| end > pool_pages)
            {
                tracing::warn!(
                    destination = format_args!("{:#x}", batch.destination),
                    pool = format_args!("{pool:#x}"),
                    pages = pool_pages,
                    kind = range.kind,
                    start = range.start,
                    count = range.count,
                    "page mapping outside the pool"
                );
                return E_INVALIDARG;
            }
        }
    }
    S_OK
}

extern "system" fn signal(this: This, fence: This, value: u64) -> HResult {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    if !this.is_null() {
        let state = &queue(this).state;
        let mut held = lock(&state.held);
        if !held.is_empty() {
            held.push(Held::Signal(fence as usize, value));
            drop(held);
            remember_waiting(this, state);
            release_held(false);
            return S_OK;
        }
    }
    crate::console_fence::signal(fence, value)
}

extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HResult {
    signal(this, fence, value)
}

extern "system" fn wait(this: This, fence: This, value: u64) -> HResult {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    if !this.is_null() && crate::console_fence::completed(fence) < value {
        let state = &queue(this).state;
        lock(&state.held).push(Held::Wait(fence as usize, value));
        remember_waiting(this, state);
        release_held(false);
    }
    S_OK
}

extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HResult {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title supplies room for one u64.
    unsafe { out.write(crate::clock::FREQUENCY) };
    S_OK
}

/// Console queue `GetClockCalibration` (slot 17): the GPU counter and the
/// CPU performance counter, read as close together as the host allows.
///
/// The console writes only the pointers it is given and answers `S_OK`
/// either way: a null output is skipped, not refused.
extern "system" fn clock_calibration(_: This, gpu: *mut u64, cpu: *mut u64) -> HResult {
    let gpu_tick = crate::clock::gpu_ticks();
    let cpu_tick = crate::clock::cpu_ticks();
    // SAFETY: each pointer, when non-null, has room for one u64.
    unsafe {
        if !gpu.is_null() {
            gpu.write(gpu_tick);
        }
        if !cpu.is_null() {
            cpu.write(cpu_tick);
        }
    }
    S_OK
}

/// Console queue `Suspend` at base slot 21 (0xb8 in newer queues). The
/// console stops processing work submitted to a suspended queue until
/// `Resume`; this layer records the state only (docs/shortcuts.md).
extern "system" fn suspend(this: This) -> HResult {
    if !queue(this).state.suspended.swap(true, Ordering::AcqRel) {
        tracing::debug!("queue suspended");
    }
    S_OK
}

extern "system" fn resume(this: This) -> HResult {
    if queue(this).state.suspended.swap(false, Ordering::AcqRel) {
        tracing::debug!("queue resumed");
    }
    release_held(false);
    S_OK
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title supplies room for the description.
        unsafe { out.write(queue(this).state.desc) };
    }
}

#[repr(C)]
struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
}

extern "system" fn present(
    this: This,
    planes: u32,
    parameters: *const Plane,
    _options: *const u8,
) -> HResult {
    if planes > 0 && parameters.is_null() {
        return E_INVALIDARG;
    }
    if planes > 0 {
        // SAFETY: checked non-null; the title supplies the common plane prefix.
        let plane = unsafe { parameters.read() };
        if plane.count > 0 && plane.resources.is_null() {
            return E_INVALIDARG;
        }
    }
    release_held(true);
    static PRESENTS: AtomicU64 = AtomicU64::new(0);
    let frame = PRESENTS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if frame.is_power_of_two() {
        let state = &queue(this).state;
        tracing::info!(
            frame,
            submissions = state.submissions.load(Ordering::Acquire),
            empty = state.empty.load(Ordering::Relaxed),
            unknown = state.unknown.load(Ordering::Relaxed),
            commands = state.commands.load(Ordering::Relaxed),
            draws = state.draws.load(Ordering::Relaxed),
            "PresentX queue totals"
        );
    }
    #[cfg(windows)]
    if crate::warp_output::enabled() {
        let clears = std::mem::take(&mut *lock(&queue(this).state.clears));
        if planes == 1 {
            // SAFETY: the single plane and its nonempty resource array were validated above.
            let plane = unsafe { parameters.read() };
            if plane.count > 0 {
                // SAFETY: the caller keeps the first resource alive through PresentX.
                let base = unsafe { plane.resources.read() };
                if let Some((id, desc)) = crate::console_resource::plane_info(base) {
                    let color = clears.get(&id);
                    if frame.is_power_of_two() {
                        tracing::info!(
                            frame,
                            width = desc.width,
                            height = desc.height,
                            format = desc.format,
                            clears = clears.len(),
                            matched = color.is_some(),
                            "WARP base plane"
                        );
                    }
                    if let Some(bits) = color {
                        crate::warp_output::show(desc, bits.map(f32::from_bits));
                    }
                }
            }
        }
    }
    if frame == 1 {
        tracing::warn!(
            planes,
            "first console PresentX reached without host draw execution"
        );
    }
    S_OK
}

const METHODS: [(usize, *const ()); 18] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()),
    (10, execute as *const ()),
    (11, marker as *const ()),
    (12, marker as *const ()),
    (13, marker as *const ()),
    (14, signal as *const ()),
    (15, wait as *const ()),
    (16, timestamp_frequency as *const ()),
    (17, clock_calibration as *const ()),
    (21, suspend as *const ()),
    (22, resume as *const ()),
    (26, desc as *const ()),
    (29, copy_page_mappings as *const ()),
    (30, present as *const ()),
    (32, signal2_x as *const ()),
    (33, execute_x as *const ()),
];

const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

pub(crate) const fn queue_table(newer: bool) -> [*const (); 36] {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Queue.index() }, 36>());
    let mut index = 0;
    while index < METHODS.len() {
        let (slot, method) = METHODS[index];
        functions[if newer { newer_slot(slot) } else { slot }] = method;
        index += 1;
    }
    functions
}

static FUNCTIONS: Table<36> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<36> = Table(queue_table(true));

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn create_as(desc: &QueueDesc) -> This {
        let mut queue = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), desc, &QUEUE_IIDS[0], &mut queue),
            S_OK
        );
        assert!(!queue.is_null());
        queue
    }

    fn fence(initial: u64) -> This {
        let mut fence = std::ptr::null();
        assert_eq!(
            crate::console_fence::create(
                std::ptr::null(),
                initial,
                0,
                &crate::console_fence::FENCE_IIDS[0],
                &mut fence,
            ),
            S_OK
        );
        fence
    }

    fn release(this: This) {
        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        assert_eq!(release(this), 0);
    }

    #[test]
    fn queue_creation_layout_desc_and_identity_match_console_abi() {
        let desc = QueueDesc {
            kind: 2,
            priority: -1,
            flags: 3,
            nodes: 1,
        };
        let queue = create_as(&desc);
        assert_eq!(
            // SAFETY: the asserted queue layout places `kind` at +0x10.
            unsafe { queue.cast::<u8>().add(0x10).cast::<u32>().read() },
            2
        );
        let mut output = [desc; 1];
        let get_desc: extern "system" fn(This, *mut QueueDesc) = object::slot(queue, 0xd0);
        get_desc(queue, output.as_mut_ptr());
        assert_eq!(output[0].kind, 2);
        assert_eq!(output[0].priority, -1);
        assert_eq!(output[0].flags, 3);
        let mut found = std::ptr::null();
        let query: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(queue, 0);
        assert_eq!(query(queue, &QUEUE_IIDS[2], &mut found), S_OK);
        assert_eq!(found, queue);
        let release_ref: extern "system" fn(This) -> u32 = object::slot(queue, 0x10);
        assert_eq!(release_ref(found), 1);
        release(queue);
    }

    #[test]
    fn queue_creation_rejects_bad_descriptions_and_interfaces() {
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 0,
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &QUEUE_IIDS[0], &mut out),
            E_INVALIDARG
        );
        let unknown = object::guid(1, 2, 3, [4; 8]);
        out = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), &desc, &unknown, &mut out),
            object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create(
                std::ptr::null(),
                &desc,
                &QUEUE_IIDS[0],
                std::ptr::null_mut()
            ),
            object::S_FALSE
        );
        let x = QueueDescX {
            kind: 2,
            flags: 5,
            engine_or_pipe: 1,
            queue: 0,
        };
        assert_eq!(
            create_x(std::ptr::null(), &x, &QUEUE_IIDS[0], &mut out),
            S_OK
        );
        assert_eq!(super::queue(out).state.desc.kind, 2);
        assert_eq!(super::queue(out).state.desc.flags, 5);
        assert_eq!(super::queue(out).state.desc.nodes, 1);
        release(out);
        assert_eq!(
            create_x(std::ptr::null(), std::ptr::null(), &QUEUE_IIDS[0], &mut out),
            E_INVALIDARG
        );
    }

    #[test]
    fn queue_fifo_holds_submission_and_signal_until_fence_reaches_value() {
        let _serial = lock(&TEST_LOCK);
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        };
        let queue = create_as(&desc);
        let fence = fence(0);
        let wait: extern "system" fn(This, This, u64) -> HResult = object::slot(queue, 0x78);
        let signal: extern "system" fn(This, This, u64) -> HResult = object::slot(queue, 0x70);
        let execute: extern "system" fn(This, u32, *const This) = object::slot(queue, 0x50);
        assert_eq!(wait(queue, fence, 4), S_OK);
        let list = crate::device::device();
        assert_eq!(wait(queue, fence, 4), S_OK);
        execute(queue, 1, &list);
        assert_eq!(signal(queue, fence, 7), S_OK);
        assert_eq!(crate::console_fence::completed(fence), 0);
        assert_eq!(
            super::queue(queue)
                .state
                .submissions
                .load(Ordering::Acquire),
            0
        );
        assert_eq!(crate::console_fence::signal(fence, 4), S_OK);
        assert_eq!(crate::console_fence::completed(fence), 7);
        assert_eq!(
            super::queue(queue)
                .state
                .submissions
                .load(Ordering::Acquire),
            1
        );
        assert_eq!(crate::console_fence::signal(fence, 7), S_OK);
        assert_eq!(crate::console_fence::completed(fence), 7);
        assert_eq!(
            super::queue(queue)
                .state
                .submissions
                .load(Ordering::Acquire),
            1
        );
        assert_eq!(
            *lock(&super::queue(queue).state.last_submission),
            [list as usize]
        );
        release(fence);
        release(queue);
    }

    #[test]
    fn queue_signal_wait_timestamp_and_present_validate_arguments() {
        let _serial = lock(&TEST_LOCK);
        let queue = create_as(&QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        });
        let fence = fence(2);
        let signal: extern "system" fn(This, This, u64) -> HResult = object::slot(queue, 0x70);
        let wait: extern "system" fn(This, This, u64) -> HResult = object::slot(queue, 0x78);
        assert_eq!(signal(queue, std::ptr::null(), 3), E_INVALIDARG);
        assert_eq!(wait(queue, std::ptr::null(), 3), E_INVALIDARG);
        assert_eq!(signal(queue, fence, 3), S_OK);
        assert_eq!(crate::console_fence::completed(fence), 3);
        assert_eq!(wait(queue, fence, 3), S_OK);
        let frequency: extern "system" fn(This, *mut u64) -> HResult = object::slot(queue, 0x80);
        let mut value = 0;
        assert_eq!(frequency(queue, std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(frequency(queue, &mut value), S_OK);
        assert_eq!(value, crate::clock::FREQUENCY);
        let present: extern "system" fn(This, u32, *const Plane, *const u8) -> HResult =
            object::slot(queue, 0xf0);
        assert_eq!(
            present(queue, 1, std::ptr::null(), std::ptr::null()),
            E_INVALIDARG
        );
        assert_eq!(present(queue, 0, std::ptr::null(), std::ptr::null()), S_OK);
        release(fence);
        release(queue);
    }

    #[test]
    fn clock_calibration_writes_each_counter_it_is_given() {
        let _serial = lock(&TEST_LOCK);
        let queue = create_as(&QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        });
        let calibration: extern "system" fn(This, *mut u64, *mut u64) -> HResult =
            object::slot(queue, 0x88);
        let (mut gpu, mut cpu) = (0u64, 0u64);
        assert_eq!(calibration(queue, &mut gpu, &mut cpu), S_OK);
        assert!(gpu > 0 && cpu > 0);
        // The console skips a null output instead of refusing the call.
        let mut only = 0u64;
        assert_eq!(calibration(queue, std::ptr::null_mut(), &mut only), S_OK);
        assert!(only > 0);
        assert_eq!(
            calibration(queue, std::ptr::null_mut(), std::ptr::null_mut()),
            S_OK
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
        let (mut later_gpu, mut later_cpu) = (0u64, 0u64);
        assert_eq!(calibration(queue, &mut later_gpu, &mut later_cpu), S_OK);
        assert!(later_gpu > gpu && later_cpu > cpu);
        release(queue);
    }

    #[test]
    fn newer_queue_slots_shift_only_from_signal_onward() {
        let old = queue_table(false);
        let new = queue_table(true);
        assert_eq!(old[10], new[10]);
        assert_eq!(old[14], new[16]);
        assert_eq!(old[16], new[18]);
        assert_eq!(old[17], new[19]);
        assert_eq!(old[21], new[23]);
        assert_eq!(old[22], new[24]);
        assert_eq!(old[21], suspend as *const ());
        assert_eq!(old[22], resume as *const ());
        assert_eq!(old[26], new[28]);
        assert_eq!(old[29], new[31]);
        assert_eq!(old[30], new[32]);
        assert_eq!(new[35], execute_x as *const ());
        assert!(old.iter().all(|function| !function.is_null()));
        assert!(new.iter().all(|function| !function.is_null()));
    }

    #[test]
    fn suspend_and_resume_are_accepted_and_tracked_per_queue() {
        let _serial = lock(&TEST_LOCK);
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        };
        let queue = create_as(&desc);
        // The console puts Suspend/Resume at 0xa8/0xb0; newer queues shift
        // them two slots later (0xb8/0xc0), matching the title's call.
        let (suspend_offset, resume_offset) = if crate::device::newer() {
            (0xb8, 0xc0)
        } else {
            (0xa8, 0xb0)
        };
        let suspend: extern "system" fn(This) -> HResult = object::slot(queue, suspend_offset);
        let resume: extern "system" fn(This) -> HResult = object::slot(queue, resume_offset);
        assert!(!super::queue(queue).state.suspended.load(Ordering::Relaxed));
        assert_eq!(suspend(queue), S_OK);
        assert!(super::queue(queue).state.suspended.load(Ordering::Relaxed));
        assert_eq!(suspend(queue), S_OK);
        assert_eq!(resume(queue), S_OK);
        assert!(!super::queue(queue).state.suspended.load(Ordering::Relaxed));
        assert_eq!(resume(queue), S_OK);
        release(queue);
    }

    #[test]
    fn page_mapping_batches_are_validated_against_the_pool_size() {
        let _serial = lock(&TEST_LOCK);
        let desc = QueueDesc {
            kind: 0,
            priority: 0,
            flags: 0,
            nodes: 1,
        };
        let queue = create_as(&desc);
        let copy: extern "system" fn(This, u32, *const PageBatch, u64, u32, u32) -> HResult =
            object::slot(queue, 0xe8);

        assert_eq!(
            copy(queue, 1, std::ptr::null(), 0x1_0000, 4, 0),
            E_INVALIDARG
        );
        assert_eq!(copy(queue, 0, std::ptr::null(), 0x1_0000, 0, 0), S_OK);

        let ranges = [
            PageRange {
                kind: 0,
                start: 1,
                count: 2,
            },
            PageRange {
                kind: 1,
                start: 3,
                count: 4,
            },
            PageRange {
                kind: 2,
                start: 0,
                count: 1,
            },
            PageRange {
                kind: 3,
                start: 0,
                count: 0,
            },
        ];
        let batch = PageBatch {
            destination: 0x2_0000,
            count: ranges.len() as u32,
            ranges: ranges.as_ptr(),
        };
        assert_eq!(copy(queue, 1, &batch, 0x1_0000, 8, 0), S_OK);

        let outside = [PageRange {
            kind: 0,
            start: 5,
            count: 4,
        }];
        let batch = PageBatch {
            destination: 0x2_0000,
            count: 1,
            ranges: outside.as_ptr(),
        };
        assert_eq!(copy(queue, 1, &batch, 0x1_0000, 8, 0), E_INVALIDARG);

        let unknown = [PageRange {
            kind: 4,
            start: 0,
            count: 1,
        }];
        let batch = PageBatch {
            destination: 0x2_0000,
            count: 1,
            ranges: unknown.as_ptr(),
        };
        assert_eq!(copy(queue, 1, &batch, 0x1_0000, 8, 0), E_INVALIDARG);

        let empty = PageBatch {
            destination: 0,
            count: 0,
            ranges: std::ptr::null(),
        };
        assert_eq!(copy(queue, 1, &empty, 0x1_0000, 0, 0), S_OK);
        release(queue);
    }
}
