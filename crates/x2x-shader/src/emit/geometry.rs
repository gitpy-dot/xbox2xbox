//! Legacy ES+GS container pair and the mesh record consumed after its compute
//! pass. The record follows XCL's geometry and NGG interface, with a native
//! DXIL mesh reader built by the same module writer as the other stages.

use super::HostShader;
use super::bitcode::{Attr, Bin, Cast, Term, V, pred};
use super::container::{MESH_OUTPUT_LIMIT, SigElement, mesh_output_bytes, same_mode_per_row};
use super::shader::{Mesh, Shader};
use crate::dxbc::{u16_at, u32_at};
use crate::{Container, FourCC, HwStage, NativeProgram, ShaderError, native_programs};

/// Triangle inputs in a wave of 64 ES lanes, three lanes per triangle.
pub const GS_PRIMS_PER_GROUP: u32 = 21;
const HEADER_DWORDS: u32 = 4;
const THREADS: u32 = 64;

/// A fixed-stride triangle mesh record per compute group. All offsets are
/// in dwords. The first two header dwords are vertex and primitive counts,
/// followed by two reserved dwords. Each vertex is a float4 position plus
/// one raw four-dword slot per parameter. Each primitive is an EXP PRIM word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeshRecordLayout {
    vertex_dwords: u32,
    max_vertices: u32,
    max_primitives: u32,
}

impl MeshRecordLayout {
    pub fn vertex_dwords(self) -> u32 {
        self.vertex_dwords
    }

    pub fn max_vertices(self) -> u32 {
        self.max_vertices
    }

    pub fn max_primitives(self) -> u32 {
        self.max_primitives
    }

    pub fn vertices_offset(self) -> u32 {
        HEADER_DWORDS
    }

    pub fn primitives_offset(self) -> u32 {
        self.vertices_offset() + self.max_vertices * self.vertex_dwords
    }

    pub fn record_dwords(self) -> u32 {
        self.primitives_offset() + self.max_primitives
    }
}

/// Native ES and GS programs selected from the bound VS and GS containers.
#[derive(Debug)]
pub struct GeometryProgram {
    es: NativeProgram,
    gs: NativeProgram,
    outputs: Vec<SigElement>,
    max_vertex_count: u32,
    layout: MeshRecordLayout,
}

impl GeometryProgram {
    /// Selects the hardware ES variant of the VS and the GS from their XDAT
    /// blobs. The GS must declare triangle input and one triangle-strip stream.
    pub fn parse(vertex: &[u8], geometry: &[u8]) -> Result<Self, ShaderError> {
        let vertex = Container::parse(vertex)?;
        let geometry = Container::parse(geometry)?;
        let es = stage(&vertex, HwStage::Es)?;
        let gs = stage(&geometry, HwStage::Gs)?;
        let psv = required_part(&geometry, FourCC::PSV0)?;
        let size = u32_at(psv, 0)? as usize;
        let info =
            psv[4..]
                .get(..size)
                .filter(|info| info.len() >= 36)
                .ok_or(ShaderError::Malformed(
                    "truncated GS pipeline validation data",
                ))?;
        if info[24] != 2 {
            return Err(ShaderError::Malformed(
                "expected geometry pipeline validation data",
            ));
        }
        if u32_at(info, 0)? != 3 || u32_at(info, 4)? != 5 || u32_at(info, 8)? != 1 {
            return Err(unsupported(
                "GS topology other than triangles to stream-0 triangle strip",
            ));
        }
        let max_vertex_count = u32::from(u16_at(info, 26)?);
        if !(1..=1024).contains(&max_vertex_count) {
            return Err(ShaderError::Malformed("invalid GS maximum vertex count"));
        }
        let outputs = super::signature(required_part(&geometry, FourCC::OSG1)?)?;
        let outputs = mesh_outputs(outputs)?;
        let layout = MeshRecordLayout {
            vertex_dwords: 4 * outputs.len() as u32,
            max_vertices: GS_PRIMS_PER_GROUP * max_vertex_count,
            max_primitives: GS_PRIMS_PER_GROUP * max_vertex_count.saturating_sub(2),
        };
        // EXP PRIM has 9 bits per vertex. A larger invocation needs a
        // smaller compute batch or wider records before it can be lowered.
        if layout.max_vertices > 512 {
            return Err(unsupported(
                "a GS batch whose vertices exceed the mesh record index range",
            ));
        }
        Ok(Self {
            es,
            gs,
            outputs,
            max_vertex_count,
            layout,
        })
    }

    pub fn es(&self) -> &NativeProgram {
        &self.es
    }

    pub fn gs(&self) -> &NativeProgram {
        &self.gs
    }

    /// Byte offset of GS in the logical concatenation of the two programs.
    pub fn gs_start(&self) -> usize {
        self.es.code.len()
    }

    /// Builds the paired control-flow graph and carries live register values
    /// across the ES handover. The wave64 execution ABI is used for both stages.
    pub fn build_ir(&self) -> Result<crate::ir::Program, ShaderError> {
        if !self.es.wave64 || !self.gs.wave64 {
            return Err(unsupported(
                "an ES+GS pair outside the wave64 execution ABI",
            ));
        }
        crate::ir::build_geometry(
            &self.es.code,
            &self.gs.code,
            self.es.vgprs.max(self.gs.vgprs),
        )
    }

    pub fn max_vertex_count(&self) -> u32 {
        self.max_vertex_count
    }

    pub fn record_layout(&self) -> MeshRecordLayout {
        self.layout
    }

    /// Number of DispatchMesh groups per record. Large records are drawn by
    /// copying each triangle's vertices into a smaller mesh group.
    pub fn mesh_groups_per_record(&self) -> u32 {
        let cap = self.mesh_vertex_limit();
        if self.layout.max_vertices <= cap {
            1
        } else {
            self.layout.max_primitives.max(1).div_ceil(cap / 3)
        }
    }

    /// Emits the SM 6.6 mesh reader. Bind the record buffer as raw SRV t0 in
    /// space 1 and dispatch records along X, for at most 65,535 mesh groups
    /// per dispatch. Each dispatch starts at record zero of the bound view.
    pub fn mesh_passthrough(&self) -> HostShader {
        let layout = self.layout;
        let cap = self.mesh_vertex_limit();
        let compact = layout.max_vertices > cap;
        let per_group = layout
            .max_primitives
            .max(1)
            .div_ceil(self.mesh_groups_per_record());
        let mut s = Shader::new(false);
        s.threads = Some([THREADS, 1, 1]);
        s.mesh = Some(Mesh {
            max_vertices: if compact {
                3 * per_group
            } else {
                layout.max_vertices
            },
            max_primitives: per_group,
            topology: 2,
        });
        s.outputs.clone_from(&self.outputs);
        let b = s.entry;
        let srv = s.root_srv_handle(0);
        let x = s.m.i32(0);
        let group = s.op(b, "groupId.i32", Attr::ReadNone, s.t.i32, 94, &[x]);
        let lane = s.op(
            b,
            "flattenedThreadIdInGroup.i32",
            Attr::ReadNone,
            s.t.i32,
            96,
            &[],
        );
        let (record, first) = if compact {
            let groups = s.m.i32(self.mesh_groups_per_record());
            let record = s.m.bin(b, Bin::UDiv, group, groups);
            let local = s.m.bin(b, Bin::URem, group, groups);
            (record, scaled(&mut s, b, local, per_group))
        } else {
            (group, x)
        };
        let record = scaled(&mut s, b, record, 4 * layout.record_dwords());
        let [nv, np] = raw_load(&mut s, b, srv, record);
        let nv = s.m.cast(b, Cast::Bitcast, nv, s.t.i32);
        let np = s.m.cast(b, Cast::Bitcast, np, s.t.i32);
        let nv = min(&mut s, b, nv, layout.max_vertices);
        let np = min(&mut s, b, np, layout.max_primitives);
        let has_vertices = s.m.cmp(b, pred::NE, nv, x);
        let np = s.m.select(b, has_vertices, np, x);
        let (mesh_vertices, mesh_prims) = if compact {
            let more = s.m.cmp(b, pred::IUGT, np, first);
            let left = s.m.bin(b, Bin::Sub, np, first);
            let left = s.m.select(b, more, left, x);
            let n = min(&mut s, b, left, per_group);
            (scaled(&mut s, b, n, 3), n)
        } else {
            (nv, np)
        };
        s.op(
            b,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            s.t.void,
            168,
            &[mesh_vertices, mesh_prims],
        );
        let vertices = add(&mut s, b, record, 4 * layout.vertices_offset());
        let stride = 4 * layout.vertex_dwords;
        let b = if compact {
            b
        } else {
            for_thread_items(&mut s, b, lane, mesh_vertices, |s, b, i| {
                copy_vertex(s, b, srv, vertices, stride, i, i);
            })
        };
        let prims = add(&mut s, b, record, 4 * layout.primitives_offset());
        let tail = for_thread_items(&mut s, b, lane, mesh_prims, |s, b, i| {
            let j = s.m.bin(b, Bin::Add, first, i);
            let j = scaled(s, b, j, 4);
            let at = s.m.bin(b, Bin::Add, prims, j);
            let [packed] = raw_load(s, b, srv, at);
            let (indices, invalid) = triangle_indices(s, b, packed, nv);
            let indices = if compact {
                let base = scaled(s, b, i, 3);
                std::array::from_fn(|corner| {
                    let out = add(s, b, base, corner as u32);
                    copy_vertex(s, b, srv, vertices, stride, indices[corner], out);
                    s.m.select(b, invalid, base, out)
                })
            } else {
                indices
            };
            let [a, b_index, c] = indices;
            s.op(
                b,
                "emitIndices",
                Attr::NoUnwind,
                s.t.void,
                169,
                &[i, a, b_index, c],
            );
        });
        s.m.terminate(tail, Term::Ret);
        HostShader {
            stage: HwStage::Ms,
            dxil: s.finish(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: vec![0],
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
        }
    }

    fn mesh_vertex_limit(&self) -> u32 {
        (32..=256)
            .step_by(32)
            .take_while(|&n| mesh_output_bytes(&self.outputs, &[], n, 0) <= MESH_OUTPUT_LIMIT)
            .last()
            .expect("32 vertices with up to 32 float4 rows fit in 32 KiB")
    }
}

fn required_part<'a>(c: &Container<'a>, tag: FourCC) -> Result<&'a [u8], ShaderError> {
    c.part(tag)
        .map(|part| part.data)
        .ok_or(ShaderError::Malformed("missing ES+GS container part"))
}

fn stage(c: &Container, stage: HwStage) -> Result<NativeProgram, ShaderError> {
    let mut variants = native_programs(required_part(c, FourCC::DXIL)?)?
        .into_iter()
        .filter(|program| program.stage == stage);
    let variant = variants
        .next()
        .ok_or(unsupported("a missing hardware stage in an ES+GS pair"))?;
    if variants.next().is_some() {
        return Err(unsupported("an ambiguous hardware stage in an ES+GS pair"));
    }
    Ok(variant)
}

fn unsupported(what: &'static str) -> ShaderError {
    ShaderError::Unsupported { offset: 0, what }
}

fn mesh_outputs(mut outputs: Vec<SigElement>) -> Result<Vec<SigElement>, ShaderError> {
    let mut masks = [0; 32];
    for e in &mut outputs {
        if e.half || !matches!(e.kind, 0 | 3 | 6 | 7) {
            return Err(unsupported(
                "a GS output unsupported by the mesh vertex signature",
            ));
        }
        let row = e
            .row
            .and_then(|r| masks.get_mut(r as usize))
            .ok_or(unsupported(
                "a GS output outside the mesh vertex signature registers",
            ))?;
        let used = (1 << e.cols) - 1;
        let mask = used << e.col;
        if mask > 15 || *row & mask != 0 {
            return Err(ShaderError::Malformed(
                "overlapping or invalid GS output columns",
            ));
        }
        *row |= mask;
        e.usage = used;
        e.interp = match (e.kind, e.comp) {
            (3, 9) => 4,
            (6 | 7 | 0, 9) => 2,
            (0, _) => 1,
            _ => return Err(unsupported("a GS system value with a non-float type")),
        };
    }
    if outputs.iter().filter(|e| e.kind == 3).count() != 1
        || !outputs.iter().any(|e| e.kind == 3 && e.cols == 4)
    {
        return Err(unsupported("a GS without one four-component position"));
    }
    // The slot order is position first, user semantics by register, then
    // clip/cull distances by register. Packed elements share the LDS row,
    // but each of their record slots carries a full copy of those bits.
    outputs.sort_by_key(|e| {
        let kind = match e.kind {
            3 => 0,
            0 => 1,
            _ => 2,
        };
        (kind, e.row)
    });
    same_mode_per_row(&mut outputs, false);
    Ok(outputs)
}

fn add(s: &mut Shader, b: usize, v: V, n: u32) -> V {
    let n = s.m.i32(n);
    s.m.bin(b, Bin::Add, v, n)
}

fn scaled(s: &mut Shader, b: usize, v: V, n: u32) -> V {
    let n = s.m.i32(n);
    s.m.bin(b, Bin::Mul, v, n)
}

fn min(s: &mut Shader, b: usize, v: V, n: u32) -> V {
    let n = s.m.i32(n);
    s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v, n])
}

fn raw_load<const N: usize>(s: &mut Shader, b: usize, srv: V, at: V) -> [V; N] {
    let mask = (1 << N) - 1;
    let (undef, mask, align) = (s.m.undef(s.t.i32), s.m.i8(mask), s.m.i32(4));
    let ret = s.op(
        b,
        "rawBufferLoad.f32",
        Attr::ReadOnly,
        s.t.res_ret,
        139,
        &[srv, at, undef, mask, align],
    );
    std::array::from_fn(|i| s.m.extract(b, ret, i as u32))
}

fn copy_vertex(s: &mut Shader, b: usize, srv: V, vertices: V, stride: u32, index: V, out: V) {
    let offset = scaled(s, b, index, stride);
    let vertex = s.m.bin(b, Bin::Add, vertices, offset);
    for id in 0..s.outputs.len() {
        let (comp, col, cols) = {
            let e = &s.outputs[id];
            (e.comp, usize::from(e.col), usize::from(e.cols))
        };
        let at = add(s, b, vertex, 16 * id as u32);
        let values: [V; 4] = raw_load(s, b, srv, at);
        for (c, x) in values[col..col + cols].iter().copied().enumerate() {
            let (name, value) = if comp == 9 {
                ("storeVertexOutput.f32", x)
            } else {
                (
                    "storeVertexOutput.i32",
                    s.m.cast(b, Cast::Bitcast, x, s.t.i32),
                )
            };
            let args = [s.m.i32(id as u32), s.m.i32(0), s.m.i8(c as u8), value, out];
            s.op(b, name, Attr::NoUnwind, s.t.void, 171, &args);
        }
    }
}

fn triangle_indices(s: &mut Shader, b: usize, packed: V, nv: V) -> ([V; 3], V) {
    let word = s.m.cast(b, Cast::Bitcast, packed, s.t.i32);
    let zero = s.m.i32(0);
    let mask = s.m.i32(0x1ff);
    let mut bad = s.m.cmp(b, pred::SLT, word, zero);
    let indices: [V; 3] = std::array::from_fn(|i| {
        let shift = s.m.i32(10 * i as u32);
        let shifted = s.m.bin(b, Bin::LShr, word, shift);
        let idx = s.m.bin(b, Bin::And, shifted, mask);
        let outside = s.m.cmp(b, pred::IUGE, idx, nv);
        bad = s.m.bin(b, Bin::Or, bad, outside);
        idx
    });
    (indices.map(|i| s.m.select(b, bad, zero, i)), bad)
}

/// Lane n owns items n, n + THREADS, and so on.
fn for_thread_items(
    s: &mut Shader,
    from: usize,
    lane: V,
    count: V,
    body: impl FnOnce(&mut Shader, usize, V),
) -> usize {
    let head = s.m.new_block();
    let work = s.m.new_block();
    let tail = s.m.new_block();
    s.m.terminate(from, Term::Br(head));
    let i = s.m.phi(head, s.t.i32);
    let more = s.m.cmp(head, pred::IULT, i, count);
    s.m.terminate(head, Term::CondBr(more, work, tail));
    body(s, work, i);
    let next = add(s, work, i, THREADS);
    s.m.terminate(work, Term::Br(head));
    s.m.set_phi(i, vec![(lane, from), (next, work)]);
    tail
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DxilProgram, ShaderKind, dxbc};

    fn outputs(rows: u32) -> Vec<SigElement> {
        std::iter::once(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        })
        .chain((1..rows).map(|row| SigElement {
            name: "TEXCOORD".into(),
            index: row - 1,
            kind: 0,
            comp: 9,
            interp: 2,
            row: Some(row),
            col: 0,
            cols: 4,
            usage: 15,
            half: false,
        }))
        .collect()
    }

    fn containers(rows: u32, max_vertices: u32, input_primitive: u32) -> (Vec<u8>, Vec<u8>) {
        let es = [0xbe88_0381u32, 0xbe80_2000].map(u32::to_le_bytes);
        let gs = [0xbe89_0308u32, 0xbf81_0000].map(u32::to_le_bytes);
        let vs = crate::native::tests::native_part(&[
            (HwStage::Es, es.as_flattened()),
            (HwStage::Vs, &gs[1]),
        ]);
        let gs = crate::native::tests::native_part(&[(HwStage::Gs, gs.as_flattened())]);
        let signature = super::super::container::signature(&outputs(rows), false);
        let mut psv = vec![0; 40];
        psv[..4].copy_from_slice(&36u32.to_le_bytes());
        psv[4..8].copy_from_slice(&input_primitive.to_le_bytes());
        psv[8..12].copy_from_slice(&5u32.to_le_bytes());
        psv[12..16].copy_from_slice(&1u32.to_le_bytes());
        psv[28] = 2;
        psv[30..32].copy_from_slice(&(max_vertices as u16).to_le_bytes());
        (
            dxbc::build(&[(FourCC::DXIL, &vs)]),
            dxbc::build(&[
                (FourCC::DXIL, &gs),
                (FourCC::PSV0, &psv),
                (FourCC::OSG1, &signature),
            ]),
        )
    }

    #[test]
    fn selects_es_variant_and_sizes_mesh_record() {
        let (vs, gs) = containers(2, 4, 3);
        let program = GeometryProgram::parse(&vs, &gs).unwrap();
        assert_eq!(program.es().stage, HwStage::Es);
        assert_eq!(program.gs().stage, HwStage::Gs);
        assert_eq!(program.gs_start(), 8);
        assert_eq!(program.max_vertex_count(), 4);
        let layout = program.record_layout();
        assert_eq!(layout.vertex_dwords(), 8);
        assert_eq!(layout.max_vertices(), 84);
        assert_eq!(layout.max_primitives(), 42);
        assert_eq!(layout.vertices_offset(), 4);
        assert_eq!(layout.primitives_offset(), 676);
        assert_eq!(layout.record_dwords(), 718);
        assert_eq!(program.mesh_groups_per_record(), 1);
    }

    #[test]
    fn carries_scalar_state_across_the_es_handover() {
        use crate::ir::{Exit, Reg};
        let (vs, gs) = containers(2, 4, 3);
        let program = GeometryProgram::parse(&vs, &gs).unwrap();
        let paired = program.build_ir().unwrap();
        let [es, gs] = paired.blocks.as_slice() else {
            panic!("expected ES and GS blocks");
        };
        assert_eq!(es.exit, Exit::Jump(1));
        assert_eq!(gs.offset, program.gs_start());
        assert_eq!(es.insts.len(), 1);
        let reg = Reg::S(8);
        let written = es.insts[0].write(reg).unwrap();
        assert_eq!(gs.insts[0].read(reg), Some(written));
        assert_eq!(gs.exit, Exit::End);

        let standalone = crate::ir::build(&program.es().code, true, program.es().vgprs).unwrap();
        assert_eq!(standalone.blocks[0].exit, Exit::Indirect);
    }

    #[test]
    fn rejects_other_topology_and_index_overflow() {
        for (limit, input) in [(4, 2), (25, 3)] {
            let (vs, gs) = containers(2, limit, input);
            assert!(matches!(
                GeometryProgram::parse(&vs, &gs),
                Err(ShaderError::Unsupported { .. })
            ));
        }
        let (vs, gs) = containers(2, 0, 3);
        assert!(matches!(
            GeometryProgram::parse(&vs, &gs),
            Err(ShaderError::Malformed(_))
        ));
    }

    #[test]
    fn emits_mesh_reader_with_direct_and_compact_outputs() {
        for (rows, max_vertices, groups, mesh_v, mesh_p) in [
            (2, 4, 1, 84, 42),
            (32, 4, 2, 63, 21),
            (2, 13, 3, 231, 77),
            (1, 1, 1, 21, 1),
        ] {
            let (vs, gs) = containers(rows, max_vertices, 3);
            let program = GeometryProgram::parse(&vs, &gs).unwrap();
            assert_eq!(program.mesh_groups_per_record(), groups);
            let host = program.mesh_passthrough();
            assert_eq!(host.root_srvs, [0]);
            let c = Container::parse(&host.dxil).unwrap();
            let d = DxilProgram::parse(c.part(FourCC::DXIL).unwrap().data).unwrap();
            assert_eq!(d.kind, ShaderKind::Mesh);
            assert_eq!(d.shader_model, (6, 6));
            let psv = c.part(FourCC::PSV0).unwrap().data;
            assert_eq!(u16_at(psv, 16).unwrap(), mesh_v);
            assert_eq!(u16_at(psv, 18).unwrap(), mesh_p);
            #[cfg(windows)]
            {
                use super::super::validator::Validator;
                let path = Validator::default_path();
                if let Ok(mut validator) = Validator::load(path.as_deref()) {
                    validator.validate(&mut host.dxil.clone()).unwrap();
                } else {
                    eprintln!("mesh reader DXIL validation skipped (dxil.dll unavailable)");
                }
            }
        }
    }
}
