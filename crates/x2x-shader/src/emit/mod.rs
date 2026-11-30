//! Deterministic, deliberately bounded GFX10-to-DXIL emission.
//!
//! This is a real SM 6.6 emitter for wave32 pixel and compute programs with no
//! resource, memory, LDS, barrier, interpolation or wave operations. Scalar and
//! vector register dwords become LLVM scalar values; vector integer operations
//! therefore describe one active lane, not a host-wave SIMD program. Unsupported
//! machine operations fail with [`ShaderError::Unsupported`].
//!
//! Pixel programs may write one complete, uncompressed `exp mrt0`. Compute
//! programs receive local thread IDs in `v0` through `v2`. Other initial scalar
//! and vector registers are zero; `EXEC` must be the untouched full wave mask.
//! Control flow is uniform (`s_branch` and SCC branches), and joins must be SSA
//! phis. No host descriptor/root binding is produced.

mod bitcode;
mod container;
mod shader;

use std::collections::{HashMap, HashSet};

use crate::gfx10::{Fields, Operand};
use crate::ir::{self, Exit, Program, Reg, Value};
use crate::native::{ComputeIo, HwStage, NativeProgram, StageIo};
use crate::{ShaderError, ShaderKind, dxil::DxilProgram};
use bitcode::{Attr, Bin, Cast, Term, pred};

/// The bounded PC stage emitted by this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitStage {
    /// Pixel shader; the only output is `SV_Target0`.
    Pixel,
    /// Compute shader with a nonzero D3D12 thread-group size.
    Compute { threads: [u32; 3] },
}

/// A host shader and the two useful views of its translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: ShaderKind,
    /// Complete DXIL program header followed by LLVM bitcode.
    pub dxil: Vec<u8>,
    /// The LLVM bitcode contained in [`Self::dxil`].
    pub bitcode: Vec<u8>,
    /// Complete PC DXBC container, including signatures and PSV0.
    pub container: Vec<u8>,
}

impl HostShader {
    /// Parses the emitted DXIL program header (not LLVM validation).
    pub fn program(&self) -> Result<DxilProgram<'_>, ShaderError> {
        DxilProgram::parse(&self.dxil)
    }
}

/// Emits an already-built wave32 GFX10 SSA program.
///
/// The caller supplies no implicit resources: all input registers other than
/// `EXEC` (and compute thread IDs) are zero. Every unsupported instruction,
/// modifier, stage feature or malformed IR form is rejected rather than
/// producing approximate bytecode.
pub fn emit(program: &Program, stage: EmitStage) -> Result<HostShader, ShaderError> {
    if program.wave64 {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "wave64 emission",
        });
    }
    if program.vgprs > 256 {
        return Err(ShaderError::Malformed("more than 256 VGPRs"));
    }
    if let EmitStage::Compute { threads } = stage {
        validate_threads(threads)?;
    }
    validate_program(program)?;
    lower(program, stage)
}

/// Emits one native Xbox program, applying its full-format pixel export patch.
///
/// Only resourceless wave32 PS and CS programs are accepted. Pixel inputs,
/// depth/kill control, user SGPRs, compute system SGPRs, scratch and LDS are
/// outside this emitter's contract.
pub fn emit_native(program: &NativeProgram) -> Result<HostShader, ShaderError> {
    if program.wave64 {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "wave64 emission",
        });
    }
    if !program.layout.is_empty() || !program.used.is_empty() {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "root parameters or used resources",
        });
    }
    let stage = match (&program.stage, &program.io) {
        (
            HwStage::Ps,
            StageIo::Ps {
                inputs,
                input_addr,
                db_shader_control,
                patches,
            },
        ) => {
            if !inputs.is_empty() || *input_addr != 0 || *db_shader_control != 0 {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "pixel inputs, depth export or kill",
                });
            }
            for patch in patches {
                let end = (patch.offset as usize)
                    .checked_add(patch.code.len().saturating_mul(4))
                    .ok_or(ShaderError::Malformed("pixel export patch overflow"))?;
                if end > program.code.len() {
                    return Err(ShaderError::Malformed("pixel export patch outside code"));
                }
            }
            EmitStage::Pixel
        }
        (HwStage::Cs, StageIo::Cs(io)) => {
            validate_compute_io(io)?;
            EmitStage::Compute {
                threads: io.threads,
            }
        }
        (HwStage::Ps | HwStage::Cs, _) => {
            return Err(ShaderError::Malformed("stage and stage I/O disagree"));
        }
        (stage, _) => {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: match stage {
                    HwStage::Ls => "local shader emission",
                    HwStage::Hs => "hull shader emission",
                    HwStage::Es => "export shader emission",
                    HwStage::Gs => "geometry shader emission",
                    HwStage::Vs => "vertex shader emission",
                    HwStage::Ms => "mesh shader emission",
                    HwStage::Ps | HwStage::Cs => unreachable!(),
                },
            });
        }
    };
    let ir = ir::build(&program.patched_code(), program.wave64, program.vgprs)?;
    emit(&ir, stage)
}

fn validate_threads(threads: [u32; 3]) -> Result<(), ShaderError> {
    let total = threads.iter().try_fold(1u32, |n, &x| n.checked_mul(x));
    if threads.contains(&0) || total > Some(1024) {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "thread-group dimensions outside D3D12 limits",
        });
    }
    Ok(())
}

fn validate_compute_io(io: &ComputeIo) -> Result<(), ShaderError> {
    validate_threads(io.threads)?;
    let (ids, info) = io.system_sgprs();
    if io.user_sgprs() != 0
        || ids.iter().any(Option::is_some)
        || info.is_some()
        || io.rsrc2 & 1 != 0
        || io.lds_bytes() != 0
    {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "compute user/system SGPRs, scratch or LDS",
        });
    }
    Ok(())
}

fn validate_program(program: &Program) -> Result<(), ShaderError> {
    if program.blocks.is_empty() {
        return Err(ShaderError::Malformed("program has no blocks"));
    }
    let n = program.blocks.len();
    let mut actual_preds = vec![Vec::new(); n];
    let mut ends = 0usize;
    for (b, block) in program.blocks.iter().enumerate() {
        if b > 0 && block.offset <= program.blocks[b - 1].offset {
            return Err(ShaderError::Malformed(
                "block offsets are not strictly increasing",
            ));
        }
        for &target in &block.exit.successors() {
            if target == 0 {
                return Err(ShaderError::Unsupported {
                    offset: block.offset,
                    what: "a branch to the program entry",
                });
            }
            if target >= n {
                return Err(ShaderError::Malformed(
                    "control-flow target outside program",
                ));
            }
            actual_preds[target].push(b);
        }
        if block.exit == Exit::End {
            ends += 1;
        }
    }
    if ends == 0 {
        return Err(ShaderError::Malformed("program has no end block"));
    }
    for (b, block) in program.blocks.iter().enumerate() {
        if block.preds != actual_preds[b] {
            return Err(ShaderError::Malformed(
                "block predecessor list disagrees with exits",
            ));
        }
        if block.exit == Exit::Indirect {
            return Err(ShaderError::Unsupported {
                offset: block.offset,
                what: "indirect control flow",
            });
        }
        if matches!(block.exit, Exit::Branch { .. }) {
            let Some(last) = block.insts.last() else {
                return Err(ShaderError::Malformed(
                    "conditional exit has no branch instruction",
                ));
            };
            if !matches!(last.name(), "s_cbranch_scc0" | "s_cbranch_scc1")
                || !last.writes.is_empty()
            {
                return Err(ShaderError::Unsupported {
                    offset: last.machine.offset,
                    what: last.name(),
                });
            }
            if last.read(Reg::Scc).is_none() {
                return Err(ShaderError::Malformed("SCC branch has no SCC operand"));
            }
        }
    }
    let mut reachable = vec![false; n];
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        if reachable[b] {
            continue;
        }
        reachable[b] = true;
        work.extend(program.blocks[b].exit.successors());
    }
    if reachable.contains(&false) {
        return Err(ShaderError::Malformed("unreachable block"));
    }

    let mut definitions: HashMap<Value, Reg> = HashMap::new();
    for &(reg, value) in &program.inputs {
        validate_reg(program, reg)?;
        if definitions.insert(value, reg).is_some() {
            return Err(ShaderError::Malformed("duplicate input SSA value"));
        }
    }
    let exec = program.inputs.iter().any(|&(r, _)| r == Reg::S(ir::EXEC));
    let mut has_vector = false;
    let mut writes_exec = false;
    for block in &program.blocks {
        for phi in &block.phis {
            validate_reg(program, phi.reg)?;
            if phi.args.len() != block.preds.len() {
                return Err(ShaderError::Malformed("phi predecessor count mismatch"));
            }
            if definitions.insert(phi.value, phi.reg).is_some() {
                return Err(ShaderError::Malformed("duplicate phi SSA value"));
            }
            writes_exec |= is_exec(phi.reg);
        }
        for inst in &block.insts {
            has_vector |= is_vector(inst);
            for &(reg, value) in &inst.writes {
                validate_reg(program, reg)?;
                writes_exec |= is_exec(reg);
                if definitions.insert(value, reg).is_some() {
                    return Err(ShaderError::Malformed("duplicate instruction SSA value"));
                }
            }
        }
    }
    if has_vector && !exec {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "vector code without an EXEC input",
        });
    }
    if writes_exec {
        return Err(ShaderError::Unsupported {
            offset: 0,
            what: "EXEC modification",
        });
    }
    let defined: HashSet<Value> = definitions.keys().copied().collect();
    let check = |value: Value, _offset: usize| {
        if defined.contains(&value) {
            Ok(())
        } else {
            Err(ShaderError::Malformed(
                "read or phi argument has no SSA definition",
            ))
        }
    };
    for block in &program.blocks {
        for phi in &block.phis {
            for &arg in &phi.args {
                check(arg, block.offset)?;
            }
        }
        for inst in &block.insts {
            for &(_, value) in &inst.reads {
                check(value, inst.machine.offset)?;
            }
        }
    }
    Ok(())
}

fn validate_reg(program: &Program, reg: Reg) -> Result<(), ShaderError> {
    match reg {
        Reg::V(reg) if usize::from(reg) < usize::from(program.vgprs) => Ok(()),
        Reg::V(_) => Err(ShaderError::Malformed("VGPR outside program allocation")),
        Reg::S(_) | Reg::Scc => Ok(()),
    }
}

fn is_exec(reg: Reg) -> bool {
    matches!(reg, Reg::S(ir::EXEC))
}

fn is_vector(inst: &ir::Inst) -> bool {
    matches!(inst.fields, Fields::Valu(_) | Fields::Exp { .. })
}

fn lower(program: &Program, stage: EmitStage) -> Result<HostShader, ShaderError> {
    let mut shader = shader::Shader::new(stage);
    shader.blocks.push(shader.entry);
    shader
        .blocks
        .extend((1..program.blocks.len()).map(|_| shader.m.new_block()));

    for &(reg, value) in &program.inputs {
        let (ty, lowered) = match reg {
            Reg::Scc => (shader.i1, shader.m.bool(false)),
            Reg::S(ir::EXEC) => (shader.i32, shader.m.i32(u32::MAX)),
            Reg::S(_) => (shader.i32, shader.m.i32(0)),
            Reg::V(_) => (shader.i32, shader.m.i32(0)),
        };
        shader.define(value, ty, lowered)?;
    }
    if let EmitStage::Compute { .. } = stage {
        for (component, reg) in [0u32, 1, 2].into_iter().zip([0u8, 1, 2]) {
            if let Some(&(_, value)) = program.inputs.iter().find(|&&(r, _)| r == Reg::V(reg)) {
                let component = shader.m.i32(component);
                let tid = shader.op(
                    shader.entry,
                    "threadIdInGroup.i32",
                    Attr::ReadNone,
                    shader.i32,
                    95,
                    &[component],
                );
                shader.values.insert(value, tid);
            }
        }
    }

    // Create all phi placeholders before resolving any incoming edge (loops
    // may refer forward to their own phi).
    for (b, block) in program.blocks.iter().enumerate() {
        for phi in &block.phis {
            let ty = reg_type(&shader, phi.reg);
            let lowered = shader.m.phi(shader.blocks[b], ty);
            shader.define(phi.value, ty, lowered)?;
        }
    }
    for (b, block) in program.blocks.iter().enumerate() {
        for inst in &block.insts {
            let host = shader.blocks[b];
            lower_inst(&mut shader, program, host, inst)?;
        }
        lower_exit(&mut shader, program, b)?;
    }
    // Incoming values may be defined by predecessor instructions, including a
    // loop's back edge. Resolve phis only after every SSA definition is lowered.
    for block in &program.blocks {
        for phi in &block.phis {
            let lowered = shader.values[&phi.value];
            let mut incoming = Vec::with_capacity(phi.args.len());
            for (&pred, &arg) in block.preds.iter().zip(&phi.args) {
                incoming.push((value(&shader, arg, block.offset)?, shader.blocks[pred]));
            }
            shader.m.set_phi(lowered, incoming);
        }
    }
    shader.finish()
}

fn reg_type(shader: &shader::Shader, reg: Reg) -> bitcode::Ty {
    match reg {
        Reg::Scc => shader.i1,
        Reg::S(_) | Reg::V(_) => shader.i32,
    }
}

fn value(shader: &shader::Shader, value: Value, _offset: usize) -> Result<bitcode::V, ShaderError> {
    shader
        .values
        .get(&value)
        .copied()
        .ok_or(ShaderError::Malformed(
            "SSA value used before it was lowered",
        ))
}

fn reg_value(
    shader: &shader::Shader,
    inst: &ir::Inst,
    reg: Reg,
) -> Result<bitcode::V, ShaderError> {
    let ssa = inst.read(reg).ok_or(ShaderError::Malformed(
        "instruction operand has no register read",
    ))?;
    value(shader, ssa, inst.machine.offset)
}

fn operand(
    shader: &mut shader::Shader,
    inst: &ir::Inst,
    block: usize,
    op: &Operand,
) -> Result<bitcode::V, ShaderError> {
    let unsupported = || ShaderError::Unsupported {
        offset: inst.machine.offset,
        what: inst.name(),
    };
    match *op {
        Operand::Scalar {
            code: crate::gfx10::NULL,
            ..
        } => Ok(shader.m.i32(0)),
        Operand::Scalar { code, dwords: 1 } => Ok(reg_value(shader, inst, Reg::S(code))?),
        Operand::Vector { reg, dwords: 1 } => Ok(reg_value(shader, inst, Reg::V(reg))?),
        Operand::Const(code @ 128..=192) => Ok(shader.m.i32(u32::from(code - 128))),
        Operand::Const(code @ 193..=208) => Ok(shader.m.i32((code - 208) as u32)),
        Operand::Const(code @ 240..=248) => {
            let bits = match code {
                240 => 0x3f00_0000,
                241 => 0xbf00_0000,
                242 => 0x3f80_0000,
                243 => 0xbf80_0000,
                244 => 0x4000_0000,
                245 => 0xc000_0000,
                246 => 0x4080_0000,
                247 => 0xc080_0000,
                248 => 0x3e22_f983,
                _ => unreachable!(),
            };
            Ok(shader.m.i32(bits))
        }
        Operand::Const(251) => Ok(reg_value(shader, inst, Reg::S(ir::VCC))?),
        Operand::Const(252) => Ok(reg_value(shader, inst, Reg::S(ir::EXEC))?),
        Operand::Const(253) => {
            let condition = reg_value(shader, inst, Reg::Scc)?;
            Ok(shader.m.cast(block, Cast::ZExt, condition, shader.i32))
        }
        Operand::Literal(bits) => Ok(shader.m.i32(bits)),
        _ => Err(unsupported()),
    }
}

fn scalar_dst(inst: &ir::Inst, dst: Option<Operand>) -> Result<Reg, ShaderError> {
    match dst {
        Some(Operand::Scalar { code, dwords: 1 }) if code < crate::ir::VCC => Ok(Reg::S(code)),
        _ => Err(ShaderError::Unsupported {
            offset: inst.machine.offset,
            what: inst.name(),
        }),
    }
}

fn plain_vector(v: &crate::gfx10::Valu) -> bool {
    v.neg == 0
        && v.abs == 0
        && v.neg_hi == 0
        && v.opsel == 0
        && v.opsel_hi == 0
        && !v.clamp
        && v.omod == 0
        && v.sdwa.is_none()
        && v.dpp.is_none()
        && v.carry.is_none()
}

fn lower_inst(
    shader: &mut shader::Shader,
    _program: &Program,
    block: usize,
    inst: &ir::Inst,
) -> Result<(), ShaderError> {
    let unsupported = || ShaderError::Unsupported {
        offset: inst.machine.offset,
        what: inst.name(),
    };
    match &inst.fields {
        Fields::Sop {
            dst,
            src,
            imm: None,
            ..
        } => {
            let result = match inst.name() {
                "s_mov_b32" => {
                    expect_sources(inst, src, 1)?;
                    operand(shader, inst, block, &src[0])?
                }
                "s_not_b32" => {
                    expect_sources(inst, src, 1)?;
                    let source = operand(shader, inst, block, &src[0])?;
                    let all_ones = shader.m.i32(u32::MAX);
                    shader.m.bin(block, Bin::Xor, source, all_ones)
                }
                "s_add_u32" | "s_sub_u32" | "s_add_i32" | "s_sub_i32" | "s_and_b32"
                | "s_or_b32" | "s_xor_b32" => {
                    expect_sources(inst, src, 2)?;
                    let a = operand(shader, inst, block, &src[0])?;
                    let b = operand(shader, inst, block, &src[1])?;
                    let (op, carry_op) = match inst.name() {
                        "s_add_u32" | "s_add_i32" => (Bin::Add, pred::IULT),
                        "s_sub_u32" | "s_sub_i32" => (Bin::Sub, pred::IULT),
                        "s_and_b32" => (Bin::And, pred::NE),
                        "s_or_b32" => (Bin::Or, pred::NE),
                        "s_xor_b32" => (Bin::Xor, pred::NE),
                        _ => unreachable!(),
                    };
                    let r = shader.m.bin(block, op, a, b);
                    let zero = shader.m.i32(0);
                    let carry = match inst.name() {
                        "s_add_u32" => shader.m.cmp(block, pred::IULT, r, a),
                        "s_sub_u32" => shader.m.cmp(block, pred::IULT, a, b),
                        "s_add_i32" | "s_sub_i32" => {
                            let sign = shader.m.i32(0x8000_0000);
                            let xa = shader.m.bin(block, Bin::Xor, a, r);
                            let xb = if inst.name() == "s_add_i32" {
                                shader.m.bin(block, Bin::Xor, b, r)
                            } else {
                                shader.m.bin(block, Bin::Xor, a, b)
                            };
                            let overflow = shader.m.bin(block, Bin::And, xa, xb);
                            let overflow = shader.m.bin(block, Bin::And, overflow, sign);
                            shader.m.cmp(block, pred::NE, overflow, zero)
                        }
                        _ => shader.m.cmp(block, carry_op, r, zero),
                    };
                    let reg = scalar_dst(inst, *dst)?;
                    let ty = reg_type(shader, reg);
                    shader.define(
                        inst.write(reg)
                            .ok_or(ShaderError::Malformed("missing scalar destination"))?,
                        ty,
                        r,
                    )?;
                    shader.define_scc(inst, carry)?;
                    ensure_writes_defined(shader, inst)?;
                    return Ok(());
                }
                "s_cselect_b32" => {
                    expect_sources(inst, src, 2)?;
                    let a = operand(shader, inst, block, &src[0])?;
                    let b = operand(shader, inst, block, &src[1])?;
                    let condition = reg_value(shader, inst, Reg::Scc)?;
                    shader.m.select(block, condition, a, b)
                }
                name if name.starts_with("s_cmp_") => {
                    expect_sources(inst, src, 2)?;
                    let a = operand(shader, inst, block, &src[0])?;
                    let b = operand(shader, inst, block, &src[1])?;
                    let predicate = match name {
                        "s_cmp_eq_i32" => pred::EQ,
                        "s_cmp_lg_i32" => pred::NE,
                        "s_cmp_gt_i32" => pred::SGT,
                        "s_cmp_ge_i32" => pred::SGE,
                        "s_cmp_lt_i32" => pred::SLT,
                        "s_cmp_le_i32" => pred::SLE,
                        "s_cmp_eq_u32" => pred::EQ,
                        "s_cmp_lg_u32" => pred::NE,
                        "s_cmp_gt_u32" => pred::IUGT,
                        "s_cmp_ge_u32" => pred::IUGE,
                        "s_cmp_lt_u32" => pred::IULT,
                        "s_cmp_le_u32" => pred::IULE,
                        _ => return Err(unsupported()),
                    };
                    shader.m.cmp(block, predicate, a, b)
                }
                _ => return Err(unsupported()),
            };
            if matches!(inst.name(), name if name.starts_with("s_cmp_")) {
                shader.define_scc(inst, result)?;
            } else {
                let reg = scalar_dst(inst, *dst)?;
                let ty = reg_type(shader, reg);
                shader.define(
                    inst.write(reg)
                        .ok_or(ShaderError::Malformed("missing scalar destination"))?,
                    ty,
                    result,
                )?;
            }
        }
        Fields::Valu(v) => {
            if !plain_vector(v) {
                return Err(unsupported());
            }
            if let Some(rest) = inst.name().strip_prefix("v_cmp_") {
                return lower_vector_compare(shader, inst, block, v, rest);
            }
            let result = match inst.name() {
                "v_mov_b32" => {
                    expect_sources(inst, &v.src, 1)?;
                    operand(shader, inst, block, &v.src[0])?
                }
                "v_not_b32" => {
                    expect_sources(inst, &v.src, 1)?;
                    let a = operand(shader, inst, block, &v.src[0])?;
                    let all_ones = shader.m.i32(u32::MAX);
                    shader.m.bin(block, Bin::Xor, a, all_ones)
                }
                "v_add_nc_u32" | "v_sub_nc_u32" | "v_subrev_nc_u32" | "v_mul_lo_u32"
                | "v_and_b32" | "v_or_b32" | "v_xor_b32" => {
                    expect_sources(inst, &v.src, 2)?;
                    let a = operand(shader, inst, block, &v.src[0])?;
                    let b = operand(shader, inst, block, &v.src[1])?;
                    let op = match inst.name() {
                        "v_add_nc_u32" => Bin::Add,
                        "v_sub_nc_u32" => Bin::Sub,
                        "v_subrev_nc_u32" => Bin::Sub,
                        "v_mul_lo_u32" => Bin::Mul,
                        "v_and_b32" => Bin::And,
                        "v_or_b32" => Bin::Or,
                        "v_xor_b32" => Bin::Xor,
                        _ => unreachable!(),
                    };
                    shader.m.bin(
                        block,
                        op,
                        if inst.name() == "v_subrev_nc_u32" {
                            b
                        } else {
                            a
                        },
                        if inst.name() == "v_subrev_nc_u32" {
                            a
                        } else {
                            b
                        },
                    )
                }
                "v_lshlrev_b32" | "v_lshrrev_b32" | "v_ashrrev_i32" => {
                    expect_sources(inst, &v.src, 2)?;
                    let count = operand(shader, inst, block, &v.src[0])?;
                    let value = operand(shader, inst, block, &v.src[1])?;
                    let five = shader.m.i32(31);
                    let count = shader.m.bin(block, Bin::And, count, five);
                    let op = match inst.name() {
                        "v_lshlrev_b32" => Bin::Shl,
                        "v_lshrrev_b32" => Bin::LShr,
                        "v_ashrrev_i32" => Bin::AShr,
                        _ => unreachable!(),
                    };
                    shader.m.bin(block, op, value, count)
                }
                "v_min_i32" | "v_max_i32" | "v_min_u32" | "v_max_u32" => {
                    expect_sources(inst, &v.src, 2)?;
                    let a = operand(shader, inst, block, &v.src[0])?;
                    let b = operand(shader, inst, block, &v.src[1])?;
                    let predicate = match inst.name() {
                        "v_min_i32" => pred::SLT,
                        "v_max_i32" => pred::SGT,
                        "v_min_u32" => pred::IULT,
                        "v_max_u32" => pred::IUGT,
                        _ => unreachable!(),
                    };
                    let condition = shader.m.cmp(block, predicate, a, b);
                    shader.m.select(block, condition, a, b)
                }
                "v_cndmask_b32" => {
                    expect_sources(inst, &v.src, 3)?;
                    let a = operand(shader, inst, block, &v.src[0])?;
                    let b = operand(shader, inst, block, &v.src[1])?;
                    let condition = operand(shader, inst, block, &v.src[2])?;
                    let zero = shader.m.i32(0);
                    let condition = shader.m.cmp(block, pred::NE, condition, zero);
                    shader.m.select(block, condition, a, b)
                }
                _ => return Err(unsupported()),
            };
            let dst = match v.dst {
                Some(Operand::Vector { reg, dwords: 1 }) => Reg::V(reg),
                _ => return Err(unsupported()),
            };
            shader.define(
                inst.write(dst)
                    .ok_or(ShaderError::Malformed("missing vector destination"))?,
                shader.i32,
                result,
            )?;
        }
        Fields::Sopp { .. } => match inst.name() {
            "s_branch" | "s_endpgm" | "s_cbranch_scc0" | "s_cbranch_scc1" => {}
            _ => return Err(unsupported()),
        },
        Fields::Exp {
            target,
            src,
            compr,
            done: _,
            vm,
        } if shader.stage == EmitStage::Pixel => {
            if *target != 0 || *compr || *vm || src.iter().any(Option::is_none) {
                return Err(unsupported());
            }
            for (channel, source) in src.iter().enumerate() {
                let source = source.ok_or(unsupported())?;
                let value = operand(shader, inst, block, &source)?;
                let value = shader.m.cast(block, Cast::Bitcast, value, shader.f32);
                let row = shader.m.i32(0);
                let column = shader.m.i32(channel as u32);
                let void = shader.m.void();
                shader.op(
                    block,
                    "storeOutput.f32",
                    Attr::NoUnwind,
                    void,
                    5,
                    &[row, column, value],
                );
            }
        }
        _ => return Err(unsupported()),
    }
    ensure_writes_defined(shader, inst)
}

fn lower_vector_compare(
    shader: &mut shader::Shader,
    inst: &ir::Inst,
    block: usize,
    v: &crate::gfx10::Valu,
    rest: &str,
) -> Result<(), ShaderError> {
    let unsupported = || ShaderError::Unsupported {
        offset: inst.machine.offset,
        what: inst.name(),
    };
    if !matches!(
        v.dst,
        Some(Operand::Scalar {
            code: ir::VCC,
            dwords: 1
        })
    ) {
        return Err(unsupported());
    }
    expect_sources(inst, &v.src, 2)?;
    let a = operand(shader, inst, block, &v.src[0])?;
    let b = operand(shader, inst, block, &v.src[1])?;
    let (operation, kind) = rest
        .rsplit_once('_')
        .ok_or(ShaderError::Malformed("vector compare has no operand type"))?;
    let signed = match kind {
        "i32" => true,
        "u32" => false,
        _ => return Err(unsupported()),
    };
    let predicate = match operation {
        "eq" => pred::EQ,
        "ne" | "lg" => pred::NE,
        "lt" if signed => pred::SLT,
        "le" if signed => pred::SLE,
        "gt" if signed => pred::SGT,
        "ge" if signed => pred::SGE,
        "lt" => pred::IULT,
        "le" => pred::IULE,
        "gt" => pred::IUGT,
        "ge" => pred::IUGE,
        _ => return Err(unsupported()),
    };
    let condition = shader.m.cmp(block, predicate, a, b);
    let bits = shader.m.cast(block, Cast::ZExt, condition, shader.i32);
    let value = inst
        .write(Reg::S(ir::VCC))
        .ok_or(ShaderError::Malformed("vector compare does not define VCC"))?;
    shader.define(value, shader.i32, bits)?;
    ensure_writes_defined(shader, inst)
}

impl shader::Shader {
    fn define_scc(&mut self, inst: &ir::Inst, value: bitcode::V) -> Result<(), ShaderError> {
        self.define(
            inst.write(Reg::Scc)
                .ok_or(ShaderError::Malformed("instruction does not define SCC"))?,
            self.i1,
            value,
        )
    }
}

fn ensure_writes_defined(shader: &shader::Shader, inst: &ir::Inst) -> Result<(), ShaderError> {
    for &(_, value) in &inst.writes {
        if !shader.values.contains_key(&value) {
            return Err(ShaderError::Malformed("instruction result was not lowered"));
        }
    }
    Ok(())
}

fn expect_sources(_inst: &ir::Inst, src: &[Operand], count: usize) -> Result<(), ShaderError> {
    if src.len() == count {
        Ok(())
    } else {
        Err(ShaderError::Malformed("instruction operand count mismatch"))
    }
}
fn lower_exit(shader: &mut shader::Shader, program: &Program, b: usize) -> Result<(), ShaderError> {
    let block = &program.blocks[b];
    let host = shader.blocks[b];
    match block.exit {
        Exit::Jump(target) => shader.m.terminate(host, Term::Br(shader.blocks[target])),
        Exit::Branch { taken, not_taken } => {
            let inst = block
                .insts
                .last()
                .ok_or(ShaderError::Malformed("missing branch"))?;
            let mut condition = reg_value(shader, inst, Reg::Scc)?;
            if inst.name() == "s_cbranch_scc0" {
                let zero = shader.m.bool(false);
                condition = shader.m.cmp(host, pred::EQ, condition, zero);
            }
            shader.m.terminate(
                host,
                Term::CondBr(condition, shader.blocks[taken], shader.blocks[not_taken]),
            );
        }
        Exit::End => shader.m.terminate(host, Term::Ret),
        Exit::Indirect => unreachable!("validated"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::dxbc::{Container, FourCC};

    use bitcode::inspect::{Module as LlvmModule, Op};
    use bitcode::{Cast, TypeDef};

    use super::*;

    const END_PROGRAM: [u8; 4] = 0xbf81_0000u32.to_le_bytes();

    fn words(code: &[u32]) -> Vec<u8> {
        code.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn vop2(opcode: u32, dst: u32, src0: u32, src1: u32) -> u32 {
        (opcode << 25) | (dst << 17) | (src1 << 9) | src0
    }

    fn vopc(opcode: u32, src0: u32, src1: u32) -> u32 {
        0x7c00_0000 | (opcode << 17) | (src1 << 9) | src0
    }

    fn emitted_module(shader: &HostShader) -> LlvmModule {
        let container = Container::parse(&shader.container).unwrap();
        let dxil = container
            .parts
            .iter()
            .find(|part| part.fourcc == FourCC::DXIL)
            .unwrap();
        assert_eq!(dxil.data, shader.dxil);
        let program = DxilProgram::parse(dxil.data).unwrap();
        assert_eq!(program.bitcode, shader.bitcode);
        LlvmModule::parse(program.bitcode).unwrap()
    }

    #[test]
    fn vector_integer_semantics_emit_typed_and_terminated_dxil() {
        let code = words(&[
            vopc(0x081, 0, 1),     // v_cmp_lt_i32 vcc, v0, v1
            vop2(0x001, 2, 3, 4),  // v_cndmask_b32 v2, v3, v4, vcc
            vopc(0x0c4, 0, 1),     // v_cmp_gt_u32 vcc, v0, v1
            vop2(0x001, 3, 5, 6),  // v_cndmask_b32 v3, v5, v6, vcc
            vop2(0x01a, 7, 1, 0),  // v_lshlrev_b32 v7, v1, v0
            vop2(0x016, 8, 1, 0),  // v_lshrrev_b32 v8, v1, v0
            vop2(0x018, 9, 1, 0),  // v_ashrrev_i32 v9, v1, v0
            vop2(0x011, 10, 0, 1), // v_min_i32 v10, v0, v1
            vop2(0x012, 11, 0, 1), // v_max_i32 v11, v0, v1
            vop2(0x013, 12, 0, 1), // v_min_u32 v12, v0, v1
            vop2(0x014, 13, 0, 1), // v_max_u32 v13, v0, v1
            0xbf81_0000,           // s_endpgm
        ]);
        let program = ir::build(&code, false, 14).unwrap();
        let shader = emit(&program, EmitStage::Pixel).unwrap();
        assert_eq!(shader, emit(&program, EmitStage::Pixel).unwrap());
        let module = emitted_module(&shader);
        assert_eq!(module.terminated_blocks, module.blocks);

        let mut predicates = Vec::new();
        let mut selects = 0;
        let mut extensions = 0;
        for instruction in &module.instructions {
            match &instruction.op {
                Op::Bin { lhs, rhs, .. } => {
                    assert_eq!(module.value_ty(*lhs).unwrap(), TypeDef::Int(32));
                    assert_eq!(module.value_ty(*rhs).unwrap(), TypeDef::Int(32));
                }
                Op::Cmp {
                    lhs,
                    rhs,
                    predicate,
                } => {
                    assert_eq!(module.value_ty(*lhs).unwrap(), TypeDef::Int(32));
                    assert_eq!(module.value_ty(*rhs).unwrap(), TypeDef::Int(32));
                    predicates.push(*predicate);
                }
                Op::Select { condition, yes, no } => {
                    selects += 1;
                    assert_eq!(module.value_ty(*condition).unwrap(), TypeDef::Int(1));
                    assert_eq!(module.value_ty(*yes).unwrap(), TypeDef::Int(32));
                    assert_eq!(module.value_ty(*no).unwrap(), TypeDef::Int(32));
                    assert_eq!(instruction.ty, TypeDef::Int(32));
                }
                Op::Cast { code, source } if *code == Cast::ZExt as u64 => {
                    extensions += 1;
                    assert_eq!(module.value_ty(*source).unwrap(), TypeDef::Int(1));
                    assert_eq!(instruction.ty, TypeDef::Int(32));
                }
                _ => {}
            }
        }
        predicates.sort_unstable();
        assert_eq!(predicates, [33, 33, 34, 34, 36, 38, 40, 40]);
        assert_eq!(selects, 6);
        assert_eq!(extensions, 2);

        for shift in [Bin::Shl as u64, Bin::LShr as u64, Bin::AShr as u64] {
            let instruction = module
                .instructions
                .iter()
                .find(
                    |instruction| matches!(&instruction.op, Op::Bin { code, .. } if *code == shift),
                )
                .unwrap();
            let Op::Bin { rhs, .. } = &instruction.op else {
                unreachable!()
            };
            let mask = module
                .instructions
                .iter()
                .find(|instruction| {
                    instruction.result == Some(*rhs)
                        && matches!(&instruction.op, Op::Bin { code: 10, .. })
                })
                .unwrap();
            let Op::Bin { rhs: count, .. } = &mask.op else {
                unreachable!()
            };
            assert_eq!(module.constant_int(*count), Some(31));
        }
    }

    #[test]
    fn uniform_phi_joins_and_loops_emit_only_terminated_typed_blocks() {
        let diamond = words(&[
            0xbf06_0100, // s_cmp_eq_u32 s0, s1
            0xbf85_0002, // s_cbranch_scc1 join
            0x8002_8100, // s_add_u32 s2, s0, 1
            0x7e00_0202, // join: v_mov_b32 v0, s2
            0x7e02_0200, // v_mov_b32 v1, s0
            0xf800_080f, // exp mrt0, v0, v0, v1, v1 done
            0x0101_0000,
            0xbf81_0000,
        ]);
        let program = ir::build(&diamond, false, 2).unwrap();
        let shader = emit(&program, EmitStage::Pixel).unwrap();
        let module = emitted_module(&shader);
        assert_eq!(module.blocks, 3);
        assert_eq!(module.terminated_blocks, 3);
        let phis: Vec<_> = module
            .instructions
            .iter()
            .filter(|instruction| matches!(&instruction.op, Op::Phi { .. }))
            .collect();
        assert_eq!(phis.len(), 1);
        assert_eq!(phis[0].ty, TypeDef::Int(32));
        let Op::Phi { incoming } = &phis[0].op else {
            unreachable!()
        };
        assert_eq!(incoming.len(), 2);

        let code = words(&[
            0xbe80_0380, // s_mov_b32 s0, 0
            0x8000_8100, // loop: s_add_u32 s0, s0, 1
            0xbf07_8400, // s_cmp_lg_u32 s0, 4
            0xbf85_fffd, // s_cbranch_scc1 loop
            0x7e00_0200, // v_mov_b32 v0, s0
            0xf800_080f, // exp mrt0, v0, v0, v0, v0 done
            0x0000_0000,
            0xbf81_0000,
        ]);
        let program = ir::build(&code, false, 1).unwrap();
        let shader = emit(&program, EmitStage::Pixel).unwrap();
        assert_eq!(shader, emit(&program, EmitStage::Pixel).unwrap());
        let module = emitted_module(&shader);
        assert_eq!(module.blocks, 3);
        assert_eq!(module.terminated_blocks, 3);
        let phi = module
            .instructions
            .iter()
            .find(|instruction| matches!(&instruction.op, Op::Phi { .. }))
            .unwrap_or_else(|| {
                panic!(
                    "no phi in blocks {:?}, instructions {:?}; IR {:?}",
                    module.blocks, module.instructions, program.blocks
                )
            });
        assert_eq!(phi.ty, TypeDef::Int(32));
        let Op::Phi { incoming } = &phi.op else {
            unreachable!()
        };
        assert_eq!(incoming.len(), 2);
        assert!(module.instructions.iter().any(|instruction| {
            matches!(&instruction.op, Op::Branch { targets, condition: Some(_) }
                if targets[0] == instruction.block)
        }));
    }

    #[test]
    fn unsupported_vector_forms_remain_typed_errors() {
        let float_compare = words(&[vopc(0x001, 0, 1), 0xbf81_0000]);
        let program = ir::build(&float_compare, false, 2).unwrap();
        assert!(matches!(
            emit(&program, EmitStage::Pixel),
            Err(ShaderError::Unsupported { .. })
        ));

        let execute_compare = words(&[vopc(0x091, 0, 1), 0xbf81_0000]);
        let program = ir::build(&execute_compare, false, 2).unwrap();
        assert!(matches!(
            emit(&program, EmitStage::Pixel),
            Err(ShaderError::Unsupported {
                what: "EXEC modification",
                ..
            })
        ));
    }

    #[test]
    fn pixel_emission_produces_a_complete_sm66_dxbc_container() {
        let program = ir::build(&END_PROGRAM, false, 1).unwrap();
        let shader = emit(&program, EmitStage::Pixel).unwrap();
        assert_eq!(shader.stage, ShaderKind::Pixel);
        assert_eq!(shader, emit(&program, EmitStage::Pixel).unwrap());

        let parsed = shader.program().unwrap();
        assert_eq!(parsed.kind, ShaderKind::Pixel);
        assert_eq!(parsed.shader_model, (6, 6));
        assert_eq!(parsed.dxil_version, 0x106);
        assert_eq!(parsed.bitcode, shader.bitcode);

        let container = Container::parse(&shader.container).unwrap();
        let dxil = container
            .parts
            .iter()
            .find(|part| part.fourcc == FourCC::DXIL)
            .unwrap();
        assert_eq!(dxil.data, shader.dxil);
        for fourcc in [FourCC::PSV0, FourCC::SFI0, FourCC::HASH] {
            assert!(container.parts.iter().any(|part| part.fourcc == fourcc));
        }
    }

    #[test]
    fn compute_emission_preserves_the_thread_group_and_is_deterministic() {
        let program = ir::build(&END_PROGRAM, false, 4).unwrap();
        let stage = EmitStage::Compute { threads: [8, 4, 2] };
        let shader = emit(&program, stage).unwrap();
        assert_eq!(shader.stage, ShaderKind::Compute);
        assert_eq!(shader.program().unwrap().shader_model, (6, 6));
        assert_eq!(shader, emit(&program, stage).unwrap());
        assert!(shader.container.len() > shader.dxil.len());
    }

    #[test]
    fn unsupported_wave64_programs_fail_instead_of_emitting_wrong_dxil() {
        let program = ir::build(&END_PROGRAM, true, 1).unwrap();
        assert!(matches!(
            emit(&program, EmitStage::Pixel),
            Err(ShaderError::Unsupported {
                what: "wave64 emission",
                ..
            })
        ));
    }
}
