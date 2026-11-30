//! Instruction selection: [`ir::Program`] to machine instructions on virtual registers.
//!
//! Literals, constant words and `Fneg`/`Fabs` produce no code of their own: they are folded into
//! the operand slots that can hold them (cbuf and immediate forms, negate/abs bits) and are only
//! moved into a register where a slot cannot take them, right before that use. Booleans live in
//! predicates; a word use gets `SEL d, RZ, 1, !p`, and a word used as a condition gets
//! `ISETP.NE`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::encode::{fits_f20, fits_s20, FMod};
use super::mir::{Bk, MOp, PRef, VRef, MI, PT_V};
use super::{Error, Kind};
use crate::ir::{self, Cmp, Node, Output, Program, Value};

/// A machine instruction on virtual registers.
pub type Vmi = MI<VRef, u32>;

/// What selection produced, before register allocation.
pub struct Selected {
    pub code: Vec<Vmi>,
    /// Width (1 or 2) of each vreg.
    pub widths: Vec<u8>,
    /// Physical register a vreg must take (pixel colour outputs).
    pub pins: Vec<Option<u8>>,
    pub preds: u32,
    /// IR node that owns each vpred (eager booleans), for the pressure fallback.
    pub pred_owner: Vec<Option<u32>>,
    pub literals: Vec<u32>,
    pub attributes: Vec<(String, u8)>,
    pub vertex_id: bool,
    pub banks: BTreeSet<u8>,
    pub samplers: BTreeSet<u8>,
    pub outputs: Vec<Output>,
    pub varyings_read: BTreeSet<(u8, u8)>,
    pub kills: bool,
}

/// Where a node's value is.
#[derive(Clone, Debug)]
enum Val {
    /// Not needed.
    Dead,
    Lit(u32),
    Cb(u8, u32),
    Reg(VRef),
    /// A boolean in a predicate.
    Cond(PRef<u32>),
    /// A boolean kept as a 0/1 word (predicate pressure fallback).
    CondWord(VRef),
    /// `Fneg` / `Fabs`: made from its operand at each use.
    Lazy,
    /// An input read again at each use.
    Load,
    /// Same value as another node (a select on a constant condition).
    Alias(Value),
    /// Texture fetch: register (vreg, sub) per lane.
    Tex([Option<VRef>; 4]),
}

/// A word source.
#[derive(Clone, Copy, Debug)]
enum Src {
    Lit(u32),
    Cb(u8, u32),
    Reg(VRef),
}

/// A float operand with its negate/abs folded.
#[derive(Clone, Copy, Debug)]
struct FOp {
    src: Src,
    m: FMod,
}

/// Generic attribute order the runtime fills (runtime.md 3); slots are given in this order.
const ATTR_ORDER: &[&str] = &[
    "sysPosAttr",
    "sysTexCoordAttr",
    "sysNormalAttr",
    "sysTangentAttr",
    "sysVertexColor0Attr",
    "sysLocalPosAttr",
    "sysLocalVecAttr",
    "sysLocalDiffAttr",
    "sysScaleAttr",
    "sysRandomAttr",
    "sysInitRotateAttr",
    "sysColor0Attr",
    "sysColor1Attr",
    "sysEmtMat0Attr",
    "sysEmtMat1Attr",
    "sysEmtMat2Attr",
    "sysEmitterPluginAttr0",
    "sysEmitterPluginAttr1",
    "sysEmitterPluginAttr2",
    "sysEmitterPluginAttr3",
    "sysEmitterPluginAttr4",
];

fn ftz(x: f32) -> f32 {
    ir::ftz(x)
}

/// A literal as a float op reads it, with modifiers applied.
fn fold_lit(bits: u32, m: FMod) -> u32 {
    if m == FMod::default() {
        return bits;
    }
    let mut x = ftz(f32::from_bits(bits));
    if m.abs {
        x = x.abs();
    }
    if m.neg {
        x = -x;
    }
    ftz(x).to_bits()
}

fn fcmp_code(c: Cmp) -> u8 {
    match c {
        Cmp::Lt => 1,
        Cmp::Eq => 2,
        Cmp::Le => 3,
        Cmp::Gt => 4,
        Cmp::Ge => 6,
        Cmp::Ne => 13, // NEU: true on NaN, as ir::eval
    }
}

fn icmp_code(c: Cmp) -> u8 {
    match c {
        Cmp::Lt => 1,
        Cmp::Eq => 2,
        Cmp::Le => 3,
        Cmp::Gt => 4,
        Cmp::Ne => 5,
        Cmp::Ge => 6,
    }
}

fn swap_cmp(c: Cmp) -> Cmp {
    match c {
        Cmp::Lt => Cmp::Gt,
        Cmp::Gt => Cmp::Lt,
        Cmp::Le => Cmp::Ge,
        Cmp::Ge => Cmp::Le,
        x => x,
    }
}

struct Isel<'a> {
    p: &'a Program,
    kind: Kind,
    word_held: &'a HashSet<u32>,
    code: Vec<Vmi>,
    widths: Vec<u8>,
    pins: Vec<Option<u8>>,
    preds: u32,
    pred_owner: Vec<Option<u32>>,
    val: Vec<Val>,
    lits: Vec<u32>,
    attrs: BTreeMap<String, u8>,
    vertex_id: bool,
    banks: BTreeSet<u8>,
    samplers: BTreeSet<u8>,
    varyings: BTreeSet<(u8, u8)>,
    kills: bool,
    rcpw: Option<VRef>,
    cur: u32,
    remat: bool,
}

const PT: PRef<u32> = PRef {
    p: PT_V,
    not: false,
};

fn inst(op: MOp) -> Vmi {
    MI {
        op,
        d: [VRef::Z; 2],
        s: [VRef::Z; 3],
        pd: [PT_V; 2],
        ps: [PT; 2],
        guard: PT,
    }
}

impl<'a> Isel<'a> {
    fn vreg(&mut self, width: u8) -> VRef {
        self.widths.push(width);
        self.pins.push(None);
        VRef {
            v: self.widths.len() as u32 - 1,
            sub: 0,
        }
    }
    fn vpred(&mut self, owner: Option<u32>) -> u32 {
        self.preds += 1;
        self.pred_owner.push(owner);
        self.preds - 1
    }
    fn emit(&mut self, mi: Vmi) {
        self.code.push(mi);
    }
    fn lit_slot(&mut self, bits: u32) -> (u8, u32) {
        let i = match self.lits.iter().position(|&x| x == bits) {
            Some(i) => i,
            None => {
                self.lits.push(bits);
                self.lits.len() - 1
            }
        };
        (1, 4 * i as u32)
    }
    fn cb(&mut self, bank: u8, off: u32) -> Bk {
        if bank != 1 {
            self.banks.insert(bank);
        }
        Bk::C(bank, off)
    }

    fn resolve(&self, mut v: Value) -> Value {
        while let Val::Alias(t) = self.val[v.0 as usize] {
            v = t;
        }
        v
    }

    /// The exact word of `v`.
    fn word(&mut self, v: Value) -> Result<Src, Error> {
        let v = self.resolve(v);
        Ok(match self.val[v.0 as usize].clone() {
            Val::Lit(x) => Src::Lit(x),
            Val::Cb(k, o) => Src::Cb(k, o),
            Val::Reg(r) | Val::CondWord(r) => Src::Reg(r),
            Val::Cond(p) => {
                if p.p == PT_V {
                    Src::Lit(u32::from(!p.not))
                } else {
                    let d = self.vreg(1);
                    let mut mi = inst(MOp::Sel(Bk::I(1)));
                    mi.d[0] = d;
                    mi.ps[0] = PRef {
                        p: p.p,
                        not: !p.not,
                    };
                    self.emit(mi);
                    Src::Reg(d)
                }
            }
            Val::Lazy => {
                let f = self.fop(v)?;
                Src::Reg(self.fmat(f)?)
            }
            Val::Tex(_) => Src::Lit(0),
            Val::Load => Src::Reg(self.load(v.0 as usize)?),
            Val::Dead | Val::Alias(_) => {
                return Err(Error::Internal(format!("node {} has no value", v.0)))
            }
        })
    }

    /// `v` as a float operand: Fneg/Fabs peeled into modifiers.
    fn fop(&mut self, v: Value) -> Result<FOp, Error> {
        let v = self.resolve(v);
        match self.p.nodes[v.0 as usize] {
            Node::Fneg(x) if matches!(self.val[v.0 as usize], Val::Lazy) => {
                let f = self.fop(x)?;
                Ok(FOp {
                    src: f.src,
                    m: FMod {
                        neg: !f.m.neg,
                        abs: f.m.abs,
                    },
                })
            }
            Node::Fabs(x) if matches!(self.val[v.0 as usize], Val::Lazy) => {
                let f = self.fop(x)?;
                Ok(FOp {
                    src: f.src,
                    m: FMod {
                        neg: false,
                        abs: true,
                    },
                })
            }
            _ => Ok(FOp {
                src: self.word(v)?,
                m: FMod::default(),
            }),
        }
    }

    /// A register holding `s`.
    fn reg(&mut self, s: Src) -> VRef {
        match s {
            Src::Reg(r) => r,
            Src::Lit(0) => VRef::Z,
            Src::Lit(x) => {
                let d = self.vreg(1);
                let mut mi = inst(MOp::Mov32i(x));
                mi.d[0] = d;
                self.emit(mi);
                d
            }
            Src::Cb(k, o) => {
                let d = self.vreg(1);
                let b = self.cb(k, o);
                let mut mi = inst(MOp::Mov(b));
                mi.d[0] = d;
                self.emit(mi);
                d
            }
        }
    }

    /// Move `s` into an existing register (a pinned output or a pair half).
    fn mov_to(&mut self, d: VRef, s: Src) {
        let mut mi = match s {
            Src::Reg(r) => {
                let mut mi = inst(MOp::Mov(Bk::R));
                mi.s[1] = r;
                mi
            }
            Src::Lit(x) => inst(MOp::Mov32i(x)),
            Src::Cb(k, o) => {
                let b = self.cb(k, o);
                inst(MOp::Mov(b))
            }
        };
        mi.d[0] = d;
        self.emit(mi);
    }

    /// A register holding the float value of `f` (modifiers applied).
    fn fmat(&mut self, f: FOp) -> Result<VRef, Error> {
        if f.m == FMod::default() {
            return Ok(self.reg(f.src));
        }
        if let Src::Lit(x) = f.src {
            return Ok(self.reg(Src::Lit(fold_lit(x, f.m))));
        }
        // d = mod(x) + (-0): exact, keeps the sign of zero.
        let d = self.vreg(1);
        let negz = FMod {
            neg: true,
            abs: false,
        };
        let mut mi = match f.src {
            Src::Reg(r) => {
                let mut mi = inst(MOp::Fadd {
                    b: Bk::R,
                    ma: f.m,
                    mb: negz,
                    sat: false,
                });
                mi.s[0] = r;
                mi.s[1] = VRef::Z;
                mi
            }
            Src::Cb(k, o) => {
                let b = self.cb(k, o);
                let mut mi = inst(MOp::Fadd {
                    b,
                    ma: negz,
                    mb: f.m,
                    sat: false,
                });
                mi.s[0] = VRef::Z;
                mi
            }
            Src::Lit(_) => unreachable!(),
        };
        mi.d[0] = d;
        self.emit(mi);
        Ok(d)
    }

    /// Operand A of a float op that takes modifiers on A.
    fn fa(&mut self, f: FOp) -> (VRef, FMod) {
        match f.src {
            Src::Lit(x) => (self.reg(Src::Lit(fold_lit(x, f.m))), FMod::default()),
            s => (self.reg(s), f.m),
        }
    }

    /// Operand B of a float op: (kind, register, modifiers). `imm32`: the op has a 32-bit
    /// immediate form, chosen by returning `Bk::I` with `long` true.
    fn fb(&mut self, f: FOp, imm32: bool) -> (Bk, VRef, FMod, bool) {
        match f.src {
            Src::Reg(r) => (Bk::R, r, f.m, false),
            Src::Cb(k, o) => {
                let b = self.cb(k, o);
                (b, VRef::Z, f.m, false)
            }
            Src::Lit(x) => {
                let x = fold_lit(x, f.m);
                if x & 0x7fff_ffff == 0 {
                    // +-0: RZ with the sign as a negate.
                    (
                        Bk::R,
                        VRef::Z,
                        FMod {
                            neg: x != 0,
                            abs: false,
                        },
                        false,
                    )
                } else if fits_f20(x) {
                    (Bk::I(x), VRef::Z, FMod::default(), false)
                } else if imm32 {
                    (Bk::I(x), VRef::Z, FMod::default(), true)
                } else {
                    let (k, o) = self.lit_slot(x);
                    (Bk::C(k, o), VRef::Z, FMod::default(), false)
                }
            }
        }
    }

    /// Operand B of an integer op: `imm` 0 none, 20 (signed 20-bit), 32 (32I form).
    fn ib(&mut self, s: Src, imm: u8) -> (Bk, VRef, bool) {
        match s {
            Src::Reg(r) => (Bk::R, r, false),
            Src::Lit(0) => (Bk::R, VRef::Z, false),
            Src::Cb(k, o) => {
                let b = self.cb(k, o);
                (b, VRef::Z, false)
            }
            Src::Lit(x) => {
                if imm == 32 {
                    (Bk::I(x), VRef::Z, true)
                } else if imm == 20 && fits_s20(x) {
                    (Bk::I(x), VRef::Z, false)
                } else {
                    let (k, o) = self.lit_slot(x);
                    (Bk::C(k, o), VRef::Z, false)
                }
            }
        }
    }

    /// `v` as a condition.
    fn cond(&mut self, v: Value) -> Result<PRef<u32>, Error> {
        let v = self.resolve(v);
        match self.val[v.0 as usize].clone() {
            Val::Cond(p) => return Ok(p),
            Val::Lit(x) => {
                return Ok(PRef {
                    p: PT_V,
                    not: x == 0,
                })
            }
            _ => {}
        }
        let s = self.word(v)?;
        let p = self.vpred(None);
        let mut mi = match s {
            Src::Cb(k, o) => {
                let b = self.cb(k, o);
                inst(MOp::Isetp {
                    b,
                    cmp: 5,
                    signed: false,
                })
            }
            s => {
                let r = self.reg(s);
                let mut mi = inst(MOp::Isetp {
                    b: Bk::R,
                    cmp: 5,
                    signed: false,
                });
                mi.s[0] = r;
                mi.s[1] = VRef::Z;
                mi
            }
        };
        if matches!(mi.op, MOp::Isetp { b: Bk::C(..), .. }) {
            mi.s[0] = VRef::Z;
        }
        mi.pd[0] = p;
        self.emit(mi);
        Ok(PRef { p, not: false })
    }

    fn is_reg(&self, s: &Src) -> bool {
        matches!(s, Src::Reg(_))
    }

    fn set(&mut self, v: Val) {
        self.val[self.cur as usize] = v;
    }

    fn new_d(&mut self) -> VRef {
        let d = self.vreg(1);
        self.set(Val::Reg(d));
        d
    }

    /// A boolean result in predicate `p`: kept there, or as a word under pressure.
    fn set_cond(&mut self, p: u32) {
        if self.word_held.contains(&self.cur) {
            self.val[self.cur as usize] = Val::Cond(PRef { p, not: false });
            let Src::Reg(r) = self.word(Value(self.cur)).unwrap() else {
                unreachable!()
            };
            self.set(Val::CondWord(r));
        } else {
            self.set(Val::Cond(PRef { p, not: false }));
        }
    }

    /// Emit the read of input node `i` (attribute, vertex id, varying) into a new register.
    fn load(&mut self, i: usize) -> Result<VRef, Error> {
        let d = self.vreg(1);
        let mi = match self.p.nodes[i].clone() {
            Node::Attr { name, comp } => {
                if self.kind != Kind::Vertex {
                    return Err(Error::WrongStage("attribute read in a pixel half".into()));
                }
                if comp > 3 {
                    return Err(Error::Unsupported(format!("attribute component {comp}")));
                }
                let n = self.attrs.len() as u8;
                let slot = *self.attrs.entry(name).or_insert(n);
                // slots are renumbered after selection; the first-use index stands in for now
                inst(MOp::Ald(0x80 + 16 * u32::from(slot) + 4 * u32::from(comp)))
            }
            Node::VertexId => {
                if self.kind != Kind::Vertex {
                    return Err(Error::WrongStage("vertex id in a pixel half".into()));
                }
                self.vertex_id = true;
                inst(MOp::Ald(0x2fc))
            }
            Node::Varying { location, comp } => {
                if self.kind != Kind::Pixel {
                    return Err(Error::WrongStage("varying read in a vertex half".into()));
                }
                if location >= 32 || comp > 3 {
                    return Err(Error::Unsupported(format!("varying {location}.{comp}")));
                }
                self.varyings.insert((location, comp));
                let mut mi = inst(MOp::Ipa {
                    attr: 0x80 + 16 * u32::from(location) + 4 * u32::from(comp),
                    pass: false,
                });
                mi.s[1] = self.rcpw.expect("position W read first");
                mi
            }
            _ => unreachable!(),
        };
        let mut mi = mi;
        mi.d[0] = d;
        self.emit(mi);
        Ok(d)
    }

    fn lower_node(&mut self, i: usize, lanes: &[BTreeSet<u8>]) -> Result<(), Error> {
        self.cur = i as u32;
        let node = self.p.nodes[i].clone();
        match node {
            Node::F(x) => self.set(Val::Lit(x.to_bits())),
            Node::I(x) => self.set(Val::Lit(x)),
            Node::Cbuf { bank, offset } => {
                if offset % 4 == 0 && offset < 0x10000 {
                    self.set(Val::Cb(bank, offset));
                } else if offset < 0x8000 {
                    self.banks.insert(bank);
                    let d = self.new_d();
                    let mut mi = inst(MOp::Ldc {
                        bank,
                        off: offset as i32,
                    });
                    mi.d[0] = d;
                    self.emit(mi);
                } else {
                    return Err(Error::Unsupported(format!("constant offset {offset:#x}")));
                }
            }
            Node::CbufAt { bank, base, offset } => {
                self.banks.insert(bank);
                let b = self.word(base)?;
                let mut rb = self.reg(b);
                let mut off = offset;
                if !(-0x8000..0x8000).contains(&offset) {
                    let t = self.vreg(1);
                    let mut mi = inst(MOp::Iadd32i(offset as u32));
                    mi.d[0] = t;
                    mi.s[0] = rb;
                    self.emit(mi);
                    rb = t;
                    off = 0;
                }
                let d = self.new_d();
                let mut mi = inst(MOp::Ldc { bank, off });
                mi.d[0] = d;
                mi.s[0] = rb;
                self.emit(mi);
            }
            Node::Attr { .. } | Node::VertexId | Node::Varying { .. } => {
                if self.remat {
                    // re-read at each use (register pressure)
                    self.set(Val::Load);
                } else {
                    let d = self.load(i)?;
                    self.set(Val::Reg(d));
                }
            }
            Node::Fadd(a, b) | Node::Fmin(a, b) | Node::Fmax(a, b) => {
                let (mut fa, mut fb) = (self.fop(a)?, self.fop(b)?);
                let is_add = matches!(node, Node::Fadd(..));
                // min/max keep their operand order (which zero or NaN wins is order-dependent)
                if is_add && !self.is_reg(&fa.src) && self.is_reg(&fb.src) {
                    std::mem::swap(&mut fa, &mut fb);
                }
                let (ra, ma) = self.fa(fa);
                let (bk, rb, mb, long) = self.fb(fb, is_add);
                let d = self.new_d();
                let mut mi = match (&node, long) {
                    (Node::Fadd(..), true) => {
                        let Bk::I(v) = bk else { unreachable!() };
                        inst(MOp::Fadd32i { v, ma, mb })
                    }
                    (Node::Fadd(..), false) => inst(MOp::Fadd {
                        b: bk,
                        ma,
                        mb,
                        sat: false,
                    }),
                    (Node::Fmin(..), _) => inst(MOp::Fmnmx {
                        b: bk,
                        ma,
                        mb,
                        max: false,
                    }),
                    _ => inst(MOp::Fmnmx {
                        b: bk,
                        ma,
                        mb,
                        max: true,
                    }),
                };
                mi.d[0] = d;
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
            }
            Node::Fmul(a, b) => {
                let (mut fa, mut fb) = (self.fop(a)?, self.fop(b)?);
                // FMUL has no abs: such an operand is made in a register first.
                if fa.m.abs {
                    fa = FOp {
                        src: Src::Reg(self.fmat(fa)?),
                        m: FMod::default(),
                    };
                }
                if fb.m.abs {
                    fb = FOp {
                        src: Src::Reg(self.fmat(fb)?),
                        m: FMod::default(),
                    };
                }
                if !self.is_reg(&fa.src) && self.is_reg(&fb.src) {
                    std::mem::swap(&mut fa, &mut fb);
                }
                let neg = fa.m.neg ^ fb.m.neg;
                let ra = self.reg(fa.src);
                let (bk, rb, mb, long) = self.fb(
                    FOp {
                        src: fb.src,
                        m: FMod { neg, abs: false },
                    },
                    true,
                );
                let d = self.new_d();
                let mut mi = if long {
                    let Bk::I(v) = bk else { unreachable!() };
                    inst(MOp::Fmul32i(v))
                } else {
                    inst(MOp::Fmul { b: bk, neg: mb.neg })
                };
                mi.d[0] = d;
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
            }
            Node::Ffma(a, b, c) => {
                let (mut fa, mut fb, mut fc) = (self.fop(a)?, self.fop(b)?, self.fop(c)?);
                if fa.m.abs {
                    fa = FOp {
                        src: Src::Reg(self.fmat(fa)?),
                        m: FMod::default(),
                    };
                }
                if fb.m.abs {
                    fb = FOp {
                        src: Src::Reg(self.fmat(fb)?),
                        m: FMod::default(),
                    };
                }
                if fc.m.abs {
                    fc = FOp {
                        src: Src::Reg(self.fmat(fc)?),
                        m: FMod::default(),
                    };
                }
                if !self.is_reg(&fa.src) && self.is_reg(&fb.src) {
                    std::mem::swap(&mut fa, &mut fb);
                }
                let neg_b = fa.m.neg ^ fb.m.neg;
                let ra = self.reg(fa.src);
                let d;
                let mut mi;
                if !self.is_reg(&fc.src) && self.is_reg(&fb.src) {
                    // rc form: B register, C constant (a literal goes to c1)
                    let rb = self.reg(fb.src);
                    let (k, o) = match fc.src {
                        Src::Cb(k, o) => {
                            self.cb(k, o);
                            (k, o)
                        }
                        Src::Lit(x) if x & 0x7fff_ffff == 0 => {
                            // c = +-0: RZ
                            d = self.new_d();
                            mi = inst(MOp::Ffma {
                                b: Bk::R,
                                c: None,
                                neg_b,
                                neg_c: fc.m.neg ^ (x != 0),
                            });
                            mi.d[0] = d;
                            mi.s = [ra, rb, VRef::Z];
                            self.emit(mi);
                            return Ok(());
                        }
                        Src::Lit(x) => self.lit_slot(fold_lit(
                            x,
                            FMod {
                                neg: fc.m.neg,
                                abs: false,
                            },
                        )),
                        Src::Reg(_) => unreachable!(),
                    };
                    let neg_c = matches!(fc.src, Src::Cb(..)) && fc.m.neg;
                    d = self.new_d();
                    mi = inst(MOp::Ffma {
                        b: Bk::R,
                        c: Some((k, o)),
                        neg_b,
                        neg_c,
                    });
                    mi.s = [ra, rb, VRef::Z];
                } else {
                    let rc = self.reg(fc.src);
                    let (bk, rb, mb, _) = self.fb(
                        FOp {
                            src: fb.src,
                            m: FMod {
                                neg: neg_b,
                                abs: false,
                            },
                        },
                        false,
                    );
                    d = self.new_d();
                    mi = inst(MOp::Ffma {
                        b: bk,
                        c: None,
                        neg_b: mb.neg,
                        neg_c: fc.m.neg,
                    });
                    mi.s = [ra, rb, rc];
                }
                mi.d[0] = d;
                self.emit(mi);
            }
            Node::Fneg(_) | Node::Fabs(_) => self.set(Val::Lazy),
            Node::Sat(a) => {
                let f = self.fop(a)?;
                let (ra, ma) = self.fa(f);
                let d = self.new_d();
                let mut mi = inst(MOp::Fadd {
                    b: Bk::R,
                    ma,
                    mb: FMod {
                        neg: true,
                        abs: false,
                    },
                    sat: true,
                });
                mi.d[0] = d;
                mi.s[0] = ra;
                self.emit(mi);
            }
            Node::Rcp(a)
            | Node::Rsq(a)
            | Node::Sqrt(a)
            | Node::Lg2(a)
            | Node::Sin(a)
            | Node::Cos(a)
            | Node::Ex2(a) => {
                let f = self.fop(a)?;
                let (mut ra, mut m) = self.fa(f);
                let op = match node {
                    Node::Cos(_) => 0,
                    Node::Sin(_) => 1,
                    Node::Ex2(_) => 2,
                    Node::Lg2(_) => 3,
                    Node::Rcp(_) => 4,
                    Node::Rsq(_) => 5,
                    _ => 8,
                };
                if op <= 2 {
                    // range reduction first, as NVIDIA emits
                    let t = self.vreg(1);
                    let mut mi = inst(MOp::Rro { m, ex2: op == 2 });
                    mi.d[0] = t;
                    mi.s[0] = ra;
                    self.emit(mi);
                    ra = t;
                    m = FMod::default();
                }
                let d = self.new_d();
                let mut mi = inst(MOp::Mufu { op, m });
                mi.d[0] = d;
                mi.s[0] = ra;
                self.emit(mi);
            }
            Node::Floor(a) | Node::Trunc(a) | Node::F2I { value: a, .. } => {
                let f = self.fop(a)?;
                let (ra, m) = self.fa(f);
                let d = self.new_d();
                let mut mi = match node {
                    Node::Floor(_) => inst(MOp::F2f { m, round: 1 }),
                    Node::Trunc(_) => inst(MOp::F2f { m, round: 3 }),
                    Node::F2I { signed, .. } => inst(MOp::F2i { m, signed }),
                    _ => unreachable!(),
                };
                mi.d[0] = d;
                mi.s[0] = ra;
                self.emit(mi);
            }
            Node::I2F { value, signed } => {
                let s = self.word(value)?;
                let ra = self.reg(s);
                let d = self.new_d();
                let mut mi = inst(MOp::I2f { signed });
                mi.d[0] = d;
                mi.s[0] = ra;
                self.emit(mi);
            }
            Node::Iadd(a, b) | Node::And(a, b) | Node::Or(a, b) | Node::Xor(a, b) => {
                let (mut sa, mut sb) = (self.word(a)?, self.word(b)?);
                if !self.is_reg(&sa) && self.is_reg(&sb) {
                    std::mem::swap(&mut sa, &mut sb);
                }
                let ra = self.reg(sa);
                let (bk, rb, long) = self.ib(sb, 32);
                let d = self.new_d();
                let lop = match node {
                    Node::And(..) => 0,
                    Node::Or(..) => 1,
                    Node::Xor(..) => 2,
                    _ => 9,
                };
                let mut mi = match (lop, bk, long) {
                    (9, Bk::I(v), true) => inst(MOp::Iadd32i(v)),
                    (9, b, _) => inst(MOp::Iadd(b)),
                    (op, Bk::I(v), true) => inst(MOp::Lop32i { v, op }),
                    (op, b, _) => inst(MOp::Lop { b, op }),
                };
                mi.d[0] = d;
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
            }
            Node::Imul(a, b) => {
                let (sa, sb) = (self.word(a)?, self.word(b)?);
                let ra = self.reg(sa);
                let rb = self.reg(sb);
                // NVIDIA's 32-bit multiply: lo*lo, merged lo*hi, then hi*hi<<16 + carries.
                let t1 = self.vreg(1);
                let t2 = self.vreg(1);
                let x = |hi_a, hi_b, cbcc, psl, mrg| MOp::Xmad {
                    hi_a,
                    hi_b,
                    cbcc,
                    psl,
                    mrg,
                };
                let mut m1 = inst(x(false, false, false, false, false));
                m1.d[0] = t1;
                m1.s = [ra, rb, VRef::Z];
                self.emit(m1);
                let mut m2 = inst(x(false, true, false, false, true));
                m2.d[0] = t2;
                m2.s = [ra, rb, VRef::Z];
                self.emit(m2);
                let d = self.new_d();
                let mut m3 = inst(x(true, true, true, true, false));
                m3.d[0] = d;
                m3.s = [ra, t2, t1];
                self.emit(m3);
            }
            Node::Shl(a, n)
            | Node::Shr {
                value: a, by: n, ..
            } => {
                let signed = matches!(node, Node::Shr { signed: true, .. });
                let s = self.word(a)?;
                let ra = self.reg(s);
                let d = self.new_d();
                let op = match node {
                    Node::Shl(..) if n >= 32 => MOp::Mov(Bk::R),
                    Node::Shl(..) => MOp::Shl(n),
                    _ if n >= 32 && !signed => MOp::Mov(Bk::R),
                    _ => MOp::Shr {
                        n: n.min(31),
                        signed,
                    },
                };
                let mut mi = inst(op);
                mi.d[0] = d;
                if !matches!(op, MOp::Mov(_)) {
                    mi.s[0] = ra;
                }
                self.emit(mi);
            }
            Node::Fcmp(cmp, a, b) => {
                let (mut fa, mut fb) = (self.fop(a)?, self.fop(b)?);
                let mut cmp = cmp;
                if !self.is_reg(&fa.src) && self.is_reg(&fb.src) {
                    std::mem::swap(&mut fa, &mut fb);
                    cmp = swap_cmp(cmp);
                }
                let (ra, ma) = self.fa(fa);
                let (bk, rb, mb, _) = self.fb(fb, false);
                let p = self.vpred(Some(self.cur));
                let mut mi = inst(MOp::Fsetp {
                    b: bk,
                    ma,
                    mb,
                    cmp: fcmp_code(cmp),
                });
                mi.pd[0] = p;
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
                self.set_cond(p);
            }
            Node::Icmp { cmp, signed, a, b } => {
                let (mut sa, mut sb) = (self.word(a)?, self.word(b)?);
                let mut cmp = cmp;
                if !self.is_reg(&sa) && self.is_reg(&sb) {
                    std::mem::swap(&mut sa, &mut sb);
                    cmp = swap_cmp(cmp);
                }
                let ra = self.reg(sa);
                let (bk, rb, _) = self.ib(sb, 20);
                let p = self.vpred(Some(self.cur));
                let mut mi = inst(MOp::Isetp {
                    b: bk,
                    cmp: icmp_code(cmp),
                    signed,
                });
                mi.pd[0] = p;
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
                self.set_cond(p);
            }
            Node::Not(a) => {
                let c = self.cond(a)?;
                let c = PRef {
                    p: c.p,
                    not: !c.not,
                };
                if self.word_held.contains(&self.cur) && c.p != PT_V {
                    self.set(Val::Cond(c));
                    let Src::Reg(r) = self.word(Value(self.cur))? else {
                        unreachable!()
                    };
                    self.set(Val::CondWord(r));
                } else {
                    self.set(Val::Cond(c));
                }
            }
            Node::BoolAnd(a, b) | Node::BoolOr(a, b) => {
                let or = matches!(node, Node::BoolOr(..));
                let (ca, cb) = (self.cond(a)?, self.cond(b)?);
                let p = self.vpred(Some(self.cur));
                let mut mi = inst(MOp::Psetp);
                if or {
                    // a | b = !(!a & !b): the PSETP's second result
                    mi.ps = [
                        PRef {
                            p: ca.p,
                            not: !ca.not,
                        },
                        PRef {
                            p: cb.p,
                            not: !cb.not,
                        },
                    ];
                    mi.pd[1] = p;
                } else {
                    mi.ps = [ca, cb];
                    mi.pd[0] = p;
                }
                self.emit(mi);
                self.set_cond(p);
            }
            Node::Select { cond, a, b } => {
                let c = self.cond(cond)?;
                if c.p == PT_V {
                    self.set(Val::Alias(if c.not { b } else { a }));
                    return Ok(());
                }
                if self.resolve(a) == self.resolve(b) {
                    self.set(Val::Alias(a));
                    return Ok(());
                }
                let (mut sa, mut sb) = (self.word(a)?, self.word(b)?);
                let mut c = c;
                if !self.is_reg(&sa) && self.is_reg(&sb) {
                    std::mem::swap(&mut sa, &mut sb);
                    c.not = !c.not;
                }
                let ra = self.reg(sa);
                let (bk, rb, _) = self.ib(sb, 20);
                let d = self.new_d();
                let mut mi = inst(MOp::Sel(bk));
                mi.d[0] = d;
                mi.s[0] = ra;
                mi.s[1] = rb;
                mi.ps[0] = c;
                self.emit(mi);
            }
            Node::Tex {
                slot,
                u,
                v,
                lod,
                layer,
            } => {
                if slot > 4 {
                    return Err(Error::Unsupported(format!("sampler slot {slot}")));
                }
                self.samplers.insert(slot);
                let used: Vec<u8> = lanes[i].iter().copied().collect();
                // mask and where each lane lands (isa.md 4.4): (mask, d1 used, lane order)
                let (mask, two, order): (u8, bool, &[u8]) = match used.as_slice() {
                    [l] => (*l, false, &[0, 1, 2, 3][*l as usize..*l as usize + 1]),
                    [0, 1] => (4, false, &[0, 1]),
                    [0, 3] => (5, false, &[0, 3]),
                    [1, 3] => (6, false, &[1, 3]),
                    [2, 3] => (7, false, &[2, 3]),
                    [0, 2] | [0, 2, 3] => (2, true, &[0, 2, 3]),
                    [1, 2] | [1, 2, 3] => (3, true, &[1, 2, 3]),
                    [0, 1, 2] => (0, true, &[0, 1, 2]),
                    [0, 1, 3] => (1, true, &[0, 1, 3]),
                    _ => (4, true, &[0, 1, 2, 3]),
                };
                let n = order.len() as u8;
                let w0 = n.min(2);
                let w1 = n.saturating_sub(2);
                let g0 = self.vreg(w0);
                let g1 = if two { self.vreg(w1) } else { VRef::Z };
                let mut regs = [None; 4];
                for (k, &l) in order.iter().enumerate() {
                    regs[l as usize] = Some(if k < 2 {
                        VRef {
                            v: g0.v,
                            sub: k as u8,
                        }
                    } else {
                        VRef {
                            v: g1.v,
                            sub: k as u8 - 2,
                        }
                    });
                }
                let lod_src = match lod {
                    Some(l) => Some(self.word(l)?),
                    None => None,
                };
                let target = match (lod_src, self.kind, layer.is_some()) {
                    (None, Kind::Pixel, false) => 1,
                    (None, Kind::Vertex, false) | (Some(Src::Lit(0)), _, false) => 2,
                    (_, _, false) => 3,
                    // 2D arrays: implicit level (pixel halves) or level 0
                    (None, Kind::Pixel, true) => 7,
                    (None, Kind::Vertex, true) | (Some(Src::Lit(0)), _, true) => 8,
                    (_, _, true) => {
                        return Err(Error::Unsupported(
                            "an array texture fetch at an explicit level".into(),
                        ))
                    }
                };
                let (ra, rb) = if let Some(layer) = layer {
                    // layer in a[15:0], u in a + 1, v in b (isa.md 4.4)
                    let pair = self.vreg(2);
                    let sl = self.word(layer)?;
                    let su = self.word(u)?;
                    self.mov_to(pair, sl);
                    self.mov_to(VRef { v: pair.v, sub: 1 }, su);
                    let sv = self.word(v)?;
                    (pair, self.reg(sv))
                } else if target == 3 {
                    let pair = self.vreg(2);
                    let su = self.word(u)?;
                    let sv = self.word(v)?;
                    self.mov_to(pair, su);
                    self.mov_to(VRef { v: pair.v, sub: 1 }, sv);
                    let rl = self.reg(lod_src.unwrap());
                    (pair, rl)
                } else {
                    let su = self.word(u)?;
                    let ra = self.reg(su);
                    let sv = self.word(v)?;
                    (ra, self.reg(sv))
                };
                let mut mi = inst(MOp::Texs {
                    handle: 8 + 2 * u32::from(slot),
                    target,
                    mask,
                    w0,
                    w1,
                });
                mi.d = [g0, g1];
                mi.s[0] = ra;
                mi.s[1] = rb;
                self.emit(mi);
                self.set(Val::Tex(regs));
            }
            Node::TexLod { slot, u, v } => {
                if self.kind != Kind::Pixel {
                    return Err(Error::WrongStage("level query in a vertex half".into()));
                }
                if slot > 4 {
                    return Err(Error::Unsupported(format!("sampler slot {slot}")));
                }
                self.samplers.insert(slot);
                let pair = self.vreg(2);
                let su = self.word(u)?;
                let sv = self.word(v)?;
                self.mov_to(pair, su);
                self.mov_to(VRef { v: pair.v, sub: 1 }, sv);
                let d = self.new_d();
                let mut mi = inst(MOp::Tmml {
                    handle: 8 + 2 * u32::from(slot),
                });
                mi.d[0] = d;
                mi.s[0] = pair;
                self.emit(mi);
            }
            Node::Lane(t, lane) => {
                let t = self.resolve(t);
                let Val::Tex(regs) = self.val[t.0 as usize] else {
                    return Err(Error::Unsupported(
                        "lane of something other than a texture fetch".into(),
                    ));
                };
                let r = regs[usize::from(lane & 3)]
                    .ok_or_else(|| Error::Internal("lane not fetched".into()))?;
                self.set(Val::Reg(r));
            }
            Node::Kill(c) => {
                if self.kind != Kind::Pixel {
                    return Err(Error::WrongStage("kill in a vertex half".into()));
                }
                let c = self.cond(c)?;
                self.set(Val::Lit(0));
                if c.p == PT_V && c.not {
                    return Ok(());
                }
                self.kills = true;
                let mut mi = inst(MOp::Kil);
                mi.guard = c;
                self.emit(mi);
            }
        }
        Ok(())
    }

    /// Store vertex outputs `outs`, all the value `v`.
    fn store(&mut self, outs: &[Output], v: Value) -> Result<(), Error> {
        let s = self.word(v)?;
        let r = self.reg(s);
        for &o in outs {
            self.store_reg(o, r)?;
        }
        Ok(())
    }

    fn store_reg(&mut self, o: Output, r: VRef) -> Result<(), Error> {
        let off = match o {
            Output::Position(c) if c < 4 => 0x70 + 4 * u32::from(c),
            Output::Varying { location, comp } if location < 32 && comp < 4 => {
                0x80 + 16 * u32::from(location) + 4 * u32::from(comp)
            }
            Output::Color(_) => {
                return Err(Error::WrongStage("colour output in a vertex half".into()))
            }
            _ => return Err(Error::Unsupported(format!("output {o:?}"))),
        };
        let mut mi = inst(MOp::Ast(off));
        mi.s[0] = r;
        self.emit(mi);
        Ok(())
    }
}

/// The values a node reads.
fn operands(n: &Node) -> Vec<Value> {
    match n {
        Node::F(_)
        | Node::I(_)
        | Node::Cbuf { .. }
        | Node::Attr { .. }
        | Node::VertexId
        | Node::Varying { .. } => vec![],
        Node::CbufAt { base, .. } => vec![*base],
        Node::Fadd(a, b)
        | Node::Fmul(a, b)
        | Node::Fmin(a, b)
        | Node::Fmax(a, b)
        | Node::Iadd(a, b)
        | Node::Imul(a, b)
        | Node::And(a, b)
        | Node::Or(a, b)
        | Node::Xor(a, b)
        | Node::Fcmp(_, a, b)
        | Node::BoolAnd(a, b)
        | Node::BoolOr(a, b)
        | Node::Icmp { a, b, .. } => vec![*a, *b],
        Node::Ffma(a, b, c) => vec![*a, *b, *c],
        Node::Select { cond, a, b } => vec![*cond, *a, *b],
        Node::Fneg(a)
        | Node::Fabs(a)
        | Node::Sat(a)
        | Node::Rcp(a)
        | Node::Rsq(a)
        | Node::Sqrt(a)
        | Node::Sin(a)
        | Node::Cos(a)
        | Node::Ex2(a)
        | Node::Lg2(a)
        | Node::Floor(a)
        | Node::Trunc(a)
        | Node::Not(a)
        | Node::Kill(a)
        | Node::Shl(a, _)
        | Node::Lane(a, _) => vec![*a],
        Node::F2I { value, .. } | Node::I2F { value, .. } | Node::Shr { value, .. } => vec![*value],
        Node::Tex {
            u, v, lod, layer, ..
        } => {
            let mut o = vec![*u, *v];
            o.extend(lod.iter().copied());
            o.extend(layer.iter().copied());
            o
        }
        Node::TexLod { u, v, .. } => vec![*u, *v],
    }
}

/// Which nodes are needed, and which lanes of each texture fetch.
fn liveness(p: &Program) -> (Vec<bool>, Vec<BTreeSet<u8>>) {
    let n = p.nodes.len();
    let mut live = vec![false; n];
    let mut lanes = vec![BTreeSet::new(); n];
    for v in p.outputs.values() {
        live[v.0 as usize] = true;
    }
    for (i, node) in p.nodes.iter().enumerate() {
        if matches!(node, Node::Kill(_)) {
            live[i] = true;
        }
    }
    for i in (0..n).rev() {
        if !live[i] {
            continue;
        }
        for v in operands(&p.nodes[i]) {
            live[v.0 as usize] = true;
        }
        if let Node::Lane(t, lane) = p.nodes[i] {
            lanes[t.0 as usize].insert(lane & 3);
        }
    }
    // a fetch whose word is used but no lane: fetch red anyway
    for i in 0..n {
        if live[i] && matches!(p.nodes[i], Node::Tex { .. }) && lanes[i].is_empty() {
            lanes[i].insert(0);
        }
    }
    (live, lanes)
}

fn check_operands(p: &Program) -> Result<(), Error> {
    for (i, node) in p.nodes.iter().enumerate() {
        if operands(node).iter().any(|v| v.0 as usize >= i) {
            return Err(Error::Unsupported(format!("node {i} reads a later value")));
        }
    }
    for v in p.outputs.values() {
        if v.0 as usize >= p.nodes.len() {
            return Err(Error::Unsupported("output of a missing node".into()));
        }
    }
    Ok(())
}

/// Registers a node's result holds (0: folded into its users or a lane of a fetch; a predicate
/// counts as one, few as they are).
fn reg_cost(p: &Program, i: usize, remat: bool, lanes: &[BTreeSet<u8>]) -> i64 {
    match &p.nodes[i] {
        Node::F(_)
        | Node::I(_)
        | Node::Cbuf { .. }
        | Node::Fneg(_)
        | Node::Fabs(_)
        | Node::Lane(..)
        | Node::Kill(_) => 0,
        Node::Attr { .. } | Node::VertexId | Node::Varying { .. } if remat => 0,
        Node::Tex { .. } => lanes[i].len() as i64,
        _ => 1,
    }
}

/// Node order with sinking: a node moves down to just before its first user when each register
/// operand it reads stays live past that point anyway, so no other live range grows and its own
/// shrinks (inputs and literals always move). Pixel colour values stay where they are.
fn sunk_order(
    p: &Program,
    live: &[bool],
    kind: Kind,
    remat: bool,
    lanes: &[BTreeSet<u8>],
) -> Vec<usize> {
    let n = p.nodes.len();
    let ops: Vec<Vec<usize>> = (0..n)
        .map(|i| operands(&p.nodes[i]).iter().map(|v| v.0 as usize).collect())
        .collect();
    // liveness looks through Fneg/Fabs (folded into their users) and Lane (a register of its fetch)
    let base = |mut v: usize| {
        while let Node::Fneg(x) | Node::Fabs(x) | Node::Lane(x, _) = p.nodes[v] {
            v = x.0 as usize;
        }
        v
    };
    let mut users: Vec<Vec<usize>> = vec![vec![]; n];
    let mut rusers: Vec<Vec<usize>> = vec![vec![]; n];
    for i in 0..n {
        if live[i] {
            for &o in &ops[i] {
                users[o].push(i);
                rusers[base(o)].push(i);
            }
        }
    }
    let cost: Vec<i64> = (0..n).map(|i| reg_cost(p, i, remat, lanes)).collect();
    let pinned: Vec<bool> = (0..n)
        .map(|i| {
            matches!(p.nodes[i], Node::Kill(_))
                || p.outputs.values().any(|v| v.0 as usize == i) && kind == Kind::Pixel
        })
        .collect();
    // The order is built from the last node back: a node that stays goes in front of every
    // node placed so far; a moved one goes just before its first user in the order so far (so
    // positions are those of the final order, ties and nested moves included).
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut at: Vec<Option<usize>> = vec![None; n];
    for i in (0..n).rev() {
        if !live[i] {
            continue;
        }
        for (k, &j) in order.iter().enumerate() {
            at[j] = Some(k);
        }
        let first = users[i].iter().filter_map(|&u| at[u]).min();
        let ok = !pinned[i]
            && first.is_some_and(|fu| {
                ops[i].iter().map(|&o| base(o)).all(|o| {
                    cost[o] == 0
                        || rusers[o]
                            .iter()
                            .any(|&u| u != i && at[u].is_some_and(|p| p >= fu))
                })
            });
        match first {
            // moving to the front of the order is where it stays anyway
            Some(fu) if ok && fu > 0 => order.insert(fu, i),
            _ => order.insert(0, i),
        }
    }
    order
}

/// Select instructions for `p`. `word_held`: boolean nodes to keep as words. `mode` 0: node
/// order; 1: values sunk to their first use where that frees registers; 2: that, and inputs read
/// again at each use.
pub fn select(
    p: &Program,
    kind: Kind,
    word_held: &HashSet<u32>,
    mode: u8,
) -> Result<Selected, Error> {
    check_operands(p)?;
    let (live, lanes) = liveness(p);
    let mut s = Isel {
        p,
        kind,
        word_held,
        code: Vec::new(),
        widths: Vec::new(),
        pins: Vec::new(),
        preds: 0,
        pred_owner: Vec::new(),
        val: vec![Val::Dead; p.nodes.len()],
        lits: Vec::new(),
        attrs: BTreeMap::new(),
        vertex_id: false,
        banks: BTreeSet::new(),
        samplers: BTreeSet::new(),
        varyings: BTreeSet::new(),
        kills: false,
        rcpw: None,
        cur: 0,
        remat: mode >= 2,
    };
    // pixel halves: position W once, then its reciprocal multiplies every generic read
    if kind == Kind::Pixel
        && p.nodes
            .iter()
            .enumerate()
            .any(|(i, n)| live[i] && matches!(n, Node::Varying { .. }))
    {
        let w = s.vreg(1);
        let mut mi = inst(MOp::Ipa {
            attr: 0x7c,
            pass: true,
        });
        mi.d[0] = w;
        s.emit(mi);
        let r = s.vreg(1);
        let mut mi = inst(MOp::Mufu {
            op: 4,
            m: FMod::default(),
        });
        mi.d[0] = r;
        mi.s[0] = w;
        s.emit(mi);
        s.rcpw = Some(r);
    }
    let mut by_value: BTreeMap<u32, Vec<Output>> = BTreeMap::new();
    for (o, v) in &p.outputs {
        by_value.entry(v.0).or_default().push(*o);
    }
    let order: Vec<usize> = if mode >= 1 {
        sunk_order(p, &live, kind, mode >= 2, &lanes)
    } else {
        (0..p.nodes.len()).filter(|&i| live[i]).collect()
    };
    for i in order {
        s.lower_node(i, &lanes)?;
        if kind == Kind::Vertex {
            if let Some(outs) = by_value.get(&(i as u32)) {
                s.store(&outs.clone(), Value(i as u32))?;
            }
        }
    }
    let mut outputs: Vec<Output> = p.outputs.keys().copied().collect();
    match kind {
        Kind::Vertex => {
            // position is always written (SPH omap 0xf0): unwritten components are 0
            for c in 0..4 {
                if !p.outputs.contains_key(&Output::Position(c)) {
                    let mut mi = inst(MOp::Ast(0x70 + 4 * u32::from(c)));
                    mi.s[0] = VRef::Z;
                    s.emit(mi);
                    outputs.push(Output::Position(c));
                }
            }
        }
        Kind::Pixel => {
            for o in p.outputs.keys() {
                if !matches!(o, Output::Color(c) if *c < 4) {
                    return Err(Error::WrongStage(format!("{o:?} written by a pixel half")));
                }
            }
            // colour target 0 is read from R0..R3 at EXIT; unwritten components are 0
            let mut srcs = Vec::new();
            for c in 0..4u8 {
                srcs.push(match p.outputs.get(&Output::Color(c)) {
                    Some(v) => s.word(*v)?,
                    None => Src::Lit(0),
                });
            }
            for (c, src) in srcs.into_iter().enumerate() {
                let d = s.vreg(1);
                s.pins[d.v as usize] = Some(c as u8);
                match src {
                    Src::Lit(0) => s.mov_to(d, Src::Reg(VRef::Z)),
                    src => s.mov_to(d, src),
                }
            }
            for c in 0..4 {
                if !p.outputs.contains_key(&Output::Color(c)) {
                    outputs.push(Output::Color(c));
                }
            }
        }
    }
    s.emit(inst(MOp::Exit));
    outputs.sort();
    outputs.dedup();

    // attribute slots: runtime order, sysPosAttr 0 and sysTexCoordAttr 1 when present
    let mut names: Vec<String> = s.attrs.keys().cloned().collect();
    let rank = |n: &String| {
        ATTR_ORDER
            .iter()
            .position(|x| *x == n.as_str())
            .unwrap_or(ATTR_ORDER.len())
    };
    let first_use: BTreeMap<String, u8> = s.attrs.clone();
    names.sort_by_key(|n| (rank(n), first_use[n]));
    let remap: BTreeMap<u8, u8> = names
        .iter()
        .enumerate()
        .map(|(slot, n)| (first_use[n], slot as u8))
        .collect();
    for mi in &mut s.code {
        if let MOp::Ald(off) = &mut mi.op {
            if (0x80..0x280).contains(off) {
                let tmp = ((*off - 0x80) / 16) as u8;
                *off = 0x80 + 16 * u32::from(remap[&tmp]) + (*off & 15);
            }
        }
    }
    let attributes = names
        .iter()
        .enumerate()
        .map(|(slot, n)| (n.clone(), slot as u8))
        .collect();

    Ok(Selected {
        code: s.code,
        widths: s.widths,
        pins: s.pins,
        preds: s.preds,
        pred_owner: s.pred_owner,
        literals: s.lits,
        attributes,
        vertex_id: s.vertex_id,
        banks: s.banks,
        samplers: s.samplers,
        outputs,
        varyings_read: s.varyings,
        kills: s.kills,
    })
}
