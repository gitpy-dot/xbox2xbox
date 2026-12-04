//! Console-facing CPU descriptor-heap COM ABI.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw COM layout and the extended-description placement read are ported
//! from VIctory-7900XTX's `victory-gpu::descriptor` (Marvisak and contributors)
//! under GPL-3.0-or-later. Original authorship remains with the original
//! authors.
//!
//! This module owns only CPU storage for descriptor heaps. It never creates a
//! host D3D12 descriptor heap and never touches a GPU. The placement address is
//! a hint supplied by the title: an exact, non-overflowing range is borrowed,
//! while every other hint falls back to owned, zeroed, 64-byte-aligned storage.
//!
//! Render target, depth, constant buffer, shader resource, unordered access,
//! placed and sampler views are recorded as records written into the
//! title-owned descriptor memory exactly where the reference writes them, and
//! `CopyDescriptorsSimple`/`CopyDescriptors` copy descriptor bytes between
//! those slots. A descriptor naming a view holds `[VIEW_TAG, index,
//! generation]` into the process-wide view table, so a title copying
//! descriptor bytes keeps resolving the same view. Nothing here builds a host
//! descriptor slot or a host view.
//!
//! Deviation from the reference: every view is a table entry (the reference's
//! `VICTORY_VIEW_INLINE=0` behavior) instead of naming constant buffer and
//! placed views whole in their records, and entries are never freed because no
//! console resource releases them yet. Both are recorded in
//! `docs/shortcuts.md`.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::BTreeMap;
use std::mem::size_of;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard};

use tracing::debug;

use crate::descriptor::{SAMPLER_DESCRIPTOR_SIZE, VIEW_DESCRIPTOR_SIZE};
use crate::object::{self, HResult, Iid, Object, Table, This};

use object::{E_INVALIDARG, E_OUTOFMEMORY};

/// Console descriptor-heap interface IDs: base followed by the pageable IDs.
pub(crate) const HEAP_IIDS: [Iid; 4] = [
    object::guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    object::guid(
        0x63ee58fb,
        0x1268,
        0x4835,
        [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6],
    ),
    object::guid(
        0x905db94b,
        0xa00c,
        0x4140,
        [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57],
    ),
    object::guid(
        0xc4fec28f,
        0x7966,
        0x4e95,
        [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8],
    ),
];

const VIEWS: u32 = 0;
const SAMPLERS: u32 = 1;
const RENDER_TARGETS: u32 = 2;
const DEPTH_STENCILS: u32 = 3;
const RTV_DSV_DESCRIPTOR_SIZE: u32 = 128;
const HEAP_ALIGNMENT: usize = 64;

/// Console descriptor-heap description.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeapDesc {
    pub kind: u32,
    pub count: u32,
    pub flags: u32,
    pub nodes: u32,
}

/// Extended placement hint stored immediately after a [`HeapDesc`].
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub address: u64,
    pub size: u64,
}

/// Owned CPU allocation used when the title does not provide a usable hint.
struct Memory {
    pointer: NonNull<u8>,
    layout: Layout,
}

impl Memory {
    fn zeroed(size: u64) -> std::result::Result<Self, HResult> {
        let size = usize::try_from(size).map_err(|_| E_OUTOFMEMORY)?;
        if size == 0 {
            return Err(E_OUTOFMEMORY);
        }
        let layout = Layout::from_size_align(size, HEAP_ALIGNMENT).map_err(|_| E_OUTOFMEMORY)?;
        // SAFETY: `size` is non-zero and `Layout::from_size_align` accepted the
        // alignment, so `alloc_zeroed` receives a valid layout.
        let pointer = NonNull::new(unsafe { alloc_zeroed(layout) }).ok_or(E_OUTOFMEMORY)?;
        Ok(Self { pointer, layout })
    }

    fn address(&self) -> u64 {
        self.pointer.as_ptr() as u64
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: this allocation was made by `Memory::zeroed` with this exact
        // layout, and `Drop` runs once before the allocation is forgotten.
        unsafe { dealloc(self.pointer.as_ptr(), self.layout) };
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: HeapDesc,
    start: u64,
    // `None` means the placement range remains owned by the title.
    memory: Option<Memory>,
}

static FUNCTIONS: Table<24> = {
    let mut functions = object::d3d12_object(object::missing_table::<
        { object::ObjectKind::DescriptorHeap.index() },
        24,
    >());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const ();
    functions[8] = get_desc as *const ();
    functions[9] = start as *const ();
    functions[10] = start as *const ();
    Table(functions)
};

fn increment(kind: u32) -> Option<u32> {
    match kind {
        VIEWS => Some(VIEW_DESCRIPTOR_SIZE as u32),
        SAMPLERS => Some(SAMPLER_DESCRIPTOR_SIZE as u32),
        RENDER_TARGETS | DEPTH_STENCILS => Some(RTV_DSV_DESCRIPTOR_SIZE),
        _ => None,
    }
}

fn heap_size(desc: HeapDesc) -> Option<u64> {
    let increment = u64::from(increment(desc.kind)?);
    increment.checked_mul(u64::from(desc.count.max(1)))
}

// SAFETY: the caller must supply a readable `HeapDesc` at `pointer`.
unsafe fn read_description(pointer: *const HeapDesc) -> Option<HeapDesc> {
    // SAFETY: the safety contract is stated on this function; `as_ref` also
    // rejects a null pointer.
    unsafe { pointer.as_ref().copied() }
}

// SAFETY: `desc_ptr` must point to a readable `HeapDesc` followed by a readable
// `Placement`, as required by the console create-heap ABI.
unsafe fn read_placement(desc_ptr: *const HeapDesc) -> Placement {
    // SAFETY: the caller guarantees the extended description is in bounds;
    // `read_unaligned` permits the 64-bit fields to follow a 32-bit-aligned
    // `HeapDesc`.
    unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() }
}

// SAFETY: `out` must be non-null and point to a writable `HeapDesc`.
unsafe fn write_description(out: *mut HeapDesc, desc: HeapDesc) {
    // SAFETY: the safety contract is stated on this function.
    unsafe { out.write(desc) };
}

/// Creates a CPU-only console descriptor heap.
///
/// The ABI requires 16 readable bytes after `desc_ptr`, even when the placement
/// hint is ignored. An exact non-zero placement range is borrowed; otherwise a
/// zeroed 64-byte-aligned CPU allocation is owned by the returned object.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: `create_heap` validates `desc_ptr` through `read_description`,
    // which returns `None` for null.
    let Some(desc) = (unsafe { read_description(desc_ptr) }) else {
        return E_INVALIDARG;
    };
    let Some(size) = heap_size(desc) else {
        return E_INVALIDARG;
    };

    // SAFETY: a valid `HeapDesc` was read, and the console ABI requires the
    // extended `Placement` bytes immediately after it to be readable.
    let placement = unsafe { read_placement(desc_ptr) };
    let placed = placement.address != 0 && placement.size == size;
    debug!(?desc, placed, "console descriptor heap");

    let (start, memory) = if placed {
        if placement.address.checked_add(size).is_none() {
            return E_INVALIDARG;
        }
        (placement.address, None)
    } else {
        match Memory::zeroed(size) {
            Ok(memory) => {
                let start = memory.address();
                (start, Some(memory))
            }
            Err(hr) => return hr,
        }
    };

    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
    });
    object::hand_out(
        object::ObjectKind::DescriptorHeap.index(),
        heap,
        iid,
        &HEAP_IIDS,
        out,
    )
}

/// Returns the console descriptor increment, or zero for an unknown kind.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, kept as words until a command needs a host view.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RtvRecord {
    pub(crate) tag: u32,
    pub(crate) described: u32,
    pub(crate) resource: This,
    pub(crate) desc: [u32; 6],
}
pub(crate) const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

/// Device method 0xa0: records the view at `handle` (descriptor memory).
///
/// A zero handle is a no-op; a null description records an undescribed view.
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method 0xa8: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation.
///
/// A title copies descriptors as bytes, so a copied handle must resolve the
/// same view: the index and generation travel with the descriptor. Entries
/// are never freed in this increment because no console resource releases
/// them yet; a released resource's entries would be reused under a new
/// generation, so descriptors naming the old one go stale instead of naming
/// whatever is made at the same address next.
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: BTreeMap<View, u32>,
    free: Vec<u32>,
}

static VIEW_TABLE: Mutex<Views> = Mutex::new(Views {
    list: Vec::new(),
    index: BTreeMap::new(),
    free: Vec::new(),
});
pub(crate) const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

fn views() -> MutexGuard<'static, Views> {
    VIEW_TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

impl Views {
    /// The record words of `view` as a table entry, if it has one.
    fn entry_of(&self, view: &View) -> Option<[u32; 2]> {
        let &i = self.index.get(view)?;
        Some([i, self.list[i as usize].1])
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

/// The two words that name `view` in a record: its table entry.
fn words_for(view: View) -> [u32; 2] {
    // A view written before keeps its entry and generation.
    if let Some(words) = views().entry_of(&view) {
        return words;
    }
    views().entry(view)
}

fn record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    let [i, generation] = words_for(view);
    // SAFETY: the handle is a descriptor slot, at least 16 bytes.
    unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) };
}

/// The view the record words `i` and `generation` name, if the entry is
/// still at that generation.
#[cfg(test)]
fn view_at(i: u32, generation: u32) -> Option<View> {
    let views = views();
    let (view, current) = views.list.get(i as usize)?;
    (*current == generation).then(|| view.clone())
}

/// The view recorded at `handle`, if one is (and its entry is current).
#[cfg(test)]
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method 0x88: a constant buffer view, `(address lo/hi, size)`.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    if let Some([lo, hi, size, _]) = words(desc) {
        let address = u64::from(lo) | u64::from(hi) << 32;
        record(handle, View::Constant(address, size));
    }
}

/// Device method 0x90: a shader resource view.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method 0x98: an unordered access view and its counter.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Device method 0x230: a shader resource view of memory the title placed
/// itself, `(resource desc, view desc, handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(false, resource, desc));
    }
}

/// Device method 0x238: an unordered access view of placed memory.
pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(true, resource, desc));
    }
}

/// Device method 0xb0: a sampler.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8: the console's own sampler description.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method 0xc0: `count` descriptors of `kind` from `src` to `dst`.
///
/// This layer has no title-write journal: the bytes are copied plainly.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    let len = u64::from(count) * step;
    if dst != 0 && src != 0 {
        // SAFETY: both ranges are descriptor slots the title owns, and `len`
        // bytes at each are valid for the copy.
        unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len as usize) };
    }
}

/// Device method 0xb8: ranges of descriptors (start and count each)
/// gathered from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let Some(step) = increment(kind) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                match dst.next() {
                    Some(next) => (to, room) = next,
                    None => return,
                }
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(object::ObjectKind::DescriptorHeap.index(), iid, found, out)
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

extern "system" fn get_desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: the ABI makes a null output valid for this void method, and
        // the non-null branch supplies a writable `HeapDesc`.
        unsafe { write_description(out, heap(this).desc) };
    }
}

extern "system" fn start(this: This) -> u64 {
    heap_start(this)
}

fn heap(this: This) -> &'static Heap {
    // SAFETY: every handle passed to these methods comes from `create_heap`,
    // whose `Object` is the first field of a live `Heap`.
    unsafe { &*this.cast::<Heap>() }
}

/// Returns the CPU/GPU start address held by a console descriptor heap.
pub(crate) fn heap_start(this: This) -> u64 {
    heap(this).start
}

/// Returns a copy of a console descriptor heap's description.
#[cfg(test)]
pub(crate) fn heap_description(this: This) -> HeapDesc {
    heap(this).desc
}

/// Reports whether a console descriptor heap contains sampler descriptors.
#[cfg(test)]
pub(crate) fn heap_is_sampler(this: This) -> bool {
    heap(this).desc.kind == SAMPLERS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device;
    use crate::object::{E_NOINTERFACE, E_POINTER, S_FALSE, S_OK};
    use std::mem::offset_of;
    use std::mem::{align_of, size_of as mem_size_of};
    use std::ptr::null;
    use std::ptr::null_mut;
    use std::slice;

    #[repr(C)]
    struct Extended {
        desc: HeapDesc,
        placement: Placement,
    }

    fn create_with(
        desc: HeapDesc,
        placement: Placement,
        iid: *const Iid,
        out: *mut This,
    ) -> HResult {
        let extended = Extended { desc, placement };
        create_heap(null_mut(), &extended.desc, iid, out)
    }

    fn new_heap(desc: HeapDesc, placement: Placement) -> This {
        let mut out: This = null_mut();
        assert_eq!(create_with(desc, placement, &HEAP_IIDS[0], &mut out), S_OK);
        out
    }

    fn release_all(this: This) {
        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        while release(this) != 0 {}
    }

    fn refs(this: This) -> u32 {
        // SAFETY: `this` is a live descriptor heap returned by `create_heap`.
        unsafe { &*this }.ref_count()
    }

    fn desc(kind: u32, count: u32) -> HeapDesc {
        HeapDesc {
            kind,
            count,
            flags: 0x8000_0001,
            nodes: 3,
        }
    }

    #[test]
    fn layouts_and_guids_match_console_abi() {
        assert_eq!(mem_size_of::<HeapDesc>(), 16);
        assert_eq!(align_of::<HeapDesc>(), 4);
        assert_eq!(offset_of!(HeapDesc, kind), 0);
        assert_eq!(offset_of!(HeapDesc, count), 4);
        assert_eq!(offset_of!(HeapDesc, flags), 8);
        assert_eq!(offset_of!(HeapDesc, nodes), 12);

        assert_eq!(mem_size_of::<Placement>(), 16);
        assert_eq!(align_of::<Placement>(), 8);
        assert_eq!(offset_of!(Placement, address), 0);
        assert_eq!(offset_of!(Placement, size), 8);

        assert_eq!(mem_size_of::<Extended>(), 32);
        assert_eq!(offset_of!(Extended, placement), 16);
        assert_eq!(offset_of!(Heap, object), 0);
        assert_eq!(offset_of!(Heap, desc), 0x10);
        assert_eq!(offset_of!(Heap, start), 0x20);

        let guids = HEAP_IIDS.map(|iid| object::guid_text(&iid));
        assert_eq!(guids[0], "8efb471d-616c-4f49-90f7-127bb763fa51");
        assert_eq!(guids[1], "63ee58fb-1268-4835-86da-f008ce62f0d6");
        assert_eq!(guids[2], "905db94b-a00c-4140-9df5-2b64ca9ea357");
        assert_eq!(guids[3], "c4fec28f-7966-4e95-9f94-f431cb56c3b8");

        assert_eq!(
            increment_size(null_mut(), VIEWS),
            VIEW_DESCRIPTOR_SIZE as u32
        );
        assert_eq!(
            increment_size(null_mut(), SAMPLERS),
            SAMPLER_DESCRIPTOR_SIZE as u32
        );
        assert_eq!(increment_size(null_mut(), RENDER_TARGETS), 128);
        assert_eq!(increment_size(null_mut(), DEPTH_STENCILS), 128);
        assert_eq!(increment_size(null_mut(), 4), 0);
    }

    #[test]
    fn vtable_slots_match_console_contract() {
        assert_eq!(FUNCTIONS.0.len(), 24);
        assert!(FUNCTIONS.0.iter().all(|slot| !slot.is_null()));
        assert_eq!(FUNCTIONS.0[0], query as *const ());
        assert_eq!(FUNCTIONS.0[1], object::add_ref as *const ());
        assert_eq!(FUNCTIONS.0[2], release as *const ());
        assert_eq!(FUNCTIONS.0[7], object::parent_device as *const ());
        assert_eq!(FUNCTIONS.0[8], get_desc as *const ());
        assert_eq!(FUNCTIONS.0[9], start as *const ());
        assert_eq!(FUNCTIONS.0[10], start as *const ());
        assert_eq!(FUNCTIONS.0[9], FUNCTIONS.0[10]);
    }

    #[test]
    fn owned_heaps_are_sized_aligned_zeroed_and_writable() {
        for (kind, increment) in [
            (VIEWS, VIEW_DESCRIPTOR_SIZE),
            (SAMPLERS, SAMPLER_DESCRIPTOR_SIZE),
            (RENDER_TARGETS, RTV_DSV_DESCRIPTOR_SIZE as usize),
            (DEPTH_STENCILS, RTV_DSV_DESCRIPTOR_SIZE as usize),
        ] {
            for count in [0, 3] {
                let description = desc(kind, count);
                let this = new_heap(description, Placement::default());
                let expected = increment * usize::try_from(count.max(1)).unwrap();
                let cpu: extern "system" fn(This) -> u64 = object::slot(this, 0x48);
                let gpu: extern "system" fn(This) -> u64 = object::slot(this, 0x50);
                let address = cpu(this);

                assert_eq!(address % HEAP_ALIGNMENT as u64, 0);
                assert_eq!(gpu(this), address);
                assert_eq!(heap_start(this), address);
                assert_eq!(heap_description(this), description);
                assert_eq!(heap_is_sampler(this), kind == SAMPLERS);

                let heap = heap(this);
                let memory = heap.memory.as_ref().unwrap();
                assert_eq!(memory.layout.size(), expected);
                assert_eq!(memory.address(), address);

                // SAFETY: the owned allocation is `expected` readable bytes and
                // remains live until `release_all` below.
                let bytes = unsafe { slice::from_raw_parts(address as *const u8, expected) };
                assert!(bytes.iter().all(|byte| *byte == 0));

                // SAFETY: the allocation is writable and `expected` is
                // non-zero, so the final byte is in bounds.
                unsafe { (address as *mut u8).add(expected - 1).write(0x5a) };
                // SAFETY: the same final byte remains in bounds and live.
                assert_eq!(unsafe { *(address as *const u8).add(expected - 1) }, 0x5a);

                release_all(this);
            }
        }
    }

    #[test]
    fn placement_hints_are_accepted_only_for_exact_nonzero_ranges() {
        let description = desc(VIEWS, 4);
        let size = u64::from(VIEW_DESCRIPTOR_SIZE as u32) * 4;
        let mut borrowed = vec![0xa5_a5_a5_a5_a5_a5_a5_a5_u64; 16];
        let address = borrowed.as_mut_ptr() as u64;

        let placed = new_heap(description, Placement { address, size });
        assert_eq!(heap_start(placed), address);
        assert!(heap(placed).memory.is_none());
        release_all(placed);
        assert!(
            borrowed
                .iter()
                .all(|word| *word == 0xa5_a5_a5_a5_a5_a5_a5_a5)
        );

        for placement in [
            Placement { address: 0, size },
            Placement {
                address,
                size: size - 1,
            },
        ] {
            let owned = new_heap(description, placement);
            assert_ne!(heap_start(owned), placement.address);
            assert!(heap(owned).memory.is_some());
            release_all(owned);
            assert!(
                borrowed
                    .iter()
                    .all(|word| *word == 0xa5_a5_a5_a5_a5_a5_a5_a5)
            );
        }
    }

    #[test]
    fn placed_heaps_borrow_memory_without_freeing_it() {
        let mut borrowed = vec![0x1111_1111_1111_1111_u64; 16];
        let address = borrowed.as_mut_ptr() as u64;
        let this = new_heap(desc(VIEWS, 4), Placement { address, size: 128 });

        assert!(heap(this).memory.is_none());
        // SAFETY: the hint exactly covers the live `u64` allocation, and the
        // heap borrows it without taking ownership.
        unsafe { (address as *mut u64).write(0x2222_2222_2222_2222) };
        assert_eq!(borrowed[0], 0x2222_2222_2222_2222);

        release_all(this);

        borrowed[1] = 0x3333_3333_3333_3333;
        assert_eq!(borrowed[1], 0x3333_3333_3333_3333);
        assert_eq!(borrowed[2], 0x1111_1111_1111_1111);
    }

    #[test]
    fn description_and_start_getters_match_abi() {
        let description = desc(SAMPLERS, 7);
        let this = new_heap(description, Placement::default());

        let mut output = HeapDesc::default();
        let get_description: extern "system" fn(This, *mut HeapDesc) = object::slot(this, 0x40);
        get_description(this, &mut output);
        assert_eq!(output, description);
        get_description(this, null_mut());

        let cpu: extern "system" fn(This) -> u64 = object::slot(this, 0x48);
        let gpu: extern "system" fn(This) -> u64 = object::slot(this, 0x50);
        assert_eq!(cpu(this), heap_start(this));
        assert_eq!(gpu(this), heap_start(this));

        let parent: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0x38);
        for iid in [
            &device::DEVICE_IIDS[0],
            &device::LEVEL_IIDS[0],
            &device::LEVEL_IIDS[1],
        ] {
            let mut out: This = null_mut();
            assert_eq!(parent(this, iid, &mut out), S_OK);
            assert_eq!(out, device::device());
            object::release(out);
        }
        assert_eq!(parent(this, &device::DEVICE_IIDS[0], null_mut()), E_POINTER);

        release_all(this);
    }

    #[test]
    fn creation_rejects_invalid_arguments_and_overflowing_hints() {
        let description = desc(VIEWS, 4);
        let mut out: This = null_mut();

        assert_eq!(
            create_heap(null_mut(), null(), &HEAP_IIDS[0], &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());

        for kind in [4, u32::MAX] {
            out = null_mut();
            assert_eq!(
                create_with(desc(kind, 1), Placement::default(), &HEAP_IIDS[0], &mut out),
                E_INVALIDARG
            );
            assert!(out.is_null());
        }

        let unknown = object::guid(0x1234, 0x5678, 0x9abc, [1, 2, 3, 4, 5, 6, 7, 8]);
        out = null_mut();
        assert_eq!(
            create_with(description, Placement::default(), &unknown, &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());

        out = null_mut();
        assert_eq!(
            create_with(description, Placement::default(), null(), &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());

        assert_eq!(
            create_with(description, Placement::default(), &HEAP_IIDS[0], null_mut()),
            S_FALSE
        );

        out = null_mut();
        assert_eq!(
            create_with(
                description,
                Placement {
                    address: u64::MAX - 16,
                    size: 128,
                },
                &HEAP_IIDS[0],
                &mut out,
            ),
            E_INVALIDARG
        );
        assert!(out.is_null());
    }

    #[test]
    fn query_addref_release_lifetime_matches_com() {
        let this = new_heap(desc(VIEWS, 2), Placement::default());
        assert_eq!(refs(this), 1);

        let query: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0);
        for iid in [
            object::IUNKNOWN,
            HEAP_IIDS[0],
            HEAP_IIDS[1],
            HEAP_IIDS[2],
            HEAP_IIDS[3],
        ] {
            let mut found: This = null_mut();
            assert_eq!(query(this, &iid, &mut found), S_OK);
            assert_eq!(found, this);
        }
        assert_eq!(refs(this), 6);

        let unknown = object::guid(0x1234, 0x5678, 0x9abc, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut found = this;
        assert_eq!(query(this, &unknown, &mut found), E_NOINTERFACE);
        assert!(found.is_null());
        assert_eq!(refs(this), 6);

        found = this;
        assert_eq!(query(this, null(), &mut found), E_NOINTERFACE);
        assert!(found.is_null());
        assert_eq!(refs(this), 6);

        assert_eq!(query(this, &HEAP_IIDS[0], null_mut()), E_POINTER);
        assert_eq!(refs(this), 6);

        let add_ref: extern "system" fn(This) -> u32 = object::slot(this, 0x8);
        assert_eq!(add_ref(this), 7);
        assert_eq!(refs(this), 7);

        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        for expected in (1..=6).rev() {
            assert_eq!(release(this), expected);
        }
        assert_eq!(release(this), 0);
    }

    fn views(count: usize) -> Vec<u8> {
        let mut bytes = vec![0_u8; count * VIEW_DESCRIPTOR_SIZE];
        for index in 0..count {
            bytes[index * VIEW_DESCRIPTOR_SIZE..(index + 1) * VIEW_DESCRIPTOR_SIZE]
                .fill(index as u8);
        }
        bytes
    }

    #[test]
    fn descriptor_records_match_console_abi_layouts() {
        assert_eq!(mem_size_of::<RtvRecord>(), 40);
        assert_eq!(align_of::<RtvRecord>(), align_of::<u64>());
        assert_eq!(offset_of!(RtvRecord, tag), 0);
        assert_eq!(offset_of!(RtvRecord, described), 4);
        assert_eq!(offset_of!(RtvRecord, resource), 8);
        assert_eq!(offset_of!(RtvRecord, desc), 16);
        assert_eq!(mem_size_of::<[u32; 3]>(), 12);

        assert_eq!(RTV_TAG, u32::from_le_bytes(*b"vRTV"));
        assert_eq!(DSV_TAG, u32::from_le_bytes(*b"vDSV"));
        assert_eq!(VIEW_TAG, u32::from_le_bytes(*b"vVIE"));
        assert!(mem_size_of::<RtvRecord>() <= RTV_DSV_DESCRIPTOR_SIZE as usize);
    }

    #[test]
    fn render_target_and_depth_records_write_their_words() {
        let desc = [1, 2, 3, 4, 5, 6];
        let mut buffer = vec![0xa5_u8; 2 * RTV_DSV_DESCRIPTOR_SIZE as usize];
        let first = buffer.as_mut_ptr() as u64;
        let second = first + u64::from(RTV_DSV_DESCRIPTOR_SIZE);
        let resource = device::device();

        create_rtv(null_mut(), resource, &desc, first);
        // SAFETY: `create_rtv` wrote a complete `RtvRecord` into this slot.
        let recorded = unsafe { (first as *const RtvRecord).read_unaligned() };
        assert_eq!(
            recorded,
            RtvRecord {
                tag: RTV_TAG,
                described: 1,
                resource,
                desc,
            }
        );

        create_rtv(null_mut(), resource, null(), second);
        // SAFETY: `create_rtv` wrote a complete `RtvRecord` into this slot.
        let recorded = unsafe { (second as *const RtvRecord).read_unaligned() };
        assert_eq!(
            recorded,
            RtvRecord {
                tag: RTV_TAG,
                described: 0,
                resource,
                desc: [0; 6],
            }
        );

        create_dsv(null_mut(), resource, &desc, second);
        // SAFETY: `create_dsv` wrote a complete `RtvRecord` into this slot.
        let recorded = unsafe { (second as *const RtvRecord).read_unaligned() };
        assert_eq!(
            recorded,
            RtvRecord {
                tag: DSV_TAG,
                described: 1,
                resource,
                desc,
            }
        );

        let before = buffer.clone();
        create_rtv(null_mut(), resource, &desc, 0);
        create_dsv(null_mut(), resource, &desc, 0);
        assert_eq!(buffer, before);
    }

    #[test]
    fn constant_buffer_records_resolve_to_the_constant_view() {
        let desc = [0x1234_5678, 0x9abc, 256, 0xffff_ffff];
        let mut slot = [0_u8; VIEW_DESCRIPTOR_SIZE];
        let handle = slot.as_mut_ptr() as u64;
        create_cbv(null_mut(), &desc, handle);
        assert_eq!(view(handle), Some(View::Constant(0x9abc_1234_5678, 256)));

        // The same view at another handle keeps the same entry and generation.
        let mut other = [0_u8; VIEW_DESCRIPTOR_SIZE];
        let other_handle = other.as_mut_ptr() as u64;
        create_cbv(null_mut(), &desc, other_handle);
        assert_eq!(&slot[..8], &other[..8]);
        assert_eq!(view(other_handle), view(handle));

        // A title copying the three record words keeps resolving the view.
        let mut copied = [0_u8; VIEW_DESCRIPTOR_SIZE];
        copied[..12].copy_from_slice(&slot[..12]);
        let copied_handle = copied.as_mut_ptr() as u64;
        assert_eq!(
            view(copied_handle),
            Some(View::Constant(0x9abc_1234_5678, 256))
        );

        // A null description writes nothing; a zero handle is a no-op.
        let mut untouched = [0xa5_u8; VIEW_DESCRIPTOR_SIZE];
        let untouched_handle = untouched.as_mut_ptr() as u64;
        create_cbv(null_mut(), null(), untouched_handle);
        assert!(untouched.iter().all(|byte| *byte == 0xa5));
        assert_eq!(view(untouched_handle), None);
        create_cbv(null_mut(), &desc, 0);
        assert_eq!(view(0), None);
    }

    #[test]
    fn shader_and_unordered_records_round_trip() {
        let resource = device::device();
        let desc = [9_u32; 10];
        let mut slot = [0_u8; 2 * VIEW_DESCRIPTOR_SIZE];
        let first = slot.as_mut_ptr() as u64;
        let second = first + VIEW_DESCRIPTOR_SIZE as u64;

        create_srv(null_mut(), resource, &desc, first);
        assert_eq!(
            view(first),
            Some(View::Shader(resource as usize, Some(desc)))
        );
        create_srv(null_mut(), resource, null(), second);
        assert_eq!(view(second), Some(View::Shader(resource as usize, None)));

        create_uav(null_mut(), resource, null(), &desc, first);
        assert_eq!(
            view(first),
            Some(View::Unordered(resource as usize, 0, Some(desc)))
        );
        create_uav(null_mut(), resource, resource, null(), second);
        assert_eq!(
            view(second),
            Some(View::Unordered(resource as usize, resource as usize, None))
        );
    }

    #[test]
    fn placed_and_sampler_records_round_trip() {
        let resource_words = [1_u32; 14];
        let desc_words: [u32; 16] = std::array::from_fn(|i| i as u32 + 1);
        let mut slot = [0_u8; 3 * VIEW_DESCRIPTOR_SIZE];
        let first = slot.as_mut_ptr() as u64;
        let second = first + VIEW_DESCRIPTOR_SIZE as u64;
        let third = second + VIEW_DESCRIPTOR_SIZE as u64;

        create_placed_srv(null_mut(), &resource_words, &desc_words, first);
        assert_eq!(
            view(first),
            Some(View::Placed(false, resource_words, desc_words))
        );
        create_placed_uav(null_mut(), &resource_words, &desc_words, second);
        assert_eq!(
            view(second),
            Some(View::Placed(true, resource_words, desc_words))
        );

        // A missing description writes nothing.
        let mut untouched = [0xa5_u8; VIEW_DESCRIPTOR_SIZE];
        let untouched_handle = untouched.as_mut_ptr() as u64;
        create_placed_srv(null_mut(), &resource_words, null(), untouched_handle);
        create_placed_uav(null_mut(), null(), &desc_words, untouched_handle);
        assert!(untouched.iter().all(|byte| *byte == 0xa5));

        let sampler = [7_u32; 13];
        create_sampler(null_mut(), &sampler, third);
        assert_eq!(view(third), Some(View::Sampler(sampler)));
        let console: [u32; 27] = std::array::from_fn(|i| i as u32);
        create_sampler_x(null_mut(), &console, third);
        assert_eq!(view(third), Some(View::ConsoleSampler(console)));

        let mut untouched = [0xa5_u8; VIEW_DESCRIPTOR_SIZE];
        let untouched_handle = untouched.as_mut_ptr() as u64;
        create_sampler(null_mut(), null(), untouched_handle);
        create_sampler_x(null_mut(), null(), untouched_handle);
        assert!(untouched.iter().all(|byte| *byte == 0xa5));
        assert_eq!(view(untouched_handle), None);
    }

    #[test]
    fn copy_simple_copies_the_increment_bytes_for_views_and_samplers() {
        let source = views(8);
        let mut destination = vec![0_u8; source.len()];
        copy_simple(
            null_mut(),
            3,
            destination.as_mut_ptr() as u64,
            source.as_ptr() as u64,
            VIEWS,
        );
        assert_eq!(&destination[..96], &source[..96]);
        assert!(destination[96..].iter().all(|byte| *byte == 0));

        let untouched = destination.clone();
        copy_simple(
            null_mut(),
            3,
            destination.as_mut_ptr() as u64,
            source.as_ptr() as u64,
            9,
        );
        copy_simple(null_mut(), 3, 0, source.as_ptr() as u64, VIEWS);
        copy_simple(null_mut(), 3, destination.as_mut_ptr() as u64, 0, VIEWS);
        assert_eq!(destination, untouched);

        let mut samplers = vec![0_u8; 64];
        copy_simple(
            null_mut(),
            2,
            samplers.as_mut_ptr() as u64,
            source.as_ptr() as u64,
            SAMPLERS,
        );
        assert_eq!(&samplers[..32], &source[..32]);
        assert!(samplers[32..].iter().all(|byte| *byte == 0));
    }

    #[test]
    fn copy_scatters_source_ranges_into_destination_ranges_in_order() {
        let source = views(8);
        let src = source.as_ptr() as u64;
        let mut destination = vec![0xee_u8; 6 * VIEW_DESCRIPTOR_SIZE];
        let dst = destination.as_mut_ptr() as u64;
        let src_starts = [src, src + 4 * VIEW_DESCRIPTOR_SIZE as u64];
        let src_sizes = [2_u32, 3];
        let dst_starts = [dst, dst + 2 * VIEW_DESCRIPTOR_SIZE as u64];
        let dst_sizes = [1_u32, 4];

        copy(
            null_mut(),
            2,
            dst_starts.as_ptr(),
            dst_sizes.as_ptr(),
            2,
            src_starts.as_ptr(),
            src_sizes.as_ptr(),
            VIEWS,
        );
        assert_eq!(&destination[..32], &source[..32]);
        assert!(
            destination[VIEW_DESCRIPTOR_SIZE..2 * VIEW_DESCRIPTOR_SIZE]
                .iter()
                .all(|byte| *byte == 0xee)
        );
        // The first source range's second descriptor spills into the second
        // destination range, ahead of the second source range.
        assert_eq!(
            &destination[2 * VIEW_DESCRIPTOR_SIZE..3 * VIEW_DESCRIPTOR_SIZE],
            &source[VIEW_DESCRIPTOR_SIZE..2 * VIEW_DESCRIPTOR_SIZE]
        );
        assert_eq!(
            &destination[3 * VIEW_DESCRIPTOR_SIZE..6 * VIEW_DESCRIPTOR_SIZE],
            &source[4 * VIEW_DESCRIPTOR_SIZE..7 * VIEW_DESCRIPTOR_SIZE]
        );

        // Destinations running out drops the rest of the source.
        let mut small = vec![0xee_u8; 2 * VIEW_DESCRIPTOR_SIZE];
        let small_starts = [small.as_mut_ptr() as u64];
        let small_sizes = [2_u32];
        copy(
            null_mut(),
            1,
            small_starts.as_ptr(),
            small_sizes.as_ptr(),
            1,
            src_starts.as_ptr(),
            &3_u32,
            VIEWS,
        );
        assert_eq!(small, source[..2 * VIEW_DESCRIPTOR_SIZE]);

        // A null size array means one descriptor per range.
        let mut one_each = vec![0xee_u8; 2 * VIEW_DESCRIPTOR_SIZE];
        let starts = [
            one_each.as_mut_ptr() as u64,
            one_each.as_mut_ptr() as u64 + VIEW_DESCRIPTOR_SIZE as u64,
        ];
        copy(
            null_mut(),
            2,
            starts.as_ptr(),
            null(),
            2,
            src_starts.as_ptr(),
            null(),
            VIEWS,
        );
        assert_eq!(&one_each[..32], &source[..32]);
        assert_eq!(
            &one_each[32..],
            &source[4 * VIEW_DESCRIPTOR_SIZE..5 * VIEW_DESCRIPTOR_SIZE]
        );

        // Null starts and unknown kinds leave the destination alone.
        let untouched = one_each.clone();
        copy(
            null_mut(),
            2,
            starts.as_ptr(),
            null(),
            2,
            null(),
            null(),
            VIEWS,
        );
        copy(
            null_mut(),
            2,
            null(),
            null(),
            2,
            src_starts.as_ptr(),
            null(),
            VIEWS,
        );
        copy(
            null_mut(),
            2,
            starts.as_ptr(),
            null(),
            2,
            src_starts.as_ptr(),
            null(),
            4,
        );
        assert_eq!(one_each, untouched);
    }
}
