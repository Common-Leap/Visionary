//! Runs a stage of the game's own Maxwell code on chosen inputs: the oracle every generated
//! program is checked against.
//!
//! Public API (stable):
//! - [`run`]`(stage, kind, inputs) -> Result<ir::Result, Error>`: one invocation.
//! - [`Machine`]: the same with the decoding done once (`Machine::new(stage, kind)?.run(inputs)`),
//!   plus [`Machine::run_traced`] for a per-instruction trace.
//! - [`Kind`], [`Error`], [`Step`], [`DEFAULT_STEP_LIMIT`].
//!
//! Semantics follow Eden's shader recompiler (`frontend/maxwell/translate/impl/*.cpp`) for a
//! single thread: `.FTZ` and rounding modes as encoded, condition codes (`I2I.CC` feeds `CSETP`),
//! `SSY`/`SYNC` as a stack of join points, `DEPBAR` as a no-op, `TMML` writing one register per
//! mask bit. Fields `eff_wgpu`'s decoder drops are read from the instruction's raw word.
//!
//! Interface:
//! - vertex `ALD a[0x80 + 16 s + 4 c]` reads [`ir::Inputs::attr`] with the name the stage's
//!   reflection gives slot `s`; `a[0x2fc]` is the vertex id. `AST a[0x70..0x7c]` writes
//!   [`ir::Output::Position`], `a[0x80 + 16 n + 4 c]` writes [`ir::Output::Varying`].
//! - pixel `IPA a[0x7c]` (position W, which the hardware gives as 1/w) is 1.0, so the code's
//!   multiply by its reciprocal is exact; a generic `IPA` is Eden's `varying * W * multiplier`.
//!   The colour is the registers SPH `omap` render target 0 names, read at `EXIT`
//!   ([`ir::Output::Color`]). `KIL` marks the result killed and execution goes on (Eden demotes).
//! - `c[1]` is the stage's literal block; any other bank is [`ir::Inputs::cbuf`] (hardware bank).
//! - texture handle `h` is sampler slot `(h - 8) / 2`. Implicit-LOD fetches pass `lod = None`
//!   (the level [`ir::Inputs::lod`] models), and `TMML` reports that same level. 2D array
//!   fetches pass the layer (a[15:0]) to [`ir::Inputs::tex_layer`].

use std::fmt;

use eff_wgpu::bnsh::{Binding, Stage};
use eff_wgpu::maxwell::decode::{
    decode, BoolOp, CcTest, FMod, FloatCmp, Inst, IntCmp, LogicOp, MufuOp, Op, Pred, Rounding, Src,
    TexTarget, PT, RZ,
};

use crate::ir;

/// Which stage the code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Vertex,
    Pixel,
}

/// Why a stage could not be run.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// The stage's bytes are not laid out as a graphics stage (no header, no code).
    Layout(String),
    /// An instruction word the decoder does not know (LDG, STG, ...).
    UnknownOp { addr: u32, word: u64 },
    /// A known instruction in a form this interpreter does not model; `what` names it.
    Unsupported { addr: u32, word: u64, what: String },
    /// More instructions ran than the step limit allows (a loop that does not end).
    StepLimit { addr: u32 },
    /// Execution reached a state the hardware would not (ran past the code, `SYNC` with an
    /// empty stack, a parked self-branch).
    Fault { addr: u32, what: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Layout(s) => write!(f, "layout: {s}"),
            Error::UnknownOp { addr, word } => write!(f, "unknown op {word:016x} at {addr:#x}"),
            Error::Unsupported { addr, word, what } => {
                write!(f, "unsupported {what} ({word:016x}) at {addr:#x}")
            }
            Error::StepLimit { addr } => write!(f, "step limit reached at {addr:#x}"),
            Error::Fault { addr, what } => write!(f, "fault at {addr:#x}: {what}"),
        }
    }
}

impl std::error::Error for Error {}

/// Instructions one invocation may execute before [`Error::StepLimit`].
pub const DEFAULT_STEP_LIMIT: usize = 200_000;

/// One executed instruction, for [`Machine::run_traced`].
#[derive(Debug, Clone)]
pub struct Step {
    /// Byte address from the first instruction (after the 0x50-byte header).
    pub addr: u32,
    pub word: u64,
    /// The decoded instruction, as `eff_wgpu` prints it.
    pub text: String,
    /// False when its guard predicate skipped it.
    pub executed: bool,
    /// What it wrote: `("R4", bits)`, `("P0", 0/1)`, `("o[0x70]", bits)`, `("CC", zszco)`.
    pub writes: Vec<(String, u32)>,
}

/// Run `stage` once on `inputs`.
pub fn run(stage: &Stage, kind: Kind, inputs: &dyn ir::Inputs) -> Result<ir::Result, Error> {
    Machine::new(stage, kind)?.run(inputs)
}

/// A decoded stage, ready to run many times.
#[derive(Debug, Clone)]
pub struct Machine {
    kind: Kind,
    /// Instruction words from the header's end; every 4th (index % 4 == 0) is a control word.
    words: Vec<u64>,
    insts: Vec<Option<Inst>>,
    literals: Vec<u8>,
    /// Reflection input name per generic attribute slot.
    attr_names: Vec<Option<String>>,
    /// SPH pixel imap byte per generic attribute (two bits per component).
    imap: [u8; 32],
    /// SPH pixel omap render-target mask word.
    omap_target: u32,
    omap_extra: u32,
    /// Instructions one invocation may execute.
    pub step_limit: usize,
}

const SPH: usize = 0x50;

fn word_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

impl Machine {
    /// Decode `stage`. Unknown or unsupported instructions are reported only when executed.
    pub fn new(stage: &Stage, kind: Kind) -> Result<Self, Error> {
        let code = &stage.code;
        if code.len() <= SPH {
            return Err(Error::Layout("no code after the header".into()));
        }
        // Control +0x6f8 is the size of header plus instructions.
        let end = word_at(&stage.control, 0x6f8)
            .map(|s| s as usize)
            .filter(|&s| s > SPH && s <= code.len())
            .unwrap_or(code.len());
        let words: Vec<u64> = code[SPH..end]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_le_bytes(*c))
            .collect();
        let insts = words
            .iter()
            .enumerate()
            .map(|(i, &w)| (i % 4 != 0).then(|| decode(w, (i * 8) as u32)))
            .collect();
        let mut attr_names = vec![None; 32];
        for Binding { name, slot } in &stage.reflection.inputs {
            if let Some(s) = usize::try_from(*slot).ok().filter(|&s| s < 32) {
                attr_names[s] = Some(name.clone());
            }
        }
        let mut imap = [0u8; 32];
        imap.copy_from_slice(&code[0x18..0x38]);
        Ok(Self {
            kind,
            words,
            insts,
            literals: stage.literals().to_vec(),
            attr_names,
            imap,
            omap_target: word_at(code, 0x48).unwrap_or(0),
            omap_extra: word_at(code, 0x4c).unwrap_or(0),
            step_limit: DEFAULT_STEP_LIMIT,
        })
    }

    /// The decoded instructions with their raw words, in address order.
    pub fn listing(&self) -> impl Iterator<Item = (&Inst, u64)> {
        self.insts
            .iter()
            .zip(&self.words)
            .filter_map(|(i, w)| i.as_ref().map(|i| (i, *w)))
    }

    /// Run once on `inputs`.
    pub fn run(&self, inputs: &dyn ir::Inputs) -> Result<ir::Result, Error> {
        State::new(self, inputs, None).execute()
    }

    /// Run once, handing every instruction reached (executed or skipped by its guard) to `trace`.
    pub fn run_traced(
        &self,
        inputs: &dyn ir::Inputs,
        trace: &mut dyn FnMut(&Step),
    ) -> Result<ir::Result, Error> {
        State::new(self, inputs, Some(trace)).execute()
    }
}

#[derive(Default, Clone, Copy)]
struct Flags {
    z: bool,
    s: bool,
    c: bool,
    o: bool,
}

struct State<'a> {
    m: &'a Machine,
    inputs: &'a dyn ir::Inputs,
    regs: [u32; 256],
    preds: [bool; 8],
    cc: Flags,
    stack: Vec<u32>,
    out: ir::Result,
    trace: Option<&'a mut dyn FnMut(&Step)>,
    writes: Vec<(String, u32)>,
    addr: u32,
    word: u64,
}

fn bits(w: u64, lo: u32, len: u32) -> u64 {
    (w >> lo) & ((1u64 << len) - 1)
}

fn bit(w: u64, at: u32) -> bool {
    (w >> at) & 1 != 0
}

fn ftz_if(x: f32, on: bool) -> f32 {
    if on {
        ir::ftz(x)
    } else {
        x
    }
}

fn saturate(x: f32) -> f32 {
    if x.is_nan() {
        0.0
    } else {
        x.clamp(0.0, 1.0)
    }
}

fn abs_neg(x: f32, m: FMod) -> f32 {
    let x = if m.abs { x.abs() } else { x };
    if m.neg {
        -x
    } else {
        x
    }
}

fn next_up(x: f32) -> f32 {
    if x.is_nan() || x == f32::INFINITY {
        return x;
    }
    if x == 0.0 {
        return f32::from_bits(1);
    }
    let b = x.to_bits();
    f32::from_bits(if x > 0.0 { b + 1 } else { b - 1 })
}

fn next_down(x: f32) -> f32 {
    -next_up(-x)
}

/// Round an exactly computed value to f32 by a Maxwell rounding mode (0 RN, 1 RM, 2 RP, 3 RZ).
fn round_to_f32(x: f64, mode: u64) -> f32 {
    let r = x as f32;
    if mode == 0 || x.is_nan() || f64::from(r) == x {
        return r;
    }
    let rd = f64::from(r);
    match mode {
        1 if rd > x => next_down(r),
        2 if rd < x => next_up(r),
        3 if rd.abs() > x.abs() => {
            if r > 0.0 {
                next_down(r)
            } else {
                next_up(r)
            }
        }
        _ => r,
    }
}

fn float_cmp(a: f32, b: f32, cmp: FloatCmp) -> bool {
    use FloatCmp::*;
    let nan = a.is_nan() || b.is_nan();
    match cmp {
        F => false,
        T => true,
        Lt => !nan && a < b,
        Eq => !nan && a == b,
        Le => !nan && a <= b,
        Gt => !nan && a > b,
        Ne => !nan && a != b,
        Ge => !nan && a >= b,
        Num => !nan,
        Nan => nan,
        Ltu => nan || a < b,
        Equ => nan || a == b,
        Leu => nan || a <= b,
        Gtu => nan || a > b,
        Neu => nan || a != b,
        Geu => nan || a >= b,
    }
}

fn int_cmp(a: u32, b: u32, cmp: IntCmp, signed: bool) -> bool {
    let (sa, sb) = (a as i32, b as i32);
    match cmp {
        IntCmp::F => false,
        IntCmp::T => true,
        IntCmp::Eq => a == b,
        IntCmp::Ne => a != b,
        IntCmp::Lt => {
            if signed {
                sa < sb
            } else {
                a < b
            }
        }
        IntCmp::Le => {
            if signed {
                sa <= sb
            } else {
                a <= b
            }
        }
        IntCmp::Gt => {
            if signed {
                sa > sb
            } else {
                a > b
            }
        }
        IntCmp::Ge => {
            if signed {
                sa >= sb
            } else {
                a >= b
            }
        }
    }
}

fn bool_op(a: bool, op: BoolOp, b: bool) -> bool {
    match op {
        BoolOp::And => a && b,
        BoolOp::Or => a || b,
        BoolOp::Xor => a != b,
    }
}

/// Sign- or zero-extend the `len`-bit field at `lo`.
fn extract(v: u32, lo: u32, len: u32, signed: bool) -> u32 {
    if len >= 32 {
        return v;
    }
    let field = (v >> lo) & ((1u32 << len) - 1);
    if signed && field >> (len - 1) & 1 != 0 {
        field | !((1u32 << len) - 1)
    } else {
        field
    }
}

impl<'a> State<'a> {
    fn new(
        m: &'a Machine,
        inputs: &'a dyn ir::Inputs,
        trace: Option<&'a mut dyn FnMut(&Step)>,
    ) -> Self {
        Self {
            m,
            inputs,
            regs: [0; 256],
            preds: [false; 8],
            cc: Flags::default(),
            stack: Vec::new(),
            out: ir::Result::default(),
            trace,
            writes: Vec::new(),
            addr: 0,
            word: 0,
        }
    }

    fn unsupported(&self, what: impl Into<String>) -> Error {
        Error::Unsupported {
            addr: self.addr,
            word: self.word,
            what: what.into(),
        }
    }

    fn fault(&self, what: impl Into<String>) -> Error {
        Error::Fault {
            addr: self.addr,
            what: what.into(),
        }
    }

    fn r(&self, r: u8) -> u32 {
        if r == RZ {
            0
        } else {
            self.regs[r as usize]
        }
    }

    fn set(&mut self, r: u8, v: u32) {
        if r != RZ {
            self.regs[r as usize] = v;
            if self.trace.is_some() {
                self.writes.push((format!("R{r}"), v));
            }
        }
    }

    fn setf(&mut self, r: u8, v: f32) {
        self.set(r, v.to_bits());
    }

    fn p(&self, p: Pred) -> bool {
        let v = p.reg == PT || self.preds[p.reg as usize];
        v != p.not
    }

    fn setp(&mut self, p: u8, v: bool) {
        if p != PT {
            self.preds[p as usize] = v;
            if self.trace.is_some() {
                self.writes.push((format!("P{p}"), u32::from(v)));
            }
        }
    }

    fn set_cc(&mut self, cc: Flags) {
        self.cc = cc;
        if self.trace.is_some() {
            let v = u32::from(cc.z) << 3 | u32::from(cc.s) << 2 | u32::from(cc.c) << 1;
            self.writes.push(("CC(zsco)".into(), v | u32::from(cc.o)));
        }
    }

    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        if bank == 1 {
            word_at(&self.m.literals, offset as usize).unwrap_or(0)
        } else {
            self.inputs.cbuf(bank, offset)
        }
    }

    fn src(&self, s: Src) -> u32 {
        match s {
            Src::Reg(r) => self.r(r),
            Src::Cbuf { bank, offset } => self.cbuf(bank, offset),
            Src::Imm(v) => v,
        }
    }

    fn fsrc(&self, s: Src) -> f32 {
        f32::from_bits(self.src(s))
    }

    fn fr(&self, r: u8) -> f32 {
        f32::from_bits(self.r(r))
    }

    /// Eden `GetFlowTest`.
    fn flow(&self, cc: CcTest) -> Result<bool, Error> {
        let Flags { z, s, c, o } = self.cc;
        Ok(match cc.0 {
            0 => false,
            1 => (s && !z) != o,
            2 => !s && z,
            3 => s != (z || o),
            4 => (!s != o) && !z,
            5 => !z,
            6 => s == o,
            7 => !s || !z,
            8 => s && z,
            9 => s != o,
            10 => z,
            11 => (s != o) || z,
            12 => !s != (z || o),
            13 => s || !z,
            14 => (!s || z) != o,
            15 => true,
            16 => !o,
            17 => !c,
            18 => !s,
            19 => z || !c,
            20 => c && !z,
            21 => s,
            22 => c,
            23 => o,
            30 => s || z,
            31 => !s && !z,
            28 => false,
            other => return Err(self.unsupported(format!("flow test {other}"))),
        })
    }

    fn store_attr(&mut self, offset: u32, v: u32) -> Result<(), Error> {
        let output = match offset {
            0x70..=0x7c => ir::Output::Position(((offset - 0x70) / 4) as u8),
            0x80..=0x27c => ir::Output::Varying {
                location: ((offset - 0x80) / 16) as u8,
                comp: ((offset / 4) % 4) as u8,
            },
            _ => return Err(self.unsupported(format!("attribute store a[{offset:#x}]"))),
        };
        self.out.outputs.insert(output, v);
        if self.trace.is_some() {
            self.writes.push((format!("o[{offset:#x}]"), v));
        }
        Ok(())
    }

    fn load_attr(&self, offset: u32) -> Result<u32, Error> {
        match offset {
            0x2fc => Ok(self.inputs.vertex_id()),
            0x80..=0x27c => {
                let slot = ((offset - 0x80) / 16) as usize;
                let comp = ((offset / 4) % 4) as u8;
                match &self.m.attr_names[slot] {
                    Some(name) => Ok(self.inputs.attr(name, comp)),
                    None => Err(self.unsupported(format!("attribute slot {slot} has no name"))),
                }
            }
            _ => Err(self.unsupported(format!("attribute load a[{offset:#x}]"))),
        }
    }

    fn finish_pixel(&mut self) -> Result<(), Error> {
        if self.m.omap_extra & 3 != 0 {
            return Err(self.unsupported("pixel sample mask or depth output"));
        }
        let target = self.m.omap_target;
        if target & !0xf != 0 {
            return Err(self.unsupported("pixel render targets past 0"));
        }
        for comp in 0..4u8 {
            if target >> comp & 1 != 0 {
                let v = self.regs[comp as usize];
                self.out.outputs.insert(ir::Output::Color(comp), v);
            }
        }
        Ok(())
    }

    fn execute(mut self) -> Result<ir::Result, Error> {
        let mut index = 1usize;
        let mut steps = 0usize;
        loop {
            if index.is_multiple_of(4) {
                index += 1;
            }
            let Some(Some(inst)) = self.m.insts.get(index) else {
                self.addr = (index * 8) as u32;
                return Err(self.fault("ran past the end of the code"));
            };
            steps += 1;
            self.addr = inst.addr;
            self.word = self.m.words[index];
            if steps > self.m.step_limit {
                return Err(Error::StepLimit { addr: self.addr });
            }
            let executed = self.p(inst.guard);
            let mut next = index + 1;
            let mut done = false;
            if executed {
                match self.exec(&inst.op)? {
                    Flow::Next => {}
                    Flow::Jump(target) => {
                        if target == inst.addr && inst.guard.is_always() {
                            return Err(self.fault("parked on a branch to itself"));
                        }
                        next = (target / 8) as usize;
                    }
                    Flow::Exit => done = true,
                }
            }
            if let Some(trace) = self.trace.as_mut() {
                let step = Step {
                    addr: inst.addr,
                    word: self.m.words[index],
                    text: format!("{inst}"),
                    executed,
                    writes: std::mem::take(&mut self.writes),
                };
                trace(&step);
            }
            if done {
                if self.m.kind == Kind::Pixel {
                    self.finish_pixel()?;
                }
                return Ok(self.out);
            }
            index = next;
        }
    }

    fn exec(&mut self, op: &Op) -> Result<Flow, Error> {
        let w = self.word;
        match *op {
            // DEPBAR waits on scoreboards: nothing for a single in-order thread.
            Op::Nop | Op::Depbar => {}
            Op::Unknown(word) => {
                // DEPBAR waits on scoreboards: nothing for a single in-order thread.
                if (word >> 48) & 0xfff8 == 0xf0f0 {
                    return Ok(Flow::Next);
                }
                return Err(Error::UnknownOp {
                    addr: self.addr,
                    word,
                });
            }
            Op::Exit(cc) => {
                if self.flow(cc)? {
                    return Ok(Flow::Exit);
                }
            }
            Op::Kil(cc) => {
                if self.m.kind != Kind::Pixel {
                    return Err(self.unsupported("KIL outside a pixel stage"));
                }
                if self.flow(cc)? {
                    self.out.killed = true;
                }
            }
            Op::Bra { target, cc } => {
                if bit(w, 5) {
                    return Err(self.unsupported("BRA through a constant"));
                }
                if self.flow(cc)? {
                    return Ok(Flow::Jump(target));
                }
            }
            Op::Ssy { target } => {
                if self.stack.len() > 64 {
                    return Err(self.fault("SSY stack overflow"));
                }
                self.stack.push(target);
            }
            Op::Sync(cc) => {
                if self.flow(cc)? {
                    let Some(target) = self.stack.pop() else {
                        return Err(self.fault("SYNC with no SSY"));
                    };
                    return Ok(Flow::Jump(target));
                }
            }
            Op::Mov { d, s } => {
                let v = self.src(s);
                self.set(d, v);
            }
            Op::Sel { d, a, b, p } => {
                let v = if self.p(p) { self.r(a) } else { self.src(b) };
                self.set(d, v);
            }
            Op::Ffma {
                d,
                a,
                b,
                c,
                neg_b,
                neg_c,
                sat,
            } => {
                if bit(w, 47) {
                    return Err(self.unsupported("FFMA.CC"));
                }
                let fmz = bits(w, 53, 2);
                let rnd = bits(w, 51, 2);
                let ftz = fmz != 0;
                let x = ftz_if(self.fr(a), ftz);
                let y = ftz_if(self.fsrc(b), ftz);
                let y = if neg_b { -y } else { y };
                let z = ftz_if(self.fsrc(c), ftz);
                let z = if neg_c { -z } else { z };
                let mut v = if rnd == 0 {
                    x.mul_add(y, z)
                } else {
                    round_to_f32(f64::from(x).mul_add(f64::from(y), f64::from(z)), rnd)
                };
                if fmz == 2 && !sat && (x == 0.0 || y == 0.0) {
                    v = z;
                }
                v = ftz_if(v, ftz);
                if sat {
                    v = saturate(v);
                }
                self.setf(d, v);
            }
            Op::Fmul {
                d,
                a,
                b,
                neg_b,
                sat,
                scale,
            } => {
                let short = w >> 60 < 3;
                let (fmz, rnd, cc) = if short {
                    (bits(w, 53, 2), 0, bit(w, 52))
                } else {
                    (bits(w, 44, 2), bits(w, 39, 2), bit(w, 47))
                };
                if cc {
                    return Err(self.unsupported("FMUL.CC"));
                }
                let ftz = fmz != 0;
                let mut x = ftz_if(self.fr(a), ftz);
                if scale != 0 {
                    x = ftz_if(x * 2f32.powi(i32::from(scale)), ftz);
                }
                let y = ftz_if(self.fsrc(b), ftz);
                let y = if neg_b { -y } else { y };
                let mut v = if rnd == 0 {
                    x * y
                } else {
                    round_to_f32(f64::from(x) * f64::from(y), rnd)
                };
                if fmz == 2 && !sat && (x == 0.0 || y == 0.0) {
                    v = 0.0;
                }
                v = ftz_if(v, ftz);
                if sat {
                    v = saturate(v);
                }
                self.setf(d, v);
            }
            Op::Fadd {
                d,
                a,
                b,
                ma,
                mb,
                sat,
            } => {
                let short = w >> 60 < 3;
                let (ftz, rnd, cc) = if short {
                    (bit(w, 55), 0, bit(w, 52))
                } else {
                    (bit(w, 44), bits(w, 39, 2), bit(w, 47))
                };
                if cc {
                    return Err(self.unsupported("FADD.CC"));
                }
                let x = abs_neg(ftz_if(self.fr(a), ftz), ma);
                let y = abs_neg(ftz_if(self.fsrc(b), ftz), mb);
                let mut v = if rnd == 0 {
                    x + y
                } else {
                    round_to_f32(f64::from(x) + f64::from(y), rnd)
                };
                v = ftz_if(v, ftz);
                if sat {
                    v = saturate(v);
                }
                self.setf(d, v);
            }
            Op::Fmnmx { d, a, b, ma, mb, p } => {
                if bit(w, 47) {
                    return Err(self.unsupported("FMNMX.CC"));
                }
                let ftz = bit(w, 44);
                let x = abs_neg(ftz_if(self.fr(a), ftz), ma);
                let y = abs_neg(ftz_if(self.fsrc(b), ftz), mb);
                let v = if self.p(p) { x.min(y) } else { x.max(y) };
                self.setf(d, ftz_if(v, ftz));
            }
            Op::Mufu { d, a, op, m, sat } => {
                let op_id = bits(w, 20, 4);
                if op_id == 6 || op_id == 7 || op_id > 8 {
                    return Err(self.unsupported(format!("MUFU op {op_id}")));
                }
                // Single-precision results computed exactly, as ir::eval does.
                let x = abs_neg(ir::ftz(self.fr(a)), m);
                let mut v = ir::ftz(match op {
                    MufuOp::Cos => x.cos(),
                    MufuOp::Sin => x.sin(),
                    MufuOp::Ex2 => x.exp2(),
                    MufuOp::Lg2 => x.log2(),
                    MufuOp::Rcp => 1.0 / x,
                    MufuOp::Rsq => 1.0 / x.sqrt(),
                    MufuOp::Sqrt => x.sqrt(),
                });
                if sat {
                    v = saturate(v);
                }
                self.setf(d, v);
            }
            Op::Rro { d, s, m } => {
                // Eden passes the value through with its abs/neg.
                let v = abs_neg(self.fsrc(s), m);
                self.setf(d, v);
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
                if bit(w, 47) {
                    return Err(self.unsupported("FSET.CC"));
                }
                let ftz = bit(w, 55);
                let x = abs_neg(ftz_if(self.fr(a), ftz), ma);
                let y = abs_neg(ftz_if(self.fsrc(b), ftz), mb);
                let c = bool_op(float_cmp(x, y, cmp), bop, self.p(p));
                let t = if bf { 0x3f80_0000 } else { u32::MAX };
                self.set(d, if c { t } else { 0 });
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
                let ftz = bit(w, 47);
                let x = abs_neg(ftz_if(self.fr(a), ftz), ma);
                let y = abs_neg(ftz_if(self.fsrc(b), ftz), mb);
                let c = float_cmp(x, y, cmp);
                let q = self.p(p);
                self.setp(p0, bool_op(c, bop, q));
                self.setp(p1, bool_op(!c, bop, q));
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
                let (va, vb) = (self.r(a), self.src(b));
                let c = if x {
                    self.extended_cmp(va, vb, cmp, signed)
                } else {
                    int_cmp(va, vb, cmp, signed)
                };
                let q = self.p(p);
                self.setp(p0, bool_op(c, bop, q));
                self.setp(p1, bool_op(!c, bop, q));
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
                let (va, vb) = (self.r(a), self.src(b));
                let c = if x {
                    self.extended_cmp(va, vb, cmp, signed)
                } else {
                    int_cmp(va, vb, cmp, signed)
                };
                let c = bool_op(c, bop, self.p(p));
                let v = if c {
                    if bf {
                        0x3f80_0000
                    } else {
                        u32::MAX
                    }
                } else {
                    0
                };
                self.set(d, v);
                if bit(w, 47) {
                    if x {
                        return Err(self.unsupported("ISET.CC with X"));
                    }
                    self.set_cc(Flags {
                        z: v == 0,
                        s: !bf && v != 0,
                        c: false,
                        o: false,
                    });
                }
            }
            Op::Psetp {
                p0,
                p1,
                a,
                b,
                op1,
                op2,
                c,
            } => {
                let first = bool_op(self.p(a), op1, self.p(b));
                let q = self.p(c);
                self.setp(p0, bool_op(first, op2, q));
                self.setp(p1, bool_op(!first, op2, q));
            }
            Op::Pset {
                d,
                a,
                b,
                op1,
                op2,
                c,
                bf,
            } => {
                if bit(w, 47) {
                    return Err(self.unsupported("PSET.CC"));
                }
                let v = bool_op(bool_op(self.p(a), op1, self.p(b)), op2, self.p(c));
                let t = if bf { 0x3f80_0000 } else { u32::MAX };
                self.set(d, if v { t } else { 0 });
            }
            Op::Csetp { p0, p1, cc, bop, p } => {
                let c = self.flow(cc)?;
                let q = self.p(p);
                self.setp(p0, bool_op(c, bop, q));
                self.setp(p1, bool_op(!c, bop, q));
            }
            Op::R2p { a, mask, byte, cc } => {
                let src = self.r(a);
                let mask = self.src(mask);
                let base = u32::from(byte) * 8;
                if cc {
                    let mut f = self.cc;
                    for i in 0..4 {
                        if mask >> i & 1 != 0 {
                            let v = src >> (base + i) & 1 != 0;
                            match i {
                                0 => f.z = v,
                                1 => f.s = v,
                                2 => f.c = v,
                                _ => f.o = v,
                            }
                        }
                    }
                    self.set_cc(f);
                } else {
                    for i in 0..7u32 {
                        if mask >> i & 1 != 0 {
                            self.setp(i as u8, src >> (base + i) & 1 != 0);
                        }
                    }
                }
            }
            Op::I2f { d, s, .. } => {
                let v = self.i2f(self.src(s))?;
                self.setf(d, v);
            }
            Op::F2i { d, s, m, round, .. } => {
                let v = self.f2i(self.fsrc(s), m, round)?;
                self.set(d, v);
            }
            Op::F2f {
                d,
                s,
                m,
                round,
                sat,
            } => {
                if bit(w, 47) {
                    return Err(self.unsupported("F2F.CC"));
                }
                if bits(w, 8, 2) != 2 || bits(w, 10, 2) != 2 {
                    return Err(self.unsupported("F2F other than F32 to F32"));
                }
                let ftz = bit(w, 44);
                let x = abs_neg(ftz_if(self.fsrc(s), ftz), m);
                let mut v = match round {
                    None => x + 0.0,
                    Some(Rounding::Nearest) => x.round_ties_even(),
                    Some(Rounding::Floor) => x.floor(),
                    Some(Rounding::Ceil) => x.ceil(),
                    Some(Rounding::Trunc) => x.trunc(),
                };
                v = ftz_if(v, ftz);
                if sat {
                    v = saturate(v);
                }
                self.setf(d, v);
            }
            Op::I2i { d, s, .. } => {
                let v = self.i2i(self.src(s))?;
                self.set(d, v);
            }
            Op::Iadd { d, a, b, .. } => self.iadd(d, a, b)?,
            Op::Iadd3 {
                d,
                a,
                b,
                c,
                neg,
                x,
                cc,
            } => {
                if w >> 60 == 5 && bits(w, 31, 8) != 0 {
                    return Err(self.unsupported("IADD3 shift or half select"));
                }
                if cc {
                    return Err(self.unsupported("IADD3.CC"));
                }
                let n = |v: u32, on: bool| if on { v.wrapping_neg() } else { v };
                let mut v = n(self.r(a), neg[0]).wrapping_add(n(self.src(b), neg[1]));
                if x {
                    v = v.wrapping_add(u32::from(self.cc.c));
                }
                v = v.wrapping_add(n(self.r(c), neg[2]));
                self.set(d, v);
            }
            Op::Iscadd {
                d,
                a,
                b,
                shift,
                neg_a,
                neg_b,
            } => {
                if bit(w, 47) {
                    return Err(self.unsupported("ISCADD.CC"));
                }
                let (mut x, mut y) = (self.r(a), self.src(b));
                if neg_a && neg_b {
                    y = y.wrapping_add(1);
                } else {
                    if neg_a {
                        x = x.wrapping_neg();
                    }
                    if neg_b {
                        y = y.wrapping_neg();
                    }
                }
                self.set(d, (x << shift).wrapping_add(y));
            }
            Op::Xmad {
                d,
                a,
                b,
                c,
                signed_a,
                hi_a,
                hi_b,
                mode,
                psl,
                mrg,
                x,
                cc,
                ..
            } => {
                if x {
                    return Err(self.unsupported("XMAD.X"));
                }
                if cc {
                    return Err(self.unsupported("XMAD.CC"));
                }
                // Eden reads the B sign bit (49) in every form, the immediate one included.
                let signed_b = bit(w, 49);
                let vb = self.src(b);
                let va = extract(self.r(a), if hi_a { 16 } else { 0 }, 16, signed_a);
                let hb = extract(vb, if hi_b { 16 } else { 0 }, 16, signed_b);
                let mut product = va.wrapping_mul(hb);
                if psl {
                    product <<= 16;
                }
                let vc = self.src(c);
                let opc = match mode {
                    0 => vc,
                    1 => vc & 0xffff,
                    2 => vc >> 16,
                    4 => (vb << 16).wrapping_add(vc),
                    _ => return Err(self.unsupported(format!("XMAD mode {mode}"))),
                };
                let mut v = product.wrapping_add(opc);
                if mrg {
                    v = (v & 0xffff) | (vb & 0xffff) << 16;
                }
                self.set(d, v);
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
                if x {
                    return Err(self.unsupported("LOP.X"));
                }
                let mut va = self.r(a);
                let mut vb = self.src(b);
                if inv_a {
                    va = !va;
                }
                if inv_b {
                    vb = !vb;
                }
                let v = match op {
                    LogicOp::And => va & vb,
                    LogicOp::Or => va | vb,
                    LogicOp::Xor => va ^ vb,
                    LogicOp::PassB => vb,
                };
                // Only the register forms write a predicate (LOP32I has none).
                if w >> 60 >= 3 {
                    let pv = match p_mode {
                        0 => false,
                        1 => true,
                        2 => v == 0,
                        _ => v != 0,
                    };
                    self.setp(p_out, pv);
                }
                if cc {
                    self.set_cc(Flags {
                        z: v == 0,
                        s: (v as i32) < 0,
                        c: false,
                        o: false,
                    });
                }
                self.set(d, v);
            }
            Op::Lop3 { .. } => return Err(self.unsupported("LOP3")),
            Op::Shl { d, a, b, wrap } => {
                if bit(w, 43) || bit(w, 47) {
                    return Err(self.unsupported("SHL.X or SHL.CC"));
                }
                let n = self.src(b);
                let v = self.r(a);
                let v = if wrap {
                    v << (n & 31)
                } else if n < 32 {
                    v << n
                } else {
                    0
                };
                self.set(d, v);
            }
            Op::Shr {
                d,
                a,
                b,
                signed,
                wrap,
            } => {
                if bit(w, 43) || bit(w, 47) {
                    return Err(self.unsupported("SHR.X or SHR.CC"));
                }
                let mut v = self.r(a);
                if bit(w, 40) {
                    v = v.reverse_bits();
                }
                let n = self.src(b);
                let n = if wrap { n & 31 } else { n };
                let v = if signed {
                    ((v as i32) >> n.min(31)) as u32
                } else if n < 32 {
                    v >> n
                } else {
                    0
                };
                self.set(d, v);
            }
            Op::Ald {
                d,
                base,
                offset,
                count,
                output,
            } => {
                if base != RZ || output || bit(w, 31) || bits(w, 39, 8) != 0xff {
                    return Err(self.unsupported("indexed, output or patch ALD"));
                }
                for c in 0..u32::from(count) {
                    let v = self.load_attr(offset + 4 * c)?;
                    self.set(d.wrapping_add(c as u8), v);
                }
            }
            Op::Ast {
                s,
                base,
                offset,
                count,
            } => {
                if self.m.kind != Kind::Vertex {
                    return Err(self.unsupported("AST outside a vertex stage"));
                }
                if base != RZ || bit(w, 31) || bits(w, 39, 8) != 0xff {
                    return Err(self.unsupported("indexed or patch AST"));
                }
                for c in 0..u32::from(count) {
                    let v = self.r(s.wrapping_add(c as u8));
                    self.store_attr(offset + 4 * c, v)?;
                }
            }
            Op::Ldc {
                d,
                base,
                bank,
                offset,
                ..
            } => {
                let size = bits(w, 48, 3);
                let mode = bits(w, 44, 2);
                let mut addr = self.r(base).wrapping_add(offset as u32);
                let mut bank = u32::from(bank);
                match mode {
                    0 => {}
                    // Segmented: the address's top half adds to the bank.
                    1 => {
                        bank += addr >> 16;
                        addr &= 0xffff;
                    }
                    _ => return Err(self.unsupported(format!("LDC mode {mode}"))),
                }
                let bank = u8::try_from(bank).map_err(|_| self.fault("LDC bank past 255"))?;
                match size {
                    0..=3 => {
                        let len = if size < 2 { 8 } else { 16 };
                        let word = self.cbuf(bank, addr & !3);
                        let v = extract(word, (addr & 3) * 8, len, size & 1 == 1);
                        self.set(d, v);
                    }
                    4 => {
                        let v = self.cbuf(bank, addr & !3);
                        self.set(d, v);
                    }
                    5 => {
                        let lo = self.cbuf(bank, addr & !3);
                        let hi = self.cbuf(bank, (addr & !3).wrapping_add(4));
                        self.set(d, lo);
                        self.set(d.wrapping_add(1), hi);
                    }
                    _ => return Err(self.unsupported(format!("LDC size {size}"))),
                }
            }
            Op::Ipa {
                d,
                attr,
                base,
                mode,
                mul,
                sat,
            } => self.ipa(d, attr, base, mode, mul, sat)?,
            Op::Texs {
                d0,
                d1,
                a,
                b,
                handle,
                target,
                mask,
            } => self.texs(d0, d1, a, b, handle, target, mask)?,
            Op::Tmml { d, a, handle, .. } => {
                let slot = self.sampler_slot(handle)?;
                if bit(w, 35) {
                    return Err(self.unsupported("TMML.NDV"));
                }
                if bits(w, 28, 3) != 2 {
                    return Err(self.unsupported("TMML target other than 2D"));
                }
                let mask = bits(w, 31, 4);
                if mask & 0b1100 != 0 {
                    return Err(self.unsupported("TMML B/A results"));
                }
                // Both LOD results are the level `ir::Inputs::lod` models, as 8.8 fixed point
                // (the level an implicit fetch at the same coordinates samples).
                let next = |r: u8| if r == RZ { RZ } else { r + 1 };
                let lod = self
                    .inputs
                    .lod(slot, ir::ftz(self.fr(a)), ir::ftz(self.fr(next(a))));
                let word = ir::lod_word(lod);
                let mut reg = d;
                for e in 0..2 {
                    if mask >> e & 1 != 0 {
                        self.set(reg, word);
                        reg = reg.wrapping_add(1);
                    }
                }
            }
            Op::S2r { .. } => return Err(self.unsupported("S2R in a graphics stage")),
        }
        Ok(Flow::Next)
    }

    /// Eden `ExtendedIntegerCompare` (`.X` compares).
    fn extended_cmp(&self, a: u32, b: u32, cmp: IntCmp, signed: bool) -> bool {
        let carry = u32::from(self.cc.c);
        let z = self.cc.z;
        let mid = a.wrapping_add(!b).wrapping_add(carry) as i32;
        let flip = !signed && (((a as i32) < 0) != ((b as i32) < 0));
        let lt = if flip { mid >= 0 } else { mid < 0 };
        let gt = if flip { mid <= 0 } else { mid > 0 };
        match cmp {
            IntCmp::F => false,
            IntCmp::T => true,
            IntCmp::Lt => lt,
            IntCmp::Eq => mid == 0 && z,
            IntCmp::Le => lt || (mid == 0 && z),
            IntCmp::Gt => gt || (mid == 0 && !z),
            IntCmp::Ne => mid != 0 || !z,
            IntCmp::Ge => {
                let ge = if flip { mid < 0 } else { mid >= 0 };
                ge || (mid == 0 && z)
            }
        }
    }

    fn iadd(&mut self, d: u8, a: u8, b: Src) -> Result<(), Error> {
        let w = self.word;
        let short = w >> 60 < 3;
        let (po, neg_a, neg_b, x, cc, sat) = if short {
            let po = bits(w, 55, 2) == 3;
            (
                po,
                !po && bit(w, 56),
                false,
                bit(w, 53),
                bit(w, 52),
                bit(w, 54),
            )
        } else {
            let po = bits(w, 48, 2) == 3;
            (
                po,
                bit(w, 49),
                !po && bit(w, 48),
                bit(w, 43),
                bit(w, 47),
                bit(w, 50),
            )
        };
        if sat {
            return Err(self.unsupported("IADD.SAT"));
        }
        if cc && (x || po) {
            return Err(self.unsupported("IADD.CC with X or PO"));
        }
        let mut va = self.r(a);
        if neg_a {
            va = va.wrapping_neg();
        }
        let mut vb = self.src(b);
        if neg_b {
            vb = vb.wrapping_neg();
        }
        let (mut v, carry) = va.overflowing_add(vb);
        if x {
            v = v.wrapping_add(u32::from(self.cc.c));
        }
        if po {
            v = v.wrapping_add(1);
        }
        if cc {
            let overflow = ((va ^ v) & (vb ^ v)) >> 31 != 0;
            self.set_cc(Flags {
                z: v == 0,
                s: (v as i32) < 0,
                c: carry,
                o: overflow,
            });
        }
        self.set(d, v);
        Ok(())
    }

    fn i2f(&self, src: u32) -> Result<f32, Error> {
        let w = self.word;
        if bit(w, 47) {
            return Err(self.unsupported("I2F.CC"));
        }
        if bits(w, 8, 2) != 2 {
            return Err(self.unsupported("I2F to other than F32"));
        }
        let format = bits(w, 10, 2);
        let signed = bit(w, 13);
        let selector = bits(w, 41, 2) as u32;
        let (abs, neg) = (bit(w, 49), bit(w, 45));
        let small_abs = |v: u32, n: u32| {
            let least = (-(1i64 << (n - 1))) as u32;
            if v == least {
                v
            } else {
                (v as i32).unsigned_abs()
            }
        };
        let (value, size) = match format {
            0 => {
                let v = extract(src, selector * 8, 8, signed);
                (if abs { small_abs(v, 8) } else { v }, 8)
            }
            1 => {
                if selector & 1 != 0 {
                    return Err(self.unsupported("I2F 16-bit odd selector"));
                }
                let v = extract(src, selector * 8, 16, signed);
                (if abs { small_abs(v, 16) } else { v }, 16)
            }
            2 => {
                if selector != 0 {
                    return Err(self.unsupported("I2F 32-bit selector"));
                }
                let v = if abs && signed {
                    (src as i32).wrapping_abs() as u32
                } else {
                    src
                };
                (v, 32)
            }
            _ => return Err(self.unsupported("I2F from 64 bits")),
        };
        let exact = if signed {
            f64::from(value as i32)
        } else {
            f64::from(value)
        };
        let mut v = round_to_f32(exact, bits(w, 39, 2));
        if neg {
            let least = (-(1i64 << (size - 1))) as u32;
            if abs || !signed || value != least {
                v = -v;
            }
        }
        Ok(v)
    }

    fn f2i(&self, x: f32, m: FMod, round: Rounding) -> Result<u32, Error> {
        let w = self.word;
        if bit(w, 47) {
            return Err(self.unsupported("F2I.CC"));
        }
        if bits(w, 10, 2) != 2 {
            return Err(self.unsupported("F2I from other than F32"));
        }
        let signed = bit(w, 12);
        let (lo, hi): (f64, f64) = match (bits(w, 8, 2), signed) {
            (1, true) => (f64::from(i16::MIN), f64::from(i16::MAX)),
            (1, false) => (0.0, f64::from(u16::MAX)),
            (2, true) => (f64::from(i32::MIN), f64::from(i32::MAX)),
            (2, false) => (0.0, f64::from(u32::MAX)),
            _ => return Err(self.unsupported("F2I to 64 bits")),
        };
        let x = abs_neg(ftz_if(x, bit(w, 44)), m);
        if x.is_nan() {
            return Ok(0);
        }
        let r = match round {
            Rounding::Nearest => x.round_ties_even(),
            Rounding::Floor => x.floor(),
            Rounding::Ceil => x.ceil(),
            Rounding::Trunc => x.trunc(),
        };
        // Eden clamps in f32 against the bounds cast to f32, then converts.
        let r = r.clamp(lo as f32, hi as f32);
        Ok(if signed { (r as i32) as u32 } else { r as u32 })
    }

    fn i2i(&mut self, src: u32) -> Result<u32, Error> {
        let w = self.word;
        let dst_width = bits(w, 8, 2);
        let src_width = bits(w, 10, 2);
        let (dst_signed, src_signed) = (bit(w, 12), bit(w, 13));
        let selector = bits(w, 41, 3) as u32;
        let width = |v: u64| match v {
            0 => Some(8u32),
            1 => Some(16),
            2 => Some(32),
            _ => None,
        };
        let (Some(dw), Some(sw)) = (width(dst_width), width(src_width)) else {
            return Err(self.unsupported("I2I 64-bit"));
        };
        if (sw == 16 && selector & 1 != 0) || (sw == 32 && selector != 0) {
            return Err(self.unsupported("I2I selector"));
        }
        let mut v = extract(src, selector * 8, sw, src_signed);
        if bit(w, 49) {
            v = (v as i32).wrapping_abs() as u32;
        }
        if bit(w, 45) {
            v = v.wrapping_neg();
        }
        let result = if bit(w, 50) {
            let both = dst_signed && src_signed;
            let (min, max): (i64, i64) = match dw {
                8 => (
                    if both { -0x80 } else { 0 },
                    if dst_signed { 0x7f } else { 0xff },
                ),
                16 => (
                    if both { -0x8000 } else { 0 },
                    if dst_signed { 0x7fff } else { 0xffff },
                ),
                _ => (
                    if both { i64::from(i32::MIN) } else { 0 },
                    if dst_signed {
                        i64::from(i32::MAX)
                    } else {
                        i64::from(u32::MAX)
                    },
                ),
            };
            let value = if !dst_signed && src_signed {
                i64::from((v as i32).max(0))
            } else if both {
                i64::from(v as i32)
            } else {
                i64::from(v)
            };
            if both {
                value.clamp(min, max) as u32
            } else {
                // Unsigned clamp of the 32-bit pattern.
                (value as u32 as i64).clamp(min, max) as u32
            }
        } else {
            extract(v, 0, dw, false)
        };
        if bit(w, 47) {
            self.set_cc(Flags {
                z: result == 0,
                s: (result as i32) < 0,
                c: false,
                o: false,
            });
        }
        Ok(result)
    }

    fn ipa(
        &mut self,
        d: u8,
        attr: u32,
        base: u8,
        mode: u8,
        mul: u8,
        sat: bool,
    ) -> Result<(), Error> {
        let w = self.word;
        if self.m.kind != Kind::Pixel {
            return Err(self.unsupported("IPA outside a pixel stage"));
        }
        if bit(w, 38) && base != RZ {
            return Err(self.unsupported("indexed IPA"));
        }
        if bits(w, 52, 2) != 0 {
            return Err(self.unsupported("IPA centroid/offset sample mode"));
        }
        let mut v = match attr {
            // Position W: the hardware's 1/w, fed as 1 so the code's reciprocal is exact.
            0x7c => 1.0f32,
            0x80..=0x27c => {
                let n = ((attr - 0x80) / 16) as u8;
                let c = ((attr / 4) % 4) as u8;
                let mut v = f32::from_bits(self.inputs.varying(n, c));
                let imap = self.m.imap[n as usize];
                let first = (0..4)
                    .map(|k| imap >> (2 * k) & 3)
                    .find(|&k| k != 0)
                    .unwrap_or(0);
                // Perspective (2) or unused (0): the host value times position W.
                if first == 2 || first == 0 {
                    v *= 1.0;
                }
                v
            }
            _ => return Err(self.unsupported(format!("IPA a[{attr:#x}]"))),
        };
        if mode == 1 {
            v *= self.fr(mul);
        }
        if sat {
            v = saturate(v);
        }
        self.setf(d, v);
        Ok(())
    }

    fn sampler_slot(&self, handle: u32) -> Result<u8, Error> {
        if handle < 8 || !handle.is_multiple_of(2) || handle > 8 + 2 * 15 {
            return Err(self.unsupported(format!("texture handle {handle}")));
        }
        Ok(((handle - 8) / 2) as u8)
    }

    #[allow(clippy::too_many_arguments)]
    fn texs(
        &mut self,
        d0: u8,
        d1: u8,
        a: u8,
        b: u8,
        handle: u32,
        target: TexTarget,
        mask: u8,
    ) -> Result<(), Error> {
        let w = self.word;
        // Bit 59 is the precision: 0 packs half floats (Eden `Precision::F16`), 1 is F32.
        if !bit(w, 59) {
            return Err(self.unsupported("TEXS.F16"));
        }
        let slot = self.sampler_slot(handle)?;
        let next = |r: u8| if r == RZ { RZ } else { r + 1 };
        let (u, v, lod, layer) = match target {
            TexTarget::D2 => (self.fr(a), self.fr(b), None, None),
            TexTarget::D2LodZero => (self.fr(a), self.fr(b), Some(0.0), None),
            TexTarget::D2LodLevel => (self.fr(a), self.fr(next(a)), Some(self.fr(b)), None),
            // 2D arrays: the layer is a[15:0] as an unsigned 16-bit integer, u is a + 1.
            TexTarget::Array2D => (self.fr(next(a)), self.fr(b), None, Some(self.r(a) & 0xffff)),
            TexTarget::Array2DLodZero => (
                self.fr(next(a)),
                self.fr(b),
                Some(0.0),
                Some(self.r(a) & 0xffff),
            ),
            other => return Err(self.unsupported(format!("TEXS target {other:?}"))),
        };
        let lod = lod.map(ir::ftz);
        let texel = match layer {
            Some(l) => self.inputs.tex_layer(slot, l, ir::ftz(u), ir::ftz(v), lod),
            None => self.inputs.tex(slot, ir::ftz(u), ir::ftz(v), lod),
        };
        const RG: [u8; 8] = [1, 2, 4, 8, 3, 9, 10, 12];
        const RGBA: [u8; 5] = [7, 11, 13, 14, 15];
        let comps = if d1 == RZ {
            RG[mask as usize & 7]
        } else {
            *RGBA
                .get(mask as usize)
                .ok_or_else(|| self.unsupported(format!("TEXS mask {mask}")))?
        };
        let dests = [d0, next(d0), d1, next(d1)];
        let mut k = 0;
        for (c, &value) in texel.iter().enumerate() {
            if comps >> c & 1 != 0 {
                self.setf(dests[k], value);
                k += 1;
            }
        }
        Ok(())
    }
}

enum Flow {
    Next,
    Jump(u32),
    Exit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directed_rounding_steps_toward_its_side() {
        let x = 1.0f64 + 1e-12;
        assert_eq!(round_to_f32(x, 3), 1.0);
        assert_eq!(round_to_f32(x, 2), next_up(1.0));
        assert_eq!(round_to_f32(-x, 3), -1.0);
        assert_eq!(round_to_f32(-x, 1), -next_up(1.0));
        assert_eq!(round_to_f32(1e300, 3), f32::MAX);
    }

    #[test]
    fn half_extraction_sign_extends() {
        assert_eq!(extract(0x8000_0000, 16, 16, true), 0xffff_8000);
        assert_eq!(extract(0x8000_0000, 16, 16, false), 0x8000);
        assert_eq!(extract(0x1234_5678, 0, 16, false), 0x5678);
    }

    use crate::harness::{self, CorpusFile, CorpusPart, Life, PartInputs};
    use crate::ir::{Inputs, Output};

    /// A corpus file, or `None` (test skipped) when the corpus is not on this machine.
    fn corpus_file(rel: &str) -> Option<CorpusFile> {
        let root = harness::corpus_root();
        let path = root.join(rel);
        if !path.exists() {
            eprintln!("corpus file {rel} not found; skipped");
            return None;
        }
        Some(CorpusFile::load(&root, &path).unwrap())
    }

    fn part_drawing(file: &CorpusFile, program: i32) -> &CorpusPart {
        file.parts
            .iter()
            .find(|p| p.shader_index == program)
            .unwrap()
    }

    fn f(r: &ir::Result, o: Output) -> Option<f32> {
        r.outputs.get(&o).map(|&w| f32::from_bits(w))
    }

    /// runtime.md 2.1: a dead or unborn particle's vertex goes to clip (0, 0, far * 5) and the
    /// half exits without writing w; an alive one writes all four.
    #[test]
    fn dead_and_unborn_particles_are_sent_past_the_far_plane() {
        let Some(file) = corpus_file("boss/marx/ef_marx.eff") else {
            return;
        };
        let part = part_drawing(&file, 211);
        let m = Machine::new(file.vertex(part).unwrap(), Kind::Vertex).unwrap();
        let inputs = part.inputs(11);
        let (mut away, mut alive) = (0, 0);
        for i in 0..64 {
            let s = inputs.sample(i);
            let r = m.run(&s).unwrap();
            let far = f32::from_bits(s.cbuf(harness::bank::VIEW, 0x124));
            if s.life == Life::Alive {
                alive += 1;
                assert!(r.outputs.contains_key(&Output::Position(3)));
            } else {
                away += 1;
                assert_eq!(f(&r, Output::Position(0)), Some(0.0));
                assert_eq!(f(&r, Output::Position(1)), Some(0.0));
                assert_eq!(f(&r, Output::Position(2)), Some(far * 5.0));
                assert!(!r.outputs.contains_key(&Output::Position(3)));
            }
        }
        assert!(away > 0 && alive > 0);
    }

    /// The quad corner comes from gl_VertexID: four ids give the four UV corners (varying 1).
    #[test]
    fn quad_corners_follow_the_vertex_id() {
        let Some(file) = corpus_file("boss/marx/ef_marx.eff") else {
            return;
        };
        let part = part_drawing(&file, 211);
        let m = Machine::new(file.vertex(part).unwrap(), Kind::Vertex).unwrap();
        let inputs = part.inputs(5);
        let mut corners = std::collections::BTreeSet::new();
        for i in 0..64 {
            let s = inputs.sample(i);
            if s.life != Life::Alive {
                continue;
            }
            let r = m.run(&s).unwrap();
            let uv = |c| {
                f(
                    &r,
                    Output::Varying {
                        location: 1,
                        comp: c,
                    },
                )
                .unwrap()
            };
            corners.insert((s.vertex_id, uv(0).to_bits(), uv(1).to_bits()));
        }
        let uvs: std::collections::BTreeSet<(u32, u32)> =
            corners.iter().map(|&(_, u, v)| (u, v)).collect();
        assert_eq!(corners.len(), 4, "{corners:?}");
        assert_eq!(uvs.len(), 4, "{uvs:?}");
    }

    /// The integer division every pattern-animated half carries (isa.md 7.2): `I2I.CC RZ,
    /// divisor` then `CSETP.NEU` then `SEL quotient, -1`. A zero divisor (static +0x308) must
    /// select -1; the part's own divisor (1) selects the quotient.
    #[test]
    fn a_zero_divisor_selects_minus_one() {
        let Some(file) = corpus_file("ui/matchup/ef_matchup.eff") else {
            return;
        };
        let part = part_drawing(&file, 17);
        let m = Machine::new(file.vertex(part).unwrap(), Kind::Vertex).unwrap();
        let selected = |inputs: &PartInputs| {
            let mut out = Vec::new();
            let s = inputs.sample(0);
            m.run_traced(&s, &mut |step| {
                if step.addr == 0x1630 && step.executed {
                    out.extend(step.writes.iter().map(|w| w.1));
                }
            })
            .unwrap();
            out
        };
        let own = part.inputs(1);
        assert_eq!(read(&own.static_block, 0x308), 1.0);
        assert_ne!(selected(&own), vec![u32::MAX]);
        let mut zero = own.clone();
        zero.static_block[0x308..0x30c].copy_from_slice(&0f32.to_le_bytes());
        assert_eq!(selected(&zero), vec![u32::MAX]);
    }

    fn read(block: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(block[at..at + 4].try_into().unwrap())
    }

    /// Pixel halves hand over the colour components their SPH output map names, from R0..R3.
    #[test]
    fn pixel_halves_write_the_components_their_header_names() {
        let Some(file) = corpus_file("fighter/edge/ef_edge.eff") else {
            return;
        };
        let mut checked = 0;
        for part in file.parts.iter().take(200) {
            let fs = file.pixel(part).unwrap();
            let mask = u32::from_le_bytes(fs.code[0x48..0x4c].try_into().unwrap()) & 0xf;
            let m = Machine::new(fs, Kind::Pixel).unwrap();
            let r = m.run(&part.inputs(2).sample(0)).unwrap();
            let written: u32 = (0..4)
                .filter(|&c| r.outputs.contains_key(&Output::Color(c)))
                .map(|c| 1 << c)
                .sum();
            assert_eq!(written, mask);
            checked += 1;
        }
        assert!(checked > 0);
    }
}
