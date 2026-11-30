//! Maxwell (SM 5.3, GM20B) instruction words for every form the backend emits, and control words.
//!
//! Field positions follow envytools `envydis/gm107.c` and Mesa NAK `sm50.rs` (isa.md 2.2). The
//! general encoders take every field the corpus uses, so `backend_asmcheck` can re-encode corpus
//! words from their decoding and compare all 64 bits; the backend calls them with NVIDIA's own
//! choices (`.FTZ` on every float op, rounding nearest, lane mask 0xf).

/// The zero register.
pub const RZ: u8 = 255;
/// The always-true predicate.
pub const PT: u8 = 7;

/// Operand B of an ALU form: register, constant-bank word, or immediate (raw bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum B {
    R(u8),
    /// `c[bank][offset]`, offset in bytes (multiple of 4, below 0x10000).
    C(u8, u32),
    /// 20-bit immediate: for float forms the top 19 bits of an f32 whose low 12 mantissa bits
    /// are zero; for integer forms a signed value in -2^19 .. 2^19.
    I(u32),
}

/// Negate / absolute value on a float operand (absolute value applies first).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
pub struct FMod {
    pub neg: bool,
    pub abs: bool,
}

/// A predicate operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct P {
    pub reg: u8,
    pub not: bool,
}

impl P {
    /// `PT`.
    pub const T: P = P {
        reg: PT,
        not: false,
    };
}

/// Rounding/flush flags of float ops (the backend always uses [`FTZ`]).
#[derive(Clone, Copy, Debug)]
pub struct Fl {
    /// 0 none, 1 ftz, 2 fmz (two-bit fields; one-bit fields take bit 0).
    pub ftz: u8,
    /// 0 rn, 1 rm, 2 rp, 3 rz.
    pub rnd: u8,
    pub sat: bool,
    pub cc: bool,
}

/// `.FTZ`, round to nearest, no saturate, no condition codes.
pub const FTZ: Fl = Fl {
    ftz: 1,
    rnd: 0,
    sat: false,
    cc: false,
};

/// Whether `bits` (an f32) fits the 20-bit float immediate.
pub fn fits_f20(bits: u32) -> bool {
    bits & 0xfff == 0
}

/// Whether `v` fits the signed 20-bit integer immediate.
pub fn fits_s20(v: u32) -> bool {
    (-(1 << 19)..(1 << 19)).contains(&(v as i32))
}

/// Instruction word builder.
#[derive(Clone, Copy, Debug)]
pub struct W(pub u64);

impl W {
    /// Opcode in the top 16 bits, guard PT.
    pub fn new(op16: u16) -> W {
        W((op16 as u64) << 48 | 7 << 16)
    }
    /// Set the `len`-bit field at `lo` to `v`.
    pub fn f(mut self, lo: u32, len: u32, v: u64) -> W {
        let m = ((1u64 << len) - 1) << lo;
        self.0 = self.0 & !m | (v << lo) & m;
        self
    }
    /// Set bit `at`.
    pub fn b(self, at: u32, on: bool) -> W {
        self.f(at, 1, on as u64)
    }
    /// Execute under predicate `p`.
    pub fn guard(self, p: P) -> W {
        self.f(16, 3, p.reg as u64).b(19, p.not)
    }
    fn d(self, r: u8) -> W {
        self.f(0, 8, r as u64)
    }
    fn a(self, r: u8) -> W {
        self.f(8, 8, r as u64)
    }
    fn c39(self, r: u8) -> W {
        self.f(39, 8, r as u64)
    }
    fn cbuf(self, bank: u8, off: u32) -> W {
        assert!(
            off.is_multiple_of(4) && off < 0x10000,
            "cbuf offset {off:#x}"
        );
        self.f(20, 14, (off / 4) as u64).f(34, 5, bank as u64)
    }
    fn f20(self, v: u32) -> W {
        assert!(fits_f20(v), "float immediate {v:#x} has low bits");
        self.f(20, 19, ((v >> 12) & 0x7ffff) as u64)
            .b(56, v >> 31 != 0)
    }
    fn s20(self, v: u32) -> W {
        assert!(fits_s20(v), "integer immediate {v:#x} out of range");
        self.f(20, 19, (v & 0x7ffff) as u64).b(56, (v as i32) < 0)
    }
    fn pred39(self, p: P) -> W {
        self.f(39, 3, p.reg as u64).b(42, p.not)
    }
}

/// Register (0x5c..), cbuf (0x4c..) or immediate (0x38..) spelling of an ALU op.
fn alu(reg_op: u16, b: B, float: bool) -> W {
    match b {
        B::R(r) => W::new(reg_op).f(20, 8, r as u64),
        B::C(k, o) => W::new(reg_op - 0x1000).cbuf(k, o),
        B::I(v) => {
            let w = W::new(reg_op - 0x2400);
            if float {
                w.f20(v)
            } else {
                w.s20(v)
            }
        }
    }
}

/// Same for the 12-bit-opcode compare families (FSETP 0x5bb, ISETP 0x5b6): imm = reg - 0x2500.
fn alu12(reg_op: u16, b: B, float: bool) -> W {
    match b {
        B::R(r) => W::new(reg_op).f(20, 8, r as u64),
        B::C(k, o) => W::new(reg_op - 0x1000).cbuf(k, o),
        B::I(v) => {
            let w = W::new(reg_op - 0x2500);
            if float {
                w.f20(v)
            } else {
                w.s20(v)
            }
        }
    }
}

/// `MOV d, b` (lane mask 0xf in every corpus word).
pub fn mov(d: u8, b: B, mask: u8) -> W {
    alu(0x5c98, b, false).d(d).f(39, 4, mask as u64)
}
/// `MOV32I d, v`.
pub fn mov32i(d: u8, v: u32, mask: u8) -> W {
    W::new(0x0100)
        .d(d)
        .f(20, 32, v as u64)
        .f(12, 4, mask as u64)
}
/// `FADD d, a, b`.
pub fn fadd(d: u8, a: u8, b: B, ma: FMod, mb: FMod, fl: &Fl) -> W {
    alu(0x5c58, b, true)
        .d(d)
        .a(a)
        .b(48, ma.neg)
        .b(46, ma.abs)
        .b(45, mb.neg)
        .b(49, mb.abs)
        .b(50, fl.sat)
        .f(44, 1, fl.ftz as u64)
        .f(39, 2, fl.rnd as u64)
        .b(47, fl.cc)
}
/// `FADD32I d, a, v`.
pub fn fadd32i(d: u8, a: u8, v: u32, ma: FMod, mb: FMod, fl: &Fl) -> W {
    W::new(0x0800)
        .d(d)
        .a(a)
        .f(20, 32, v as u64)
        .b(56, ma.neg)
        .b(54, ma.abs)
        .b(53, mb.neg)
        .b(57, mb.abs)
        .f(55, 1, fl.ftz as u64)
        .b(52, fl.cc)
}
/// `scale`: raw 3-bit field (1 d2, 2 d4, 3 d8, 4 m8, 5 m4, 6 m2).
pub fn fmul(d: u8, a: u8, b: B, neg_b: bool, scale: u8, fl: &Fl) -> W {
    alu(0x5c68, b, true)
        .d(d)
        .a(a)
        .b(48, neg_b)
        .f(41, 3, scale as u64)
        .f(44, 2, fl.ftz as u64)
        .f(39, 2, fl.rnd as u64)
        .b(50, fl.sat)
        .b(47, fl.cc)
}
/// `FMUL32I d, a, v` (no negate bits: fold the sign into `v`).
pub fn fmul32i(d: u8, a: u8, v: u32, fl: &Fl) -> W {
    W::new(0x1e00)
        .d(d)
        .a(a)
        .f(20, 32, v as u64)
        .f(53, 2, fl.ftz as u64)
        .b(55, fl.sat)
        .b(52, fl.cc)
}
/// `d = a * b + c`; (b, c) = (reg, reg) | (reg, cbuf) | (cbuf, reg) | (imm, reg).
pub fn ffma(d: u8, a: u8, b: B, c: B, neg_b: bool, neg_c: bool, fl: &Fl) -> W {
    let w = match (b, c) {
        (B::R(rb), B::R(rc)) => W::new(0x5980).f(20, 8, rb as u64).c39(rc),
        (B::R(rb), B::C(k, o)) => W::new(0x5180).c39(rb).cbuf(k, o),
        (B::C(k, o), B::R(rc)) => W::new(0x4980).cbuf(k, o).c39(rc),
        (B::I(v), B::R(rc)) => W::new(0x3280).f20(v).c39(rc),
        _ => panic!("no FFMA form for {b:?}, {c:?}"),
    };
    w.d(d)
        .a(a)
        .b(48, neg_b)
        .b(49, neg_c)
        .b(50, fl.sat)
        .f(51, 2, fl.rnd as u64)
        .f(53, 2, fl.ftz as u64)
        .b(47, fl.cc)
}
/// `d = p ? min(a, b) : max(a, b)`.
pub fn fmnmx(d: u8, a: u8, b: B, ma: FMod, mb: FMod, p: P, ftz: bool) -> W {
    alu(0x5c60, b, true)
        .d(d)
        .a(a)
        .b(48, ma.neg)
        .b(46, ma.abs)
        .b(45, mb.neg)
        .b(49, mb.abs)
        .pred39(p)
        .b(44, ftz)
}
/// op: 0 cos 1 sin 2 ex2 3 lg2 4 rcp 5 rsq 8 sqrt.
pub fn mufu(d: u8, a: u8, op: u8, m: FMod, sat: bool) -> W {
    W::new(0x5080)
        .d(d)
        .a(a)
        .f(20, 4, op as u64)
        .b(46, m.abs)
        .b(48, m.neg)
        .b(50, sat)
}
/// Range reduction ahead of MUFU sin/cos (`ex2` false) or ex2 (`ex2` true).
pub fn rro(d: u8, b: B, m: FMod, ex2: bool) -> W {
    alu(0x5c90, b, true)
        .d(d)
        .b(39, ex2)
        .b(45, m.neg)
        .b(49, m.abs)
}
/// round: None = plain conversion, Some(0..3) = round/floor/ceil/trunc to integral.
/// Types: 1 f16, 2 f32, 3 f64.
pub fn f2f(d: u8, b: B, dst: u8, src: u8, round: Option<u8>, m: FMod, fl: &Fl) -> W {
    let w = alu(0x5ca8, b, true)
        .d(d)
        .f(8, 2, dst as u64)
        .f(10, 2, src as u64);
    let w = match round {
        Some(r) => w.b(42, true).f(39, 2, r as u64),
        None => w.f(39, 2, fl.rnd as u64),
    };
    w.b(45, m.neg)
        .b(49, m.abs)
        .f(44, 1, fl.ftz as u64)
        .b(50, fl.sat)
        .b(47, fl.cc)
}
/// to: (size log2 bytes, signed); src float type; round 0 none 1 floor 2 ceil 3 trunc.
pub fn f2i(d: u8, b: B, to: (u8, bool), src: u8, round: u8, m: FMod, fl: &Fl) -> W {
    alu(0x5cb0, b, true)
        .d(d)
        .f(8, 2, to.0 as u64)
        .b(12, to.1)
        .f(10, 2, src as u64)
        .f(39, 2, round as u64)
        .b(45, m.neg)
        .b(49, m.abs)
        .f(44, 1, fl.ftz as u64)
        .b(47, fl.cc)
}
/// from: (size log2 bytes, signed); dst float type; rnd 0 rn 1 rm 2 rp 3 rz; byte select.
#[allow(clippy::too_many_arguments)]
pub fn i2f(d: u8, b: B, from: (u8, bool), dst: u8, rnd: u8, byte: u8, m: FMod, cc: bool) -> W {
    alu(0x5cb8, b, false)
        .d(d)
        .f(10, 2, from.0 as u64)
        .b(13, from.1)
        .f(8, 2, dst as u64)
        .f(39, 2, rnd as u64)
        .f(41, 2, byte as u64)
        .b(45, m.neg)
        .b(49, m.abs)
        .b(47, cc)
}
/// cmp: FloatCmp index (0 F, 1 LT, 2 EQ, 3 LE, 4 GT, 5 NE, 6 GE, ..., 13 NEU, 15 T);
/// bop 0 and 1 or 2 xor. `p0 = cmp bop pc`, `p1 = !cmp bop pc`.
#[allow(clippy::too_many_arguments)]
pub fn fsetp(
    p0: u8,
    p1: u8,
    a: u8,
    b: B,
    cmp: u8,
    bop: u8,
    pc: P,
    ma: FMod,
    mb: FMod,
    ftz: bool,
) -> W {
    alu12(0x5bb0, b, true)
        .f(3, 3, p0 as u64)
        .f(0, 3, p1 as u64)
        .a(a)
        .f(48, 4, cmp as u64)
        .f(45, 2, bop as u64)
        .pred39(pc)
        .b(43, ma.neg)
        .b(7, ma.abs)
        .b(6, mb.neg)
        .b(44, mb.abs)
        .b(47, ftz)
}
/// cmp: IntCmp index (0 F, 1 LT, 2 EQ, 3 LE, 4 GT, 5 NE, 6 GE, 7 T).
#[allow(clippy::too_many_arguments)]
pub fn isetp(p0: u8, p1: u8, a: u8, b: B, cmp: u8, signed: bool, bop: u8, pc: P, x: bool) -> W {
    alu12(0x5b60, b, false)
        .f(3, 3, p0 as u64)
        .f(0, 3, p1 as u64)
        .a(a)
        .f(49, 3, cmp as u64)
        .b(48, signed)
        .f(45, 2, bop as u64)
        .pred39(pc)
        .b(43, x)
}
/// `p0 = (a op1 b) op2 c`, `p1 = !(a op1 b) op2 c`.
pub fn psetp(p0: u8, p1: u8, a: P, b: P, c: P, op1: u8, op2: u8) -> W {
    W::new(0x5090)
        .f(3, 3, p0 as u64)
        .f(0, 3, p1 as u64)
        .f(12, 3, a.reg as u64)
        .b(15, a.not)
        .f(29, 3, b.reg as u64)
        .b(32, b.not)
        .pred39(c)
        .f(24, 2, op1 as u64)
        .f(45, 2, op2 as u64)
}
/// `d = p ? a : b`.
pub fn sel(d: u8, a: u8, b: B, p: P) -> W {
    alu(0x5ca0, b, false).d(d).a(a).pred39(p)
}
/// `IADD d, a, b`.
pub fn iadd(d: u8, a: u8, b: B, neg_a: bool, neg_b: bool, x: bool, cc: bool) -> W {
    alu(0x5c10, b, false)
        .d(d)
        .a(a)
        .b(49, neg_a)
        .b(48, neg_b)
        .b(43, x)
        .b(47, cc)
}
/// `IADD32I d, a, v`.
pub fn iadd32i(d: u8, a: u8, v: u32, neg_a: bool, x: bool, cc: bool) -> W {
    W::new(0x1c00)
        .d(d)
        .a(a)
        .f(20, 32, v as u64)
        .b(56, neg_a)
        .b(53, x)
        .b(52, cc)
}
/// Register form: `mode` 0 none, 1 clo, 2 chi, 3 csfu, 4 cbcc.
#[allow(clippy::too_many_arguments)]
pub fn xmad(
    d: u8,
    a: u8,
    b: u8,
    c: u8,
    hi_a: bool,
    hi_b: bool,
    mode: u8,
    psl: bool,
    mrg: bool,
    signed: (bool, bool),
    x: bool,
    cc: bool,
) -> W {
    W::new(0x5b00)
        .d(d)
        .a(a)
        .f(20, 8, b as u64)
        .c39(c)
        .b(53, hi_a)
        .b(35, hi_b)
        .f(50, 3, mode as u64)
        .b(36, psl)
        .b(37, mrg)
        .b(48, signed.0)
        .b(49, signed.1)
        .b(38, x)
        .b(47, cc)
}
/// `SHL d, a, b`; without `wrap`, shifts of 32 or more give 0.
pub fn shl(d: u8, a: u8, b: B, wrap: bool) -> W {
    alu(0x5c48, b, false).d(d).a(a).b(39, wrap)
}
/// `SHR d, a, b` (`signed`: arithmetic).
pub fn shr(d: u8, a: u8, b: B, signed: bool, wrap: bool) -> W {
    alu(0x5c28, b, false).d(d).a(a).b(48, signed).b(39, wrap)
}
/// op: 0 and 1 or 2 xor 3 pass b; `pmode` 0 none (p_out PT).
#[allow(clippy::too_many_arguments)]
pub fn lop(
    d: u8,
    a: u8,
    b: B,
    op: u8,
    inv: (bool, bool),
    x: bool,
    cc: bool,
    p_out: u8,
    pmode: u8,
) -> W {
    alu(0x5c40, b, false)
        .d(d)
        .a(a)
        .f(41, 2, op as u64)
        .b(39, inv.0)
        .b(40, inv.1)
        .b(43, x)
        .b(47, cc)
        .f(48, 3, p_out as u64)
        .f(44, 2, pmode as u64)
}
/// `LOP32I.op d, a, v`.
pub fn lop32i(d: u8, a: u8, v: u32, op: u8, inv: (bool, bool), x: bool, cc: bool) -> W {
    W::new(0x0400)
        .d(d)
        .a(a)
        .f(20, 32, v as u64)
        .f(53, 2, op as u64)
        .b(55, inv.0)
        .b(56, inv.1)
        .b(57, x)
        .b(52, cc)
}
/// `ld c[bank][a + offset]`; size 0 u8 1 s8 2 u16 3 s16 4 b32 5 b64.
pub fn ldc(d: u8, a: u8, bank: u8, offset: i32, size: u8) -> W {
    assert!((-0x8000..0x8000).contains(&offset), "LDC offset {offset}");
    W::new(0xef90)
        .d(d)
        .a(a)
        .f(20, 16, (offset as u32 & 0xffff) as u64)
        .f(36, 5, bank as u64)
        .f(48, 3, size as u64)
}
/// `ld a[base + offset]`: count 1..4 words.
pub fn ald(d: u8, base: u8, offset: u32, count: u8, output: bool, patch: bool, vertex: u8) -> W {
    W::new(0xefd8)
        .d(d)
        .a(base)
        .f(20, 10, offset as u64)
        .f(47, 2, (count - 1) as u64)
        .b(32, output)
        .b(31, patch)
        .c39(vertex)
}
/// `st a[base + offset], s`: count 1..4 words.
pub fn ast(s: u8, base: u8, offset: u32, count: u8, patch: bool, vertex: u8) -> W {
    W::new(0xeff0)
        .d(s)
        .a(base)
        .f(20, 10, offset as u64)
        .f(47, 2, (count - 1) as u64)
        .b(31, patch)
        .c39(vertex)
}
/// Interpolate attribute byte address `attr`; mode 0 pass, 1 multiply (by `mul`), 2 constant, 3 sc.
pub fn ipa(d: u8, attr: u32, base: u8, mul: u8, mode: u8, sat: bool) -> W {
    W::new(0xe000)
        .d(d)
        .a(base)
        .f(20, 8, mul as u64)
        .f(28, 10, attr as u64)
        .c39(RZ)
        .f(47, 3, PT as u64)
        .b(51, sat)
        .f(54, 2, mode as u64)
}
/// Texture fetch, handle = word offset in the texture bank (8 + 2 * sampler slot).
/// target: 0 1D.LZ, 1 2D, 2 2D.LZ, 3 2D.LL, ...; mask as isa.md 4.4 (depends on `d1 == RZ`).
/// Bit 59 is the result precision (Eden `Precision`: 1 = F32, set in every corpus word).
#[allow(clippy::too_many_arguments)]
pub fn texs(d0: u8, d1: u8, a: u8, b: u8, handle: u32, target: u8, mask: u8, nodep: bool) -> W {
    W::new(0xd000)
        .d(d0)
        .a(a)
        .f(20, 8, b as u64)
        .f(28, 8, d1 as u64)
        .f(36, 13, handle as u64)
        .b(49, nodep)
        .f(50, 3, mask as u64)
        .f(53, 4, target as u64)
        .b(59, true)
}
/// `TMML.LOD d, a, handle, 2D, mask 0x2` (isa.md 4.4): one register, the level at the
/// coordinates in `a`, `a + 1` as 8.8 fixed point.
pub fn tmml(d: u8, a: u8, handle: u32) -> W {
    W::new(0xdf58)
        .d(d)
        .a(a)
        .f(20, 8, RZ as u64)
        .f(28, 3, 2)
        .f(31, 4, 2)
        .f(36, 13, handle as u64)
}
/// `KIL` (cc 0xf: always; guard it with [`W::guard`]).
pub fn kil(cc: u8) -> W {
    W::new(0xe330).f(0, 5, cc as u64)
}
/// `EXIT`.
pub fn exit(cc: u8) -> W {
    W::new(0xe300).f(0, 5, cc as u64)
}
/// Branch to `to` from the instruction at `from` (byte addresses; the offset counts from from + 8).
pub fn bra(from: u32, to: u32, cc: u8) -> W {
    W::new(0xe240)
        .f(0, 5, cc as u64)
        .f(20, 24, ((to as i64 - from as i64 - 8) as u64) & 0xff_ffff)
}
/// `NOP`.
pub fn nop(cc: u8, imm16: u16) -> W {
    W::new(0x50b0).f(8, 5, cc as u64).f(20, 16, imm16 as u64)
}

/// One instruction's 21 control bits: stall 0..15, yield flag (raw bit 4), write barrier 0..5 or
/// 7 none, read barrier 0..5 or 7 none, wait mask over barriers 0..5, reuse mask.
pub fn ctl(stall: u8, bit4: bool, wr: u8, rd: u8, wait: u8, reuse: u8) -> u32 {
    stall as u32 & 15
        | (bit4 as u32) << 4
        | (wr as u32 & 7) << 5
        | (rd as u32 & 7) << 8
        | (wait as u32 & 63) << 11
        | (reuse as u32 & 15) << 17
}

/// The control word of a bundle of three instructions.
pub fn bundle(c: [u32; 3]) -> u64 {
    c[0] as u64 | (c[1] as u64) << 21 | (c[2] as u64) << 42
}

/// The NOP word NVIDIA pads with.
pub const NOP: u64 = 0x50b0_0000_0007_0f00;
/// Control bits of a padding NOP (stall 0, no yield, no barriers).
pub const NOP_CTL: u32 = 0x7e0;
/// Control bits of the closing EXIT and self-branch (stall 15, yield).
pub const END_CTL: u32 = 0x7ff;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_words_of_fixed_shapes() {
        // From listings (isa/show.sh): the end of every stage and two common forms.
        assert_eq!(exit(0xf).0, 0xe300_0000_0007_000f);
        assert_eq!(bra(0x288, 0x288, 0xf).0, 0xe240_0fff_ff87_000f);
        assert_eq!(nop(0xf, 0).0, NOP);
        assert_eq!(
            kil(0xf).guard(P { reg: 0, not: false }).0,
            0xe330_0000_0000_000f
        );
        // ipa pass $r3 a[0x7c]; ipa $r0 a[0xa0] $r3
        assert_eq!(ipa(3, 0x7c, RZ, RZ, 0, false).0, 0xe003_ff87_cff7_ff03);
        assert_eq!(ipa(0, 0xa0, RZ, 3, 1, false).0, 0xe043_ff8a_0037_ff00);
        // fadd ftz sat $r3 $r5 neg 0x0
        let sat = Fl { sat: true, ..FTZ };
        assert_eq!(
            fadd(
                3,
                5,
                B::R(RZ),
                FMod::default(),
                FMod {
                    neg: true,
                    abs: false
                },
                &sat
            )
            .0,
            0x5c5c_3000_0ff7_0503
        );
        // xmad psl cbcc $r11 h1 $r1 h1 $r23 $r18
        assert_eq!(
            xmad(
                11,
                1,
                23,
                18,
                true,
                true,
                4,
                true,
                false,
                (false, false),
                false,
                false
            )
            .0,
            0x5b30_0918_0177_010b
        );
        assert_eq!(bundle([END_CTL, NOP_CTL, NOP_CTL]), 0x001f_8000_fc00_07ff);
    }
}
