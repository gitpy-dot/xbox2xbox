//! SM 6.6 module metadata and PC container assembly.

use super::bitcode::{Attr, Md, Module, Ty, V};
use super::container::{self, Psv, SigElement};
use crate::{ShaderError, ShaderKind};
use std::collections::HashMap;

pub(crate) struct Shader {
    pub m: Module,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub entry: usize,
    pub main: V,
    pub stage: super::EmitStage,
    pub values: HashMap<crate::ir::Value, V>,
    pub value_types: HashMap<crate::ir::Value, Ty>,
    pub blocks: Vec<usize>,
    output: SigElement,
}

impl Shader {
    pub fn new(stage: super::EmitStage) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i32 = m.int(32);
        let f32 = m.float();
        let main_ty = m.func_ty(void, Vec::new());
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Self {
            m,
            i1,
            i32,
            f32,
            entry,
            main,
            stage,
            values: HashMap::new(),
            value_types: HashMap::new(),
            blocks: Vec::new(),
            output: SigElement {
                name: "SV_Target".into(),
                index: 0,
                kind: 16,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 4,
                usage: 0,
            },
        }
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut params = vec![self.i32];
        params.extend(args.iter().map(|&arg| self.m.type_of(arg)));
        let fty = self.m.func_ty(ret, params);
        self.m.ptr(fty);
        let function = self
            .m
            .function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![self.m.i32(opcode)];
        all.extend_from_slice(args);
        self.m.call(block, function, all)
    }

    pub fn define(
        &mut self,
        value: crate::ir::Value,
        ty: Ty,
        lowered: V,
    ) -> Result<(), ShaderError> {
        if self.m.type_of(lowered) != ty {
            return Err(ShaderError::Malformed(
                "lowered SSA value has the wrong LLVM type",
            ));
        }
        if self.values.insert(value, lowered).is_some()
            || self.value_types.insert(value, ty).is_some()
        {
            return Err(ShaderError::Malformed("an SSA value has two definitions"));
        }
        Ok(())
    }

    fn md_i32(&mut self, value: u32) -> Md {
        let value = self.m.i32(value);
        self.m.md_value(value)
    }

    fn md_i8(&mut self, value: u8) -> Md {
        let ty = self.m.int(8);
        let value = self.m.int_const(ty, i64::from(value));
        self.m.md_value(value)
    }

    fn md_string(&mut self, value: &str) -> Md {
        self.m.md_str(value)
    }

    pub fn finish(mut self) -> Result<super::HostShader, ShaderError> {
        let graphics = matches!(self.stage, super::EmitStage::Pixel);
        let sigs = if graphics {
            let outputs = self.signature_md();
            Some(self.m.md_node(vec![None, outputs, None]))
        } else {
            None
        };
        if graphics {
            let array = self.m.array(2, self.i32);
            let values = [self.m.i32(0), self.m.i32(4)];
            let value = self.m.aggregate(array, &values);
            let value = self.m.md_value(value);
            let view = self.m.md_node(vec![Some(value)]);
            self.m.named_md("dx.viewIdState", vec![view]);
        }

        let mut props = Vec::new();
        let threads = match self.stage {
            super::EmitStage::Pixel => [0; 3],
            super::EmitStage::Compute { threads } => {
                let values = threads.map(|n| Some(self.md_i32(n)));
                let group = self.m.md_node(values.to_vec());
                props.push(self.md_i32(4));
                props.push(group);
                threads
            }
        };
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.md_string("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, None, props]);
        let ident = self.md_string("xbox2xbox");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = self.md_i32(1);
        let six = self.md_i32(6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        let (name, kind) = match self.stage {
            super::EmitStage::Pixel => ("ps", 0u32),
            super::EmitStage::Compute { .. } => ("cs", 5u32),
        };
        let name = self.md_string(name);
        let major = self.md_i32(6);
        let minor = self.md_i32(6);
        let shader_model = self.m.md_node(vec![Some(name), Some(major), Some(minor)]);
        self.m.named_md("dx.shaderModel", vec![shader_model]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        let bitcode = self.m.write();
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend_from_slice(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend_from_slice(&bitcode);

        let inputs: Vec<SigElement> = Vec::new();
        let outputs = if graphics {
            vec![self.output.clone()]
        } else {
            Vec::new()
        };
        let isg1 = container::signature(&inputs, true);
        let osg1 = container::signature(&outputs, false);
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            inputs: &inputs,
            outputs: &outputs,
            threads,
        });
        let features = 0u64;
        let hash = [0u8; 20];
        let container = container::build(&[
            (crate::FourCC::SFI0, &features.to_le_bytes()),
            (crate::FourCC::ISG1, &isg1),
            (crate::FourCC::OSG1, &osg1),
            (crate::FourCC::PSV0, &psv0),
            (crate::FourCC::HASH, &hash),
            (crate::FourCC::DXIL, &dxil),
        ]);
        Ok(super::HostShader {
            stage: if graphics {
                ShaderKind::Pixel
            } else {
                ShaderKind::Compute
            },
            dxil,
            bitcode,
            container,
        })
    }

    fn signature_md(&mut self) -> Option<Md> {
        let (name, index, kind, comp, interp, col, cols, row) = (
            self.output.name.clone(),
            self.output.index,
            self.output.kind,
            self.output.comp,
            self.output.interp,
            self.output.col,
            self.output.cols,
            self.output.row.unwrap_or(u32::MAX),
        );
        let index = self.md_i32(index);
        let indices = self.m.md_node(vec![Some(index)]);
        let id = self.md_i32(0);
        let name = self.md_string(&name);
        let comp = self.md_i8(comp);
        let kind = self.md_i8(kind);
        let interp = self.md_i8(interp);
        let start = self.md_i32(1);
        let cols = self.md_i8(cols);
        let row = self.md_i32(row);
        let col = self.md_i8(col);
        let ops = vec![
            Some(id),
            Some(name),
            Some(comp),
            Some(kind),
            Some(indices),
            Some(interp),
            Some(start),
            Some(cols),
            Some(row),
            Some(col),
            None,
        ];
        let element = self.m.md_node(ops);
        Some(self.m.md_node(vec![Some(element)]))
    }
}
