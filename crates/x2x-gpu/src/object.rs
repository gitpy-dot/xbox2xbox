//! Raw console COM objects and CPU-checkable D3D12.X object contracts.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI layer is ported from VIctory-7900XTX's `victory-gpu::object`
//! (Marvisak and contributors) under GPL-3.0-or-later. The CPU identity/store
//! models remain independent, synthetic contract checks.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::error::{GpuError, Result};

pub type HResult = i32;
pub type Iid = [u8; 16];

pub const S_OK: HResult = 0;
pub const S_FALSE: HResult = 1;
pub const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
pub const E_FAIL: HResult = 0x8000_4005_u32 as i32;
pub const E_NOINTERFACE: HResult = 0x8000_4002_u32 as i32;
pub const E_POINTER: HResult = 0x8000_4003_u32 as i32;
pub const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
pub const E_OUTOFMEMORY: HResult = 0x8007_000e_u32 as i32;
pub const NOT_FOUND: HResult = 0x887a_0002_u32 as i32;
pub const MORE_DATA: HResult = 0x887a_0003_u32 as i32;

/// Construct an interface ID in Windows' little-endian field order.
pub const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Iid {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}

pub fn guid_text(g: &Iid) -> String {
    let a = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let b = u16::from_le_bytes([g[4], g[5]]);
    let c = u16::from_le_bytes([g[6], g[7]]);
    let tail: String = g[8..].iter().map(|x| format!("{x:02x}")).collect();
    format!("{a:08x}-{b:04x}-{c:04x}-{}-{}", &tail[..4], &tail[4..])
}

pub const IUNKNOWN: Iid = guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

/// The header every raw console COM object starts with.
#[repr(C)]
pub struct Object {
    functions: *const *const (),
    /// Device index (bits 0-2) and bookkeeping bits; initially all zero.
    bits: u32,
    refs: AtomicU32,
}
// SAFETY: the vtable is static and immutable, and the reference count is atomic.
unsafe impl Sync for Object {}

impl Object {
    pub(crate) const fn new<const N: usize>(table: &'static Table<N>) -> Self {
        Self {
            functions: table.0.as_ptr(),
            bits: 0,
            refs: AtomicU32::new(0),
        }
    }
    #[cfg(test)]
    pub(crate) fn ref_count(&self) -> u32 {
        self.refs.load(Ordering::Relaxed)
    }
}

/// A title-facing console object pointer. The pointee starts with [`Object`].
pub type This = *const Object;

#[repr(transparent)]
pub(crate) struct Table<const N: usize>(pub [*const (); N]);
// SAFETY: the table contains function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

pub(crate) extern "system" fn add_ref(this: This) -> u32 {
    // SAFETY: COM methods receive one of our live objects.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

/// A method the console exposes but whose effect the layer intentionally
/// ignores (for example a debug error filter). Accepting it keeps the title
/// going without pretending anything happened.
pub(crate) extern "system" fn ignore() -> HResult {
    S_OK
}

pub(crate) extern "system" fn release(this: This) -> u32 {
    // SAFETY: COM methods receive one of our live objects. Static objects are
    // never freed, so an extra release leaves the count at zero.
    let refs = &unsafe { &*this }.refs;
    let mut value = refs.load(Ordering::Relaxed);
    while value != 0 {
        match refs.compare_exchange_weak(value, value - 1, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => value = actual,
        }
    }
    refs.load(Ordering::Relaxed)
}

/// Hands out a new reference to `found`, or null and `E_NOINTERFACE`.
pub(crate) fn answer(kind: usize, iid: *const Iid, found: Option<This>, out: *mut This) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    let Some(object) = found else {
        // SAFETY: the title passes an interface id; null is tolerated.
        let iid = unsafe { iid.as_ref() }.map(guid_text).unwrap_or_default();
        tracing::warn!(object = KINDS[kind], %iid, "unknown interface");
        // SAFETY: checked non-null; the title supplies room for a pointer.
        unsafe { out.write(std::ptr::null()) };
        return E_NOINTERFACE;
    };
    add_ref(object);
    // SAFETY: checked non-null; the title supplies room for a pointer.
    unsafe { out.write(object) };
    S_OK
}

/// Hands out a boxed object as one of `known`, or drops it.
///
/// `T` must start with [`Object`], and its vtable's release slot must be
/// [`release_boxed::<T>`]. A null output only tests creation support.
pub(crate) fn hand_out<T>(
    kind: usize,
    object: Box<T>,
    iid: *const Iid,
    known: &[Iid],
    out: *mut This,
) -> HResult {
    if !is(iid, known) {
        return answer(kind, iid, None, out);
    }
    if out.is_null() {
        return S_FALSE;
    }
    answer(kind, iid, Some(Box::into_raw(object).cast()), out)
}

/// Releases a boxed object and frees it after its final reference.
pub(crate) fn release_boxed<T>(this: This) -> u32 {
    // SAFETY: `this` is the header of the live `Box<T>` passed to `hand_out`.
    let refs = &unsafe { &*this }.refs;
    let mut current = refs.load(Ordering::Acquire);
    loop {
        let Some(next) = current.checked_sub(1) else {
            return 0;
        };
        match refs.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) if next == 0 => {
                let address = this as usize;
                let keys = (address, [u8::MIN; 16])..=(address, [u8::MAX; 16]);
                {
                    let mut data = private_data();
                    while let Some((&key, _)) = data.range(keys.clone()).next() {
                        data.remove(&key);
                    }
                }
                // SAFETY: the atomic reference count reached zero exactly once.
                drop(unsafe { Box::from_raw(this.cast_mut().cast::<T>()) });
                return 0;
            }
            Ok(_) => return next,
            Err(actual) => {
                current = actual;
                continue;
            }
        }
    }
}

/// Whether `iid` is `IUnknown` or one of `known`; null is not an interface.
pub(crate) fn is(iid: *const Iid, known: &[Iid]) -> bool {
    // SAFETY: the title passes an interface id; null is tolerated.
    unsafe { iid.as_ref() }.is_some_and(|i| *i == IUNKNOWN || known.contains(i))
}

/// Private data of every raw object, keyed by its stable address and ID.
static PRIVATE: Mutex<BTreeMap<(usize, Iid), Vec<u8>>> = Mutex::new(BTreeMap::new());

fn private_data() -> std::sync::MutexGuard<'static, BTreeMap<(usize, Iid), Vec<u8>>> {
    PRIVATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

extern "system" fn get_private_data(
    this: This,
    id: *const Iid,
    size: *mut u32,
    data: *mut u8,
) -> HResult {
    // SAFETY: the title passes an ID and buffer size; either may be null.
    let (Some(id), Some(size)) = (unsafe { (id.as_ref(), size.as_mut()) }) else {
        return E_INVALIDARG;
    };
    let map = private_data();
    let Some(value) = map.get(&(this as usize, *id)) else {
        *size = 0;
        return NOT_FOUND;
    };
    let len = value.len() as u32;
    let room = std::mem::replace(size, len);
    if data.is_null() {
        return S_OK;
    }
    if room < len {
        return MORE_DATA;
    }
    // SAFETY: the title's buffer holds `room` bytes, at least `len`.
    unsafe { data.copy_from_nonoverlapping(value.as_ptr(), value.len()) };
    S_OK
}

/// Null data removes the entry; otherwise `size` bytes are copied.
extern "system" fn set_private_data(
    this: This,
    id: *const Iid,
    size: u32,
    data: *const u8,
) -> HResult {
    // SAFETY: the title passes an ID; null is tolerated.
    let Some(&id) = (unsafe { id.as_ref() }) else {
        return E_INVALIDARG;
    };
    let mut map = private_data();
    if data.is_null() {
        map.remove(&(this as usize, id));
    } else {
        // SAFETY: the title passes `size` readable bytes.
        let value = unsafe { std::slice::from_raw_parts(data, size as usize) };
        map.insert((this as usize, id), value.to_vec());
    }
    S_OK
}

/// Fills the shared D3D12 object slots: private data and name.
pub(crate) const fn d3d12_object<const N: usize>(mut f: [*const (); N]) -> [*const (); N] {
    f[3] = get_private_data as *const (); // 0x18
    f[4] = set_private_data as *const (); // 0x20
    f[5] = set_private_data_interface as *const (); // 0x28
    f[6] = set_name as *const (); // 0x30
    f
}

/// Fills the shared DXGI object slots, whose private-data order differs from
/// D3D12: set, set-interface, get.
pub(crate) const fn dxgi_object<const N: usize>(mut f: [*const (); N]) -> [*const (); N] {
    f[3] = set_private_data as *const (); // 0x18
    f[4] = set_private_data_interface as *const (); // 0x20
    f[5] = get_private_data as *const (); // 0x28
    f
}

/// DXGI objects accept an interface association and report success; no DXGI
/// method here reads it back, so the association is not retained.
extern "system" fn set_private_data_interface(_: This, _id: *const Iid, _data: This) -> HResult {
    S_OK
}

/// Names only reach our log, as there is no debug object yet.
pub(crate) extern "system" fn set_name(_: This, name: *const u16) -> HResult {
    let name = if name.is_null() {
        String::new()
    } else {
        // SAFETY: a non-null name is NUL-terminated UTF-16.
        let len = (0..).take_while(|&i| unsafe { *name.add(i) } != 0).count();
        // SAFETY: `len` UTF-16 units were just read.
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) })
    };
    tracing::debug!(%name, "named console object");
    S_OK
}

/// Returns the process device to a console device child.
pub(crate) extern "system" fn parent_device(_: This, iid: *const Iid, out: *mut This) -> HResult {
    let found = crate::device::is_device(iid).then_some(crate::device::device());
    answer(DEVICE, iid, found, out)
}

pub(crate) const DEVICE: usize = 0;
const KINDS: [&str; ObjectKind::COUNT] = [
    "device",
    "DXGI device",
    "adapter",
    "factory",
    "output",
    "heap",
    "resource",
    "fence",
    "command queue",
    "command allocator",
    "command list",
    "descriptor heap",
    "root signature",
    "query heap",
    "command signature",
    "pipeline state",
];

const MAX_SLOTS: usize = 160;

/// Which unwritten slots have been reported; each is logged once.
static REPORTED: [[AtomicBool; MAX_SLOTS]; KINDS.len()] =
    [const { [const { AtomicBool::new(false) }; MAX_SLOTS] }; KINDS.len()];

/// A typed fallback for an unwritten method. Extra title arguments are ignored
/// by the x86-64 ABI; the failure is always reported as an `HRESULT`.
extern "system" fn missing<const KIND: usize, const SLOT: usize>() -> HResult {
    if !REPORTED[KIND][SLOT].swap(true, Ordering::Relaxed) {
        tracing::warn!(
            object = KINDS[KIND],
            slot = format_args!("{:#x}", SLOT * 8),
            "method not implemented"
        );
    }
    E_NOTIMPL
}

macro_rules! missing {
    ($kind:ident; $($slot:literal)*) => {
        [$(missing::<$kind, $slot> as *const ()),*]
    };
}

/// A table of `N` slots that log and fail; callers fill in what they have.
/// Tables extend beyond known interface versions so newer calls fail safely.
pub(crate) const fn missing_table<const KIND: usize, const N: usize>() -> [*const (); N] {
    let all = missing!(KIND;
        0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
        32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60
        61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89
        90 91 92 93 94 95 96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112 113
        114 115 116 117 118 119 120 121 122 123 124 125 126 127 128 129 130 131 132 133 134 135
        136 137 138 139 140 141 142 143 144 145 146 147 148 149 150 151 152 153 154 155 156 157
        158 159
    );
    assert!(N <= all.len());
    let mut table = [std::ptr::null(); N];
    let mut i = 0;
    while i < N {
        table[i] = all[i];
        i += 1;
    }
    table[1] = add_ref as *const ();
    table[2] = release as *const ();
    table
}

#[cfg(test)]
pub(crate) fn slot<F: Copy>(object: This, offset: usize) -> F {
    // SAFETY: the object is ours and its table has the requested slot.
    let f = unsafe { *(*object).functions.add(offset / 8) };
    // SAFETY: the caller names the slot's actual function signature.
    unsafe { std::mem::transmute_copy(&f) }
}

#[cfg(test)]
pub(crate) fn missing_reported(kind: usize, slot: usize) -> bool {
    REPORTED[kind][slot].load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Device,
    DxgiDevice,
    Adapter,
    Factory,
    Output,
    Heap,
    Resource,
    Fence,
    Queue,
    Allocator,
    List,
    DescriptorHeap,
    RootSignature,
    QueryHeap,
    CommandSignature,
    Pipeline,
}

impl ObjectKind {
    pub const COUNT: usize = 16;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Device,
        Self::DxgiDevice,
        Self::Adapter,
        Self::Factory,
        Self::Output,
        Self::Heap,
        Self::Resource,
        Self::Fence,
        Self::Queue,
        Self::Allocator,
        Self::List,
        Self::DescriptorHeap,
        Self::RootSignature,
        Self::QueryHeap,
        Self::CommandSignature,
        Self::Pipeline,
    ];
    pub const fn index(self) -> usize {
        self as usize
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::DxgiDevice => "DXGI device",
            Self::Adapter => "adapter",
            Self::Factory => "factory",
            Self::Output => "output",
            Self::Heap => "heap",
            Self::Resource => "resource",
            Self::Fence => "fence",
            Self::Queue => "command queue",
            Self::Allocator => "command allocator",
            Self::List => "command list",
            Self::DescriptorHeap => "descriptor heap",
            Self::RootSignature => "root signature",
            Self::QueryHeap => "query heap",
            Self::CommandSignature => "command signature",
            Self::Pipeline => "pipeline state",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Wired,
    Missing,
}

/// A platform-independent description of a COM vtable. Byte offsets are kept
/// explicit because D3D12.X titles call slots by vtable offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VtableContract {
    slots: Vec<Slot>,
}

impl VtableContract {
    pub fn new<const N: usize>(mut slots: [Slot; N]) -> Result<Self> {
        if N < 7 {
            return Err(GpuError::InvalidArgument(
                "vtable lacks IUnknown and object slots",
            ));
        }
        slots[0] = Slot::Wired;
        slots[1] = Slot::Wired;
        slots[2] = Slot::Wired;
        slots[3] = Slot::Wired;
        slots[4] = Slot::Wired;
        slots[6] = Slot::Wired;
        Ok(Self {
            slots: slots.to_vec(),
        })
    }

    pub fn missing<const N: usize>() -> Self {
        Self {
            slots: vec![Slot::Missing; N],
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn slot(&self, offset: usize) -> Result<Slot> {
        if !offset.is_multiple_of(8) {
            return Err(GpuError::InvalidArgument(
                "vtable offset is not pointer-aligned",
            ));
        }
        self.slots
            .get(offset / 8)
            .copied()
            .ok_or(GpuError::OutOfBounds)
    }

    pub fn wired_offsets(&self) -> impl Iterator<Item = usize> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| **slot == Slot::Wired)
            .map(|(index, _)| index * 8)
    }
}

#[derive(Debug)]
pub struct ObjectIdentity {
    pub id: u64,
    pub kind: ObjectKind,
    pub interfaces: Vec<Iid>,
    pub table: VtableContract,
    refs: AtomicU32,
}

impl ObjectIdentity {
    pub fn new(
        id: u64,
        kind: ObjectKind,
        interfaces: Vec<Iid>,
        table: VtableContract,
    ) -> Result<Self> {
        if interfaces.contains(&IUNKNOWN) {
            return Err(GpuError::InvalidArgument(
                "IUnknown is implicit, not a listed interface",
            ));
        }
        if table.slot(0x18)? != Slot::Wired || table.slot(0x30)? != Slot::Wired {
            return Err(GpuError::InvalidArgument("D3D12 object slots are missing"));
        }
        Ok(Self {
            id,
            kind,
            interfaces,
            table,
            refs: AtomicU32::new(0),
        })
    }

    pub fn add_ref(&self) -> u32 {
        self.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn release(&self) -> u32 {
        let mut current = self.refs.load(Ordering::Acquire);
        while let Some(next) = current.checked_sub(1) {
            match self.refs.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
        self.refs.load(Ordering::Acquire)
    }

    pub fn refs(&self) -> u32 {
        self.refs.load(Ordering::Acquire)
    }

    /// A successful query returns the same identity and adds one reference.
    pub fn query(&self, iid: Option<&Iid>) -> std::result::Result<u64, HResult> {
        if iid.is_some_and(|wanted| *wanted == IUNKNOWN || self.interfaces.contains(wanted)) {
            self.add_ref();
            Ok(self.id)
        } else {
            Err(E_NOINTERFACE)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivateDataResult {
    Found(Vec<u8>),
    NotFound,
    MoreData { required: usize },
}

/// Private data keyed by object identity and interface ID. CPU model of the
/// D3D12 `ID3D12Object` methods; no raw title pointers are dereferenced.
#[derive(Debug, Default)]
pub struct ObjectStore {
    next_id: u64,
    objects: BTreeMap<u64, ObjectIdentity>,
    private: BTreeMap<(u64, Iid), Vec<u8>>,
}

impl ObjectStore {
    pub fn insert(
        &mut self,
        kind: ObjectKind,
        interfaces: Vec<Iid>,
        table: VtableContract,
    ) -> Result<u64> {
        let id = self.next_id;
        let object = ObjectIdentity::new(id, kind, interfaces, table)?;
        self.next_id = self.next_id.checked_add(1).ok_or(GpuError::OutOfMemory)?;
        self.objects.insert(id, object);
        Ok(id)
    }

    pub fn object(&self, id: u64) -> Result<&ObjectIdentity> {
        self.objects.get(&id).ok_or(GpuError::OutOfBounds)
    }

    pub fn query(&self, id: u64, iid: Option<&Iid>) -> std::result::Result<u64, HResult> {
        self.object(id).map_err(|_| E_NOINTERFACE)?.query(iid)
    }

    pub fn remove(&mut self, id: u64) -> Result<()> {
        if self.object(id)?.refs() != 0 {
            return Err(GpuError::InvalidArgument("object still has references"));
        }
        self.private.retain(|(object, _), _| *object != id);
        self.objects.remove(&id);
        Ok(())
    }

    pub fn set_private_data(&mut self, id: u64, iid: Iid, data: Option<&[u8]>) -> Result<()> {
        self.object(id)?;
        match data {
            Some(bytes) => {
                self.private.insert((id, iid), bytes.to_vec());
            }
            None => {
                self.private.remove(&(id, iid));
            }
        }
        Ok(())
    }

    pub fn get_private_data(&self, id: u64, iid: Iid, room: usize) -> Result<PrivateDataResult> {
        self.object(id)?;
        let Some(value) = self.private.get(&(id, iid)) else {
            return Ok(PrivateDataResult::NotFound);
        };
        if room < value.len() {
            Ok(PrivateDataResult::MoreData {
                required: value.len(),
            })
        } else {
            Ok(PrivateDataResult::Found(value.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: Iid = guid(1, 2, 3, [4; 8]);
    const OTHER_TAG: Iid = guid(5, 6, 7, [8; 8]);

    fn table() -> VtableContract {
        VtableContract::new([Slot::Wired; 8]).unwrap()
    }

    #[test]
    fn guids_round_trip_and_iunknown_is_implicit() {
        let g = guid(
            0x189819f1,
            0x1db6,
            0x4b57,
            [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
        );
        assert_eq!(guid_text(&g), "189819f1-1db6-4b57-be54-1821339b85f7");
        let object = ObjectIdentity::new(0, ObjectKind::Fence, vec![TAG], table()).unwrap();
        assert_eq!(object.query(Some(&IUNKNOWN)), Ok(0));
        assert_eq!(object.query(Some(&TAG)), Ok(0));
        assert_eq!(object.query(None), Err(E_NOINTERFACE));
        assert_eq!(object.refs(), 2);
        assert_eq!(object.release(), 1);
        assert_eq!(object.release(), 0);
        assert_eq!(object.release(), 0);
    }

    #[test]
    fn vtable_offsets_and_missing_slots_are_explicit() {
        let vtable = VtableContract::new([Slot::Missing; 8]).unwrap();
        assert_eq!(vtable.slot(0), Ok(Slot::Wired));
        assert_eq!(vtable.slot(0x28), Ok(Slot::Missing));
        assert_eq!(
            vtable.slot(1),
            Err(GpuError::InvalidArgument(
                "vtable offset is not pointer-aligned"
            ))
        );
        assert_eq!(vtable.slot(64), Err(GpuError::OutOfBounds));
        assert!(VtableContract::new([Slot::Missing; 3]).is_err());
    }

    #[test]
    fn private_data_is_scoped_and_required_size_is_reported() {
        let mut store = ObjectStore::default();
        let first = store.insert(ObjectKind::Fence, vec![TAG], table()).unwrap();
        let second = store.insert(ObjectKind::Fence, vec![TAG], table()).unwrap();
        store.set_private_data(first, TAG, Some(b"abc")).unwrap();
        store.set_private_data(second, TAG, Some(b"xy")).unwrap();
        assert_eq!(
            store.get_private_data(first, TAG, 2),
            Ok(PrivateDataResult::MoreData { required: 3 })
        );
        assert_eq!(
            store.get_private_data(first, TAG, 3),
            Ok(PrivateDataResult::Found(b"abc".to_vec()))
        );
        store.set_private_data(first, TAG, None).unwrap();
        assert_eq!(
            store.get_private_data(first, TAG, 3),
            Ok(PrivateDataResult::NotFound)
        );
        store.remove(first).unwrap();
        assert!(store.object(second).is_ok());
    }

    fn raw_test_object() -> This {
        static TABLE: Table<7> = Table(d3d12_object(missing_table::<DEVICE, 7>()));
        Box::into_raw(Box::new(Object::new(&TABLE))).cast()
    }

    fn drop_raw_test_object(this: This) {
        set_private_data(this, &TAG, 0, std::ptr::null());
        set_private_data(this, &OTHER_TAG, 0, std::ptr::null());
        // SAFETY: this object came from `Box::into_raw` in `raw_test_object`.
        drop(unsafe { Box::from_raw(this.cast_mut().cast::<Object>()) });
    }

    #[test]
    fn raw_object_layout_and_reference_count_match_com() {
        assert_eq!(std::mem::size_of::<Object>(), 0x10);
        assert_eq!(
            std::mem::align_of::<Object>(),
            std::mem::align_of::<*const ()>()
        );
        let this = raw_test_object();
        let add_ref_fn: extern "system" fn(This) -> u32 = slot(this, 0x08);
        let release_fn: extern "system" fn(This) -> u32 = slot(this, 0x10);
        assert_eq!(add_ref_fn(this), 1);
        assert_eq!(add_ref_fn(this), 2);
        assert_eq!(release_fn(this), 1);
        assert_eq!(release_fn(this), 0);
        assert_eq!(release_fn(this), 0);
        drop_raw_test_object(this);
    }

    #[test]
    fn raw_private_data_methods_implement_the_com_contract() {
        type Get = extern "system" fn(This, *const Iid, *mut u32, *mut u8) -> HResult;
        type Set = extern "system" fn(This, *const Iid, u32, *const u8) -> HResult;
        let first = raw_test_object();
        let second = raw_test_object();
        let set: Set = slot(first, 0x20);
        let get: Get = slot(first, 0x18);

        assert_eq!(set(first, &TAG, 3, b"abc".as_ptr()), S_OK);
        assert_eq!(set(first, &OTHER_TAG, 0, b"".as_ptr()), S_OK);
        assert_eq!(set(second, &TAG, 2, b"xy".as_ptr()), S_OK);
        assert_eq!(add_ref(first), 1);
        assert_eq!(release(first), 0);

        let mut size = 0;
        let mut data = [0; 3];
        assert_eq!(get(first, &TAG, &mut size, std::ptr::null_mut()), S_OK);
        assert_eq!(size, 3);
        size = 2;
        assert_eq!(get(first, &TAG, &mut size, data.as_mut_ptr()), MORE_DATA);
        assert_eq!(size, 3);
        assert_eq!(data, [0; 3]);
        assert_eq!(get(first, &TAG, &mut size, data.as_mut_ptr()), S_OK);
        assert_eq!(&data, b"abc");

        assert_eq!(
            get(first, std::ptr::null(), &mut size, data.as_mut_ptr()),
            E_INVALIDARG
        );
        assert_eq!(
            get(first, &TAG, std::ptr::null_mut(), data.as_mut_ptr()),
            E_INVALIDARG
        );
        assert_eq!(set(first, std::ptr::null(), 1, b"a".as_ptr()), E_INVALIDARG);
        assert_eq!(set(first, &TAG, 99, std::ptr::null()), S_OK);
        assert_eq!(get(first, &TAG, &mut size, data.as_mut_ptr()), NOT_FOUND);
        assert_eq!(size, 0);
        assert_eq!(
            get(first, &OTHER_TAG, &mut size, std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(size, 0);

        let get_second: Get = slot(second, 0x18);
        size = 2;
        assert_eq!(get_second(second, &TAG, &mut size, data.as_mut_ptr()), S_OK);
        assert_eq!(&data[..2], b"xy");
        drop_raw_test_object(first);
        drop_raw_test_object(second);
    }

    #[test]
    fn boxed_release_frees_once_and_removes_private_data() {
        static DROPPED: AtomicBool = AtomicBool::new(false);
        #[repr(C)]
        struct Boxed {
            object: Object,
            dropped: &'static AtomicBool,
        }
        impl Drop for Boxed {
            fn drop(&mut self) {
                self.dropped.store(true, Ordering::Release);
            }
        }
        static TABLE: Table<7> = {
            let mut table = d3d12_object(missing_table::<DEVICE, 7>());
            table[2] = release_boxed::<Boxed> as *const ();
            Table(table)
        };

        let mut this = std::ptr::null();
        assert_eq!(
            hand_out(
                DEVICE,
                Box::new(Boxed {
                    object: Object::new(&TABLE),
                    dropped: &DROPPED,
                }),
                &TAG,
                &[TAG],
                &mut this,
            ),
            S_OK
        );
        set_private_data(this, &TAG, 3, b"abc".as_ptr());
        // SAFETY: `this` is the live boxed object's header.
        assert_eq!(unsafe { (*this).refs.load(Ordering::Acquire) }, 1);
        assert_eq!(add_ref(this), 2);
        // SAFETY: `this` is the live boxed object's header.
        assert_eq!(unsafe { (*this).refs.load(Ordering::Acquire) }, 2);
        assert_eq!(release_boxed::<Boxed>(this), 1);
        // SAFETY: one reference remains, so the object is still live.
        assert_eq!(unsafe { (*this).refs.load(Ordering::Acquire) }, 1);
        assert!(!DROPPED.load(Ordering::Acquire));
        assert!(private_data().contains_key(&(this as usize, TAG)));
        assert_eq!(release_boxed::<Boxed>(this), 0);
        assert!(DROPPED.load(Ordering::Acquire));
        assert!(!private_data().contains_key(&(this as usize, TAG)));
    }

    #[test]
    fn raw_name_method_accepts_null_and_terminated_utf16() {
        let this = raw_test_object();
        let set_name_fn: extern "system" fn(This, *const u16) -> HResult = slot(this, 0x30);
        assert_eq!(set_name_fn(this, std::ptr::null()), S_OK);
        let name = ['a' as u16, 0xd800, 'b' as u16, 0];
        assert_eq!(set_name_fn(this, name.as_ptr()), S_OK);
        drop_raw_test_object(this);
    }
}
