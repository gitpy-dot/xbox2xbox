//! Console fence objects: 64-bit values and Windows event waiters.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI and CPU fence contract are ported from VIctory-7900XTX's
//! `victory-gpu::fence` (Marvisak and contributors) under GPL-3.0-or-later.
//! Original authorship and copyright remain with the original authors.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, E_NOTIMPL, HResult, Iid, Object, ObjectKind, S_OK, Table, This};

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

pub(crate) const FENCE_IIDS: [Iid; 5] = [
    object::guid(
        0x0a75_3dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    object::guid(
        0x4336_85fe,
        0xe22b,
        0x4ca0,
        [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Console GPU addresses are CPU addresses; title code reads this directly.
    value: AtomicU64,
    flags: u32,
    waiters: Mutex<Vec<(u64, usize)>>,
}

fn fence(this: This) -> &'static Fence {
    // SAFETY: called only through this object's vtable with its live pointer.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    tracing::debug!(initial, flags, "fence");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
    });
    object::hand_out(ObjectKind::Fence.index(), fence, iid, &FENCE_IIDS, out)
}

#[cfg(windows)]
fn set_event(event: usize) {
    // SAFETY: the title supplied a live Windows event handle and retains it.
    unsafe {
        if let Err(error) = windows::Win32::System::Threading::SetEvent(
            windows::Win32::Foundation::HANDLE(event as *mut c_void),
        ) {
            tracing::warn!(%error, "setting fence event failed");
        }
    }
}

#[cfg(not(windows))]
fn set_event(_: usize) {}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Fence.index(),
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Fence>(this)
}

pub(crate) extern "system" fn completed(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HResult {
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    if fence.value.load(Ordering::Acquire) >= value {
        if !event.is_null() {
            set_event(event as usize);
        }
        return S_OK;
    }
    if event.is_null() {
        tracing::warn!(value, "blocking fence wait not implemented");
        return E_NOTIMPL;
    }
    waiters.push((value, event as usize));
    S_OK
}

pub(crate) extern "system" fn signal(this: This, value: u64) -> HResult {
    {
        let fence = fence(this);
        let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
        fence.value.store(value, Ordering::Release);
        waiters.retain(|&(wanted, event)| {
            let reached = wanted <= value;
            if reached {
                set_event(event);
            }
            !reached
        });
    }
    check_multi_waits();
    crate::console_queue::release_held(false);
    S_OK
}

/// A multi-fence wait the title has registered: the event is signalled once
/// every fence, or any fence when `any` is set, has reached its value. The
/// fences are held as addresses so the registry stays shareable across threads.
struct MultiWait {
    fences: Vec<usize>,
    values: Vec<u64>,
    any: bool,
    event: usize,
}

static MULTI_WAITS: Mutex<Vec<MultiWait>> = Mutex::new(Vec::new());

fn multi_satisfied(wait: &MultiWait) -> bool {
    let mut all = !wait.fences.is_empty();
    for (&fence, &value) in wait.fences.iter().zip(&wait.values) {
        let reached = completed(fence as This) >= value;
        if wait.any && reached {
            return true;
        }
        all &= reached;
    }
    all
}

fn check_multi_waits() {
    let mut waits = MULTI_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    waits.retain(|wait| {
        let reached = multi_satisfied(wait);
        if reached {
            set_event(wait.event);
            for &fence in &wait.fences {
                release(fence as This);
            }
        }
        !reached
    });
}

/// Device slot 84 on Series consoles (`WaitForFencesX`): waits for a set of
/// fences and signals one event. Flags bit 0 selects "any fence" instead of
/// "every fence". This layer registers the wait and returns, the same
/// non-blocking contract as [`set_event_on_completion`]; the event is signalled
/// as soon as the condition holds.
pub(crate) extern "system" fn multi_fence(
    _: This,
    fences: *const This,
    values: *const u64,
    count: u32,
    flags: u32,
    event: *mut c_void,
) -> HResult {
    if fences.is_null() || values.is_null() || count == 0 || event.is_null() {
        return object::E_INVALIDARG;
    }
    // SAFETY: the title passes `count` fence pointers and `count` target values.
    let (fences, values) = unsafe {
        (
            std::slice::from_raw_parts(fences, count as usize),
            std::slice::from_raw_parts(values, count as usize),
        )
    };
    let wait = MultiWait {
        fences: fences.iter().map(|&fence| fence as usize).collect(),
        values: values.to_vec(),
        any: flags & 1 != 0,
        event: event as usize,
    };
    if multi_satisfied(&wait) {
        set_event(wait.event);
        return S_OK;
    }
    // The console fences a wait holds stay alive until the wait is resolved.
    for &fence in &wait.fences {
        object::add_ref(fence as This);
    }
    MULTI_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(wait);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}

extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

static FUNCTIONS: Table<24> = {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Fence.index() }, 24>());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const ();
    functions[8] = completed as *const ();
    functions[9] = set_event_on_completion as *const ();
    functions[10] = signal as *const ();
    functions[11] = creation_flags as *const ();
    functions[12] = gpu_address as *const ();
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn create_as(iid: &Iid, initial: u64, flags: u32) -> This {
        let mut fence = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), initial, flags, iid, &mut fence),
            S_OK
        );
        assert!(!fence.is_null());
        fence
    }

    #[test]
    fn creation_and_queries_preserve_identity_flags_and_value() {
        let fence = create_as(&FENCE_IIDS[1], 3, 5);
        assert_eq!(
            object::slot::<extern "system" fn(This) -> u64>(fence, 0x40)(fence),
            3
        );
        assert_eq!(
            object::slot::<extern "system" fn(This) -> u32>(fence, 0x58)(fence),
            5
        );
        let mut queried = std::ptr::null();
        assert_eq!(
            object::slot::<extern "system" fn(This, *const Iid, *mut This) -> HResult>(fence, 0,)(
                fence,
                &FENCE_IIDS[0],
                &mut queried
            ),
            S_OK
        );
        assert_eq!(queried, fence);
        let release: extern "system" fn(This) -> u32 = object::slot(fence, 0x10);
        assert_eq!(release(queried), 1);
        let at = object::slot::<extern "system" fn(This) -> u64>(fence, 0x60)(fence);
        // SAFETY: the GPU address names this live fence's atomic u64 field.
        assert_eq!(unsafe { *(at as *const u64) }, 3);
        assert_eq!(release(fence), 0);
    }

    #[test]
    fn parent_device_and_creation_failure_contracts_match_com() {
        let fence = create_as(&FENCE_IIDS[0], 0, 0);
        for iid in std::iter::once(&crate::device::IID).chain(&crate::device::LEVEL_IIDS) {
            let mut device = std::ptr::null();
            assert_eq!(
                object::slot::<extern "system" fn(This, *const Iid, *mut This) -> HResult>(
                    fence, 0x38,
                )(fence, iid, &mut device),
                S_OK
            );
            assert_eq!(device, crate::device::device());
            object::release(device);
        }
        let mut out = fence;
        let unknown = object::guid(1, 2, 3, [4; 8]);
        assert_eq!(
            create(std::ptr::null(), 0, 0, &unknown, &mut out),
            object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create(std::ptr::null(), 0, 0, &FENCE_IIDS[0], std::ptr::null_mut()),
            object::S_FALSE
        );
        let release: extern "system" fn(This) -> u32 = object::slot(fence, 0x10);
        assert_eq!(release(fence), 0);
    }

    #[cfg(windows)]
    #[test]
    fn signals_set_waiting_events_and_reached_waits_return_immediately() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let fence = create_as(&FENCE_IIDS[0], 1, 0);
        // SAFETY: default attributes and an unnamed manual-reset event.
        let event = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        let wait =
            object::slot::<extern "system" fn(This, u64, *mut c_void) -> HResult>(fence, 0x48);
        let signal = object::slot::<extern "system" fn(This, u64) -> HResult>(fence, 0x50);
        assert_eq!(wait(fence, 5, event.0), S_OK);
        // SAFETY: the event is live and a zero timeout does not block.
        assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(signal(fence, 5), S_OK);
        // SAFETY: the event is live and was signalled by the fence.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(wait(fence, 5, event.0), S_OK);
        assert_eq!(wait(fence, 9, std::ptr::null_mut()), E_NOTIMPL);
        // SAFETY: this test owns the event and closes it exactly once.
        let _ = unsafe { CloseHandle(event) };
        let release: extern "system" fn(This) -> u32 = object::slot(fence, 0x10);
        assert_eq!(release(fence), 0);
    }

    #[test]
    fn multi_fence_rejects_missing_arguments() {
        let fence = create_as(&FENCE_IIDS[0], 0, 0);
        let values = [1_u64];
        let event = std::ptr::dangling_mut::<c_void>();
        assert_eq!(
            multi_fence(
                std::ptr::null(),
                std::ptr::null(),
                values.as_ptr(),
                1,
                0,
                event
            ),
            object::E_INVALIDARG
        );
        assert_eq!(
            multi_fence(std::ptr::null(), &fence, std::ptr::null(), 1, 0, event),
            object::E_INVALIDARG
        );
        assert_eq!(
            multi_fence(std::ptr::null(), &fence, values.as_ptr(), 0, 0, event),
            object::E_INVALIDARG
        );
        assert_eq!(
            multi_fence(
                std::ptr::null(),
                &fence,
                values.as_ptr(),
                1,
                0,
                std::ptr::null_mut(),
            ),
            object::E_INVALIDARG
        );
        let release: extern "system" fn(This) -> u32 = object::slot(fence, 0x10);
        assert_eq!(release(fence), 0);
    }

    #[cfg(windows)]
    #[test]
    fn multi_fence_waits_for_every_fence_and_releases_its_references() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let first = create_as(&FENCE_IIDS[0], 0, 0);
        let second = create_as(&FENCE_IIDS[0], 0, 0);
        let fences = [first, second];
        let values = [5_u64, 7];
        // SAFETY: default attributes and an unnamed manual-reset event.
        let event = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        assert_eq!(
            multi_fence(
                std::ptr::null(),
                fences.as_ptr(),
                values.as_ptr(),
                2,
                0,
                event.0
            ),
            S_OK
        );
        // SAFETY: the event is live and a zero timeout does not block.
        assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);

        let signal: extern "system" fn(This, u64) -> HResult = object::slot(first, 0x50);
        assert_eq!(signal(first, 5), S_OK);
        // SAFETY: the event is live and one fence of two has been reached.
        assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(signal(second, 7), S_OK);
        // SAFETY: the event is live and every fence has been reached.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);

        // SAFETY: this test owns the event and closes it exactly once.
        let _ = unsafe { CloseHandle(event) };
        let release: extern "system" fn(This) -> u32 = object::slot(first, 0x10);
        // The wait held one reference of its own and dropped exactly that one.
        assert_eq!(release(first), 0);
        assert_eq!(release(second), 0);
    }

    #[cfg(windows)]
    #[test]
    fn multi_fence_any_flag_and_reached_waits_signal_at_once() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let first = create_as(&FENCE_IIDS[0], 0, 0);
        let second = create_as(&FENCE_IIDS[0], 0, 0);
        let fences = [first, second];
        let values = [5_u64, 7];
        // SAFETY: default attributes and an unnamed manual-reset event.
        let event = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        assert_eq!(
            multi_fence(
                std::ptr::null(),
                fences.as_ptr(),
                values.as_ptr(),
                2,
                1,
                event.0
            ),
            S_OK
        );
        let signal: extern "system" fn(This, u64) -> HResult = object::slot(first, 0x50);
        assert_eq!(signal(first, 5), S_OK);
        // SAFETY: the event is live and the "any" condition holds.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        // SAFETY: this test owns the event and closes it exactly once.
        let _ = unsafe { CloseHandle(event) };
        let release: extern "system" fn(This) -> u32 = object::slot(first, 0x10);
        assert_eq!(release(first), 0);
        assert_eq!(release(second), 0);

        let reached = create_as(&FENCE_IIDS[0], 9, 0);
        let fences = [reached];
        let values = [9_u64];
        // SAFETY: default attributes and an unnamed manual-reset event.
        let event = unsafe { CreateEventW(None, true, false, None) }.unwrap();
        assert_eq!(
            multi_fence(
                std::ptr::null(),
                fences.as_ptr(),
                values.as_ptr(),
                1,
                0,
                event.0
            ),
            S_OK
        );
        // SAFETY: the event is live and the wait was satisfied on registration.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        // SAFETY: this test owns the event and closes it exactly once.
        let _ = unsafe { CloseHandle(event) };
        // A satisfied wait takes no reference of its own.
        assert_eq!(release(reached), 0);
    }
}
