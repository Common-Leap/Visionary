//! Lifts a game vertex half (Maxwell code) to an [`ir::Program`], so its math can be read and
//! evaluated next to a generated half.
//!
//! Control flow is if-converted: instructions run in address order under an execution
//! condition, every write is a select on it, forward branches and syncs hand their condition to
//! the target address, exits drop it. This is exact for forward-only code, which is all the
//! corpus vertex halves contain (a backward branch is reported as an error).

use super::build::Builder;
use crate::ir::{Cmp, Node, Output, Program, Value};
use eff_wgpu::bnsh::Stage;
use eff_wgpu::maxwell::decode::{
    decode_program, BoolOp, FMod, FloatCmp, Inst, IntCmp, IntType, LogicOp, MufuOp, Op, Pred,
    Rounding, Src, RZ,
};
use std::collections::BTreeMap;

/// The word an output holds on paths that never write it.
pub const UNDEF: u32 = 0x7fc0_dead;

/// The instruction bytes of a stage (no SPH header, up to the control section's code size).
pub fn body(stage: &Stage) -> &[u8] {
    let w = stage
        .control
        .get(0x6f8..0x6fc)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .unwrap_or(stage.code.len());
    let size = w.min(stage.code.len()).max(0x50);
    &stage.code[0x50..size]
}

/// FNV-1a of the instruction bytes: the "instruction identity" hash of the reference docs.
pub fn inst_hash(stage: &Stage) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in body(stage) {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3);
    }
    h
}

struct Lifter<'a> {
    b: Builder,
    regs: Vec<Option<Value>>,
    preds: [Value; 8],
    cc_z: Option<Value>,
    cur: Value,
    pending: BTreeMap<u32, Value>,
    ssy: Vec<u32>,
    outs: BTreeMap<Output, Value>,
    lits: &'a [u8],
    attrs: BTreeMap<i32, String>,
    body: &'a [u8],
    alive: bool,
    consts: &'a BTreeMap<(u8, u32), u32>,
}

fn err<T>(m: impl Into<String>) -> Result<T, String> {
    Err(m.into())
}

impl<'a> Lifter<'a> {
    fn r(&mut self, r: u8) -> Value {
        if r == RZ {
            return self.b.i(0);
        }
        match self.regs[r as usize] {
            Some(v) => v,
            None => self.b.i(UNDEF),
        }
    }
    fn p(&mut self, p: Pred) -> Value {
        let v = self.preds[p.reg as usize];
        if p.not {
            self.b.not(v)
        } else {
            v
        }
    }
    fn src(&mut self, s: Src) -> Result<Value, String> {
        Ok(match s {
            Src::Reg(r) => self.r(r),
            Src::Imm(x) => self.b.i(x),
            Src::Cbuf { bank: 1, offset } => {
                let o = offset as usize;
                let w = self
                    .lits
                    .get(o..o + 4)
                    .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                    .unwrap_or(0);
                self.b.i(w)
            }
            Src::Cbuf { bank, offset } => match self.consts.get(&(bank, offset)) {
                Some(w) => self.b.i(*w),
                None => self.b.cb(bank, offset),
            },
        })
    }
    fn fm(&mut self, v: Value, m: FMod) -> Value {
        let v = if m.abs { self.b.abs(v) } else { v };
        if m.neg {
            self.b.neg(v)
        } else {
            v
        }
    }
    fn set(&mut self, cond: Value, d: u8, v: Value) {
        if d == RZ {
            return;
        }
        let old = self.r(d);
        let n = self.b.sel(cond, v, old);
        self.regs[d as usize] = Some(n);
    }
    fn setp(&mut self, cond: Value, p: u8, v: Value) {
        if p == 7 {
            return;
        }
        let old = self.preds[p as usize];
        self.preds[p as usize] = self.b.sel(cond, v, old);
    }
    fn bop(&mut self, a: Value, op: BoolOp, b: Value) -> Value {
        match op {
            BoolOp::And => self.b.and(a, b),
            BoolOp::Or => self.b.or(a, b),
            BoolOp::Xor => self.b.node(Node::Xor(a, b)),
        }
    }
    /// In alive mode: whether `a cmp b` is one of the cull tests (born later than now, or
    /// age at least the whole-frame life), which a live particle fails.
    fn cull_test(&self, a: Value, b: Value, c: FloatCmp) -> bool {
        if !self.alive {
            return false;
        }
        let attr = |v: Value, n: &str, k: u8| matches!(self.b.get(v), Node::Attr { name, comp } if name == n && *comp == k);
        let time = |v: Value| {
            matches!(
                self.b.get(v),
                Node::Cbuf {
                    bank: 10,
                    offset: 0x20
                }
            )
        };
        let age = |v: Value| match self.b.get(v) {
            Node::Fadd(x, y) => {
                matches!(self.b.get(*x), Node::Fneg(w) if attr(*w, "sysLocalVecAttr", 3))
                    && time(*y)
            }
            _ => false,
        };
        let life = |v: Value| match self.b.get(v) {
            Node::I2F { value, .. } => match self.b.get(*value) {
                Node::F2I { value, .. } => match self.b.get(*value) {
                    Node::Trunc(x) => attr(*x, "sysLocalPosAttr", 3),
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        };
        match c {
            FloatCmp::Gt => attr(a, "sysLocalVecAttr", 3) && time(b),
            FloatCmp::Lt => time(a) && attr(b, "sysLocalVecAttr", 3),
            FloatCmp::Ge => age(a) && life(b),
            _ => false,
        }
    }

    fn fcmp(&mut self, a: Value, b: Value, c: FloatCmp) -> Value {
        use FloatCmp::*;
        if self.cull_test(a, b, c) {
            return self.b.i(0);
        }
        let nan = {
            let x = self.b.fcmp(Cmp::Ne, a, a);
            let y = self.b.fcmp(Cmp::Ne, b, b);
            self.b.or(x, y)
        };
        let ordered = |s: &mut Self, c: Cmp| -> Value {
            if c == Cmp::Ne {
                let ne = s.b.fcmp(Cmp::Ne, a, b);
                let num = s.b.not(nan);
                s.b.and(ne, num)
            } else {
                s.b.fcmp(c, a, b)
            }
        };
        match c {
            F => self.b.i(0),
            T => self.b.i(1),
            Lt => ordered(self, Cmp::Lt),
            Le => ordered(self, Cmp::Le),
            Gt => ordered(self, Cmp::Gt),
            Ge => ordered(self, Cmp::Ge),
            Eq => ordered(self, Cmp::Eq),
            Ne => ordered(self, Cmp::Ne),
            Num => self.b.not(nan),
            Nan => nan,
            Ltu => {
                let o = ordered(self, Cmp::Ge);
                self.b.not(o)
            }
            Leu => {
                let o = ordered(self, Cmp::Gt);
                self.b.not(o)
            }
            Gtu => {
                let o = ordered(self, Cmp::Le);
                self.b.not(o)
            }
            Geu => {
                let o = ordered(self, Cmp::Lt);
                self.b.not(o)
            }
            Equ => {
                let o = ordered(self, Cmp::Ne);
                self.b.not(o)
            }
            Neu => self.b.fcmp(Cmp::Ne, a, b),
        }
    }
    fn icmp(&mut self, a: Value, b: Value, c: IntCmp, signed: bool) -> Value {
        let cmp = match c {
            IntCmp::F => return self.b.i(0),
            IntCmp::T => return self.b.i(1),
            IntCmp::Lt => Cmp::Lt,
            IntCmp::Le => Cmp::Le,
            IntCmp::Gt => Cmp::Gt,
            IntCmp::Ge => Cmp::Ge,
            IntCmp::Eq => Cmp::Eq,
            IntCmp::Ne => Cmp::Ne,
        };
        self.b.node(Node::Icmp { cmp, signed, a, b })
    }
    fn ineg(&mut self, v: Value) -> Value {
        let m = self.b.i(u32::MAX);
        self.b.node(Node::Imul(v, m))
    }
    fn iadd(&mut self, a: Value, b: Value) -> Value {
        self.b.node(Node::Iadd(a, b))
    }
    fn mask(&mut self, v: Value, m: u32) -> Value {
        let m = self.b.i(m);
        self.b.node(Node::And(v, m))
    }
    fn int_field(&mut self, v: Value, ty: IntType, byte: u8) -> Value {
        let bits = u32::from(ty.bytes) * 8;
        if bits >= 32 {
            return v;
        }
        let shift = u32::from(byte) * 8;
        let up = (32 - bits - shift) as u8;
        let hi = self.b.node(Node::Shl(v, up));
        self.b.node(Node::Shr {
            value: hi,
            by: (32 - bits) as u8,
            signed: ty.signed,
        })
    }
    fn round(&mut self, x: Value, r: Option<Rounding>) -> Value {
        match r {
            None => x,
            Some(Rounding::Trunc) => self.b.trunc(x),
            Some(Rounding::Floor) => self.b.floor(x),
            Some(Rounding::Ceil) => {
                let n = self.b.neg(x);
                let f = self.b.floor(n);
                self.b.neg(f)
            }
            Some(Rounding::Nearest) => rint(&mut self.b, x),
        }
    }
    fn raw(&self, addr: u32) -> u64 {
        let a = addr as usize;
        u64::from_le_bytes(self.body[a..a + 8].try_into().unwrap())
    }
    fn branch(&mut self, cond: Value, target: u32, from: u32) -> Result<(), String> {
        if target <= from {
            if self.b.lit(cond) == Some(0) {
                return Ok(());
            }
            return err(format!("backward branch at {from:#x} to {target:#x}"));
        }
        let old = self
            .pending
            .get(&target)
            .copied()
            .unwrap_or_else(|| self.b.i(0));
        let n = self.b.or(old, cond);
        self.pending.insert(target, n);
        let nc = self.b.not(cond);
        self.cur = self.b.and(self.cur, nc);
        Ok(())
    }

    fn step(&mut self, inst: &Inst) -> Result<(), String> {
        if let Some(c) = self.pending.remove(&inst.addr) {
            self.cur = self.b.or(self.cur, c);
        }
        while self.ssy.last() == Some(&inst.addr) {
            self.ssy.pop();
        }
        let g = self.p(inst.guard);
        let c = self.b.and(self.cur, g);
        if self.b.lit(c) == Some(0) && !matches!(inst.op, Op::Ssy { .. }) {
            return Ok(());
        }
        match inst.op.clone() {
            Op::Nop => {}
            Op::Exit(_) if self.alive && !inst.guard.is_always() => {}
            Op::Exit(cc) => {
                let t = self.cc(cc)?;
                let e = self.b.and(c, t);
                let ne = self.b.not(e);
                self.cur = self.b.and(self.cur, ne);
            }
            Op::Kil(_) => return err("kil in a vertex half"),
            Op::Bra { target, cc } => {
                let t = self.cc(cc)?;
                let e = self.b.and(c, t);
                self.branch(e, target, inst.addr)?;
            }
            Op::Ssy { target } => self.ssy.push(target),
            Op::Sync(cc) => {
                let t = self.cc(cc)?;
                let e = self.b.and(c, t);
                let Some(&target) = self.ssy.last() else {
                    return err("sync without ssy");
                };
                self.branch(e, target, inst.addr)?;
            }
            Op::Mov { d, s } => {
                let v = self.src(s)?;
                self.set(c, d, v)
            }
            Op::Sel { d, a, b, p } => {
                let (x, y, q) = (self.r(a), self.src(b)?, self.p(p));
                let v = self.b.sel(q, x, y);
                self.set(c, d, v)
            }
            Op::Ffma {
                d,
                a,
                b,
                c: cc_,
                neg_b,
                neg_c,
                sat,
            } => {
                let x = self.r(a);
                let y = self.src(b)?;
                let y = self.fm(
                    y,
                    FMod {
                        neg: neg_b,
                        abs: false,
                    },
                );
                let z = self.src(cc_)?;
                let z = self.fm(
                    z,
                    FMod {
                        neg: neg_c,
                        abs: false,
                    },
                );
                let mut v = self.b.fma(x, y, z);
                if sat {
                    v = self.b.sat(v)
                }
                self.set(c, d, v)
            }
            Op::Fmul {
                d,
                a,
                b,
                neg_b,
                sat,
                scale,
            } => {
                let x = self.r(a);
                let y = self.src(b)?;
                let y = self.fm(
                    y,
                    FMod {
                        neg: neg_b,
                        abs: false,
                    },
                );
                let mut v = self.b.mul(x, y);
                if scale != 0 {
                    let k = self.b.f(2f32.powi(i32::from(scale)));
                    v = self.b.mul(v, k);
                }
                if sat {
                    v = self.b.sat(v)
                }
                self.set(c, d, v)
            }
            Op::Fadd {
                d,
                a,
                b,
                ma,
                mb,
                sat,
            } => {
                let x = self.r(a);
                let x = self.fm(x, ma);
                let y = self.src(b)?;
                let y = self.fm(y, mb);
                let mut v = self.b.add(x, y);
                if sat {
                    v = self.b.sat(v)
                }
                self.set(c, d, v)
            }
            Op::Fmnmx { d, a, b, ma, mb, p } => {
                let x = self.r(a);
                let x = self.fm(x, ma);
                let y = self.src(b)?;
                let y = self.fm(y, mb);
                let q = self.p(p);
                let lo = self.b.min(x, y);
                let hi = self.b.max(x, y);
                let v = self.b.sel(q, lo, hi);
                self.set(c, d, v)
            }
            Op::Mufu { d, a, op, m, sat } => {
                let x = self.r(a);
                let x = self.fm(x, m);
                let n = match op {
                    MufuOp::Cos => Node::Cos(x),
                    MufuOp::Sin => Node::Sin(x),
                    MufuOp::Ex2 => Node::Ex2(x),
                    MufuOp::Lg2 => Node::Lg2(x),
                    MufuOp::Rcp => Node::Rcp(x),
                    MufuOp::Rsq => Node::Rsq(x),
                    MufuOp::Sqrt => Node::Sqrt(x),
                };
                let mut v = self.b.node(n);
                if sat {
                    v = self.b.sat(v)
                }
                self.set(c, d, v)
            }
            Op::Rro { d, s, m } => {
                let x = self.src(s)?;
                let v = self.fm(x, m);
                self.set(c, d, v)
            }
            Op::Fset {
                d,
                a,
                b,
                ma,
                mb,
                cmp,
                bop,
                p,
                bf,
            } => {
                let x = self.r(a);
                let x = self.fm(x, ma);
                let y = self.src(b)?;
                let y = self.fm(y, mb);
                let t = self.fcmp(x, y, cmp);
                let q = self.p(p);
                let t = self.bop(t, bop, q);
                let one = self.b.i(if bf { 0x3f80_0000 } else { u32::MAX });
                let zero = self.b.i(0);
                let v = self.b.sel(t, one, zero);
                self.set(c, d, v)
            }
            Op::Fsetp {
                p0,
                p1,
                a,
                b,
                ma,
                mb,
                cmp,
                bop,
                p,
            } => {
                let x = self.r(a);
                let x = self.fm(x, ma);
                let y = self.src(b)?;
                let y = self.fm(y, mb);
                let t = self.fcmp(x, y, cmp);
                let q = self.p(p);
                let v0 = self.bop(t, bop, q);
                let nt = self.b.not(t);
                let v1 = self.bop(nt, bop, q);
                self.setp(c, p0, v0);
                self.setp(c, p1, v1);
            }
            Op::Isetp {
                p0,
                p1,
                a,
                b,
                cmp,
                signed,
                bop,
                p,
                x,
            } => {
                if x {
                    return err("isetp.x");
                }
                let (va, vb) = (self.r(a), self.src(b)?);
                let t = self.icmp(va, vb, cmp, signed);
                let q = self.p(p);
                let v0 = self.bop(t, bop, q);
                let nt = self.b.not(t);
                let v1 = self.bop(nt, bop, q);
                self.setp(c, p0, v0);
                self.setp(c, p1, v1);
            }
            Op::Iset {
                d,
                a,
                b,
                cmp,
                signed,
                bop,
                p,
                bf,
                x,
            } => {
                if x {
                    return err("iset.x");
                }
                let (va, vb) = (self.r(a), self.src(b)?);
                let t = self.icmp(va, vb, cmp, signed);
                let q = self.p(p);
                let t = self.bop(t, bop, q);
                let one = self.b.i(if bf { 0x3f80_0000 } else { u32::MAX });
                let zero = self.b.i(0);
                let v = self.b.sel(t, one, zero);
                self.set(c, d, v)
            }
            Op::Psetp {
                p0,
                p1,
                a,
                b,
                op1,
                op2,
                c: pc,
            } => {
                let (x, y, z) = (self.p(a), self.p(b), self.p(pc));
                let t = self.bop(x, op1, y);
                let v0 = self.bop(t, op2, z);
                let nt = self.b.not(t);
                let v1 = self.bop(nt, op2, z);
                self.setp(c, p0, v0);
                self.setp(c, p1, v1);
            }
            Op::Pset {
                d,
                a,
                b,
                op1,
                op2,
                c: pc,
                bf,
            } => {
                let (x, y, z) = (self.p(a), self.p(b), self.p(pc));
                let t = self.bop(x, op1, y);
                let t = self.bop(t, op2, z);
                let one = self.b.i(if bf { 0x3f80_0000 } else { u32::MAX });
                let zero = self.b.i(0);
                let v = self.b.sel(t, one, zero);
                self.set(c, d, v)
            }
            Op::Csetp { p0, p1, cc, bop, p } => {
                let t = self.cc(cc)?;
                let q = self.p(p);
                let v0 = self.bop(t, bop, q);
                let nt = self.b.not(t);
                let v1 = self.bop(nt, bop, q);
                self.setp(c, p0, v0);
                self.setp(c, p1, v1);
            }
            Op::R2p { a, mask, byte, cc } => {
                if cc {
                    return err("r2p cc");
                }
                let m = self.src(mask)?;
                let Some(m) = self.b.lit(m) else {
                    return err("r2p mask not literal");
                };
                let v = self.r(a);
                for i in 0..7u8 {
                    if (m >> (u32::from(byte) * 8 + u32::from(i))) & 1 != 0 {
                        let s = self.b.node(Node::Shr {
                            value: v,
                            by: byte * 8 + i,
                            signed: false,
                        });
                        let bit = self.mask(s, 1);
                        let zero = self.b.i(0);
                        let t = self.b.node(Node::Icmp {
                            cmp: Cmp::Ne,
                            signed: false,
                            a: bit,
                            b: zero,
                        });
                        self.setp(c, i, t);
                    }
                }
            }
            Op::I2f {
                d,
                s,
                from,
                m,
                byte,
                ..
            } => {
                let x = self.src(s)?;
                let x = self.int_field(x, from, byte);
                let v = self.b.node(Node::I2F {
                    value: x,
                    signed: from.signed,
                });
                let v = self.fm(v, m);
                self.set(c, d, v)
            }
            Op::F2i { d, s, to, m, round } => {
                if to.bytes != 4 {
                    return err("f2i to a small type");
                }
                let x = self.src(s)?;
                let x = self.fm(x, m);
                let x = self.round(x, Some(round));
                let v = self.b.node(Node::F2I {
                    value: x,
                    signed: to.signed,
                });
                self.set(c, d, v)
            }
            Op::F2f {
                d,
                s,
                m,
                round,
                sat,
            } => {
                let x = self.src(s)?;
                let x = self.fm(x, m);
                let mut v = self.round(x, round);
                if sat {
                    v = self.b.sat(v)
                }
                self.set(c, d, v)
            }
            Op::I2i {
                d,
                s,
                from,
                to,
                neg,
                abs,
                sat,
                byte,
                ..
            } => {
                if sat || to.bytes != 4 || from.bytes != 4 {
                    return err("i2i form");
                }
                let x = self.src(s)?;
                let x = self.int_field(x, from, byte);
                let mut v = x;
                if abs {
                    let zero = self.b.i(0);
                    let lt = self.b.node(Node::Icmp {
                        cmp: Cmp::Lt,
                        signed: true,
                        a: v,
                        b: zero,
                    });
                    let n = self.ineg(v);
                    v = self.b.sel(lt, n, v);
                }
                if neg {
                    v = self.ineg(v);
                }
                // The decoder drops .CC (bit 47); read it from the word.
                if (self.raw(inst.addr) >> 47) & 1 != 0 {
                    let zero = self.b.i(0);
                    let z = self.b.node(Node::Icmp {
                        cmp: Cmp::Eq,
                        signed: false,
                        a: v,
                        b: zero,
                    });
                    let old = self.cc_z.unwrap_or(zero);
                    self.cc_z = Some(self.b.sel(c, z, old));
                }
                self.set(c, d, v)
            }
            Op::Iadd {
                d,
                a,
                b,
                neg_a,
                neg_b,
                x,
                cc,
                sat,
            } => {
                if x || cc || sat {
                    return err("iadd x/cc/sat");
                }
                let mut va = self.r(a);
                if neg_a {
                    va = self.ineg(va)
                }
                let mut vb = self.src(b)?;
                if neg_b {
                    vb = self.ineg(vb)
                }
                let v = self.iadd(va, vb);
                self.set(c, d, v)
            }
            Op::Iadd3 {
                d,
                a,
                b,
                c: c3,
                neg,
                x,
                cc,
            } => {
                if x || cc {
                    return err("iadd3 x/cc");
                }
                let mut va = self.r(a);
                let mut vb = self.src(b)?;
                let mut vc = self.r(c3);
                if neg[0] {
                    va = self.ineg(va)
                }
                if neg[1] {
                    vb = self.ineg(vb)
                }
                if neg[2] {
                    vc = self.ineg(vc)
                }
                let s = self.iadd(va, vb);
                let v = self.iadd(s, vc);
                self.set(c, d, v)
            }
            Op::Iscadd {
                d,
                a,
                b,
                shift,
                neg_a,
                neg_b,
            } => {
                let mut va = self.r(a);
                if neg_a {
                    va = self.ineg(va)
                }
                let mut vb = self.src(b)?;
                if neg_b {
                    vb = self.ineg(vb)
                }
                let sh = self.b.node(Node::Shl(va, shift));
                let v = self.iadd(sh, vb);
                self.set(c, d, v)
            }
            Op::Xmad {
                d,
                a,
                b,
                c: c3,
                signed_a,
                signed_b,
                hi_a,
                hi_b,
                mode,
                psl,
                mrg,
                x,
                cc,
            } => {
                if x || cc {
                    return err("xmad x/cc");
                }
                let va = self.r(a);
                let vb = self.src(b)?;
                let vc = self.src(c3)?;
                let half = |s: &mut Self, v: Value, hi: bool, signed: bool| -> Value {
                    if hi {
                        s.b.node(Node::Shr {
                            value: v,
                            by: 16,
                            signed,
                        })
                    } else if signed {
                        let u = s.b.node(Node::Shl(v, 16));
                        s.b.node(Node::Shr {
                            value: u,
                            by: 16,
                            signed: true,
                        })
                    } else {
                        s.mask(v, 0xffff)
                    }
                };
                let a16 = half(self, va, hi_a, signed_a);
                let b16 = half(self, vb, hi_b, signed_b);
                let mut p = self.b.node(Node::Imul(a16, b16));
                if psl {
                    p = self.b.node(Node::Shl(p, 16));
                }
                let cv = match mode {
                    0 => vc,
                    1 => self.mask(vc, 0xffff),
                    2 => self.b.node(Node::Shr {
                        value: vc,
                        by: 16,
                        signed: false,
                    }),
                    4 => {
                        let lo = self.mask(vb, 0xffff);
                        let sh = self.b.node(Node::Shl(lo, 16));
                        self.iadd(vc, sh)
                    }
                    m => return err(format!("xmad mode {m}")),
                };
                let mut r = self.iadd(p, cv);
                if mrg {
                    let lo = self.mask(r, 0xffff);
                    let bl = self.mask(vb, 0xffff);
                    let sh = self.b.node(Node::Shl(bl, 16));
                    r = self.b.node(Node::Or(lo, sh));
                }
                self.set(c, d, r)
            }
            Op::Lop {
                d,
                a,
                b,
                op,
                inv_a,
                inv_b,
                x,
                cc,
                p_out,
                p_mode,
            } => {
                if x || cc {
                    return err("lop x/cc");
                }
                let ones = self.b.i(u32::MAX);
                let mut va = self.r(a);
                if inv_a {
                    va = self.b.node(Node::Xor(va, ones))
                }
                let mut vb = self.src(b)?;
                if inv_b {
                    vb = self.b.node(Node::Xor(vb, ones))
                }
                let v = match op {
                    LogicOp::And => self.b.node(Node::And(va, vb)),
                    LogicOp::Or => self.b.node(Node::Or(va, vb)),
                    LogicOp::Xor => self.b.node(Node::Xor(va, vb)),
                    LogicOp::PassB => vb,
                };
                let zero = self.b.i(0);
                match p_mode {
                    1 => {
                        let t = self.b.i(1);
                        self.setp(c, p_out, t)
                    }
                    2 => {
                        let t = self.b.node(Node::Icmp {
                            cmp: Cmp::Eq,
                            signed: false,
                            a: v,
                            b: zero,
                        });
                        self.setp(c, p_out, t)
                    }
                    3 => {
                        let t = self.b.node(Node::Icmp {
                            cmp: Cmp::Ne,
                            signed: false,
                            a: v,
                            b: zero,
                        });
                        self.setp(c, p_out, t)
                    }
                    _ => {}
                }
                self.set(c, d, v)
            }
            Op::Lop3 {
                d,
                a,
                b,
                c: c3,
                lut,
                cc,
            } => {
                if cc {
                    return err("lop3 cc");
                }
                let (va, vb, vc) = (self.r(a), self.src(b)?, self.r(c3));
                let ones = self.b.i(u32::MAX);
                let mut acc = self.b.i(0);
                for i in 0..8u8 {
                    if lut & (1 << i) == 0 {
                        continue;
                    }
                    let pick = |s: &mut Self, bit: u8, v: Value| {
                        if i & bit != 0 {
                            v
                        } else {
                            s.b.node(Node::Xor(v, ones))
                        }
                    };
                    let x = pick(self, 4, va);
                    let y = pick(self, 2, vb);
                    let z = pick(self, 1, vc);
                    let t = self.b.node(Node::And(x, y));
                    let t = self.b.node(Node::And(t, z));
                    acc = self.b.node(Node::Or(acc, t));
                }
                self.set(c, d, acc)
            }
            Op::Shl { d, a, b, .. } => {
                let va = self.r(a);
                let vb = self.src(b)?;
                let Some(n) = self.b.lit(vb) else {
                    return err("shl by a register");
                };
                let v = if n >= 32 {
                    self.b.i(0)
                } else {
                    self.b.node(Node::Shl(va, n as u8))
                };
                self.set(c, d, v)
            }
            Op::Shr {
                d, a, b, signed, ..
            } => {
                let va = self.r(a);
                let vb = self.src(b)?;
                let Some(n) = self.b.lit(vb) else {
                    return err("shr by a register");
                };
                let v = self.b.node(Node::Shr {
                    value: va,
                    by: n.min(32) as u8,
                    signed,
                });
                self.set(c, d, v)
            }
            Op::Ald {
                d,
                base,
                offset,
                count,
                output,
            } => {
                if base != RZ || output {
                    return err("indexed or output ald");
                }
                for k in 0..u32::from(count) {
                    let at = offset + 4 * k;
                    let v = if at == 0x2fc {
                        self.b.node(Node::VertexId)
                    } else if (0x80..0x280).contains(&at) {
                        let slot = ((at - 0x80) / 16) as i32;
                        let comp = ((at - 0x80) % 16 / 4) as u8;
                        let Some(name) = self.attrs.get(&slot).cloned() else {
                            return err(format!("attribute slot {slot} not reflected"));
                        };
                        self.b.attr(&name, comp)
                    } else {
                        return err(format!("ald {at:#x}"));
                    };
                    self.set(c, d.wrapping_add(k as u8), v);
                }
            }
            Op::Ast {
                s,
                base,
                offset,
                count,
            } => {
                if base != RZ {
                    return err("indexed ast");
                }
                for k in 0..u32::from(count) {
                    let at = offset + 4 * k;
                    let o = if (0x70..0x80).contains(&at) {
                        Output::Position(((at - 0x70) / 4) as u8)
                    } else if (0x80..0x280).contains(&at) {
                        Output::Varying {
                            location: ((at - 0x80) / 16) as u8,
                            comp: ((at - 0x80) % 16 / 4) as u8,
                        }
                    } else {
                        return err(format!("ast {at:#x}"));
                    };
                    let v = self.r(s.wrapping_add(k as u8));
                    let undef = self.b.i(UNDEF);
                    let old = self.outs.get(&o).copied().unwrap_or(undef);
                    let n = self.b.sel(c, v, old);
                    self.outs.insert(o, n);
                }
            }
            Op::Ldc {
                d,
                base,
                bank,
                offset,
                bytes,
                ..
            } => {
                if bank == 1 {
                    return err("indexed literal bank");
                }
                let vb = self.r(base);
                for k in 0..(u32::from(bytes) / 4).max(1) {
                    let v = self.b.node(Node::CbufAt {
                        bank,
                        base: vb,
                        offset: offset + 4 * k as i32,
                    });
                    self.set(c, d.wrapping_add(k as u8), v);
                }
            }
            Op::Texs {
                d0,
                d1,
                a,
                b,
                handle,
                target,
                mask,
            } => {
                // As `interp` runs it: 2D fetches by sampler slot, components by write mask.
                use eff_wgpu::maxwell::decode::TexTarget;
                if handle < 8 || handle % 2 != 0 {
                    return err(format!("texture handle {handle}"));
                }
                let slot = ((handle - 8) / 2) as u8;
                let next = |r: u8| if r == RZ { RZ } else { r + 1 };
                let (u, v, lod) = match target {
                    TexTarget::D2 => (self.r(a), self.r(b), None),
                    TexTarget::D2LodZero => (self.r(a), self.r(b), Some(self.b.f(0.0))),
                    TexTarget::D2LodLevel => (self.r(a), self.r(next(a)), Some(self.r(b))),
                    other => return err(format!("texture target {other:?} in a vertex half")),
                };
                let t = self.b.node(Node::Tex {
                    slot,
                    u,
                    v,
                    lod,
                    layer: None,
                });
                const RG: [u8; 8] = [1, 2, 4, 8, 3, 9, 10, 12];
                const RGBA: [u8; 5] = [7, 11, 13, 14, 15];
                let comps = if d1 == RZ {
                    RG[mask as usize & 7]
                } else {
                    match RGBA.get(mask as usize) {
                        Some(m) => *m,
                        None => return err(format!("texture mask {mask}")),
                    }
                };
                let dests = [d0, next(d0), d1, next(d1)];
                let mut k = 0;
                for lane in 0..4u8 {
                    if comps >> lane & 1 != 0 {
                        let v = self.b.node(Node::Lane(t, lane));
                        self.set(c, dests[k], v);
                        k += 1;
                    }
                }
            }
            Op::Tmml { .. } => return err("texture level query in a vertex half"),
            Op::Ipa { .. } => return err("ipa in a vertex half"),
            Op::S2r { .. } => return err("s2r"),
            // DEPBAR waits on scoreboards: nothing for the lifted program.
            Op::Depbar => {}
            Op::Unknown(w) if (w >> 48) & 0xfff8 == 0xf0f0 => {}
            Op::Unknown(w) => return err(format!("unknown instruction {w:#018x}")),
        }
        Ok(())
    }

    fn cc(&mut self, cc: eff_wgpu::maxwell::decode::CcTest) -> Result<Value, String> {
        match cc.0 {
            15 => Ok(self.b.i(1)),
            0 => Ok(self.b.i(0)),
            // NE / NEU: zero flag clear; EQ / EQU: set.
            5 | 13 | 2 | 10 => {
                let Some(z) = self.cc_z else {
                    return err("condition code read before any write");
                };
                Ok(if matches!(cc.0, 5 | 13) {
                    self.b.not(z)
                } else {
                    z
                })
            }
            n => err(format!("condition test {n}")),
        }
    }
}

/// Round to nearest, ties to even (`F2F.RN` / `F2I.RN`), from IR floor and compares.
pub fn rint(b: &mut Builder, x: Value) -> Value {
    let f = b.floor(x);
    let d = b.sub(x, f);
    let one = b.f(1.0);
    let half = b.f(0.5);
    let up = b.add(f, one);
    let hf = b.mul(f, half);
    let hf = b.floor(hf);
    let two = b.f(2.0);
    let ev = b.mul(hf, two);
    let even = b.fcmp(Cmp::Eq, ev, f);
    let tie = b.sel(even, f, up);
    let gt = b.fcmp(Cmp::Gt, d, half);
    let lt = b.fcmp(Cmp::Lt, d, half);
    let r = b.sel(lt, f, tie);
    b.sel(gt, up, r)
}

/// Lift a vertex stage to IR. Attribute slots are named from the stage's reflection.
pub fn lift(stage: &Stage) -> Result<Program, String> {
    lift_with(stage, false)
}

/// [`lift`], and with `alive` the conditional exits (the dead / unborn particle cull) are
/// dropped: the program a live particle runs, for reading.
pub fn lift_with(stage: &Stage, alive: bool) -> Result<Program, String> {
    lift_opts(stage, alive, &BTreeMap::new())
}

/// [`lift_with`], with the constant-bank words in `consts` replaced by those literals (to read
/// one side of a runtime branch).
pub fn lift_opts(
    stage: &Stage,
    alive: bool,
    consts: &BTreeMap<(u8, u32), u32>,
) -> Result<Program, String> {
    let code = body(stage);
    let insts = decode_program(code);
    let mut b = Builder::new();
    let t = b.i(1);
    let f = b.i(0);
    let attrs = stage
        .reflection
        .inputs
        .iter()
        .map(|x| (x.slot, x.name.clone()))
        .collect();
    let mut l = Lifter {
        b,
        regs: vec![None; 256],
        preds: [f, f, f, f, f, f, f, t],
        cc_z: None,
        cur: t,
        pending: BTreeMap::new(),
        ssy: Vec::new(),
        outs: BTreeMap::new(),
        lits: stage.literals(),
        attrs,
        body: code,
        alive,
        consts,
    };
    for inst in &insts {
        l.step(inst)
            .map_err(|e| format!("{e} (at {:#x}: {inst})", inst.addr))?;
    }
    let mut b = l.b;
    for (o, v) in l.outs {
        b.out(o, v);
    }
    Ok(b.finish())
}
