//! Machine instructions between selection and encoding: an opcode with its non-register fields,
//! and register operands in fixed positions, generic over virtual or physical registers.

use super::encode::{self as e, FMod, B, FTZ, P, PT, RZ};

/// A virtual GPR reference: vreg `v`, register `sub` within it (pairs have subs 0 and 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VRef {
    pub v: u32,
    pub sub: u8,
}

impl VRef {
    /// The zero register.
    pub const Z: VRef = VRef {
        v: u32::MAX,
        sub: 0,
    };
    /// Whether this is the zero register.
    pub fn is_z(self) -> bool {
        self.v == u32::MAX
    }
}

/// A predicate reference: vpred (or [`PT_V`]), negated or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PRef<Q> {
    pub p: Q,
    pub not: bool,
}

/// The true predicate among virtual predicates.
pub const PT_V: u32 = u32::MAX;

/// Operand B kinds: register (in `s[1]`), constant word, or immediate bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bk {
    R,
    C(u8, u32),
    I(u32),
}

/// Non-register fields. Register positions: `d[0]` (and `d[1]` for TEXS), sources `s[0]` = A,
/// `s[1]` = B when [`Bk::R`], `s[2]` = C; `pd`/`ps` predicate dests and sources.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MOp {
    Mov(Bk),
    Mov32i(u32),
    Fadd {
        b: Bk,
        ma: FMod,
        mb: FMod,
        sat: bool,
    },
    Fadd32i {
        v: u32,
        ma: FMod,
        mb: FMod,
    },
    Fmul {
        b: Bk,
        neg: bool,
    },
    Fmul32i(u32),
    /// `c`: register (`s[2]`) unless `Some(bank, offset)`.
    Ffma {
        b: Bk,
        c: Option<(u8, u32)>,
        neg_b: bool,
        neg_c: bool,
    },
    Fmnmx {
        b: Bk,
        ma: FMod,
        mb: FMod,
        max: bool,
    },
    Mufu {
        op: u8,
        m: FMod,
    },
    Rro {
        m: FMod,
        ex2: bool,
    },
    F2f {
        m: FMod,
        round: u8,
    },
    F2i {
        m: FMod,
        signed: bool,
    },
    I2f {
        signed: bool,
    },
    Fsetp {
        b: Bk,
        ma: FMod,
        mb: FMod,
        cmp: u8,
    },
    Isetp {
        b: Bk,
        cmp: u8,
        signed: bool,
    },
    /// `pd[0] = ps[0] & ps[1]`, `pd[1] = !(ps[0] & ps[1])`.
    Psetp,
    /// `d = ps[0] ? a : b`.
    Sel(Bk),
    Iadd(Bk),
    Iadd32i(u32),
    Xmad {
        hi_a: bool,
        hi_b: bool,
        cbcc: bool,
        psl: bool,
        mrg: bool,
    },
    Shl(u8),
    Shr {
        n: u8,
        signed: bool,
    },
    Lop {
        b: Bk,
        op: u8,
    },
    Lop32i {
        v: u32,
        op: u8,
    },
    Ldc {
        bank: u8,
        off: i32,
    },
    Ald(u32),
    Ast(u32),
    /// `pass`: `IPA.PASS` (no multiplier), else multiply by `s[1]`.
    Ipa {
        attr: u32,
        pass: bool,
    },
    /// `w0`/`w1`: registers written at `d[0]`/`d[1]`.
    Texs {
        handle: u32,
        target: u8,
        mask: u8,
        w0: u8,
        w1: u8,
    },
    /// `TMML.LOD` of a 2D texture, one result (mask 0x2): the level as 8.8 fixed point, at the
    /// coordinates in the register pair `s[0]`, `s[0] + 1`.
    Tmml {
        handle: u32,
    },
    Kil,
    Exit,
}

/// How the scheduler treats an instruction (isa.md 6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Result after a fixed 6 cycles (13 for predicates).
    Fixed,
    /// Result through a write barrier.
    Variable,
    /// Attribute store: reads its source late, through a read barrier.
    Store,
    /// KIL / EXIT.
    Flow,
}

/// One machine instruction.
#[derive(Clone, Debug)]
pub struct MI<G, Q> {
    pub op: MOp,
    pub d: [G; 2],
    pub s: [G; 3],
    pub pd: [Q; 2],
    pub ps: [PRef<Q>; 2],
    pub guard: PRef<Q>,
}

impl MOp {
    /// How the scheduler treats it.
    pub fn class(&self) -> Class {
        match self {
            MOp::Mufu { .. }
            | MOp::F2f { .. }
            | MOp::F2i { .. }
            | MOp::I2f { .. }
            | MOp::Ldc { .. }
            | MOp::Ald(_)
            | MOp::Ipa { .. }
            | MOp::Texs { .. }
            | MOp::Tmml { .. } => Class::Variable,
            MOp::Ast(_) => Class::Store,
            MOp::Kil | MOp::Exit => Class::Flow,
            _ => Class::Fixed,
        }
    }
    /// Cycles after issue at which the instruction reads its registers (keysprobe model).
    pub fn read_delay(&self) -> i64 {
        match self {
            MOp::Mufu { .. }
            | MOp::F2f { .. }
            | MOp::F2i { .. }
            | MOp::I2f { .. }
            | MOp::Texs { .. }
            | MOp::Tmml { .. } => 4,
            MOp::Ast(_) | MOp::Ldc { .. } | MOp::Ald(_) => 2,
            _ => 0,
        }
    }
}

impl<G: Copy, Q: Copy> MI<G, Q> {
    /// Rename registers.
    pub fn map<G2, Q2>(&self, g: impl Fn(G) -> G2, q: impl Fn(Q) -> Q2) -> MI<G2, Q2> {
        let pr = |p: PRef<Q>| PRef {
            p: q(p.p),
            not: p.not,
        };
        MI {
            op: self.op,
            d: [g(self.d[0]), g(self.d[1])],
            s: [g(self.s[0]), g(self.s[1]), g(self.s[2])],
            pd: [q(self.pd[0]), q(self.pd[1])],
            ps: [pr(self.ps[0]), pr(self.ps[1])],
            guard: pr(self.guard),
        }
    }
}

/// Physical form: GPR numbers (RZ = 255) and predicate numbers (PT = 7).
pub type Phys = MI<u8, u8>;

impl Phys {
    /// GPRs written.
    pub fn defs(&self) -> Vec<u8> {
        let mut r = Vec::new();
        match self.op {
            MOp::Texs { w0, w1, .. } => {
                r.extend((0..w0).map(|k| self.d[0] + k));
                r.extend((0..w1).map(|k| self.d[1] + k));
            }
            MOp::Fsetp { .. }
            | MOp::Isetp { .. }
            | MOp::Psetp
            | MOp::Ast(_)
            | MOp::Kil
            | MOp::Exit => {}
            _ => r.push(self.d[0]),
        }
        r.retain(|&x| x != RZ);
        r
    }
    /// GPRs read.
    pub fn uses(&self) -> Vec<u8> {
        let mut r = Vec::new();
        let b_reg = |b: Bk| matches!(b, Bk::R);
        match self.op {
            MOp::Mov(b)
            | MOp::Sel(b)
            | MOp::Iadd(b)
            | MOp::Lop { b, .. }
            | MOp::Fadd { b, .. }
            | MOp::Fmul { b, .. }
            | MOp::Fmnmx { b, .. }
            | MOp::Fsetp { b, .. }
            | MOp::Isetp { b, .. } => {
                if !matches!(self.op, MOp::Mov(_)) {
                    r.push(self.s[0]);
                }
                if b_reg(b) {
                    r.push(self.s[1]);
                }
            }
            MOp::Ffma { b, c, .. } => {
                r.push(self.s[0]);
                if b_reg(b) {
                    r.push(self.s[1]);
                }
                if c.is_none() {
                    r.push(self.s[2]);
                }
            }
            MOp::Xmad { .. } => r.extend([self.s[0], self.s[1], self.s[2]]),
            MOp::Mov32i(_) | MOp::Ald(_) | MOp::Psetp | MOp::Kil | MOp::Exit => {}
            MOp::Ipa { pass, .. } => {
                if !pass {
                    r.push(self.s[1]);
                }
            }
            MOp::Texs { target, .. } => {
                r.push(self.s[0]);
                if matches!(target, 3 | 7 | 8) {
                    r.push(self.s[0].wrapping_add(1));
                }
                r.push(self.s[1]);
            }
            MOp::Tmml { .. } => {
                r.push(self.s[0]);
                r.push(self.s[0].wrapping_add(1));
            }
            _ => r.push(self.s[0]),
        }
        r.retain(|&x| x != RZ);
        r
    }
    /// Predicates written.
    pub fn pdefs(&self) -> Vec<u8> {
        let mut p: Vec<u8> = match self.op {
            MOp::Fsetp { .. } | MOp::Isetp { .. } | MOp::Psetp => vec![self.pd[0], self.pd[1]],
            _ => vec![],
        };
        p.retain(|&x| x != PT);
        p
    }
    /// Predicates read (guard included).
    pub fn puses(&self) -> Vec<u8> {
        let mut p = vec![self.guard.p];
        match self.op {
            MOp::Psetp => p.extend([self.ps[0].p, self.ps[1].p]),
            MOp::Sel(_) => p.push(self.ps[0].p),
            _ => {}
        }
        p.retain(|&x| x != PT);
        p
    }

    /// The instruction word.
    pub fn encode(&self) -> u64 {
        let d = self.d[0];
        let a = self.s[0];
        let bb = |b: Bk| match b {
            Bk::R => B::R(self.s[1]),
            Bk::C(k, o) => B::C(k, o),
            Bk::I(v) => B::I(v),
        };
        let pp = |p: PRef<u8>| P {
            reg: p.p,
            not: p.not,
        };
        let none = FMod::default();
        let w = match self.op {
            MOp::Mov(b) => e::mov(d, bb(b), 0xf),
            MOp::Mov32i(v) => e::mov32i(d, v, 0xf),
            MOp::Fadd { b, ma, mb, sat } => e::fadd(d, a, bb(b), ma, mb, &e::Fl { sat, ..FTZ }),
            MOp::Fadd32i { v, ma, mb } => e::fadd32i(d, a, v, ma, mb, &FTZ),
            MOp::Fmul { b, neg } => e::fmul(d, a, bb(b), neg, 0, &FTZ),
            MOp::Fmul32i(v) => e::fmul32i(d, a, v, &FTZ),
            MOp::Ffma { b, c, neg_b, neg_c } => {
                let c = match c {
                    Some((k, o)) => B::C(k, o),
                    None => B::R(self.s[2]),
                };
                e::ffma(d, a, bb(b), c, neg_b, neg_c, &FTZ)
            }
            MOp::Fmnmx { b, ma, mb, max } => {
                e::fmnmx(d, a, bb(b), ma, mb, P { reg: PT, not: max }, true)
            }
            MOp::Mufu { op, m } => e::mufu(d, a, op, m, false),
            MOp::Rro { m, ex2 } => e::rro(d, B::R(a), m, ex2),
            MOp::F2f { m, round } => e::f2f(d, B::R(a), 2, 2, Some(round), m, &FTZ),
            MOp::F2i { m, signed } => e::f2i(d, B::R(a), (2, signed), 2, 3, m, &FTZ),
            MOp::I2f { signed } => e::i2f(d, B::R(a), (2, signed), 2, 0, 0, none, false),
            MOp::Fsetp { b, ma, mb, cmp } => {
                e::fsetp(self.pd[0], self.pd[1], a, bb(b), cmp, 0, P::T, ma, mb, true)
            }
            MOp::Isetp { b, cmp, signed } => e::isetp(
                self.pd[0],
                self.pd[1],
                a,
                bb(b),
                cmp,
                signed,
                0,
                P::T,
                false,
            ),
            MOp::Psetp => e::psetp(
                self.pd[0],
                self.pd[1],
                pp(self.ps[0]),
                pp(self.ps[1]),
                P::T,
                0,
                0,
            ),
            MOp::Sel(b) => e::sel(d, a, bb(b), pp(self.ps[0])),
            MOp::Iadd(b) => e::iadd(d, a, bb(b), false, false, false, false),
            MOp::Iadd32i(v) => e::iadd32i(d, a, v, false, false, false),
            MOp::Xmad {
                hi_a,
                hi_b,
                cbcc,
                psl,
                mrg,
            } => e::xmad(
                d,
                a,
                self.s[1],
                self.s[2],
                hi_a,
                hi_b,
                if cbcc { 4 } else { 0 },
                psl,
                mrg,
                (false, false),
                false,
                false,
            ),
            MOp::Shl(n) => e::shl(d, a, B::I(n as u32), false),
            MOp::Shr { n, signed } => e::shr(d, a, B::I(n as u32), signed, false),
            MOp::Lop { b, op } => e::lop(d, a, bb(b), op, (false, false), false, false, PT, 0),
            MOp::Lop32i { v, op } => e::lop32i(d, a, v, op, (false, false), false, false),
            MOp::Ldc { bank, off } => e::ldc(d, a, bank, off, 4),
            MOp::Ald(off) => e::ald(d, RZ, off, 1, false, false, RZ),
            MOp::Ast(off) => e::ast(a, RZ, off, 1, false, RZ),
            MOp::Ipa { attr, pass } => e::ipa(
                d,
                attr,
                RZ,
                if pass { RZ } else { self.s[1] },
                if pass { 0 } else { 1 },
                false,
            ),
            MOp::Texs {
                handle,
                target,
                mask,
                ..
            } => e::texs(d, self.d[1], a, self.s[1], handle, target, mask, false),
            MOp::Tmml { handle } => e::tmml(d, a, handle),
            MOp::Kil => e::kil(0xf),
            MOp::Exit => e::exit(0xf),
        };
        w.guard(pp(self.guard)).0
    }
}
