//! A DXIL module and its LLVM 3.7 bitcode, written with unabbreviated
//! records only (the format DXIL fixes; codes from LLVM's `LLVMBitCodes.h`).
//!
//! Ported from VIctory-7900XTX's `victory-shader::emit::bitcode` under
//! GPL-3.0-or-later. The optimizer and diagnostics census are not included.
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum TypeDef {
    Void,
    Int(u32),
    Float,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Array(u32, Ty),
    Func(Ty, Vec<Ty>),
}

/// A value: a function, a module constant, or an instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Func(u32),
    Const(u32),
    Inst(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// LLVM cast opcodes used by the bounded emitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    ZExt = 1,
    Bitcast = 11,
}

/// Integer compare predicates used by the bounded emitter.
pub(crate) mod pred {
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
    pub const EQ: u8 = 32;
}

#[derive(Debug, Clone)]
enum Op {
    Bin(Bin, V, V),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: HashMap<TypeDef, u32>,
    consts: Vec<(Ty, Const)>,
    const_ids: HashMap<(Ty, Const), u32>,
    funcs: Vec<Func>,
    func_ids: HashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
}

impl Module {
    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = self.types.len() as u32;
        self.types.push(def.clone());
        self.type_ids.insert(def, t);
        Ty(t)
    }

    pub fn void(&mut self) -> Ty {
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        self.ty(TypeDef::Int(bits))
    }
    pub fn float(&mut self) -> Ty {
        self.ty(TypeDef::Float)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        if let Some(&i) = self.const_ids.get(&(ty, c.clone())) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push((ty, c.clone()));
        self.const_ids.insert((ty, c), i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let t = self.int(32);
        self.int_const(t, i64::from(v as i32))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    /// A constant array of constants.
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b))
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// The module as bitcode.
    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self) -> Vec<bool> {
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for b in &self.blocks {
            for &i in &b.body {
                mark(&mut live, &mut work, V::Inst(i));
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    pub fn write(&self) -> Vec<u8> {
        let mut w = Writer::default();
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        w.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group.
        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            let mut r = vec![id, 0xFFFF_FFFF];
            for &k in kinds {
                r.extend([0, k]);
            }
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=4 {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => w.record(8, &[u64::from(p.0), u64::from(*space)]),
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Func(ret, params) => {
                    let mut r = vec![0, u64::from(ret.0)];
                    r.extend(params.iter().map(|p| u64::from(p.0)));
                    w.record(21, &r);
                }
            }
        }
        w.exit();

        w.record(2, &chars("dxil-ms-dx"));
        w.record(
            3,
            &chars(
                "e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        );
        for f in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = f.attr.map_or(0, |a| a as u64);
            w.record(
                8,
                &[
                    u64::from(f.ty.0),
                    0,
                    u64::from(!f.body),
                    0,
                    attr,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            );
        }

        // Value ids: functions, constants, instructions.
        let funcs = self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, 4);
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                w.record(1, &[u64::from(ty.0)]);
                current = Some(*ty);
            }
            match c {
                Const::Int(v) => w.record(4, &[signed(*v)]),
                Const::Aggregate(ids) => {
                    let r: Vec<u64> = ids.iter().map(|&i| const_id(i)).collect();
                    w.record(7, &r);
                }
            }
        }
        w.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let live = self.live();

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &b in &post {
            let blk = &self.blocks[b];
            if let (Some(Term::Br(h)), true, [p]) = (
                blk.term,
                blk.phis.iter().all(|&i| !live[i as usize]) && blk.body.is_empty(),
                &preds[b][..],
            ) && pos[h] < pos[b]
                && !succs(*p).contains(&h)
            {
                fold[b] = Some((*p, h));
            }
        }
        let layout: Vec<usize> = post.into_iter().filter(|&b| fold[b].is_none()).collect();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Func(i) => i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        for m in &self.mds {
            match m {
                MdDef::Str(s) => w.record(1, &chars(s)),
                MdDef::Value(ty, v) => w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]),
                MdDef::Node(ops) => {
                    let r: Vec<u64> = ops
                        .iter()
                        .map(|o| o.map_or(0, |m| u64::from(m.0) + 1))
                        .collect();
                    w.record(3, &r);
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record(4, &chars(name));
            let r: Vec<u64> = nodes.iter().map(|m| u64::from(m.0)).collect();
            w.record(10, &r);
        }
        w.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        w.enter(METADATA_BLOCK, 3);
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = vec![id as u64];
            r.extend(chars(kind));
            w.record(6, &r);
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, 4);
        for (i, name) in self.funcs.iter().map(|f| &f.name).enumerate() {
            let mut r = vec![i as u64];
            r.extend(chars(name));
            w.record(1, &r);
        }
        w.exit();

        w.enter(FUNCTION_BLOCK, 4);
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        // The operands of variable-length records, reused across them.
        let mut r: Vec<u64> = Vec::new();
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => w.record(2, &[rel(*a), rel(*b), *op as u64]),
                    Op::Cast(op, v) => w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]),
                    Op::Cmp(p, a, b) => w.record(28, &[rel(*a), rel(*b), u64::from(*p)]),
                    Op::Select(c, t, f) => w.record(29, &[rel(*t), rel(*f), rel(*c)]),
                    Op::Call(f, args) => {
                        r.clear();
                        r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                        r.push(rel(V::Func(*f)));
                        r.extend(args.iter().map(|&a| rel(a)));
                        w.record(34, &r);
                    }
                    Op::Phi(incoming) => {
                        r.clear();
                        r.push(u64::from(inst.ty.0));
                        for &(v, b) in incoming {
                            r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                            r.push(from(b));
                        }
                        w.record(16, &r);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => w.record(11, &[target(t)]),
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) => f(*v),
        Op::Select(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

fn chars(s: &str) -> Vec<u64> {
    s.bytes().map(u64::from).collect()
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word.
    stack: Vec<(u32, usize)>,
}

impl Writer {
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width == 64 || v >> width == 0);
        self.cur |= v << self.bits;
        self.bits += width;
        while self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        while v >= hi {
            self.emit(v & (hi - 1) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len()));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, start) = self.stack.pop().expect("open block");
        self.words[start - 1] = (self.words.len() - start) as u32;
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

/// A test-only reader for the unabbreviated LLVM records this writer emits.
/// It follows value ids through the bytes, checks operand/result types, and
/// rejects a function whose declared blocks do not each end in a terminator.
#[cfg(test)]
pub(crate) mod inspect {
    use super::{CONSTANTS_BLOCK, FUNCTION_BLOCK, MODULE_BLOCK, TYPE_BLOCK, Ty, TypeDef};

    #[derive(Debug, Clone)]
    pub(crate) enum Op {
        Bin {
            code: u64,
            lhs: u32,
            rhs: u32,
        },
        Cast {
            code: u64,
            source: u32,
        },
        Cmp {
            predicate: u64,
            lhs: u32,
            rhs: u32,
        },
        Select {
            condition: u32,
            yes: u32,
            no: u32,
        },
        Phi {
            incoming: Vec<(u32, usize)>,
        },
        Call,
        Branch {
            targets: Vec<usize>,
            condition: Option<u32>,
        },
        Return,
    }

    #[derive(Debug, Clone)]
    pub(crate) struct Instruction {
        pub result: Option<u32>,
        pub ty: TypeDef,
        pub op: Op,
        pub block: usize,
    }

    #[derive(Debug, Default)]
    pub(crate) struct Module {
        pub types: Vec<TypeDef>,
        pub constants: Vec<TypeDef>,
        constant_ints: Vec<Option<i64>>,
        function_count: usize,
        pub instructions: Vec<Instruction>,
        pub blocks: usize,
        pub terminated_blocks: usize,
        values: Vec<Option<TypeDef>>,
    }

    impl Module {
        pub fn parse(bytes: &[u8]) -> Result<Self, String> {
            let mut module = Self::default();
            let mut functions = None;
            let mut r = Reader::new(bytes, 2);
            let magic = r.read(32)?;
            if magic != 0xDEC0_4342 {
                return Err(format!("bad LLVM bitcode magic {magic:#x}"));
            }
            if r.read(2)? != 1 {
                return Err("missing LLVM module block".into());
            }
            let (id, mut r) = r.child()?;
            if id != MODULE_BLOCK {
                return Err("unexpected outer LLVM block".into());
            }
            while r.bit < r.end {
                match r.read(r.width)? {
                    0 => break,
                    1 => {
                        let (id, mut child) = r.child()?;
                        match id {
                            TYPE_BLOCK => module.read_types(&mut child)?,
                            CONSTANTS_BLOCK => module.read_constants(&mut child)?,
                            FUNCTION_BLOCK => module
                                .read_function(&mut child, functions.ok_or("no functions")?)?,
                            _ => {}
                        }
                        r.bit = child.end;
                    }
                    3 => {
                        let (code, ops) = r.record()?;
                        if code == 8 {
                            functions = Some(ops.len() as u32);
                        }
                    }
                    _ => return Err("unknown top-level bitcode record".into()),
                }
            }
            if module.instructions.is_empty() {
                return Err("no function body".into());
            }
            Ok(module)
        }

        fn read_types(&mut self, r: &mut Reader<'_>) -> Result<(), String> {
            let mut declared = None;
            for (code, ops) in r.records()? {
                let ty = match code {
                    2 => TypeDef::Void,
                    3 => TypeDef::Float,
                    7 => TypeDef::Int(ops.first().copied().ok_or("integer width")? as u32),
                    8 => {
                        let pointee = type_id(ops.first().copied().ok_or("pointer pointee")?)?;
                        let space = ops.get(1).copied().ok_or("pointer space")? as u32;
                        if pointee.0 as usize >= self.types.len() {
                            return Err("pointer to an unknown type".into());
                        }
                        TypeDef::Ptr(pointee, space)
                    }
                    11 => {
                        let count = ops.first().copied().ok_or("array count")? as u32;
                        let element = type_id(ops.get(1).copied().ok_or("array element")?)?;
                        if element.0 as usize >= self.types.len() {
                            return Err("array of an unknown type".into());
                        }
                        TypeDef::Array(count, element)
                    }
                    21 => {
                        if ops.len() < 2 {
                            return Err("short function type".into());
                        }
                        let ret = type_id(ops[1])?;
                        if ret.0 as usize >= self.types.len() {
                            return Err("function returns an unknown type".into());
                        }
                        let mut params = Vec::new();
                        for &param in &ops[2..] {
                            let param = type_id(param)?;
                            if param.0 as usize >= self.types.len() {
                                return Err("function parameter has an unknown type".into());
                            }
                            params.push(param);
                        }
                        TypeDef::Func(ret, params)
                    }
                    1 => {
                        declared = Some(ops.first().copied().ok_or("type count")? as usize);
                        continue;
                    }
                    _ => return Err(format!("unknown type record {code}")),
                };
                self.types.push(ty);
            }
            if declared != Some(self.types.len()) {
                return Err("type count disagrees with records".into());
            }
            Ok(())
        }

        fn read_constants(&mut self, r: &mut Reader<'_>) -> Result<(), String> {
            let mut current = None;
            for (code, ops) in r.records()? {
                match code {
                    1 => current = Some(self.ty(type_id(ops[0])?)?),
                    4 | 7 => {
                        let ty = current.clone().ok_or("constant without SETTYPE")?;
                        if code == 4 && ops.len() != 1 {
                            return Err("integer constant operand count".into());
                        }
                        self.constants.push(ty);
                        self.constant_ints.push(if code == 4 {
                            Some(unsign(ops[0])?)
                        } else {
                            None
                        });
                    }
                    _ => return Err(format!("unknown constant record {code}")),
                }
            }
            Ok(())
        }

        fn read_function(&mut self, r: &mut Reader<'_>, functions: u32) -> Result<(), String> {
            let records = r.records()?;
            let declared = records
                .iter()
                .find(|(code, _)| *code == 1)
                .and_then(|(_, ops)| ops.first().copied())
                .ok_or("function block count")? as usize;
            self.blocks = declared;
            self.function_count = functions as usize;
            let base = functions as usize + self.constants.len();
            self.values = vec![None; functions as usize];
            self.values.extend(self.constants.iter().cloned().map(Some));
            if self.values.len() != base {
                return Err("value base disagrees with constants".into());
            }
            let void = TypeDef::Void;
            let mut next = base as u32;
            let mut block = 0usize;
            let mut terminated = false;
            for (code, ops) in records {
                if code == 1 {
                    continue;
                }
                if terminated {
                    block += 1;
                    terminated = false;
                }
                let current = next;
                let relative = |operand: u64| -> Result<u32, String> {
                    if operand > u64::from(current) {
                        return Err("forward value reference outside a phi".into());
                    }
                    Ok(current - operand as u32)
                };
                let instruction = match code {
                    2 => {
                        if ops.len() != 3 {
                            return Err("binary operand count".into());
                        }
                        let lhs = relative(ops[0])?;
                        let rhs = relative(ops[1])?;
                        let ty = self.value_ty(lhs)?;
                        if self.value_ty(rhs)? != ty {
                            return Err("binary operand types differ".into());
                        }
                        let result = self.result(ty.clone(), &mut next);
                        Instruction {
                            result: Some(result),
                            ty,
                            op: Op::Bin {
                                code: ops[2],
                                lhs,
                                rhs,
                            },
                            block,
                        }
                    }
                    3 => {
                        if ops.len() != 3 {
                            return Err("cast operand count".into());
                        }
                        let source = relative(ops[0])?;
                        let ty = self.ty(type_id(ops[1])?)?;
                        let result = self.result(ty.clone(), &mut next);
                        Instruction {
                            result: Some(result),
                            ty,
                            op: Op::Cast {
                                code: ops[2],
                                source,
                            },
                            block,
                        }
                    }
                    16 => {
                        if ops.is_empty() || ops.len().is_multiple_of(2) {
                            return Err("phi operand count".into());
                        }
                        let ty = self.ty(type_id(ops[0])?)?;
                        let mut incoming = Vec::new();
                        for pair in ops[1..].as_chunks::<2>().0 {
                            let delta = unsign(pair[0])?;
                            let source = i64::from(current)
                                .checked_sub(delta)
                                .ok_or("phi source outside value range")?;
                            if !(0..=u64::from(u32::MAX)).contains(&(source as u64)) {
                                return Err("phi source outside value range".into());
                            }
                            let source = source as u32;
                            let pred = pair[1] as usize;
                            if pred >= declared {
                                return Err("phi predecessor outside function".into());
                            }
                            incoming.push((source, pred));
                        }
                        let result = self.result(ty.clone(), &mut next);
                        Instruction {
                            result: Some(result),
                            ty,
                            op: Op::Phi { incoming },
                            block,
                        }
                    }
                    28 => {
                        if ops.len() != 3 {
                            return Err("compare operand count".into());
                        }
                        let lhs = relative(ops[0])?;
                        let rhs = relative(ops[1])?;
                        if self.value_ty(lhs)? != self.value_ty(rhs)? {
                            return Err("compare operand types differ".into());
                        }
                        let ty = self.ty(Ty(self
                            .types
                            .iter()
                            .position(|ty| *ty == TypeDef::Int(1))
                            .ok_or("no i1 type")?
                            as u32))?;
                        let result = self.result(ty.clone(), &mut next);
                        Instruction {
                            result: Some(result),
                            ty,
                            op: Op::Cmp {
                                predicate: ops[2],
                                lhs,
                                rhs,
                            },
                            block,
                        }
                    }
                    29 => {
                        if ops.len() != 3 {
                            return Err("select operand count".into());
                        }
                        let yes = relative(ops[0])?;
                        let no = relative(ops[1])?;
                        let condition = relative(ops[2])?;
                        let ty = self.value_ty(yes)?;
                        if self.value_ty(no)? != ty {
                            return Err("select arm types differ".into());
                        }
                        if self.value_ty(condition)? != TypeDef::Int(1) {
                            return Err("select condition is not i1".into());
                        }
                        let result = self.result(ty.clone(), &mut next);
                        Instruction {
                            result: Some(result),
                            ty,
                            op: Op::Select { condition, yes, no },
                            block,
                        }
                    }
                    34 => {
                        if ops.len() < 4 {
                            return Err("call operand count".into());
                        }
                        let TypeDef::Func(ret, params) = self.ty(type_id(ops[2])?)? else {
                            return Err("call does not name a function type".into());
                        };
                        if relative(ops[3])? >= functions {
                            return Err("call target is not a function".into());
                        }
                        if ops.len().saturating_sub(4) != params.len() {
                            return Err("call argument count differs from signature".into());
                        }
                        for (&operand, &param) in ops[4..].iter().zip(&params) {
                            if self.value_ty(relative(operand)?)? != self.ty(param)? {
                                return Err("call argument type differs from signature".into());
                            }
                        }
                        let ty = self.ty(ret)?;
                        let result = if ty == void {
                            None
                        } else {
                            Some(self.result(ty.clone(), &mut next))
                        };
                        Instruction {
                            result,
                            ty,
                            op: Op::Call,
                            block,
                        }
                    }
                    10 => {
                        if !ops.is_empty() || terminated {
                            return Err("misplaced return".into());
                        }
                        terminated = true;
                        self.terminated_blocks += 1;
                        Instruction {
                            result: None,
                            ty: void.clone(),
                            op: Op::Return,
                            block,
                        }
                    }
                    11 => {
                        if terminated || !matches!(ops.len(), 1 | 3) {
                            return Err("misplaced or malformed branch".into());
                        }
                        let condition = if ops.len() == 3 {
                            let condition = relative(ops[2])?;
                            if self.value_ty(condition)? != TypeDef::Int(1) {
                                return Err("branch condition is not i1".into());
                            }
                            Some(condition)
                        } else {
                            None
                        };
                        let targets = if ops.len() == 1 {
                            vec![ops[0] as usize]
                        } else {
                            vec![ops[0] as usize, ops[1] as usize]
                        };
                        if targets.iter().any(|&target| target >= declared) {
                            return Err("branch target outside function".into());
                        }
                        terminated = true;
                        self.terminated_blocks += 1;
                        Instruction {
                            result: None,
                            ty: void.clone(),
                            op: Op::Branch { targets, condition },
                            block,
                        }
                    }
                    _ => return Err(format!("unknown function record {code}")),
                };
                self.instructions.push(instruction);
            }
            if !terminated || self.terminated_blocks != declared {
                return Err("unterminated block".into());
            }
            for instruction in &self.instructions {
                if let Op::Phi { incoming } = &instruction.op {
                    for &(source, _) in incoming {
                        if self.value_ty(source)? != instruction.ty {
                            return Err("phi source type differs from result".into());
                        }
                    }
                }
            }
            Ok(())
        }

        fn ty(&self, ty: Ty) -> Result<TypeDef, String> {
            self.types
                .get(ty.0 as usize)
                .cloned()
                .ok_or_else(|| "unknown type id".into())
        }

        pub fn value_ty(&self, value: u32) -> Result<TypeDef, String> {
            self.values
                .get(value as usize)
                .cloned()
                .flatten()
                .ok_or_else(|| "value has no type".into())
        }

        pub fn constant_int(&self, value: u32) -> Option<i64> {
            let index = value.checked_sub(self.function_count as u32)? as usize;
            self.constant_ints.get(index).copied().flatten()
        }

        fn result(&mut self, ty: TypeDef, next: &mut u32) -> u32 {
            let result = *next;
            *next += 1;
            self.values.push(Some(ty));
            result
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Reader<'a> {
        bytes: &'a [u8],
        bit: usize,
        end: usize,
        width: u32,
    }

    impl<'a> Reader<'a> {
        fn new(bytes: &'a [u8], width: u32) -> Self {
            Self {
                bytes,
                bit: 0,
                end: bytes.len() * 8,
                width,
            }
        }

        fn read(&mut self, width: u32) -> Result<u64, String> {
            let mut value = 0u64;
            let mut shift = 0;
            let mut left = width;
            while left > 0 {
                if self.bit >= self.end {
                    return Err("bitcode runs past its input".into());
                }
                let offset = self.bit % 8;
                let take = (left as usize).min(8 - offset);
                let mask = (1u16 << take) - 1;
                let byte = self.bytes[self.bit / 8];
                value |= u64::from((byte >> offset) as u16 & mask) << shift;
                self.bit += take;
                shift += take as u32;
                left -= take as u32;
            }
            Ok(value)
        }

        fn vbr(&mut self, width: u32) -> Result<u64, String> {
            let high = 1u64 << (width - 1);
            let mut value = 0u64;
            let mut shift = 0;
            loop {
                let part = self.read(width)?;
                value |= (part & (high - 1)) << shift;
                shift += width - 1;
                if part & high == 0 {
                    return Ok(value);
                }
                if shift >= 64 {
                    return Err("oversized VBR".into());
                }
            }
        }

        fn align(&mut self) {
            self.bit = self.bit.next_multiple_of(32);
        }

        fn child(&mut self) -> Result<(u64, Self), String> {
            let id = self.vbr(8)?;
            let width = self.vbr(4)? as u32;
            if !(2..=32).contains(&width) {
                return Err("invalid block width".into());
            }
            self.align();
            let words = self.read(32)? as usize;
            let start = self.bit;
            let end = start
                .checked_add(words.checked_mul(32).ok_or("block size overflow")?)
                .ok_or("block size overflow")?;
            if end > self.end {
                return Err("block runs past its parent".into());
            }
            Ok((
                id,
                Self {
                    bytes: self.bytes,
                    bit: start,
                    end,
                    width,
                },
            ))
        }

        fn record(&mut self) -> Result<(u64, Vec<u64>), String> {
            let code = self.vbr(6)?;
            let len = self.vbr(6)? as usize;
            let mut ops = Vec::with_capacity(len);
            for _ in 0..len {
                ops.push(self.vbr(6)?);
            }
            Ok((code, ops))
        }

        fn records(&mut self) -> Result<Vec<(u64, Vec<u64>)>, String> {
            let mut records = Vec::new();
            while self.bit < self.end {
                match self.read(self.width)? {
                    0 => break,
                    3 => records.push(self.record()?),
                    _ => return Err("nested block in a leaf block".into()),
                }
            }
            Ok(records)
        }
    }

    fn type_id(value: u64) -> Result<Ty, String> {
        let value = u32::try_from(value).map_err(|_| "type id does not fit u32")?;
        Ok(Ty(value))
    }

    fn unsign(value: u64) -> Result<i64, String> {
        let magnitude = i64::try_from(value >> 1).map_err(|_| "oversized signed VBR")?;
        Ok(if value & 1 == 0 {
            magnitude
        } else {
            -magnitude
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbr_and_blocks() {
        let mut w = Writer::default();
        w.vbr(5, 6);
        w.vbr(100, 6); // two chunks: 100 = 0b1100100 -> 0b100100 | 32, then 3
        assert_eq!(w.cur, 5 | (0b10_0100 << 6) | (3 << 12));
        let mut w = Writer::default();
        w.enter(8, 3);
        w.record(1, &[1]);
        w.exit();
        let bytes = w.finish();
        // header word, length word, one record word, end word.
        assert_eq!(bytes.len() % 4, 0);
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
        assert_eq!(signed(-3), 7);
        assert_eq!(signed(2), 4);
    }

    /// A structured shader's shape: `stages` if/else diamonds in a row, each
    /// merge with one phi per register (as the lowering makes them), then a
    /// loop, and a tail that reads only the first `read` registers.
    fn synthetic(regs: usize, stages: usize, read: usize) -> Module {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        let f = m.function("dx.op.synthetic", fty, Some(Attr::ReadNone), false);
        let main_ty = m.func_ty(void, vec![]);
        m.function("main", main_ty, None, true);
        let mut b = m.new_block();
        let mut cur: Vec<V> = (0..regs).map(|r| m.i32(r as u32)).collect();
        for s in 0..stages {
            let c = m.cmp(b, pred::EQ, cur[0], cur[s % regs]);
            let (t, e, j) = (m.new_block(), m.new_block(), m.new_block());
            m.terminate(b, Term::CondBr(c, t, e));
            let x = m.call(t, f, vec![cur[s % regs], cur[(s + 1) % regs]]);
            m.terminate(t, Term::Br(j));
            m.terminate(e, Term::Br(j));
            cur = (0..regs)
                .map(|r| {
                    let p = m.phi(j, i32t);
                    let tv = if r == s % regs { x } else { cur[r] };
                    m.set_phi(p, vec![(tv, t), (cur[r], e)]);
                    p
                })
                .collect();
            b = j;
        }
        // A loop: header phis fed back from an empty latch (which is folded).
        let (head, body, latch, exit) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::Br(head));
        let phis: Vec<V> = (0..regs).map(|_| m.phi(head, i32t)).collect();
        let one = m.i32(1);
        let stepped: Vec<V> = phis
            .iter()
            .map(|&p| m.bin(body, Bin::Add, p, one))
            .collect();
        let c = m.cmp(body, pred::IULT, stepped[0], cur[0]);
        m.terminate(head, Term::Br(body));
        m.terminate(body, Term::CondBr(c, latch, exit));
        m.terminate(latch, Term::Br(head));
        for r in 0..regs {
            m.set_phi(phis[r], vec![(cur[r], b), (stepped[r], latch)]);
        }
        let mut acc = stepped[0];
        for &v in &stepped[1..read.max(1)] {
            acc = m.bin(exit, Bin::Add, acc, v);
        }
        let _ = m.call(exit, f, vec![acc, cur[0]]);
        m.terminate(exit, Term::Ret);
        m
    }

    /// FNV-1a, to pin a written module's exact bytes.
    fn fnv(bytes: &[u8]) -> u64 {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    /// Liveness as `write` computed it before the worklist: whole passes over
    /// the instructions until one changes nothing.
    fn live_by_passes(m: &Module) -> Vec<bool> {
        let mut live = vec![false; m.insts.len()];
        for b in &m.blocks {
            for &i in &b.body {
                live[i as usize] = true;
            }
            if let Some(Term::CondBr(V::Inst(c), ..)) = b.term {
                live[c as usize] = true;
            }
        }
        let mut changed = true;
        while changed {
            changed = false;
            for (i, inst) in m.insts.iter().enumerate() {
                if live[i] {
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(j) = v
                            && !live[j as usize]
                        {
                            live[j as usize] = true;
                            changed = true;
                        }
                    });
                }
            }
        }
        live
    }

    #[test]
    fn worklist_liveness_matches_passes() {
        for (regs, stages, read) in [(1, 0, 1), (1, 1, 1), (4, 3, 1), (8, 17, 3), (16, 40, 16)] {
            let m = synthetic(regs, stages, read);
            let live = m.live();
            assert_eq!(live, live_by_passes(&m), "{regs} regs x {stages} stages");
        }
    }

    #[test]
    fn unread_phis_are_dropped() {
        let mut m = Module::default();
        let i32t = m.int(32);
        let (entry, join) = (m.new_block(), m.new_block());
        let (a, b) = (m.i32(1), m.i32(2));
        m.terminate(entry, Term::Br(join));
        let read = m.phi(join, i32t);
        let unread = m.phi(join, i32t);
        // A cycle of phis that only feed each other stays dead.
        let cyc_a = m.phi(join, i32t);
        let cyc_b = m.phi(join, i32t);
        m.set_phi(read, vec![(a, entry)]);
        m.set_phi(unread, vec![(b, entry)]);
        m.set_phi(cyc_a, vec![(cyc_b, entry)]);
        m.set_phi(cyc_b, vec![(cyc_a, entry)]);
        let sum = m.bin(join, Bin::Add, read, b);
        m.terminate(join, Term::Ret);
        let ids = |v: V| match v {
            V::Inst(i) => i as usize,
            _ => unreachable!(),
        };
        let live = m.live();
        assert!(live[ids(read)] && live[ids(sum)]);
        assert!(!live[ids(unread)] && !live[ids(cyc_a)] && !live[ids(cyc_b)]);
        assert_eq!(live, live_by_passes(&m));
    }

    #[test]
    fn empty_latch_with_dead_phis_is_folded() {
        // Two identical loops except one has an unread phi in its empty latch;
        // both must fold the latch and emit identical bitcode.
        let build = |with_dead_phi: bool| {
            let mut m = Module::default();
            let i32t = m.int(32);
            let void = m.void();
            let fty = m.func_ty(void, vec![i32t]);
            let f = m.function("sink", fty, Some(Attr::NoUnwind), false);
            let main_ty = m.func_ty(void, vec![]);
            m.function("main", main_ty, None, true);
            let (entry, head, body, latch, exit) = (
                m.new_block(),
                m.new_block(),
                m.new_block(),
                m.new_block(),
                m.new_block(),
            );
            let (z, one, ten) = (m.i32(0), m.i32(1), m.i32(10));
            m.terminate(entry, Term::Br(head));
            let i = m.phi(head, i32t);
            m.terminate(head, Term::Br(body));
            let next = m.bin(body, Bin::Add, i, one);
            let cond = m.cmp(body, pred::IULT, next, ten);
            m.terminate(body, Term::CondBr(cond, latch, exit));
            if with_dead_phi {
                let dead = m.phi(latch, i32t);
                m.set_phi(dead, vec![(next, body)]);
            }
            m.terminate(latch, Term::Br(head));
            m.set_phi(i, vec![(z, entry), (next, latch)]);
            let _ = m.call(exit, f, vec![next]);
            m.terminate(exit, Term::Ret);
            m.write()
        };
        assert_eq!(build(false), build(true));
    }

    #[test]
    fn successors_of_each_terminator() {
        assert!(successors(None).is_empty());
        assert!(successors(Some(Term::Ret)).is_empty());
        assert_eq!(&*successors(Some(Term::Br(7))), &[7]);
        assert_eq!(&*successors(Some(Term::CondBr(V::Const(0), 3, 5))), &[3, 5]);
    }

    /// The written bytes are pinned to what the writer produced before the
    /// worklist and the reused record buffers.
    #[test]
    fn written_bytes_unchanged() {
        for ((regs, stages, read), len, hash) in [
            ((64, 64, 64), 38_916, 0x9586_730c_f953_4a45),
            ((128, 256, 32), 295_952, 0x89e5_de2d_64f0_8785),
        ] {
            let bytes = synthetic(regs, stages, read).write();
            assert_eq!((bytes.len(), fnv(&bytes)), (len, hash), "{regs}x{stages}");
        }
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -p victory-shader bitcode -- --ignored --nocapture"]
    fn bench_write() {
        for (regs, stages, read) in [(64, 64, 64), (128, 256, 32), (256, 512, 256)] {
            let m = synthetic(regs, stages, read);
            let bytes = m.write();
            let runs = 5;
            let t = std::time::Instant::now();
            for _ in 0..runs {
                std::hint::black_box(m.write());
            }
            let per = t.elapsed() / runs;
            println!(
                "write {regs} regs x {stages} stages ({} insts): {per:?}, {} bytes, fnv {:#018x}",
                m.insts.len(),
                bytes.len(),
                fnv(&bytes)
            );
        }
    }
}
