//! `xg_xs.dll`: the console's texture-layout library.
//!
//! This is a GPL-3.0-or-later port of the corresponding module in
//! VIctory-7900XTX (`victory-hle/src/modules/xg.rs`), with the same public
//! object ABI. Layout and copy work is supplied by `x2x-formats`.
//!
//! The standalone layout, buffer and library-lifetime exports follow the
//! read-only `omonkeyz/xbox-emulator` reference's `xg_xs` contract; the
//! port and its commit are recorded in `docs/porting.md`.
#![allow(non_snake_case)]
// Title code passes pointers the real library would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex};

use x2x_formats::texture::{Dimension, Error, Layout, Swizzle, Texture, TextureDesc};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

/// `D3D12_RESOURCE_DESC`. On Xbox the layout field carries `0x100 | mode`;
/// 1 is row-major and 0 asks the library to choose a tiled mode.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 0x38);

const SWIZZLED: u32 = 0x100;
const ROW_MAJOR: u32 = 1;
const ALLOW_RENDER_TARGET: u32 = 1;
const ALLOW_DEPTH_STENCIL: u32 = 2;
const TEXTURE_1D: u32 = 2;
const TEXTURE_3D: u32 = 4;
const MIPS: usize = 15;

/// The reference's older optimal-mode rule, retained as the confirmed
/// `XGSuggestSwizzleMode` contract. See `docs/shortcuts.md`.
fn suggested(desc: &ResourceDesc) -> Swizzle {
    if desc.dimension == TEXTURE_1D {
        Swizzle::LINEAR
    } else if desc.flags & ALLOW_DEPTH_STENCIL != 0 {
        Swizzle::SW_64KB_Z_X
    } else if desc.flags & ALLOW_RENDER_TARGET != 0 {
        Swizzle::SW_64KB_R_X
    } else {
        Swizzle::SW_4KB_S
    }
}

/// `(description, flags, out-layout)`. The title calls this with flags 0.
pub extern "system" fn XGSuggestSwizzleMode(
    desc: *const ResourceDesc,
    _flags: u32,
    out: *mut u32,
) -> HRESULT {
    // SAFETY: the title passes a description and output, either possibly null.
    match unsafe { (desc.as_ref(), out.as_mut()) } {
        (Some(desc), Some(out)) => {
            *out = SWIZZLED | suggested(desc).0;
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// Library lifetime. Both calls answer whether the library was already
/// initialized, as the reference does; nothing here allocates.
static INITIALIZED: AtomicBool = AtomicBool::new(false);

pub extern "system" fn XGInitializeLibrary() -> i32 {
    i32::from(INITIALIZED.swap(true, Ordering::AcqRel))
}

pub extern "system" fn XGTerminateLibrary() -> i32 {
    i32::from(!INITIALIZED.swap(false, Ordering::AcqRel))
}

/// Version 4 selects newer address equations in the reference; our layouts
/// use only the swizzle mode they are given. See `docs/shortcuts.md`.
pub extern "system" fn XGSetHardwareVersion(version: u32) -> i32 {
    crate::tracing::debug!(version, "XGSetHardwareVersion");
    i32::from(INITIALIZED.swap(true, Ordering::AcqRel))
}

/// Exclusive locking spans calls (`Enter` returns before `Leave`), so the
/// lock is hand-rolled over a flag instead of a guard.
static LOCKING: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static LOCK: Mutex<()> = Mutex::new(());
static LOCK_READY: Condvar = Condvar::new();

pub extern "system" fn XGEnableExclusiveLocking(enable: i32) {
    LOCKING.store(enable != 0, Ordering::Release);
}

pub extern "system" fn XGEnterExclusiveLock() -> i32 {
    if !LOCKING.load(Ordering::Acquire) {
        return 0;
    }
    let mut guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    while LOCKED.load(Ordering::Acquire) {
        guard = LOCK_READY.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    LOCKED.store(true, Ordering::Release);
    1
}

pub extern "system" fn XGLeaveExclusiveLock() {
    if !LOCKING.load(Ordering::Acquire) {
        return;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    LOCKED.store(false, Ordering::Release);
    LOCK_READY.notify_one();
}

#[repr(C)]
pub struct Computer {
    vtable: &'static Vtable,
    refs: AtomicU32,
    desc: ResourceDesc,
    mips: u32,
    texture: Texture,
}

type This = *mut Computer;

fn computer<'a>(this: This) -> &'a Computer {
    // SAFETY: computer methods receive the live object returned by the factory.
    unsafe { &*this }
}

/// Creates a layout computer. The object is released by vtable slot 0x08.
pub extern "system" fn XGCreateTextureComputer(
    desc: *const ResourceDesc,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description and output, either possibly null.
    let (Some(&desc), false) = (unsafe { desc.as_ref() }, out.is_null()) else {
        return E_INVALIDARG;
    };
    create(desc, out)
}

fn create(desc: ResourceDesc, out: *mut This) -> HRESULT {
    // SAFETY: the caller checked the output pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    let Some(texture) = texture(&desc) else {
        crate::tracing::warn!(?desc, "no texture layout");
        return E_INVALIDARG;
    };
    crate::tracing::debug!(
        width = desc.width,
        height = desc.height,
        format = desc.format,
        layout = format_args!("{:#x}", desc.layout),
        size = texture.size,
        "texture computer"
    );
    let mips = texture.planes[0].layout.mips.len() as u32;
    let computer = Box::new(Computer {
        vtable: &VTABLE,
        refs: AtomicU32::new(1),
        desc,
        mips,
        texture,
    });
    // SAFETY: checked non-null output and exclusive ownership of this allocation.
    unsafe { out.write(Box::into_raw(computer)) };
    S_OK
}

fn texture(desc: &ResourceDesc) -> Option<Texture> {
    let dimension = match desc.dimension {
        TEXTURE_1D => Dimension::Tex1d,
        3 => Dimension::Tex2d,
        TEXTURE_3D => Dimension::Tex3d,
        _ => return None,
    };
    let swizzle = match desc.layout {
        0 => suggested(desc),
        ROW_MAJOR => Swizzle::LINEAR,
        l if l & !0xff == SWIZZLED => Swizzle(l & 0xff),
        _ => return None,
    };
    let texture = Texture::new(&TextureDesc {
        dimension,
        width: u32::try_from(desc.width).ok()?,
        height: desc.height,
        depth_or_array: u32::from(desc.depth_or_array),
        mips: u32::from(desc.mips),
        format: desc.format,
        samples: desc.samples.max(1),
        swizzle,
    })
    .ok()?;
    (texture.planes[0].layout.mips.len() <= MIPS).then_some(texture)
}

/// The legacy `xg_xs` texture descriptions (`Tex1DDesc`, `Tex2DDesc`,
/// `Tex3DDesc`): packed 32-bit fields, unlike the D3D12-shaped
/// [`ResourceDesc`]. `swizzle` is a bare mode number, 0 being linear.
#[derive(Debug, Clone, Copy)]
struct LegacyDesc {
    dimension: u32,
    width: u32,
    height: u32,
    depth_or_array: u32,
    mips: u32,
    format: u32,
    samples: u32,
    swizzle: u32,
}

fn read_u32(p: *const u8, offset: usize) -> u32 {
    // SAFETY: the caller passes a descriptor that holds at least these bytes.
    unsafe { (p.add(offset) as *const u32).read_unaligned() }
}

fn legacy_1d(p: *const u8) -> LegacyDesc {
    LegacyDesc {
        dimension: TEXTURE_1D,
        width: read_u32(p, 0),
        height: 1,
        depth_or_array: read_u32(p, 8),
        mips: read_u32(p, 4),
        format: read_u32(p, 0xc),
        samples: 1,
        swizzle: read_u32(p, 0x20),
    }
}

fn legacy_2d(p: *const u8) -> LegacyDesc {
    LegacyDesc {
        dimension: 3,
        width: read_u32(p, 0),
        height: read_u32(p, 4),
        depth_or_array: read_u32(p, 0xc),
        mips: read_u32(p, 8),
        format: read_u32(p, 0x10),
        samples: read_u32(p, 0x14),
        swizzle: read_u32(p, 0x2c),
    }
}

fn legacy_3d(p: *const u8) -> LegacyDesc {
    LegacyDesc {
        dimension: TEXTURE_3D,
        width: read_u32(p, 0),
        height: read_u32(p, 4),
        depth_or_array: read_u32(p, 8),
        mips: read_u32(p, 0xc),
        format: read_u32(p, 0x10),
        samples: 1,
        swizzle: read_u32(p, 0x24),
    }
}

fn legacy_resource(d: LegacyDesc) -> Option<ResourceDesc> {
    Some(ResourceDesc {
        dimension: d.dimension,
        alignment: 0,
        width: u64::from(d.width),
        height: d.height,
        depth_or_array: u16::try_from(d.depth_or_array).ok()?,
        mips: u16::try_from(d.mips).ok()?,
        format: d.format,
        samples: d.samples,
        quality: 0,
        layout: match d.swizzle & 31 {
            0 => ROW_MAJOR,
            mode => SWIZZLED | mode,
        },
        flags: 0,
    })
}

fn legacy_computer(d: Option<LegacyDesc>, out: *mut This) -> HRESULT {
    let Some(desc) = d.and_then(legacy_resource) else {
        // SAFETY: the caller checked the output pointer.
        unsafe { out.write(std::ptr::null_mut()) };
        return E_INVALIDARG;
    };
    create(desc, out)
}

fn legacy_layout(d: Option<LegacyDesc>, out: *mut LayoutOut) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let Some(desc) = d.and_then(legacy_resource) else {
        return E_INVALIDARG;
    };
    let Some(texture) = texture(&desc) else {
        crate::tracing::warn!(?desc, "no texture layout");
        return E_INVALIDARG;
    };
    let mips = texture.planes[0].layout.mips.len() as u32;
    write_layout(&desc, mips, &texture, out)
}

pub extern "system" fn XGComputeTexture1DLayout(desc: *const u8, out: *mut LayoutOut) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a descriptor and output, either possibly null.
    legacy_layout(Some(legacy_1d(desc)), out)
}

pub extern "system" fn XGComputeTexture2DLayout(desc: *const u8, out: *mut LayoutOut) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    legacy_layout(Some(legacy_2d(desc)), out)
}

pub extern "system" fn XGComputeTexture3DLayout(desc: *const u8, out: *mut LayoutOut) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    legacy_layout(Some(legacy_3d(desc)), out)
}

pub extern "system" fn XGCreateTexture1DComputer(desc: *const u8, out: *mut This) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    legacy_computer(Some(legacy_1d(desc)), out)
}

pub extern "system" fn XGCreateTexture2DComputer(desc: *const u8, out: *mut This) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    legacy_computer(Some(legacy_2d(desc)), out)
}

pub extern "system" fn XGCreateTexture3DComputer(desc: *const u8, out: *mut This) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: as above.
    legacy_computer(Some(legacy_3d(desc)), out)
}

const BUFFER_BIND_VALID: u32 = 0xffff_f900;
const BUFFER_MISC_VALID: u32 = 0xf385_6d0a;

/// `(byte width, bind flags, misc flags)`: only placement is reported, so the
/// result carries a size, an alignment and single mip and plane counts.
pub extern "system" fn XGComputeBufferLayout(desc: *const u8, out: *mut LayoutOut) -> HRESULT {
    if desc.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    let bytes = read_u32(desc, 0);
    let bind = read_u32(desc, 8);
    let misc = read_u32(desc, 0x10);
    if bytes == 0 || bind & BUFFER_BIND_VALID != 0 || misc & BUFFER_MISC_VALID != 0 {
        return E_INVALIDARG;
    }
    if misc & 0x0400_0000 != 0 && bytes & 0xffff != 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the caller supplies a full output object; every field is plain data.
    let out = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    out.size = u64::from(bytes);
    out.alignment = if misc & 0x0c00_0000 != 0 { 0x1_0000 } else { 4 };
    out.mips = 1;
    out.dimension = 1;
    S_OK
}

/// One mip in the ABI layout. Offsets 0x00, 0x08, 0x10 and 0x1c are read by
/// the title; the remaining fields follow the older public library shape.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct MipOut {
    pub size: u64,
    pub offset: u64,
    pub slice_size: u64,
    pub pitch_texels: u32,
    pub pitch_bytes: u32,
    pub alignment: u32,
    pub padded: [u32; 3],
    pub elements: [u32; 2],
    pub texels: [u32; 2],
    pub depth_or_array: u32,
    pub samples: u32,
    pub swizzle: u32,
    pub bank_rotation: [u64; 2],
    pub slice_depth: u32,
    pub in_tail: u32,
    pub tail_position: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct PlaneOut {
    /// 1 data, 7 depth, 8 stencil. Metadata planes are not made.
    pub usage: u32,
    pub size: u64,
    pub slice_size: u64,
    pub offset: u64,
    pub alignment: u64,
    pub element_bytes: u32,
    pub standard_mips: u32,
    pub tail_mips: u32,
    pub mips: [MipOut; MIPS],
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LayoutOut {
    pub size: u64,
    pub alignment: u64,
    pub mips: u32,
    pub planes: u32,
    pub plane: [PlaneOut; 4],
    pub dimension: u32,
}
const _: () = assert!(size_of::<MipOut>() == 0x70);
const _: () = assert!(size_of::<PlaneOut>() == 0x6c8);
const _: () = assert!(size_of::<LayoutOut>() == 0x1b40);

/// A tail mip is reported in its 256-byte mode (or mode 3 for render tails).
fn tail_swizzle(swizzle: Swizzle) -> u32 {
    match swizzle.0 {
        2 | 6 | 10 | 18 | 22 | 26 => Swizzle::SW_256B_D.0,
        23 | 27 => 3,
        24 => swizzle.0,
        _ => Swizzle::SW_256B_S.0,
    }
}

fn mip_out(desc: &ResourceDesc, l: &Layout, i: usize) -> MipOut {
    let m = &l.mips[i];
    let bpe = u64::from(l.desc.element_bytes);
    let block = l.desc.block;
    let three_d = desc.dimension == TEXTURE_3D;
    let array = u32::from(desc.depth_or_array).max(1);
    let mut out = MipOut {
        pitch_texels: m.pitch * block,
        pitch_bytes: m.pitch * l.desc.element_bytes,
        padded: [m.pitch, m.rows, if three_d { m.depth_pitch } else { array }],
        elements: [m.width, m.height],
        texels: [(desc.width >> i) as u32, desc.height >> i].map(|n| n.max(1)),
        depth_or_array: if three_d { m.depth } else { array },
        samples: l.desc.samples,
        slice_depth: l.block[2],
        ..MipOut::default()
    };
    let slice = u64::from(m.pitch) * u64::from(m.rows) * bpe;
    let depth = u64::from(if three_d { m.depth_pitch } else { 1 });
    match m.tail {
        None => {
            out.offset = m.offset;
            out.slice_size = slice * u64::from(l.desc.samples);
            out.size = out.slice_size * depth;
            out.alignment = l.alignment as u32;
            out.swizzle = l.desc.swizzle.0;
        }
        Some(t) => {
            out.in_tail = 1;
            out.alignment = 256;
            out.swizzle = tail_swizzle(l.desc.swizzle);
            if l.thick {
                out.slice_size = l.alignment / u64::from(l.block[2]);
                out.tail_position = t.x | t.y << 11;
            } else {
                out.offset = u64::from(t.offset);
                out.slice_size = slice;
            }
            out.size = out.slice_size * depth;
        }
    }
    out
}

extern "system" fn add_ref(this: This) -> u32 {
    computer(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release(this: This) -> u32 {
    let left = computer(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: allocated by `Box::into_raw`; no references remain.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

extern "system" fn layout(this: This, out: *mut LayoutOut) -> HRESULT {
    let c = computer(this);
    write_layout(&c.desc, c.mips, &c.texture, out)
}

fn write_layout(desc: &ResourceDesc, mips: u32, texture: &Texture, out: *mut LayoutOut) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller supplies a full output object; every field is plain data.
    let out = unsafe {
        out.write_bytes(0, 1);
        &mut *out
    };
    out.size = texture.size;
    out.alignment = texture.alignment;
    out.mips = mips;
    out.planes = texture.planes.len() as u32;
    out.dimension = desc.dimension;
    let depth = desc.flags & ALLOW_DEPTH_STENCIL != 0 && (texture.planes.len() > 1 || mips == 1);
    for (plane, p) in out.plane.iter_mut().zip(&texture.planes) {
        let l = &p.layout;
        plane.usage = match (p.stencil, depth) {
            (true, _) => 8,
            (false, true) => 7,
            (false, false) => 1,
        };
        plane.size = l.size;
        plane.slice_size = l.slice_size;
        plane.offset = p.offset;
        plane.alignment = l.alignment;
        plane.element_bytes = l.desc.element_bytes;
        plane.standard_mips = l.first_tail_mip;
        plane.tail_mips = mips - l.first_tail_mip;
        for (i, mip) in plane.mips.iter_mut().take(l.mips.len()).enumerate() {
            *mip = mip_out(desc, l, i);
        }
    }
    S_OK
}

struct CopyArgs<'a> {
    layout: &'a Layout,
    mip: u32,
    slice: u32,
    tiled: usize,
    linear: usize,
}

fn copy_args(
    c: &Computer,
    plane: u32,
    subresource: u32,
    row: u32,
    depth: u32,
) -> Option<CopyArgs<'_>> {
    let p = c.texture.planes.get(plane as usize)?;
    let l = &p.layout;
    let (mip, slice) = (subresource % c.mips, subresource / c.mips);
    let m = l.mips.get(mip as usize)?;
    if m.height == 0 || m.width == 0 || l.subresource_depth(mip) == 0 {
        return None;
    }
    let bytes = (m.width as usize).checked_mul(l.desc.element_bytes as usize)?;
    let linear = (l.subresource_depth(mip) as usize - 1)
        .checked_mul(depth as usize)?
        .checked_add((m.height as usize - 1).checked_mul(row as usize)?)?
        .checked_add(bytes)?;
    let tiled = usize::try_from(p.offset.checked_add(l.size)?).ok()?;
    Some(CopyArgs {
        layout: l,
        mip,
        slice,
        tiled,
        linear,
    })
}

fn result(r: Result<(), Error>) -> HRESULT {
    match r {
        Ok(()) => S_OK,
        Err(Error::Unsupported) => E_NOTIMPL,
        Err(_) => E_INVALIDARG,
    }
}

/// `(tiled base, plane, subresource, linear, row pitch, depth pitch)`.
extern "system" fn copy_into(
    this: This,
    tiled: *mut u8,
    plane: u32,
    subresource: u32,
    linear: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the texture and the described rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts_mut(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts(linear, a.linear),
        )
    };
    let r = a
        .layout
        .tile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        crate::tracing::warn!(?r, desc = ?c.desc, subresource, "copy into a texture failed");
    }
    result(r)
}

/// `(linear, plane, subresource, sample, tiled base, row pitch, depth pitch)`.
#[allow(clippy::too_many_arguments)]
extern "system" fn copy_from(
    this: This,
    linear: *mut u8,
    plane: u32,
    subresource: u32,
    _sample: u32,
    tiled: *const u8,
    row: u32,
    depth: u32,
) -> HRESULT {
    let c = computer(this);
    let Some(a) = copy_args(c, plane, subresource, row, depth) else {
        return E_INVALIDARG;
    };
    if tiled.is_null() || linear.is_null() {
        return E_INVALIDARG;
    }
    let offset = c.texture.planes[plane as usize].offset as usize;
    // SAFETY: the title's memory holds the texture and output rows.
    let (tiled, linear) = unsafe {
        (
            std::slice::from_raw_parts(tiled.add(offset), a.tiled - offset),
            std::slice::from_raw_parts_mut(linear, a.linear),
        )
    };
    let r = a
        .layout
        .detile(tiled, a.mip, a.slice, linear, row as usize, depth as usize);
    if r.is_err() {
        crate::tracing::warn!(?r, desc = ?c.desc, subresource, "copy out of a texture failed");
    }
    result(r)
}

#[repr(C)]
pub struct PackedMips {
    pub standard: u8,
    pub packed: u8,
    pub tiles: u32,
    pub start: u32,
}

#[repr(C)]
pub struct SubresourceTiling {
    pub width: u32,
    pub height: u16,
    pub depth: u16,
    pub start: u32,
}

const TILE: u64 = 64 << 10;

/// Reports 64 KiB tiling for plane 0. As in the reference, a texture with a
/// tail lists at most two slices; the title reads slice 0 only.
#[allow(clippy::too_many_arguments)]
extern "system" fn tiling(
    this: This,
    tiles: *mut u32,
    packed: *mut PackedMips,
    shape: *mut [u32; 3],
    count: *mut u32,
    first: u32,
    out: *mut SubresourceTiling,
) -> HRESULT {
    let c = computer(this);
    let l = &c.texture.planes[0].layout;
    if l.alignment != TILE {
        return E_FAIL;
    }
    if l.thick {
        return E_NOTIMPL;
    }
    let standard = l.first_tail_mip;
    let tail = standard < c.mips;
    let tail_tiles = match standard {
        0 => l.slice_size / TILE,
        s if s < c.mips => l.mips[s as usize - 1].offset / TILE,
        _ => 0,
    };
    let block = l.desc.block;
    // SAFETY: outputs are null or point to their complete values; `out` has
    // room for the entry count supplied by the caller.
    unsafe {
        if let Some(t) = tiles.as_mut() {
            *t = (l.size / TILE) as u32;
        }
        if let Some(p) = packed.as_mut() {
            *p = PackedMips {
                standard: standard as u8,
                packed: (c.mips - standard) as u8,
                tiles: tail_tiles as u32,
                start: 0,
            };
        }
        if let Some(s) = shape.as_mut() {
            *s = [l.block[0] * block, l.block[1] * block, l.block[2]];
        }
        if let Some(n) = count.as_mut() {
            if !out.is_null() {
                let slices = if tail { l.slices.min(2) } else { l.slices };
                let wanted = (standard * slices).saturating_sub(first).min(*n);
                for i in 0..wanted {
                    let (slice, mip) = ((first + i) / standard, (first + i) % standard);
                    let m = &l.mips[mip as usize];
                    let entry = if tail && slice > 0 {
                        SubresourceTiling {
                            width: 0,
                            height: 0,
                            depth: 0,
                            start: 0,
                        }
                    } else {
                        SubresourceTiling {
                            width: m.pitch / l.block[0],
                            height: (m.rows / l.block[1]) as u16,
                            depth: 1,
                            start: ((u64::from(slice) * l.slice_size + m.offset) / TILE) as u32,
                        }
                    };
                    out.add(i as usize).write(entry);
                }
                *n = wanted;
            } else {
                *n = 0;
            }
        }
    }
    S_OK
}

/// Slot 0x30: `(plane, mip, x, y, z/slice, sample, bit position)`. Invalid
/// coordinates return zero, matching the reference library's CPU path.
extern "system" fn element_offset(
    this: This,
    plane: u32,
    mip: u32,
    x: u64,
    y: u32,
    z: u32,
    _sample: u32,
    bit: *mut u32,
) -> u64 {
    if !bit.is_null() {
        // SAFETY: room for one output or null.
        unsafe { bit.write(0) };
    }
    let Some(p) = computer(this).texture.planes.get(plane as usize) else {
        return 0;
    };
    let x = u32::try_from(x).unwrap_or(u32::MAX);
    match p.layout.offset(mip, x, y, z) {
        Ok(at) => p.offset + at,
        Err(e) => {
            crate::tracing::warn!(?e, mip, x, y, z, "texel outside its texture");
            0
        }
    }
}

/// Vtable slots the title does not currently call.
extern "system" fn unused(this: This) -> HRESULT {
    crate::tracing::warn!(desc = ?computer(this).desc, "unimplemented texture computer method");
    E_NOTIMPL
}

#[repr(C)]
struct Vtable([*const (); 13]);
// SAFETY: function addresses only.
unsafe impl Sync for Vtable {}

static VTABLE: Vtable = Vtable([
    add_ref as *const (),
    release as *const (),
    layout as *const (),
    unused as *const (),
    unused as *const (),
    unused as *const (),
    element_offset as *const (),
    unused as *const (),
    copy_into as *const (),
    copy_from as *const (),
    tiling as *const (),
    unused as *const (),
    unused as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xg",
        dlls: &["xg_xs.dll"],
        exports: vec![
            hle_export!(XGCreateTextureComputer),
            hle_export!(XGSuggestSwizzleMode),
            hle_export!(XGInitializeLibrary),
            hle_export!(XGTerminateLibrary),
            hle_export!(XGSetHardwareVersion),
            hle_export!(XGEnableExclusiveLocking),
            hle_export!(XGEnterExclusiveLock),
            hle_export!(XGLeaveExclusiveLock),
            hle_export!(XGComputeTexture1DLayout),
            hle_export!(XGComputeTexture2DLayout),
            hle_export!(XGComputeTexture3DLayout),
            hle_export!(XGCreateTexture1DComputer),
            hle_export!(XGCreateTexture2DComputer),
            hle_export!(XGCreateTexture3DComputer),
            hle_export!(XGComputeBufferLayout),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    /// The library keeps process-wide state; tests that touch it take turns.
    fn serial() -> MutexGuard<'static, ()> {
        static TEST: Mutex<()> = Mutex::new(());
        TEST.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn legacy_2d(
        width: u32,
        height: u32,
        mips: u32,
        array: u32,
        format: u32,
        swizzle: u32,
    ) -> [u32; 13] {
        [
            width, height, mips, array, format, 1, 0, 0, 8, 0, 0, swizzle, 0,
        ]
    }

    fn desc(width: u64, height: u32, mips: u16, format: u32, layout: u32) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array: 1,
            mips,
            format,
            samples: 1,
            quality: 0,
            layout,
            flags: 0,
        }
    }

    fn slot<T: Copy>(c: This, index: usize) -> T {
        // SAFETY: the computer is live and T is the slot's function type.
        unsafe { std::mem::transmute_copy(&(*c).vtable.0[index]) }
    }

    fn create(d: &ResourceDesc) -> This {
        let mut c = std::ptr::null_mut();
        assert_eq!(XGCreateTextureComputer(d, &mut c), S_OK);
        c
    }

    #[test]
    fn element_offsets_follow_the_layout() {
        type Offset = extern "system" fn(This, u32, u32, u64, u32, u32, u32, *mut u32) -> u64;
        let c = create(&desc(128, 4, 1, 11, 0x100));
        let offset: Offset = slot(c, 6);
        let mut bit = 7;
        assert_eq!(offset(c, 0, 0, 3, 1, 0, 0, &mut bit), (128 + 3) * 8);
        assert_eq!(bit, 0);
        assert_eq!(offset(c, 0, 0, 128, 0, 0, 0, std::ptr::null_mut()), 0);
        slot::<extern "system" fn(This) -> u32>(c, 1)(c);
    }

    #[test]
    fn suggestions_follow_the_use() {
        let mut out = 0;
        let mut d = desc(256, 256, 1, 98, 0);
        assert_eq!(XGSuggestSwizzleMode(&d, 0, &mut out), S_OK);
        assert_eq!(out, 0x105);
        d.flags = ALLOW_RENDER_TARGET;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x11b);
        d.flags = ALLOW_DEPTH_STENCIL;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x118);
        d.dimension = TEXTURE_1D;
        XGSuggestSwizzleMode(&d, 0, &mut out);
        assert_eq!(out, 0x100);
        assert_eq!(
            XGSuggestSwizzleMode(std::ptr::null(), 0, &mut out),
            E_INVALIDARG
        );
    }

    #[test]
    fn layout_and_copies_through_the_object() {
        let c = create(&desc(256, 256, 0, 98, 0x10a));
        // SAFETY: plain data, completely filled by the call.
        let mut l = Box::new(LayoutOut::default());
        let get: extern "system" fn(This, *mut LayoutOut) -> HRESULT = slot(c, 2);
        assert_eq!(get(c, &mut *l), S_OK);
        assert_eq!(
            (l.size, l.alignment, l.mips, l.planes),
            (131072, 65536, 9, 1)
        );
        let p = &l.plane[0];
        assert_eq!((p.standard_mips, p.tail_mips, p.element_bytes), (1, 8, 16));
        assert_eq!((p.mips[0].offset, p.mips[0].pitch_bytes), (65536, 1024));
        assert_eq!((p.mips[1].offset, p.mips[1].in_tail), (32768, 1));

        type Into = extern "system" fn(This, *mut u8, u32, u32, *const u8, u32, u32) -> HRESULT;
        type From =
            extern "system" fn(This, *mut u8, u32, u32, u32, *const u8, u32, u32) -> HRESULT;
        let (into, from): (Into, From) = (slot(c, 8), slot(c, 9));
        let mut tiled = vec![0u8; l.size as usize];
        for mip in 0..9u32 {
            let m = &p.mips[mip as usize];
            let row = m.elements[0] * 16;
            let rows: Vec<u8> = (0..row * m.elements[1]).map(|i| (i ^ mip) as u8).collect();
            assert_eq!(
                into(c, tiled.as_mut_ptr(), 0, mip, rows.as_ptr(), row, 0),
                S_OK
            );
            let mut back = vec![0u8; rows.len()];
            assert_eq!(
                from(c, back.as_mut_ptr(), 0, mip, 0, tiled.as_ptr(), row, 0),
                S_OK
            );
            assert_eq!(back, rows, "mip {mip}");
        }

        type Tiling = extern "system" fn(
            This,
            *mut u32,
            *mut PackedMips,
            *mut [u32; 3],
            *mut u32,
            u32,
            *mut SubresourceTiling,
        ) -> HRESULT;
        let tiling: Tiling = slot(c, 10);
        let (mut tiles, mut shape, mut n) = (0, [0; 3], 4);
        let mut packed = PackedMips {
            standard: 0,
            packed: 0,
            tiles: 0,
            start: 0,
        };
        let mut subs = (0..4)
            .map(|_| SubresourceTiling {
                width: 0,
                height: 0,
                depth: 0,
                start: 0,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            tiling(
                c,
                &mut tiles,
                &mut packed,
                &mut shape,
                &mut n,
                0,
                subs.as_mut_ptr()
            ),
            S_OK
        );
        assert_eq!(
            (tiles, packed.standard, packed.packed, packed.tiles),
            (2, 1, 8, 1)
        );
        assert_eq!((shape, n, subs[0].start), ([256, 256, 1], 1, 1));
        assert_eq!(release(c), 0);

        let c = create(&desc(256, 256, 0, 98, 0x105));
        assert_eq!(
            tiling(
                c,
                &mut tiles,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut()
            ),
            E_FAIL
        );
        assert_eq!(release(c), 0);
    }

    #[test]
    fn bad_descriptions_fail() {
        let mut c = std::ptr::null_mut();
        assert_eq!(
            XGCreateTextureComputer(&desc(256, 256, 1, 0, 0x10a), &mut c),
            E_INVALIDARG
        );
        assert_eq!(
            XGCreateTextureComputer(&desc(256, 256, 1, 28, 0x103), &mut c),
            E_INVALIDARG
        );
        assert_eq!(
            XGCreateTextureComputer(std::ptr::null(), &mut c),
            E_INVALIDARG
        );
        assert_eq!(module().exports.len(), 15);
    }

    #[test]
    fn legacy_layout_export_matches_the_computer() {
        // A bare swizzle mode (10) is the legacy spelling of `0x10a`.
        let d = legacy_2d(256, 256, 0, 1, 98, 10);
        let mut out = Box::new(LayoutOut::default());
        assert_eq!(XGComputeTexture2DLayout(d.as_ptr().cast(), &mut *out), S_OK);
        let c = create(&desc(256, 256, 0, 98, 0x10a));
        let mut through = Box::new(LayoutOut::default());
        let get: extern "system" fn(This, *mut LayoutOut) -> HRESULT = slot(c, 2);
        assert_eq!(get(c, &mut *through), S_OK);
        assert_eq!(release(c), 0);

        assert_eq!(
            (out.size, out.alignment, out.mips, out.planes, out.dimension),
            (
                through.size,
                through.alignment,
                through.mips,
                through.planes,
                through.dimension
            )
        );
        let (a, b) = (&out.plane[0], &through.plane[0]);
        assert_eq!(
            (a.element_bytes, a.standard_mips, a.tail_mips),
            (b.element_bytes, b.standard_mips, b.tail_mips)
        );
        assert_eq!(
            (a.mips[0].offset, a.mips[0].pitch_bytes, a.mips[0].in_tail),
            (b.mips[0].offset, b.mips[0].pitch_bytes, b.mips[0].in_tail)
        );
        assert_eq!((a.mips[0].offset, a.mips[0].pitch_bytes), (65536, 1024));
        assert_eq!((a.mips[1].offset, a.mips[1].in_tail), (32768, 1));

        let zero = legacy_2d(0, 256, 0, 1, 98, 10);
        assert_eq!(
            XGComputeTexture2DLayout(zero.as_ptr().cast(), &mut *out),
            E_INVALIDARG
        );
        assert_eq!(
            XGComputeTexture2DLayout(std::ptr::null(), &mut *out),
            E_INVALIDARG
        );
    }

    #[test]
    fn legacy_1d_and_3d_descriptors_produce_computers() {
        type Get = extern "system" fn(This, *mut LayoutOut) -> HRESULT;
        let mut out = Box::new(LayoutOut::default());
        let mut c: This = std::ptr::null_mut();

        // `Tex1DDesc`: width, mips, array, format, usage, bind, cpu, misc,
        // swizzle, pitch. Mode 0 is linear.
        let one = [64u32, 1, 1, 98, 0, 8, 0, 0, 0, 0];
        assert_eq!(XGCreateTexture1DComputer(one.as_ptr().cast(), &mut c), S_OK);
        slot::<Get>(c, 2)(c, &mut *out);
        assert_eq!((out.dimension, out.mips, out.planes), (2, 1, 1));
        assert_eq!(out.plane[0].element_bytes, 16);
        assert_eq!(release(c), 0);

        // `Tex3DDesc`: width, height, depth, mips, format, usage, bind, cpu,
        // misc, swizzle, pitch. Mips 0 ask for the full chain.
        let three = [16u32, 16, 16, 0, 98, 0, 8, 0, 0, 24, 0];
        assert_eq!(
            XGCreateTexture3DComputer(three.as_ptr().cast(), &mut c),
            S_OK
        );
        slot::<Get>(c, 2)(c, &mut *out);
        assert_eq!((out.dimension, out.mips, out.planes), (4, 5, 1));
        assert_eq!(release(c), 0);

        assert_eq!(
            XGCreateTexture2DComputer(std::ptr::null(), &mut c),
            E_INVALIDARG
        );
        assert_eq!(
            XGCreateTexture2DComputer(std::ptr::null(), std::ptr::null_mut()),
            E_INVALIDARG
        );
    }

    #[test]
    fn buffer_layout_reports_size_and_alignment() {
        let mut out = Box::new(LayoutOut::default());
        let d = [0x8000u32, 0, 8, 0, 0x0800_0000];
        assert_eq!(XGComputeBufferLayout(d.as_ptr().cast(), &mut *out), S_OK);
        assert_eq!(
            (out.size, out.alignment, out.mips, out.planes, out.dimension),
            (0x8000, 0x1_0000, 1, 0, 1)
        );

        let plain = [64u32, 0, 0, 0, 0];
        assert_eq!(
            XGComputeBufferLayout(plain.as_ptr().cast(), &mut *out),
            S_OK
        );
        assert_eq!(out.alignment, 4);

        let zero = [0u32, 0, 0, 0, 0];
        assert_eq!(
            XGComputeBufferLayout(zero.as_ptr().cast(), &mut *out),
            E_INVALIDARG
        );
        let bind = [64u32, 0, 0x100, 0, 0];
        assert_eq!(
            XGComputeBufferLayout(bind.as_ptr().cast(), &mut *out),
            E_INVALIDARG
        );
        let tile_pool = [0x1_0000u32, 0, 0, 0, 0x0400_0000];
        assert_eq!(
            XGComputeBufferLayout(tile_pool.as_ptr().cast(), &mut *out),
            S_OK
        );
        assert_eq!(out.alignment, 0x1_0000);
        let misaligned_pool = [0x8001u32, 0, 0, 0, 0x0400_0000];
        assert_eq!(
            XGComputeBufferLayout(misaligned_pool.as_ptr().cast(), &mut *out),
            E_INVALIDARG
        );
        assert_eq!(
            XGComputeBufferLayout(std::ptr::null(), &mut *out),
            E_INVALIDARG
        );
    }

    #[test]
    fn library_lifetime_and_exclusive_locking() {
        let _turn = serial();
        INITIALIZED.store(false, Ordering::Release);
        LOCKING.store(false, Ordering::Release);
        LOCKED.store(false, Ordering::Release);

        assert_eq!(XGInitializeLibrary(), 0);
        assert_eq!(XGInitializeLibrary(), 1);
        assert_eq!(XGSetHardwareVersion(4), 1);
        assert_eq!(XGTerminateLibrary(), 0);
        assert_eq!(XGTerminateLibrary(), 1);

        XGEnableExclusiveLocking(1);
        assert_eq!(XGEnterExclusiveLock(), 1);
        XGLeaveExclusiveLock();
        XGEnableExclusiveLocking(0);
        assert_eq!(XGEnterExclusiveLock(), 0);
        XGLeaveExclusiveLock();
    }
}
