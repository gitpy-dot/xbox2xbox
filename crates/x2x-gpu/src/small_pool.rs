//! Small device-local buffers packed together into shared heaps.
//!
//! AMDs driver reserves a full 256 KiB of local memory for every committed
//! buffer however small it is, so the handful of tiny GPU buffers the layer
//! owns (staging pieces, fences' readbacks, per-list bookkeeping) cost far
//! more than their bytes. Buffers of [`MOST`] bytes or less are placed at
//! [`SLOT`] multiples inside [`BLOCK`]-byte heaps reserved for buffers only.
//!
//! Lifetime follows the reference: a slot is free again only when nothing
//! but the pool itself holds a reference to the buffer that was there, so no
//! recorded or in-flight work can still read it ([`Pool::reclaim`]). Callers
//! just drop their buffers.
//!
//! `X2X_SMALL_POOL=0` turns placement off; every buffer is then committed.
//!
//! Behavior modeled on VIctory-xmem `crates/victory-gpu/src/card_pool.rs`
//! (commit `4e6fdc0`, author Bushyon), read-only reference; this code is our
//! own.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::host::HostDevice;
use crate::host_resource::{HostHeap, HostResource};

/// Bytes of one shared heap.
pub(crate) const BLOCK: u64 = 64 * SLOT;
/// Bytes of one slot: the placement alignment the host requires of buffers.
pub(crate) const SLOT: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
/// Slots in a heap: one bit each in a block's word.
const SLOTS: u32 = (BLOCK / SLOT) as u32;
/// The largest buffer placed here (four slots).
pub(crate) const MOST: u64 = 256 << 10;
/// How often slots held by buffers nothing references are looked for, unless
/// there is no room without them.
const RECLAIM_EVERY: Duration = Duration::from_secs(1);

/// Whether small buffers are placed here (`X2X_SMALL_POOL=0`: no).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("X2X_SMALL_POOL").is_none_or(|v| v != "0"))
}

/// The bits of `n` slots from `first`.
fn mask(first: u32, n: u32) -> u64 {
    (if n >= 64 { u64::MAX } else { (1u64 << n) - 1 }) << first
}

/// Slot occupancy of a pool's heaps, one word per heap. No COM, no clock.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Occupancy {
    blocks: Vec<u64>,
}

impl Occupancy {
    /// Heap and first slot of `n` free slots in a row, if any heap has them.
    pub(crate) fn room(&self, n: u32) -> Option<(usize, u32)> {
        debug_assert!((1..=SLOTS).contains(&n));
        self.blocks.iter().enumerate().find_map(|(block, used)| {
            (0..=SLOTS - n)
                .find(|&first| used & mask(first, n) == 0)
                .map(|first| (block, first))
        })
    }

    /// Marks `n` slots from `first` in `block` as taken.
    pub(crate) fn take(&mut self, block: usize, first: u32, n: u32) {
        debug_assert_eq!(self.blocks[block] & mask(first, n), 0);
        self.blocks[block] |= mask(first, n);
    }

    /// Marks `n` slots from `first` in `block` as free.
    pub(crate) fn free(&mut self, block: usize, first: u32, n: u32) {
        self.blocks[block] &= !mask(first, n);
    }

    /// Adds an empty heap.
    pub(crate) fn add_block(&mut self) -> usize {
        self.blocks.push(0);
        self.blocks.len() - 1
    }

    /// Whether heap `block` holds no slots.
    pub(crate) fn empty(&self, block: usize) -> bool {
        self.blocks[block] == 0
    }

    /// Removes heap `block`, moving the last heap's word into its place.
    /// Returns the index the last heap moved to, if it moved.
    pub(crate) fn remove(&mut self, block: usize) -> Option<usize> {
        debug_assert_eq!(self.blocks[block], 0, "only an empty heap is removed");
        let last = self.blocks.len() - 1;
        self.blocks.swap_remove(block);
        (block != last).then_some(block)
    }

    /// Bytes of the slots in use.
    pub(crate) fn bytes_in_use(&self) -> u64 {
        let used: u32 = self.blocks.iter().map(|word| word.count_ones()).sum();
        u64::from(used) * SLOT
    }

    /// Heaps made.
    pub(crate) fn blocks(&self) -> usize {
        self.blocks.len()
    }
}

/// What one placed buffer holds: the pool's own COM reference (kept so the
/// resource cannot die before its slots are freed), where it sits, its size
/// in slots.
struct Live {
    resource: ID3D12Resource,
    block: usize,
    first: u32,
    slots: u32,
}

struct Pool {
    device: usize,
    occupancy: Occupancy,
    heaps: Vec<HostHeap>,
    live: HashMap<usize, Live>,
    reclaimed: Option<Instant>,
}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// How many other holders reference the buffer: `AddRef` returns the count
/// with its own reference added; `Release` gives it back.
fn holders(resource: &ID3D12Resource) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = resource.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown`; adding and releasing one reference leaves the count as it
    // was, and the release returns it.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

impl Pool {
    /// Slots of buffers nothing but the pool references are free again, and
    /// heaps that then hold no slots are released.
    fn reclaim(&mut self) {
        self.reclaimed = Some(Instant::now());
        let occupancy = &mut self.occupancy;
        self.live.retain(|_, live| {
            if holders(&live.resource) <= 1 {
                occupancy.free(live.block, live.first, live.slots);
                false
            } else {
                true
            }
        });
        let mut block = 0;
        while block < self.heaps.len() {
            if self.occupancy.empty(block) {
                let moved = self.occupancy.remove(block);
                self.heaps.swap_remove(block);
                if let Some(moved_to) = moved {
                    for live in self.live.values_mut().filter(|l| l.block == moved_to) {
                        live.block = block;
                    }
                    // The heap that moved in may be empty too: look again.
                    continue;
                }
            }
            block += 1;
        }
    }

    /// Heap and first slot of `n` free slots: in a heap there, else after a
    /// reclaim, else in a new heap; `None` if the heap could not be made.
    fn place(&mut self, device: &HostDevice, n: u32) -> Option<(usize, u32)> {
        if self.reclaimed.is_none_or(|t| t.elapsed() >= RECLAIM_EVERY) {
            self.reclaim();
        }
        let at = self.occupancy.room(n).or_else(|| {
            self.reclaim();
            self.occupancy.room(n)
        });
        if let Some((block, first)) = at {
            self.occupancy.take(block, first, n);
            return Some((block, first));
        }
        self.add_heap(device)?;
        let (block, first) = self.occupancy.room(n)?;
        self.occupancy.take(block, first, n);
        Some((block, first))
    }

    fn add_heap(&mut self, device: &HostDevice) -> Option<usize> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        match device.create_heap(desc) {
            Ok(heap) => {
                self.heaps.push(heap);
                let block = self.occupancy.add_block();
                if self.heaps.len() % 16 == 1 {
                    tracing::info!(
                        blocks = self.heaps.len(),
                        mb = (self.heaps.len() as u64 * BLOCK) >> 20,
                        used_mb = self.occupancy.bytes_in_use() >> 20,
                        buffers = self.live.len(),
                        "small device-local buffers: a heap more (X2X_SMALL_POOL)"
                    );
                }
                Some(block)
            }
            Err(error) => {
                tracing::warn!(%error, "no heap for small buffers; a committed one is made");
                None
            }
        }
    }
}

fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

/// A `size`-byte default-heap buffer shaders may write, placed in a shared
/// heap; `None` when placement is off, the buffer is too big for the pool, or
/// the heap or buffer could not be made (the caller then creates a committed
/// one). The pool keeps its own reference to the buffer, so its slot frees
/// only by [`Pool::reclaim`], once no other holder remains.
pub fn buffer(
    device: &HostDevice,
    size: u64,
    initial_state: D3D12_RESOURCE_STATES,
) -> Option<HostResource> {
    if !enabled() || size == 0 || size > MOST {
        return None;
    }
    let n = size.div_ceil(SLOT) as u32;
    let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    let identity = device.raw().as_raw() as usize;
    match &*guard {
        Some(pool) if pool.device != identity => {
            tracing::warn!("small-buffer pool belongs to another device; not used");
            return None;
        }
        Some(_) => {}
        None => {
            *guard = Some(Pool {
                device: identity,
                occupancy: Occupancy::default(),
                heaps: Vec::new(),
                live: HashMap::new(),
                reclaimed: None,
            });
        }
    }
    let pool = guard.as_mut()?;
    let (block, first) = pool.place(device, n)?;
    let made = device.create_placed_resource(
        &pool.heaps[block],
        u64::from(first) * SLOT,
        buffer_desc(size),
        initial_state,
        None,
    );
    let resource = match made {
        Ok(resource) => resource,
        Err(error) => {
            pool.occupancy.free(block, first, n);
            tracing::warn!(%error, size, "no placed small buffer; a committed one is made");
            return None;
        }
    };
    pool.live.insert(
        resource.raw().as_raw() as usize,
        Live {
            resource: resource.raw().clone(),
            block,
            first,
            slots: n,
        },
    );
    Some(resource)
}

/// Blocks made and the bytes of the slots in use; zeros when the pool was
/// never touched.
pub fn stats() -> (usize, u64) {
    let guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or((0, 0), |pool| {
        (pool.occupancy.blocks(), pool.occupancy.bytes_in_use())
    })
}

/// Reclaims now, ignoring the cadence (tests).
#[cfg(test)]
pub(crate) fn reclaim_now() {
    let mut guard = POOL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pool) = guard.as_mut() {
        pool.reclaim();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_cover_the_slots_asked() {
        assert_eq!(mask(0, 1), 1);
        assert_eq!(mask(3, 2), 0b11000);
        assert_eq!(mask(0, 64), u64::MAX);
        assert_eq!(mask(60, 4), 0xf << 60);
    }

    #[test]
    fn a_heap_carries_sixty_four_slots() {
        assert_eq!(SLOTS, 64);
        assert_eq!(BLOCK, u64::from(SLOTS) * SLOT);
        // A block-aligning buffer is the largest placed, in four slots.
        assert_eq!(MOST.div_ceil(SLOT), 4);
    }

    #[test]
    fn room_finds_runs_of_free_slots_in_order() {
        let mut occupancy = Occupancy::default();
        assert_eq!(occupancy.room(1), None, "no heaps");
        assert_eq!(occupancy.add_block(), 0);
        occupancy.take(0, 0, 1);
        occupancy.take(0, 2, 1);
        assert_eq!(occupancy.room(1), Some((0, 1)));
        occupancy.take(0, 1, 1);
        assert_eq!(occupancy.room(1), Some((0, 3)));
        assert_eq!(occupancy.room(3), Some((0, 3)));
        assert_eq!(occupancy.room(62), None);
        assert_eq!(occupancy.add_block(), 1);
        assert_eq!(occupancy.room(62), Some((1, 0)));
        assert_eq!(occupancy.room(64), Some((1, 0)));
    }

    #[test]
    fn freed_slots_join_their_neighbours() {
        let mut occupancy = Occupancy::default();
        occupancy.add_block();
        occupancy.take(0, 0, 4);
        occupancy.take(0, 8, 2);
        assert_eq!(
            occupancy.room(8),
            Some((0, 10)),
            "only 54 in a row after 10"
        );
        assert_eq!(occupancy.room(55), None);
        occupancy.free(0, 0, 4);
        assert_eq!(occupancy.room(8), Some((0, 0)));
        assert_eq!(occupancy.room(55), None);
        occupancy.free(0, 8, 2);
        assert_eq!(occupancy.room(10), Some((0, 0)));
        assert_eq!(occupancy.room(64), Some((0, 0)));
        assert_eq!(occupancy.bytes_in_use(), 0);
        occupancy.take(0, 60, 4);
        assert_eq!(occupancy.bytes_in_use(), 4 * SLOT);
    }

    #[test]
    fn many_small_buffers_fill_heaps_in_order() {
        let mut occupancy = Occupancy::default();
        for _ in 0..5000 {
            let at = if let Some(at) = occupancy.room(1) {
                at
            } else {
                occupancy.add_block();
                occupancy.room(1).expect("an empty heap has a slot")
            };
            occupancy.take(at.0, at.1, 1);
        }
        assert_eq!(occupancy.blocks(), 5000usize.div_ceil(SLOTS as usize));
        assert_eq!(occupancy.bytes_in_use(), 5000 * SLOT);
    }

    /// Placed buffers land at distinct 64 KiB multiples and a slot is taken
    /// again only once nothing but the pool holds its buffer.
    #[test]
    #[ignore = "WARP smoke test; set X2X_GPU_SMOKE=1 to opt in explicitly"]
    fn placed_slot_is_taken_again_only_when_the_pool_holds_alone() {
        if std::env::var_os("X2X_GPU_SMOKE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return;
        }
        let device = HostDevice::create(crate::dxgi::HostOptions {
            warp: true,
            ..Default::default()
        })
        .expect("WARP device");
        let at = HostResource::gpu_virtual_address;
        let first = buffer(&device, 64 << 10, D3D12_RESOURCE_STATE_COMMON).expect("placed");
        let first_at = at(&first);
        assert_eq!(first_at % SLOT, 0);
        let others: Vec<_> = (0..80)
            .map(|_| buffer(&device, 256, D3D12_RESOURCE_STATE_COMMON).expect("placed"))
            .collect();
        let addresses: std::collections::HashSet<u64> = others.iter().map(at).collect();
        assert_eq!(addresses.len(), others.len(), "distinct slots");
        assert!(
            !addresses.contains(&first_at),
            "a held buffer's slot is not given out"
        );
        assert!(
            addresses.iter().all(|a| a % SLOT == 0),
            "every buffer starts at a slot multiple"
        );
        // `first` keeps its heap; the 80 others span a second one.
        assert_eq!(stats().0, 2, "two heaps for 81 slots");
        let freed_at = at(&others[0]);
        drop(others);
        reclaim_now();
        assert!(
            stats().1 < 80 * SLOT,
            "the dropped buffers' slots are free again"
        );
        assert_eq!(stats().0, 1, "the heap that emptied is released");
        let again = buffer(&device, 256, D3D12_RESOURCE_STATE_COMMON).expect("placed");
        assert_eq!(
            at(&again),
            freed_at,
            "a freed slot is handed out again at its offset"
        );
        drop(again);
        drop(first);
        reclaim_now();
        assert_eq!(stats(), (0, 0), "the last heap is released too");
    }

    #[test]
    fn a_removed_heap_is_replaced_by_the_last_one() {
        let mut occupancy = Occupancy::default();
        occupancy.add_block();
        occupancy.add_block();
        occupancy.add_block();
        occupancy.take(2, 0, 1);
        assert_eq!(occupancy.remove(0), Some(0), "the last heap moved to 0");
        assert_eq!(occupancy.blocks(), 2);
        assert!(
            !occupancy.empty(0),
            "the moved third heap keeps its taken slot"
        );
        assert_eq!(occupancy.room(63), Some((0, 1)));
        assert_eq!(occupancy.remove(1), None, "the last heap just went");
        assert_eq!(occupancy.blocks(), 1);
        assert!(!occupancy.empty(0), "the taken slot is still there");
    }
}
