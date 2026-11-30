//! The program form the generators build and the backend lowers to Maxwell: straight-line SSA over
//! 32-bit words, with predicates as booleans and branches expressed as selects.
//!
//! Float operations follow what the game's compiler emits everywhere: denormals flush to zero
//! (`.FTZ`) on input and output. Everything is evaluated in `f32`, so a program evaluated here and
//! the same program run as Maxwell agree up to the hardware's approximate `MUFU` results.

use std::collections::BTreeMap;

/// A value in a [`Program`]: the index of the node that makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Value(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl Cmp {
    fn holds<T: PartialOrd>(self, a: T, b: T) -> bool {
        match self {
            Cmp::Lt => a < b,
            Cmp::Le => a <= b,
            Cmp::Gt => a > b,
            Cmp::Ge => a >= b,
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
        }
    }
}

/// One operation. Operands are earlier values; every node makes one 32-bit word (a float, an
/// integer, or a boolean held as 0 / 1), except [`Node::Tex`], whose four lanes are read with
/// [`Node::Lane`].
#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    /// A float literal.
    F(f32),
    /// An integer literal.
    I(u32),
    /// A word of constant bank `bank` (hardware bank: reflection slot + 3) at byte `offset`.
    Cbuf {
        bank: u8,
        offset: u32,
    },
    /// `c[bank][base + offset]`, `base` an integer byte offset (LDC).
    CbufAt {
        bank: u8,
        base: Value,
        offset: i32,
    },
    /// Component `comp` (0..4) of the vertex attribute the reflection names `name`
    /// (`sysLocalPosAttr`, `sysPosAttr`, ...).
    Attr {
        name: String,
        comp: u8,
    },
    /// `gl_VertexID`, an integer.
    VertexId,
    /// Component `comp` of the varying at `location`, perspective-interpolated (pixel halves).
    Varying {
        location: u8,
        comp: u8,
    },

    Fadd(Value, Value),
    Fmul(Value, Value),
    /// `a * b + c`, fused.
    Ffma(Value, Value, Value),
    Fneg(Value),
    Fabs(Value),
    Fmin(Value, Value),
    Fmax(Value, Value),
    /// Clamp to [0, 1].
    Sat(Value),
    Rcp(Value),
    Rsq(Value),
    Sqrt(Value),
    /// Of an angle in radians.
    Sin(Value),
    Cos(Value),
    Ex2(Value),
    Lg2(Value),
    Floor(Value),
    Trunc(Value),
    /// Float to integer, truncating toward zero, saturating at the type's range.
    F2I {
        value: Value,
        signed: bool,
    },
    I2F {
        value: Value,
        signed: bool,
    },

    Iadd(Value, Value),
    /// Low 32 bits of the product.
    Imul(Value, Value),
    Shl(Value, u8),
    /// Logical (unsigned) or arithmetic (signed) right shift.
    Shr {
        value: Value,
        by: u8,
        signed: bool,
    },
    And(Value, Value),
    Or(Value, Value),
    Xor(Value, Value),

    /// Float compare; NaN compares false except for `Ne`.
    Fcmp(Cmp, Value, Value),
    Icmp {
        cmp: Cmp,
        signed: bool,
        a: Value,
        b: Value,
    },
    Not(Value),
    BoolAnd(Value, Value),
    BoolOr(Value, Value),
    /// `cond ? a : b`.
    Select {
        cond: Value,
        a: Value,
        b: Value,
    },

    /// A 2D fetch of the texture bound at sampler `slot` (0..2 textures, 3 frame copy, 4 depth
    /// copy): `lod` `None` is the hardware's own level (pixel halves), `Some` an explicit level.
    /// With `layer` (an integer; its low 16 bits are used) the texture is a 2D array and the
    /// fetch reads that layer.
    Tex {
        slot: u8,
        u: Value,
        v: Value,
        lod: Option<Value>,
        layer: Option<Value>,
    },
    /// Lane `lane` (0 r .. 3 a) of a [`Node::Tex`].
    Lane(Value, u8),
    /// The level of detail the hardware picks for an implicit-level fetch of sampler `slot` at
    /// (u, v), as `TMML` reports it: an unsigned integer, the level in 8.8 fixed point (pixel
    /// halves).
    TexLod {
        slot: u8,
        u: Value,
        v: Value,
    },
    /// Discard the pixel when `cond` holds (pixel halves).
    Kill(Value),
}

/// Where a vertex half writes: clip position, or a generic varying location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Output {
    /// Clip-space position, component 0..4.
    Position(u8),
    /// Varying `location` (0..32), component 0..4.
    Varying { location: u8, comp: u8 },
    /// Pixel colour target 0, component 0..4.
    Color(u8),
}

/// A program: nodes in order (each operand comes earlier) and the values it writes.
#[derive(Debug, Clone, Default)]
pub struct Program {
    pub nodes: Vec<Node>,
    pub outputs: BTreeMap<Output, Value>,
    /// [`Node::Kill`] nodes, in order.
    pub kills: Vec<Value>,
}

impl Program {
    pub fn push(&mut self, node: Node) -> Value {
        if let Node::Kill(_) = node {
            self.kills.push(Value(self.nodes.len() as u32));
        }
        self.nodes.push(node);
        Value(self.nodes.len() as u32 - 1)
    }

    pub fn f(&mut self, v: f32) -> Value {
        self.push(Node::F(v))
    }

    pub fn write(&mut self, output: Output, value: Value) {
        self.outputs.insert(output, value);
    }
}

/// What a program reads, for [`eval`].
pub trait Inputs {
    /// The 32-bit word at `c[bank][offset]`; 0 past the end of a bound block.
    fn cbuf(&self, bank: u8, offset: u32) -> u32;
    fn attr(&self, name: &str, comp: u8) -> u32;
    fn vertex_id(&self) -> u32;
    fn varying(&self, location: u8, comp: u8) -> u32;
    /// RGBA of the texture at `slot`, sampled at (u, v), level `lod` (`None`: the level
    /// [`Inputs::lod`] gives).
    fn tex(&self, slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4];
    /// [`Inputs::tex`] of layer `layer` of a 2D array texture. The default ignores the layer;
    /// an implementation that models textures should not (and a wrapper should pass it on).
    fn tex_layer(&self, slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        let _ = layer;
        self.tex(slot, u, v, lod)
    }
    /// The level an implicit-level fetch of `slot` at (u, v) samples (the hardware's, from
    /// screen-space derivatives); 0 unless an implementation models it.
    fn lod(&self, slot: u8, u: f32, v: f32) -> f32 {
        let _ = (slot, u, v);
        0.0
    }
}

/// `TMML`'s word for level `lod`: unsigned 8.8 fixed point, truncated, saturating.
pub fn lod_word(lod: f32) -> u32 {
    let x = (ftz(lod) * 256.0).trunc();
    if x.is_nan() {
        0
    } else {
        x.clamp(0.0, u32::MAX as f32) as u32
    }
}

/// The words a program wrote, and whether a kill fired.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Result {
    pub outputs: BTreeMap<Output, u32>,
    pub killed: bool,
}

/// Flush a denormal to (signed) zero, as `.FTZ` does.
pub fn ftz(x: f32) -> f32 {
    if x.is_subnormal() {
        0.0f32.copysign(x)
    } else {
        x
    }
}

/// Evaluate `program` on `inputs`.
pub fn eval(program: &Program, inputs: &dyn Inputs) -> Result {
    let mut words: Vec<u32> = Vec::with_capacity(program.nodes.len());
    let mut lanes: BTreeMap<u32, [f32; 4]> = BTreeMap::new();
    let mut killed = false;
    for (index, node) in program.nodes.iter().enumerate() {
        let w = |v: &Value| words[v.0 as usize];
        let fl = |v: &Value| ftz(f32::from_bits(words[v.0 as usize]));
        let out = |x: f32| ftz(x).to_bits();
        let b = |x: bool| u32::from(x);
        let word = match node {
            Node::F(x) => x.to_bits(),
            Node::I(x) => *x,
            Node::Cbuf { bank, offset } => inputs.cbuf(*bank, *offset),
            Node::CbufAt { bank, base, offset } => {
                inputs.cbuf(*bank, (w(base) as i64 + i64::from(*offset)) as u32)
            }
            Node::Attr { name, comp } => inputs.attr(name, *comp),
            Node::VertexId => inputs.vertex_id(),
            Node::Varying { location, comp } => inputs.varying(*location, *comp),
            Node::Fadd(a, c) => out(fl(a) + fl(c)),
            Node::Fmul(a, c) => out(fl(a) * fl(c)),
            Node::Ffma(a, c, d) => out(fl(a).mul_add(fl(c), fl(d))),
            Node::Fneg(a) => out(-fl(a)),
            Node::Fabs(a) => out(fl(a).abs()),
            Node::Fmin(a, c) => out(fl(a).min(fl(c))),
            Node::Fmax(a, c) => out(fl(a).max(fl(c))),
            Node::Sat(a) => {
                let x = fl(a);
                out(if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) })
            }
            Node::Rcp(a) => out(1.0 / fl(a)),
            Node::Rsq(a) => out(1.0 / fl(a).sqrt()),
            Node::Sqrt(a) => out(fl(a).sqrt()),
            Node::Sin(a) => out(fl(a).sin()),
            Node::Cos(a) => out(fl(a).cos()),
            Node::Ex2(a) => out(fl(a).exp2()),
            Node::Lg2(a) => out(fl(a).log2()),
            Node::Floor(a) => out(fl(a).floor()),
            Node::Trunc(a) => out(fl(a).trunc()),
            Node::F2I { value, signed } => {
                let x = fl(value).trunc();
                if *signed {
                    if x.is_nan() {
                        0
                    } else {
                        (x.clamp(i32::MIN as f32, i32::MAX as f32) as i32) as u32
                    }
                } else if x.is_nan() {
                    0
                } else {
                    x.clamp(0.0, u32::MAX as f32) as u32
                }
            }
            Node::I2F { value, signed } => {
                if *signed {
                    out(w(value) as i32 as f32)
                } else {
                    out(w(value) as f32)
                }
            }
            Node::Iadd(a, c) => w(a).wrapping_add(w(c)),
            Node::Imul(a, c) => w(a).wrapping_mul(w(c)),
            Node::Shl(a, n) => w(a).checked_shl(u32::from(*n)).unwrap_or(0),
            Node::Shr { value, by, signed } => {
                if *signed {
                    ((w(value) as i32) >> (*by).min(31)) as u32
                } else {
                    w(value).checked_shr(u32::from(*by)).unwrap_or(0)
                }
            }
            Node::And(a, c) => w(a) & w(c),
            Node::Or(a, c) => w(a) | w(c),
            Node::Xor(a, c) => w(a) ^ w(c),
            Node::Fcmp(cmp, a, c) => {
                let (x, y) = (fl(a), fl(c));
                b(if x.is_nan() || y.is_nan() {
                    *cmp == Cmp::Ne
                } else {
                    cmp.holds(x, y)
                })
            }
            Node::Icmp {
                cmp,
                signed,
                a,
                b: c,
            } => b(if *signed {
                cmp.holds(w(a) as i32, w(c) as i32)
            } else {
                cmp.holds(w(a), w(c))
            }),
            Node::Not(a) => b(w(a) == 0),
            Node::BoolAnd(a, c) => b(w(a) != 0 && w(c) != 0),
            Node::BoolOr(a, c) => b(w(a) != 0 || w(c) != 0),
            Node::Select { cond, a, b: c } => {
                if w(cond) != 0 {
                    w(a)
                } else {
                    w(c)
                }
            }
            Node::Tex {
                slot,
                u,
                v,
                lod,
                layer,
            } => {
                let lod = lod.as_ref().map(fl);
                let texel = match layer {
                    Some(l) => inputs.tex_layer(*slot, w(l) & 0xffff, fl(u), fl(v), lod),
                    None => inputs.tex(*slot, fl(u), fl(v), lod),
                };
                lanes.insert(index as u32, texel);
                0
            }
            Node::TexLod { slot, u, v } => lod_word(inputs.lod(*slot, fl(u), fl(v))),
            Node::Lane(t, lane) => lanes
                .get(&t.0)
                .map(|l| out(l[usize::from(*lane & 3)]))
                .unwrap_or(0),
            Node::Kill(cond) => {
                killed |= w(cond) != 0;
                0
            }
        };
        words.push(word);
    }
    Result {
        outputs: program
            .outputs
            .iter()
            .map(|(output, value)| (*output, words[value.0 as usize]))
            .collect(),
        killed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoInputs;
    impl Inputs for NoInputs {
        fn cbuf(&self, _: u8, offset: u32) -> u32 {
            (offset as f32).to_bits()
        }
        fn attr(&self, _: &str, comp: u8) -> u32 {
            f32::from(comp).to_bits()
        }
        fn vertex_id(&self) -> u32 {
            3
        }
        fn varying(&self, _: u8, _: u8) -> u32 {
            0
        }
        fn tex(&self, _: u8, u: f32, v: f32, _: Option<f32>) -> [f32; 4] {
            [u, v, 0.0, 1.0]
        }
    }

    #[test]
    fn a_select_on_a_compare_picks_its_arm() {
        let mut p = Program::default();
        let a = p.push(Node::Cbuf { bank: 9, offset: 8 });
        let two = p.f(2.0);
        let gt = p.push(Node::Fcmp(Cmp::Gt, a, two));
        let s = p.push(Node::Select {
            cond: gt,
            a,
            b: two,
        });
        let m = p.push(Node::Ffma(s, two, two));
        p.write(Output::Position(0), m);
        let r = eval(&p, &NoInputs);
        assert_eq!(f32::from_bits(r.outputs[&Output::Position(0)]), 18.0);
    }

    #[test]
    fn denormals_flush_to_zero() {
        let mut p = Program::default();
        let tiny = p.f(1e-38);
        let half = p.f(0.5);
        let m = p.push(Node::Fmul(tiny, half));
        p.write(Output::Position(0), m);
        assert_eq!(eval(&p, &NoInputs).outputs[&Output::Position(0)], 0);
    }
}
