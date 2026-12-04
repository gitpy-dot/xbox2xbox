//! CPU-only console pipeline-state COM objects.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The raw ABI, interface IDs and vtable layout are ported from
//! VIctory-7900XTX's `victory-gpu::pipeline` (Marvisak and contributors) under
//! GPL-3.0-or-later. Original authorship and copyright remain with the
//! original authors.
//!
//! This module deliberately performs no host D3D12 work. It owns the title's
//! shader containers and the bytes of recognized pipeline-stream subobjects so
//! later code can validate or translate them after the creation call returns.
//! It does not create a host pipeline, translate a shader, or execute GPU work.
//!
//! Reference shortcuts retained here:
//! * the root-signature pointer in direct descriptions is not retained or
//!   dereferenced;
//! * direct graphics descriptions contain no fixed-function state;
//! * `create_compute_x` ignores the console extension block;
//! * an unknown stream subobject stops parsing, as in the reference;
//! * absent shader stages are accepted here and left for later host validation;
//! * the 32-byte inline command packet remains zero, because this layer does
//!   not execute console command packets.
//!
//! Stream bytes are owned, but pointer-bearing payloads inside them remain
//! opaque values. In particular, input-layout semantic names, stream-output
//! declarations, root-signature pointers and cached-PSO pointers are not
//! dereferenced or deep-copied by this ABI increment. A later consumer must
//! resolve those pointers while the title still owns them or extend this
//! representation with explicit deep ownership.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::{offset_of, size_of};

use crate::object::{
    self, E_INVALIDARG, E_OUTOFMEMORY, HResult, Iid, Object, ObjectKind, Table, This,
};
use crate::pipeline::{Shader, ShaderKind};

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

/// Console pipeline-state interfaces: the base interface followed by the three
/// pageable/device-child interfaces exposed by the reference ABI.
pub const PIPELINE_IIDS: [Iid; 4] = [
    object::guid(
        0x765a_30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The primary console pipeline-state interface.
#[cfg(test)]
pub const PIPELINE_IID: Iid = PIPELINE_IIDS[0];

/// `ID3D12Device` vtable slot for `CreateGraphicsPipelineState`.
#[cfg(test)]
pub const CREATE_GRAPHICS_SLOT: usize = 10;
/// `ID3D12Device` vtable slot for `CreateComputePipelineState`.
#[cfg(test)]
pub const CREATE_COMPUTE_SLOT: usize = 11;
/// `ID3D12Device` vtable slot for the console compute-state extension.
#[cfg(test)]
pub const CREATE_COMPUTE_X_SLOT: usize = 62;
/// `ID3D12Device` vtable slot for `CreatePipelineState`.
#[cfg(test)]
pub const CREATE_STREAM_SLOT: usize = 86;

/// A title shader container. A null code pointer or zero size means that the
/// stage is absent.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bytecode {
    pub code: *const u8,
    pub size: usize,
}

/// Direct graphics-pipeline description on x86-64.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphicsHead {
    pub root: This,
    /// Vertex, pixel, domain, hull, geometry.
    pub stages: [Bytecode; 5],
}

/// Direct compute-pipeline description on x86-64.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputeHead {
    pub root: This,
    pub stage: Bytecode,
}

/// A pipeline-state stream supplied by the title.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamDesc {
    pub size: usize,
    pub stream: *const u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Object>() == 0x10);
    assert!(size_of::<Bytecode>() == 16);
    assert!(offset_of!(Bytecode, code) == 0);
    assert!(offset_of!(Bytecode, size) == 8);
    assert!(size_of::<GraphicsHead>() == 0x58);
    assert!(offset_of!(GraphicsHead, root) == 0);
    assert!(offset_of!(GraphicsHead, stages) == 8);
    assert!(size_of::<ComputeHead>() == 0x18);
    assert!(offset_of!(ComputeHead, root) == 0);
    assert!(offset_of!(ComputeHead, stage) == 8);
    assert!(size_of::<StreamDesc>() == 0x10);
    assert!(offset_of!(StreamDesc, size) == 0);
    assert!(offset_of!(StreamDesc, stream) == 8);
};

/// One owned stream subobject. `bytes` includes the four-byte kind and the
/// complete fixed-size payload copied from the title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Subobject {
    pub kind: u32,
    pub bytes: Vec<u8>,
}

/// The recognized prefix of a pipeline-state stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StreamState {
    pub subobjects: Vec<Subobject>,
    /// Set when the reference-compatible parser stopped at an unknown kind.
    pub unknown_kind: Option<u32>,
    pub unknown_offset: Option<usize>,
}

/// A boxed console pipeline-state object. The first two fields are the raw ABI
/// prefix; everything after them is private CPU-owned state.
#[repr(C)]
pub(crate) struct Pipeline {
    object: Object,
    packet: [u32; 8],
    pub shaders: Vec<Shader>,
    pub stream: Option<StreamState>,
}

const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

const GRAPHICS_STAGES: [ShaderKind; 5] = [
    ShaderKind::Vertex,
    ShaderKind::Pixel,
    ShaderKind::Domain,
    ShaderKind::Hull,
    ShaderKind::Geometry,
];

/// Returns the live CPU state of a pipeline object.
#[cfg(test)]
pub(crate) fn pipeline(this: This) -> &'static Pipeline {
    // SAFETY: callers use a live pipeline pointer returned by this module or
    // received through its vtable, and `Pipeline` starts with `Object`.
    unsafe { &*this.cast::<Pipeline>() }
}

/// Owned shader containers, in title stream order.
#[cfg(test)]
pub(crate) fn shaders(this: This) -> &'static [Shader] {
    &pipeline(this).shaders
}

/// Owned stream state, or `None` for a direct graphics/compute description.
#[cfg(test)]
pub(crate) fn stream_state(this: This) -> Option<&'static StreamState> {
    pipeline(this).stream.as_ref()
}

/// The inline command packet. This CPU-only increment keeps it zero.
#[cfg(test)]
pub(crate) fn packet(this: This) -> &'static [u32; 8] {
    &pipeline(this).packet
}

fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, HResult> {
    let mut owned = Vec::new();
    owned
        .try_reserve_exact(bytes.len())
        .map_err(|_| E_OUTOFMEMORY)?;
    owned.extend_from_slice(bytes);
    Ok(owned)
}

fn copy_shader(kind: ShaderKind, code: Bytecode) -> Result<Option<Shader>, HResult> {
    if code.code.is_null() || code.size == 0 {
        return Ok(None);
    }
    if code.size > isize::MAX as usize {
        return Err(E_INVALIDARG);
    }
    // SAFETY: the non-null code pointer names `size` readable bytes, and the
    // size is bounded by `isize::MAX` as required by `from_raw_parts`.
    let bytes = unsafe { std::slice::from_raw_parts(code.code, code.size) };
    Ok(Some(Shader {
        kind,
        bytecode: copy_bytes(bytes)?,
    }))
}

fn hand_out(
    shaders: Vec<Shader>,
    stream: Option<StreamState>,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    tracing::debug!(
        shaders = shaders.len(),
        stream = stream.is_some(),
        "console pipeline state retained"
    );
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        shaders,
        stream,
    });
    object::hand_out(
        ObjectKind::Pipeline.index(),
        pipeline,
        iid,
        &PIPELINE_IIDS,
        out,
    )
}

/// `ID3D12Device::CreateGraphicsPipelineState`:
/// `(this, desc, iid, out)`.
///
/// The root pointer is ignored, matching the reference shortcut. Shader
/// containers are copied synchronously; absent stages are accepted.
pub extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let mut shaders = Vec::new();
    for (kind, code) in GRAPHICS_STAGES.into_iter().zip(desc.stages) {
        let shader = match copy_shader(kind, code) {
            Ok(shader) => shader,
            Err(hr) => return hr,
        };
        if let Some(shader) = shader {
            shaders.push(shader);
        }
    }
    hand_out(shaders, None, iid, out)
}

/// `ID3D12Device::CreateComputePipelineState`: `(this, desc, iid, out)`.
///
/// The root pointer is ignored, matching the reference shortcut. An absent
/// compute shader is accepted and left for later host validation.
pub extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let shader = match copy_shader(ShaderKind::Compute, desc.stage) {
        Ok(shader) => shader,
        Err(hr) => return hr,
    };
    let shaders = shader.into_iter().collect();
    hand_out(shaders, None, iid, out)
}

/// Console compute creation at device slot 62 (`0x1f0`):
/// `(this, desc, extension_count, extensions, iid, out)`.
///
/// Shortcut retained from the reference: the console shader-setting extension
/// block is ignored, including a non-null count with a null extension pointer.
pub extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extension_count: u32,
    _extensions: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    create_compute(this, desc, iid, out)
}

/// Returns the reference subobject's total size, including its kind, and the
/// shader stage when the subobject carries shader bytecode.
fn subobject(kind: u32) -> Option<(usize, Option<ShaderKind>)> {
    let stage = |kind| Some((24, Some(kind)));
    match kind {
        1 => stage(ShaderKind::Vertex),
        2 => stage(ShaderKind::Pixel),
        3 => stage(ShaderKind::Domain),
        4 => stage(ShaderKind::Hull),
        5 => stage(ShaderKind::Geometry),
        6 => stage(ShaderKind::Compute),
        23 => stage(ShaderKind::Amplification),
        24 => stage(ShaderKind::Mesh),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_usize(bytes: &[u8], at: usize) -> usize {
    let mut value = [0_u8; size_of::<usize>()];
    let len = value.len();
    value.copy_from_slice(&bytes[at..at + len]);
    usize::from_le_bytes(value)
}

fn parse_stream(desc: &StreamDesc) -> Result<(Vec<Shader>, StreamState), HResult> {
    if desc.size > isize::MAX as usize {
        return Err(E_INVALIDARG);
    }
    // SAFETY: the caller checked that `stream` is non-null and `size` is
    // bounded by `isize::MAX`; the title supplies `size` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(desc.stream, desc.size) };
    let mut shaders = Vec::new();
    let mut state = StreamState::default();
    let mut at = 0;
    while desc.size - at >= 8 {
        let kind = read_u32(bytes, at);
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "unknown pipeline subobject; remaining stream ignored"
            );
            state.unknown_kind = Some(kind);
            state.unknown_offset = Some(at);
            break;
        };
        if desc.size - at < size {
            return Err(E_INVALIDARG);
        }
        if let Some(stage) = stage {
            let code = Bytecode {
                code: read_usize(bytes, at + 8) as *const u8,
                size: read_usize(bytes, at + 8 + size_of::<usize>()),
            };
            if let Some(shader) = copy_shader(stage, code)? {
                shaders.push(shader);
            }
        }
        state.subobjects.push(Subobject {
            kind,
            bytes: copy_bytes(&bytes[at..at + size])?,
        });
        at += size;
    }
    Ok((shaders, state))
}

/// `ID3D12Device::CreatePipelineState`: `(this, desc, iid, out)`.
///
/// Recognized subobjects are copied in order. Unknown kinds stop parsing, as
/// in the reference, and trailing bytes shorter than a kind header are
/// ignored. Unlike the reference parser, a truncated known subobject is
/// rejected instead of read past the supplied stream.
pub extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HResult {
    // SAFETY: the title supplies a description; null is tolerated.
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let parsed = match parse_stream(desc) {
        Ok(parsed) => parsed,
        Err(hr) => return hr,
    };
    let (shaders, stream) = parsed;
    hand_out(shaders, Some(stream), iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HResult {
    object::answer(
        ObjectKind::Pipeline.index(),
        iid,
        object::is(iid, &PIPELINE_IIDS).then_some(this),
        out,
    )
}

extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1. Slots 0, 2 and 7 are the pipeline's
/// query, release and parent-device methods respectively.
static FUNCTIONS: Table<24> = {
    let mut functions =
        object::d3d12_object(object::missing_table::<{ ObjectKind::Pipeline.index() }, 24>());
    functions[0] = query as *const ();
    functions[2] = release as *const ();
    functions[7] = object::parent_device as *const (); // 0x38
    Table(functions)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, E_POINTER, IUNKNOWN, S_FALSE, S_OK};

    const OTHER_IID: Iid = object::guid(0x5a5a_5a5a, 0x5a5a, 0x5a5a, [0x5a; 8]);
    const NONE: Bytecode = Bytecode {
        code: std::ptr::null(),
        size: 0,
    };

    fn write_u32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_usize(bytes: &mut [u8], at: usize, value: usize) {
        let value = value.to_le_bytes();
        bytes[at..at + value.len()].copy_from_slice(&value);
    }

    fn append_subobject(stream: &mut Vec<u8>, kind: u32, size: usize) -> usize {
        let at = stream.len();
        stream.resize(at + size, 0);
        write_u32(stream, at, kind);
        at
    }

    fn append_shader(stream: &mut Vec<u8>, kind: u32, code: &[u8]) {
        let at = append_subobject(stream, kind, 24);
        write_usize(stream, at + 8, code.as_ptr() as usize);
        write_usize(stream, at + 8 + size_of::<usize>(), code.len());
    }

    fn create_compute_with(code: &[u8]) -> This {
        let desc = ComputeHead {
            root: std::ptr::null(),
            stage: Bytecode {
                code: code.as_ptr(),
                size: code.len(),
            },
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_compute(std::ptr::null(), &desc, &PIPELINE_IID, &mut out,),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    fn create_stream_with(bytes: &[u8]) -> This {
        let desc = StreamDesc {
            size: bytes.len(),
            stream: bytes.as_ptr(),
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IID, &mut out),
            S_OK
        );
        assert!(!out.is_null());
        out
    }

    fn refs(this: This) -> u32 {
        // SAFETY: `this` is a live pipeline returned by a creation function.
        unsafe { &*this }.ref_count()
    }

    fn release_all(this: This, count: u32) {
        let release: extern "system" fn(This) -> u32 = object::slot(this, 0x10);
        for remaining in (0..count).rev() {
            assert_eq!(release(this), remaining);
        }
    }

    fn shader_parts(this: This) -> Vec<(ShaderKind, &'static [u8])> {
        shaders(this)
            .iter()
            .map(|shader| (shader.kind, shader.bytecode.as_slice()))
            .collect()
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn abi_layouts_match_the_console_contract() {
        assert_eq!(size_of::<Object>(), 0x10);
        assert_eq!(size_of::<Bytecode>(), 16);
        assert_eq!(offset_of!(Bytecode, code), 0);
        assert_eq!(offset_of!(Bytecode, size), 8);
        assert_eq!(size_of::<GraphicsHead>(), 0x58);
        assert_eq!(offset_of!(GraphicsHead, root), 0);
        assert_eq!(offset_of!(GraphicsHead, stages), 8);
        assert_eq!(size_of::<ComputeHead>(), 0x18);
        assert_eq!(offset_of!(ComputeHead, root), 0);
        assert_eq!(offset_of!(ComputeHead, stage), 8);
        assert_eq!(size_of::<StreamDesc>(), 0x10);
        assert_eq!(offset_of!(StreamDesc, size), 0);
        assert_eq!(offset_of!(StreamDesc, stream), 8);
        assert_eq!(offset_of!(Pipeline, packet), 0x10);
    }

    #[test]
    fn interface_guids_and_device_slots_match_the_console_contract() {
        assert_eq!(PIPELINE_IIDS.len(), 4);
        assert_eq!(PIPELINE_IID, PIPELINE_IIDS[0]);
        assert_eq!(
            object::guid_text(&PIPELINE_IIDS[0]),
            "765a30f3-f624-4c6f-a828-ace948622445"
        );
        assert_eq!(
            object::guid_text(&PIPELINE_IIDS[1]),
            "63ee58fb-1268-4835-86da-f008ce62f0d6"
        );
        assert_eq!(
            object::guid_text(&PIPELINE_IIDS[2]),
            "905db94b-a00c-4140-9df5-2b64ca9ea357"
        );
        assert_eq!(
            object::guid_text(&PIPELINE_IIDS[3]),
            "c4fec28f-7966-4e95-9f94-f431cb56c3b8"
        );
        assert_eq!(CREATE_GRAPHICS_SLOT, 10);
        assert_eq!(CREATE_GRAPHICS_SLOT * 8, 0x50);
        assert_eq!(CREATE_COMPUTE_SLOT, 11);
        assert_eq!(CREATE_COMPUTE_SLOT * 8, 0x58);
        assert_eq!(CREATE_COMPUTE_X_SLOT, 62);
        assert_eq!(CREATE_COMPUTE_X_SLOT * 8, 0x1f0);
        assert_eq!(CREATE_STREAM_SLOT, 86);
        assert_eq!(CREATE_STREAM_SLOT * 8, 0x2b0);
    }

    #[test]
    fn subobject_sizes_and_stage_kinds_match_the_console_contract() {
        for (kind, stage) in [
            (1, ShaderKind::Vertex),
            (2, ShaderKind::Pixel),
            (3, ShaderKind::Domain),
            (4, ShaderKind::Hull),
            (5, ShaderKind::Geometry),
            (6, ShaderKind::Compute),
            (23, ShaderKind::Amplification),
            (24, ShaderKind::Mesh),
        ] {
            assert_eq!(subobject(kind), Some((24, Some(stage))));
        }
        for (kind, size) in [
            (0, 16),
            (12, 24),
            (19, 24),
            (7, 40),
            (15, 40),
            (8, 336),
            (10, 48),
            (11, 56),
            (17, 16),
            (21, 64),
            (22, 32),
            (9, 8),
            (13, 8),
            (14, 8),
            (16, 8),
            (18, 8),
            (20, 8),
        ] {
            assert_eq!(subobject(kind), Some((size, None)));
        }
        assert_eq!(subobject(25), None);
        assert_eq!(subobject(u32::MAX), None);
    }

    #[test]
    fn vtable_slots_match_the_console_contract() {
        assert_eq!(FUNCTIONS.0.len(), 24);
        assert_eq!(FUNCTIONS.0[0], query as *const ());
        assert_eq!(FUNCTIONS.0[1], object::add_ref as *const ());
        assert_eq!(FUNCTIONS.0[2], release as *const ());
        assert_eq!(FUNCTIONS.0[7], object::parent_device as *const ());

        let this = create_compute_with(&[1, 2, 3, 4]);
        let set_interface: extern "system" fn(This, *const Iid, This) -> HResult =
            object::slot(this, 0x28);
        assert_eq!(
            set_interface(this, std::ptr::null(), std::ptr::null_mut()),
            S_OK
        );

        let set_name: extern "system" fn(This, *const u16) -> HResult = object::slot(this, 0x30);
        assert_eq!(set_name(this, std::ptr::null()), S_OK);

        let get_device: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0x38);
        let mut device = std::ptr::null();
        assert_eq!(
            get_device(this, std::ptr::null(), &mut device),
            E_NOINTERFACE
        );
        assert!(device.is_null());
        release_all(this, 1);
    }

    #[test]
    fn graphics_stage_order_and_owned_byte_lifetime_match_the_contract() {
        let mut code = [
            vec![0x11; 3],
            vec![0x22; 5],
            vec![0x33; 7],
            vec![0x44; 9],
            vec![0x55; 11],
        ];
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: code[0].as_ptr(),
                    size: code[0].len(),
                },
                Bytecode {
                    code: code[1].as_ptr(),
                    size: code[1].len(),
                },
                Bytecode {
                    code: code[2].as_ptr(),
                    size: code[2].len(),
                },
                Bytecode {
                    code: code[3].as_ptr(),
                    size: code[3].len(),
                },
                Bytecode {
                    code: code[4].as_ptr(),
                    size: code[4].len(),
                },
            ],
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IID, &mut out,),
            S_OK
        );
        for bytes in &mut code {
            bytes.fill(0xee);
        }
        drop(code);

        assert_eq!(
            shader_parts(out),
            vec![
                (ShaderKind::Vertex, &[0x11; 3][..]),
                (ShaderKind::Pixel, &[0x22; 5][..]),
                (ShaderKind::Domain, &[0x33; 7][..]),
                (ShaderKind::Hull, &[0x44; 9][..]),
                (ShaderKind::Geometry, &[0x55; 11][..]),
            ]
        );
        assert_eq!(packet(out), &[0; 8]);
        assert!(stream_state(out).is_none());
        release_all(out, 1);
    }

    #[test]
    fn absent_shader_stages_are_accepted() {
        let pixel = [0xa5; 4];
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                NONE,
                Bytecode {
                    code: pixel.as_ptr(),
                    size: pixel.len(),
                },
                NONE,
                NONE,
                NONE,
            ],
        };
        let mut out = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IID, &mut out,),
            S_OK
        );
        assert_eq!(shader_parts(out), vec![(ShaderKind::Pixel, &pixel[..])]);
        release_all(out, 1);

        let compute = ComputeHead {
            root: std::ptr::null(),
            stage: NONE,
        };
        assert_eq!(
            create_compute(std::ptr::null(), &compute, &PIPELINE_IID, &mut out,),
            S_OK
        );
        assert!(shaders(out).is_empty());
        release_all(out, 1);
    }

    #[test]
    fn compute_x_retains_the_reference_extension_shortcut() {
        let code = [0x71; 6];
        let desc = ComputeHead {
            root: std::ptr::null(),
            stage: Bytecode {
                code: code.as_ptr(),
                size: code.len(),
            },
        };
        for count in [0, 9] {
            let mut out = std::ptr::null();
            assert_eq!(
                create_compute_x(
                    std::ptr::null(),
                    &desc,
                    count,
                    std::ptr::null(),
                    &PIPELINE_IID,
                    &mut out,
                ),
                S_OK
            );
            assert_eq!(shader_parts(out), vec![(ShaderKind::Compute, &code[..])]);
            release_all(out, 1);
        }
    }

    #[test]
    fn stream_parsing_owns_shader_and_state_bytes() {
        let mut mesh = vec![0x91; 7];
        let mut pixel = vec![0x62; 5];
        let mut stream = Vec::new();
        append_shader(&mut stream, 24, &mesh);
        let topology = append_subobject(&mut stream, 14, 8);
        write_u32(&mut stream, topology + 4, 3);
        append_shader(&mut stream, 2, &pixel);
        let targets = append_subobject(&mut stream, 15, 40);
        write_u32(&mut stream, targets + 4, 28);
        write_u32(&mut stream, targets + 36, 1);

        let this = create_stream_with(&stream);
        mesh.fill(0xee);
        pixel.fill(0xee);
        stream.fill(0xee);
        drop(mesh);
        drop(pixel);
        drop(stream);

        assert_eq!(
            shader_parts(this),
            vec![
                (ShaderKind::Mesh, &[0x91; 7][..]),
                (ShaderKind::Pixel, &[0x62; 5][..]),
            ]
        );
        let state = stream_state(this).expect("stream state");
        assert_eq!(
            state
                .subobjects
                .iter()
                .map(|subobject| subobject.kind)
                .collect::<Vec<_>>(),
            vec![24, 14, 2, 15]
        );
        assert_eq!(state.unknown_kind, None);
        assert_eq!(state.unknown_offset, None);
        assert_eq!(state.subobjects[0].bytes.len(), 24);
        assert_eq!(state.subobjects[1].bytes.len(), 8);
        assert_eq!(state.subobjects[3].bytes.len(), 40);
        assert_eq!(read_u32(&state.subobjects[1].bytes, 4), 3);
        assert_eq!(read_u32(&state.subobjects[3].bytes, 4), 28);
        assert_eq!(read_u32(&state.subobjects[3].bytes, 36), 1);
        release_all(this, 1);
    }

    #[test]
    fn stream_parser_matches_reference_unknown_and_trailing_behavior() {
        let vertex = [0x31; 4];
        let ignored = [0x77; 3];
        let mut stream = Vec::new();
        append_shader(&mut stream, 1, &vertex);
        let unknown = append_subobject(&mut stream, 0xdead_beef, 8);
        append_shader(&mut stream, 2, &ignored);
        stream.extend_from_slice(&[0xaa; 4]);

        let this = create_stream_with(&stream);
        assert_eq!(shader_parts(this), vec![(ShaderKind::Vertex, &vertex[..])]);
        let state = stream_state(this).expect("stream state");
        assert_eq!(state.unknown_kind, Some(0xdead_beef));
        assert_eq!(state.unknown_offset, Some(unknown));
        assert_eq!(state.subobjects.len(), 1);
        release_all(this, 1);

        let mut trailing = vec![0_u8; 4];
        trailing.copy_from_slice(&[1, 2, 3, 4]);
        let this = create_stream_with(&trailing);
        assert!(shaders(this).is_empty());
        assert_eq!(
            stream_state(this).expect("stream state").subobjects.len(),
            0
        );
        release_all(this, 1);
    }

    #[test]
    fn stream_parser_rejects_truncated_known_subobjects() {
        for bytes in [vec![0_u8; 23], vec![0_u8; 335]] {
            let kind = if bytes.len() == 23 { 1 } else { 8 };
            let mut bytes = bytes;
            write_u32(&mut bytes, 0, kind);
            let desc = StreamDesc {
                size: bytes.len(),
                stream: bytes.as_ptr(),
            };
            let mut out = std::ptr::null();
            assert_eq!(
                create_stream(std::ptr::null(), &desc, &PIPELINE_IID, &mut out,),
                E_INVALIDARG
            );
            assert!(out.is_null());
        }
    }

    #[test]
    fn creation_rejects_invalid_null_and_oversized_arguments() {
        let iid = PIPELINE_IID;
        let mut out = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), std::ptr::null(), &iid, &mut out,),
            E_INVALIDARG
        );
        assert_eq!(
            create_compute(std::ptr::null(), std::ptr::null(), &iid, &mut out,),
            E_INVALIDARG
        );
        assert_eq!(
            create_compute_x(
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                &iid,
                &mut out,
            ),
            E_INVALIDARG
        );
        assert_eq!(
            create_stream(std::ptr::null(), std::ptr::null(), &iid, &mut out,),
            E_INVALIDARG
        );

        let null_stream = StreamDesc {
            size: 0,
            stream: std::ptr::null(),
        };
        assert_eq!(
            create_stream(std::ptr::null(), &null_stream, &iid, &mut out,),
            E_INVALIDARG
        );
        let nonempty = [0_u8; 8];
        let oversized_stream = StreamDesc {
            size: isize::MAX as usize + 1,
            stream: nonempty.as_ptr(),
        };
        assert_eq!(
            create_stream(std::ptr::null(), &oversized_stream, &iid, &mut out,),
            E_INVALIDARG
        );

        let oversized = Bytecode {
            code: std::ptr::dangling::<u8>(),
            size: isize::MAX as usize + 1,
        };
        let graphics = GraphicsHead {
            root: std::ptr::null(),
            stages: [oversized, NONE, NONE, NONE, NONE],
        };
        assert_eq!(
            create_graphics(std::ptr::null(), &graphics, &iid, &mut out,),
            E_INVALIDARG
        );
        let compute = ComputeHead {
            root: std::ptr::null(),
            stage: oversized,
        };
        assert_eq!(
            create_compute(std::ptr::null(), &compute, &iid, &mut out,),
            E_INVALIDARG
        );
        assert!(out.is_null());

        let desc = ComputeHead {
            root: std::ptr::null(),
            stage: NONE,
        };
        assert_eq!(
            create_compute(std::ptr::null(), &desc, &OTHER_IID, &mut out,),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create_compute(std::ptr::null(), &desc, std::ptr::null(), &mut out,),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            create_compute(std::ptr::null(), &desc, &iid, std::ptr::null_mut(),),
            S_FALSE
        );
    }

    #[test]
    fn queries_preserve_identity_and_reference_lifetime() {
        let this = create_compute_with(&[9, 8, 7]);
        assert_eq!(refs(this), 1);
        let query_fn: extern "system" fn(This, *const Iid, *mut This) -> HResult =
            object::slot(this, 0);
        let mut found = std::ptr::null();
        for iid in std::iter::once(&IUNKNOWN).chain(&PIPELINE_IIDS) {
            assert_eq!(query_fn(this, iid, &mut found), S_OK);
            assert_eq!(found, this);
        }
        assert_eq!(refs(this), 6);

        found = this;
        assert_eq!(query_fn(this, &OTHER_IID, &mut found), E_NOINTERFACE);
        assert!(found.is_null());
        found = this;
        assert_eq!(query_fn(this, std::ptr::null(), &mut found), E_NOINTERFACE);
        assert!(found.is_null());
        assert_eq!(
            query_fn(this, &PIPELINE_IID, std::ptr::null_mut()),
            E_POINTER
        );

        let add_ref: extern "system" fn(This) -> u32 = object::slot(this, 0x08);
        assert_eq!(add_ref(this), 7);
        release_all(this, 7);
    }
}
