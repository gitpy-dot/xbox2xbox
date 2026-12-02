//! Audio coprocessor allocation and command/message contracts.
//!
//! The APU heap, SHAPE context allocation, and immediate ACP queue model are
//! adapted from VIctory-7900XTX's GPL-3.0-or-later
//! `victory-hle/src/modules/audio.rs`. XMA contexts decode into PCM rings.
//! Other SHAPE execution remains limited (see shortcuts.md).
#![allow(non_snake_case)]
// Title code passes shared-memory pointers the real HAL would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

mod xma;

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const ALREADY_ALLOCATED: HRESULT = 0x8ACA_0001_u32 as i32;
const APU_BASE: u32 = 0x0001_0000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Block {
    size: usize,
    apu: u32,
    layout: Layout,
}

#[derive(Default)]
struct Heap {
    blocks: BTreeMap<usize, Block>,
    by_apu: BTreeMap<u32, usize>,
    free: BTreeMap<u32, u32>,
    created: bool,
}

static HEAP: Mutex<Heap> = Mutex::new(Heap {
    blocks: BTreeMap::new(),
    by_apu: BTreeMap::new(),
    free: BTreeMap::new(),
    created: false,
});

impl Heap {
    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        if self.free.is_empty() && !self.created {
            self.free.insert(APU_BASE, u32::MAX);
        }
        self.created = true;
        let (start, end, apu) = self.free.iter().find_map(|(&start, &end)| {
            let apu = start.checked_next_multiple_of(align)?;
            (apu.checked_add(size)? <= end).then_some((start, end, apu))
        })?;
        self.free.remove(&start);
        if start < apu {
            self.free.insert(start, apu);
        }
        let after = apu + size;
        if after < end {
            self.free.insert(after, end);
        }
        Some(apu)
    }

    fn give_back(&mut self, mut start: u32, mut end: u32) {
        if let Some((&before, &before_end)) = self.free.range(..start).next_back()
            && before_end == start
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(after_end) = self.free.remove(&end) {
            end = after_end;
        }
        self.free.insert(start, end);
    }
}

/// Zeroed host memory and the corresponding 32-bit APU address.
fn heap_alloc(size: usize, align: usize) -> Option<(*mut u8, u32)> {
    let layout = Layout::from_size_align(size.max(1), align.max(16)).ok()?;
    let mut heap = lock(&HEAP);
    let apu = heap.take(u32::try_from(layout.size()).ok()?, align as u32)?;
    // SAFETY: non-zero size and a valid layout.
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        heap.give_back(apu, apu + layout.size() as u32);
        return None;
    }
    heap.blocks
        .insert(ptr as usize, Block { size, apu, layout });
    heap.by_apu.insert(apu, ptr as usize);
    if size >= 32 << 20 {
        crate::tracing::info!(mb = size >> 20, at = ?ptr, "audio memory for the title from our allocator");
    }
    Some((ptr, apu))
}

fn heap_free(ptr: *mut u8) {
    let mut heap = lock(&HEAP);
    let Some(block) = heap.blocks.remove(&(ptr as usize)) else {
        return;
    };
    heap.by_apu.remove(&block.apu);
    heap.give_back(block.apu, block.apu + block.layout.size() as u32);
    drop(heap);
    // SAFETY: allocated by `heap_alloc` with this exact layout.
    unsafe { std::alloc::dealloc(ptr, block.layout) };
}

fn heap_map(ptr: usize) -> u32 {
    let heap = lock(&HEAP);
    match heap.blocks.range(..=ptr).next_back() {
        Some((&start, block)) if ptr < start.saturating_add(block.size.max(1)) => {
            block.apu + (ptr - start) as u32
        }
        _ => 0,
    }
}

fn heap_unmap(apu: u32) -> Option<*mut u8> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let block = &heap.blocks[&host];
    (apu < start.saturating_add(block.size.max(1) as u32))
        .then(|| (host + (apu - start) as usize) as *mut u8)
}

/// Resolves a complete APU range and keeps its allocation alive for the call.
fn with_heap_range<T>(apu: u32, len: usize, access: impl FnOnce(*mut u8) -> T) -> Option<T> {
    let heap = lock(&HEAP);
    let (&start, &host) = heap.by_apu.range(..=apu).next_back()?;
    let offset = (apu - start) as usize;
    let end = offset.checked_add(len)?;
    (end <= heap.blocks[&host].size).then(|| access((host as *mut u8).wrapping_add(offset)))
}

/// Sizes the heap once. As in the reference, the supplied cached/non-cached
/// sizes are validated but per-allocation budgets are not enforced.
pub extern "system" fn ApuCreateHeap(cached: u32, _non_cached: u32) -> HRESULT {
    if cached == 0 {
        return E_INVALIDARG;
    }
    let mut heap = lock(&HEAP);
    if heap.created {
        return ALREADY_ALLOCATED;
    }
    heap.created = true;
    heap.free.insert(APU_BASE, u32::MAX);
    S_OK
}

/// The host address of an APU address, null outside allocated blocks.
pub extern "system" fn ApuMapApuAddress(apu: u32) -> *mut c_void {
    heap_unmap(apu).map_or(std::ptr::null_mut(), |p| p.cast())
}

/// Allocates zeroed host memory and optionally returns its APU address.
pub extern "system" fn ApuAlloc(
    out: *mut *mut c_void,
    apu: *mut u32,
    size: u32,
    align: u32,
    _flags: u32,
) -> HRESULT {
    if out.is_null() || size == 0 || align < 4 || !align.is_power_of_two() {
        return E_INVALIDARG;
    }
    let Some((ptr, address)) = heap_alloc(size as usize, align as usize) else {
        return E_OUTOFMEMORY;
    };
    // SAFETY: checked host output; optional APU output checked below.
    unsafe {
        out.write(ptr.cast());
        if !apu.is_null() {
            apu.write(address);
        }
    }
    S_OK
}

/// Frees a block returned by `ApuAlloc`; null/unknown pointers are ignored.
pub extern "system" fn ApuFree(ptr: *mut c_void) {
    let contexts = lock(&CONTEXTS);
    if contexts
        .as_ref()
        .is_some_and(|arrays| arrays.contains(&(ptr as usize)))
    {
        return;
    }
    heap_free(ptr.cast());
}

/// The APU address of any byte in a heap block, zero elsewhere.
pub extern "system" fn ApuMapVirtualAddress(ptr: *const c_void) -> u32 {
    heap_map(ptr as usize)
}

/// Whether a pointer lies in the heap and meets the optional alignment.
pub extern "system" fn ApuIsVirtualAddressValid(ptr: *const c_void, align: u32) -> bool {
    let apu = heap_map(ptr as usize);
    apu != 0 && (align == 0 || apu.is_multiple_of(align))
}

/// Six SHAPE context counts, host arrays, and APU addresses.
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; 6],
    arrays: [*mut c_void; 6],
    apu: [u32; 6],
}

/// Rate conversion, EQ/compression, filter/volume, DMA, XMA, PCM. The three
/// sizes seen cleared by the title are exact; the others use reference bounds.
const CONTEXT_BYTES: [usize; 6] = [32, 256, 256, 16, 64, 256];
static CONTEXTS: Mutex<Option<[usize; 6]>> = Mutex::new(None);
#[cfg(test)]
static CONTEXT_TESTS: Mutex<()> = Mutex::new(());

/// Allocates all six context arrays once and fills the packed output.
pub extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let mut allocated = lock(&CONTEXTS);
    if allocated.is_some() {
        return E_FAIL;
    }
    // SAFETY: the caller provides a ShapeContexts; packed fields use unaligned access.
    let counts = unsafe { std::ptr::addr_of!((*contexts).counts).read_unaligned() };
    let mut arrays: [*mut c_void; 6] = [std::ptr::null_mut(); 6];
    let mut addresses = [0u32; 6];
    for i in 0..6 {
        if counts[i] == 0 {
            continue;
        }
        let Some(bytes) = (counts[i] as usize).checked_mul(CONTEXT_BYTES[i]) else {
            arrays.iter().for_each(|&p| heap_free(p.cast()));
            return E_OUTOFMEMORY;
        };
        let Some((ptr, apu)) = heap_alloc(bytes, 256) else {
            arrays.iter().for_each(|&p| heap_free(p.cast()));
            return E_OUTOFMEMORY;
        };
        (arrays[i], addresses[i]) = (ptr.cast(), apu);
    }
    // SAFETY: as above.
    unsafe {
        std::ptr::addr_of_mut!((*contexts).arrays).write_unaligned(arrays);
        std::ptr::addr_of_mut!((*contexts).apu).write_unaligned(addresses);
    }
    xma::set_contexts(arrays[4].cast(), counts[4] as usize);
    *allocated = Some(arrays.map(|p| p as usize));
    S_OK
}

/// Releases the arrays allocated by `AcpHalAllocateShapeContexts`.
pub extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    match lock(&CONTEXTS).take() {
        Some(arrays) => {
            xma::set_contexts(std::ptr::null_mut(), 0);
            arrays.iter().for_each(|&p| heap_free(p as *mut u8));
            S_OK
        }
        None => E_FAIL,
    }
}

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;
const FLOWGRAPH_COMPLETED: u32 = 0x02;
const COMMAND_COMPLETED: u32 = 0x10;
const DISCONNECTED: u32 = 0x80;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Message {
    kind: u32,
    dropped: u32,
    usec: u32,
    data: [u8; 16],
}

struct State {
    connected: bool,
    mask: u32,
    messages: VecDeque<Message>,
    capacity: usize,
    dropped: u32,
}

impl State {
    /// A registered message; drops are counted into the next queued message.
    fn post(&mut self, kind: u32, data: &[u8]) {
        if self.mask & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let mut message = Message {
            kind,
            dropped: std::mem::take(&mut self.dropped),
            // The deterministic model has no wall-clock timestamp.
            usec: 0,
            data: [0; 16],
        };
        message.data[..data.len()].copy_from_slice(data);
        self.messages.push_back(message);
    }
}

#[repr(C)]
pub struct Acp {
    vtable: &'static AcpMethods,
    state: Mutex<State>,
}

#[repr(C)]
struct AcpMethods {
    connect: extern "system" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: extern "system" fn(*mut Acp) -> HRESULT,
    submit: extern "system" fn(*mut Acp, u32, u64, u32, *const c_void, u32) -> HRESULT,
    pop_message: extern "system" fn(*mut Acp, *mut Message) -> bool,
    message_count: extern "system" fn(*mut Acp) -> u32,
    release: extern "system" fn(*mut Acp),
}

static ACP_METHODS: AcpMethods = AcpMethods {
    connect,
    disconnect,
    submit,
    pop_message,
    message_count,
    release,
};

fn state(this: *mut Acp) -> MutexGuard<'static, State> {
    // SAFETY: methods receive the live object made by `AcpHalCreate`.
    lock(unsafe { &(*this).state })
}

extern "system" fn connect(this: *mut Acp, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    let mut state = state(this);
    state.connected = true;
    state.capacity = messages as usize;
    S_OK
}

extern "system" fn disconnect(this: *mut Acp) -> HRESULT {
    let mut state = state(this);
    if !state.connected {
        return E_FAIL;
    }
    state.post(DISCONNECTED, &[]);
    state.connected = false;
    S_OK
}

fn word(data: *const c_void, at: usize) -> Option<u32> {
    // SAFETY: ACP data begins with packed u32 words; null means no data.
    (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(at).read_unaligned() })
}

/// Handles message registration, flowgraph load, and command completion
/// synchronously. XMA commands control the background decoder.
extern "system" fn submit(
    this: *mut Acp,
    command: u32,
    id: u64,
    frame: u32,
    data: *const c_void,
    notification: u32,
) -> HRESULT {
    static SEEN: Mutex<u64> = Mutex::new(0);
    if command < 64 && *lock(&SEEN) & 1 << command == 0 {
        *lock(&SEEN) |= 1 << command;
        crate::tracing::info!(command, "first coprocessor command of this kind");
    }
    let mut state = state(this);
    match command {
        REGISTER_MESSAGES => state.mask |= word(data, 0).unwrap_or(0),
        UNREGISTER_MESSAGES => state.mask &= !word(data, 0).unwrap_or(0),
        LOAD_FLOWGRAPH => {
            let flowgraph = word(data, 1).unwrap_or(0);
            state.post(FLOWGRAPH_COMPLETED, &flowgraph.to_le_bytes());
        }
        _ if xma::command(command, |at| word(data, at)) => {}
        _ => return E_NOTIMPL,
    }
    if id != 0 {
        let mut done = [0u8; 16];
        done[..4].copy_from_slice(&command.to_le_bytes());
        done[4..12].copy_from_slice(&id.to_le_bytes());
        done[12..].copy_from_slice(&frame.to_le_bytes());
        state.post(COMMAND_COMPLETED, &done);
    }
    if notification != 0
        && let Some(word) = heap_unmap(notification)
    {
        // SAFETY: a u32 inside a live APU block, read as volatile by the title.
        unsafe { word.cast::<u32>().write_volatile(1) };
    }
    S_OK
}

extern "system" fn pop_message(this: *mut Acp, out: *mut Message) -> bool {
    let Some(message) = state(this).messages.pop_front() else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: room for one packed message or null.
        unsafe { out.write_unaligned(message) };
    }
    true
}

extern "system" fn message_count(this: *mut Acp) -> u32 {
    state(this).messages.len() as u32
}

extern "system" fn release(this: *mut Acp) {
    // SAFETY: created by `Box::into_raw`; the owner releases it exactly once.
    drop(unsafe { Box::from_raw(this) });
}

/// Creates an ACP object. Its non-COM six-slot vtable owns it until release.
pub extern "system" fn AcpHalCreate(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let acp = Box::new(Acp {
        vtable: &ACP_METHODS,
        state: Mutex::new(State {
            connected: false,
            mask: 0,
            messages: VecDeque::new(),
            capacity: 0,
            dropped: 0,
        }),
    });
    // SAFETY: checked output and exclusive allocation ownership.
    unsafe { out.write(Box::into_raw(acp)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "audio",
        dlls: &["acphal.dll"],
        exports: vec![
            hle_export!(AcpHalAllocateShapeContexts),
            hle_export!(AcpHalReleaseShapeContexts),
            hle_export!(AcpHalCreate),
            hle_export!(ApuAlloc),
            hle_export!(ApuCreateHeap),
            hle_export!(ApuFree),
            hle_export!(ApuIsVirtualAddressValid),
            hle_export!(ApuMapApuAddress),
            hle_export!(ApuMapVirtualAddress),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_maps_every_byte_and_frees_it() {
        let _serial = lock(&CONTEXT_TESTS);
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0x100, 128, 1), S_OK);
        assert!(apu >= APU_BASE && apu.is_multiple_of(128));
        let bytes = ptr.cast::<u8>();
        // SAFETY: this test owns the 0x100-byte allocation.
        assert!(unsafe { bytes.read() } == 0);
        let inner = bytes.wrapping_add(0x40).cast_const().cast();
        assert_eq!(ApuMapVirtualAddress(inner), apu + 0x40);
        assert!(ApuIsVirtualAddressValid(ptr, 128));
        assert_eq!(heap_unmap(apu + 4), Some(bytes.wrapping_add(4)));
        ApuFree(ptr);
        assert!(ApuMapApuAddress(apu).is_null());
        assert_eq!(ApuMapVirtualAddress(inner), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 0, 4, 0), E_INVALIDARG);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 4, 3, 0), E_INVALIDARG);
    }

    #[test]
    fn shape_contexts_are_allocated_once_and_released() {
        let _serial = lock(&CONTEXT_TESTS);
        let mut contexts = ShapeContexts {
            counts: [1, 0, 0, 0, 2, 0],
            arrays: [std::ptr::null_mut(); 6],
            apu: [0; 6],
        };
        assert_eq!(AcpHalAllocateShapeContexts(&mut contexts), S_OK);
        // SAFETY: packed fields read with their actual alignment.
        let arrays = unsafe { std::ptr::addr_of!(contexts.arrays).read_unaligned() };
        // SAFETY: packed fields read with their actual alignment.
        let addresses = unsafe { std::ptr::addr_of!(contexts.apu).read_unaligned() };
        assert!(!arrays[0].is_null() && !arrays[4].is_null());
        assert!(addresses[4].is_multiple_of(256));
        assert_eq!(ApuMapApuAddress(addresses[0]), arrays[0]);
        assert_eq!(ApuMapApuAddress(addresses[4]), arrays[4]);
        assert_eq!(AcpHalAllocateShapeContexts(&mut contexts), E_FAIL);
        assert_eq!(AcpHalReleaseShapeContexts(), S_OK);
        assert!(ApuMapApuAddress(addresses[0]).is_null());
        assert!(ApuMapApuAddress(addresses[4]).is_null());
    }

    fn empty_message() -> Message {
        Message {
            kind: 0,
            dropped: 0,
            usec: 0,
            data: [0; 16],
        }
    }

    fn message_kind(message: &Message) -> u32 {
        // SAFETY: packed fields are read at their actual one-byte alignment.
        unsafe { std::ptr::addr_of!(message.kind).read_unaligned() }
    }

    fn message_dropped(message: &Message) -> u32 {
        // SAFETY: packed fields are read at their actual one-byte alignment.
        unsafe { std::ptr::addr_of!(message.dropped).read_unaligned() }
    }

    #[test]
    fn acp_messages_are_fifo_and_count_queue_drops() {
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created and owned by this test.
        let m = unsafe { &(*acp).vtable };
        assert_eq!((m.connect)(acp, 16, 2), S_OK);
        let mask = FLOWGRAPH_COMPLETED | COMMAND_COMPLETED | DISCONNECTED;
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 0, 0, (&raw const mask).cast(), 0),
            S_OK
        );
        let flowgraph = [7u32, 9];
        assert_eq!(
            (m.submit)(acp, LOAD_FLOWGRAPH, 11, 42, flowgraph.as_ptr().cast(), 0),
            S_OK
        );
        let mut message = empty_message();
        assert!((m.pop_message)(acp, &mut message));
        assert_eq!(message_kind(&message), FLOWGRAPH_COMPLETED);
        assert_eq!(u32::from_le_bytes(message.data[..4].try_into().unwrap()), 9);
        assert!((m.pop_message)(acp, &mut message));
        assert_eq!(message_kind(&message), COMMAND_COMPLETED);
        assert_eq!(
            u64::from_le_bytes(message.data[4..12].try_into().unwrap()),
            11
        );
        assert_eq!(
            u32::from_le_bytes(message.data[12..].try_into().unwrap()),
            42
        );

        // Two slots: two completions fit, four more are counted as drops.
        for id in 12..=17 {
            assert_eq!(
                (m.submit)(acp, REGISTER_MESSAGES, id, 0, std::ptr::null(), 0),
                S_OK
            );
        }
        assert_eq!((m.message_count)(acp), 2);
        assert!((m.pop_message)(acp, &mut message));
        assert!((m.pop_message)(acp, &mut message));
        assert_eq!((m.message_count)(acp), 0);
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 18, 0, std::ptr::null(), 0),
            S_OK
        );
        assert!((m.pop_message)(acp, &mut message));
        assert_eq!(message_dropped(&message), 4);
        assert_eq!((m.submit)(acp, 12, 19, 0, std::ptr::null(), 0), E_NOTIMPL);
        assert_eq!((m.disconnect)(acp), S_OK);
        assert!((m.pop_message)(acp, &mut message));
        assert_eq!(message_kind(&message), DISCONNECTED);
        (m.release)(acp);
    }

    #[test]
    fn heap_creation_and_notification_words_are_defined() {
        let _serial = lock(&CONTEXT_TESTS);
        assert_eq!(ApuCreateHeap(0, 0), E_INVALIDARG);
        assert!(matches!(ApuCreateHeap(1, 0), S_OK | ALREADY_ALLOCATED));
        let (mut ptr, mut apu) = (std::ptr::null_mut(), 0);
        assert_eq!(ApuAlloc(&mut ptr, &mut apu, 4, 4, 0), S_OK);
        let mut acp = std::ptr::null_mut();
        assert_eq!(AcpHalCreate(&mut acp), S_OK);
        // SAFETY: just created and owned by this test.
        let m = unsafe { &(*acp).vtable };
        assert_eq!((m.connect)(acp, 1, 1), S_OK);
        let mask = COMMAND_COMPLETED;
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 1, 0, (&raw const mask).cast(), 0),
            S_OK
        );
        assert_eq!(
            (m.submit)(acp, REGISTER_MESSAGES, 1, 0, (&raw const mask).cast(), apu),
            S_OK
        );
        // SAFETY: the APU word is live and the HAL writes it volatile.
        assert_eq!(unsafe { ptr.cast::<u32>().read_volatile() }, 1);
        (m.release)(acp);
        ApuFree(ptr);
        assert_eq!(AcpHalCreate(std::ptr::null_mut()), E_INVALIDARG);
    }
}
