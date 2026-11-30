//! Random IR programs for checking the backend: every [`crate::ir::Node`] kind, typed dataflow (floats,
//! integers, booleans, texture fetches) with operands drawn mostly from recent values, the way a
//! real half's values are short-lived, and deterministic inputs to run them on.

use std::collections::BTreeMap;

use super::Kind;
use crate::ir::{self, Cmp, Node, Output, Program, Value};

/// SplitMix64.
#[derive(Clone, Debug)]
pub struct Rng(pub u64);

impl Rng {
    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// Uniform in 0..n.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    /// True `percent` times in 100.
    pub fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
    /// Uniform in [lo, hi).
    pub fn float(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * ((self.next_u64() >> 40) as f32 / (1u64 << 24) as f32)
    }
}

fn mix(mut h: u64, x: u64) -> u64 {
    h ^= x
        .wrapping_add(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2);
    let mut r = Rng(h);
    r.next_u64()
}

/// Names a vertex half reads.
pub const ATTRS: &[&str] = &[
    "sysLocalPosAttr",
    "sysLocalVecAttr",
    "sysScaleAttr",
    "sysRandomAttr",
    "sysInitRotateAttr",
    "sysPosAttr",
    "sysTexCoordAttr",
    "sysEmtMat0Attr",
    "sysColor0Attr",
];

/// Deterministic inputs: floats in modest ranges from a hash of what is read.
#[derive(Clone, Debug)]
pub struct TestInputs {
    pub seed: u64,
}

impl TestInputs {
    fn unit(&self, a: u64, b: u64) -> f32 {
        (mix(mix(self.seed, a), b) >> 40) as f32 / (1u64 << 24) as f32
    }
}

impl ir::Inputs for TestInputs {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        let u = self.unit(u64::from(bank) << 32 | u64::from(offset), 1);
        // a few exact small values (0, 1, 2) as real blocks hold flags and counts
        match (u * 16.0) as u32 {
            0 => 0,
            1 => 1.0f32.to_bits(),
            2 => 2.0f32.to_bits(),
            _ => (u * 8.0 - 4.0).to_bits(),
        }
    }
    fn attr(&self, name: &str, comp: u8) -> u32 {
        let h = name.bytes().fold(7u64, |h, b| mix(h, u64::from(b)));
        (self.unit(h, u64::from(comp)) * 4.0 - 2.0).to_bits()
    }
    fn vertex_id(&self) -> u32 {
        (self.seed % 4) as u32
    }
    fn varying(&self, location: u8, comp: u8) -> u32 {
        self.unit(u64::from(location) << 8 | u64::from(comp), 3)
            .to_bits()
    }
    fn tex(&self, slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        // None and level 0 are the same level; every NaN is the same coordinate (which NaN an
        // operation returns depends on operand order, and the hardware's NaN is canonical)
        let key = |x: f32| if x.is_nan() { 0x7fff_ffff } else { x.to_bits() };
        let l = lod.unwrap_or_else(|| self.lod(slot, u, v));
        let l = if l == 0.0 { 0 } else { key(l) };
        let h = mix(
            mix(mix(u64::from(slot), u64::from(key(u))), u64::from(key(v))),
            u64::from(l),
        );
        std::array::from_fn(|k| self.unit(h, k as u64))
    }
    fn tex_layer(&self, slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        let t = self.tex(slot, u, v, lod);
        let h = mix(u64::from(layer) + 1, u64::from(t[0].to_bits()));
        std::array::from_fn(|k| self.unit(h, k as u64))
    }
    fn lod(&self, slot: u8, u: f32, v: f32) -> f32 {
        let key = |x: f32| if x.is_nan() { 0x7fff_ffff } else { x.to_bits() };
        let h = mix(
            mix(u64::from(slot) | 0x100, u64::from(key(u))),
            u64::from(key(v)),
        );
        (self.unit(h, 9) * 6.0).floor() * 0.5
    }
}

/// Program builder with typed value pools.
struct G {
    r: Rng,
    p: Program,
    kind: Kind,
    floats: Vec<Value>,
    ints: Vec<Value>,
    bools: Vec<Value>,
    /// Running combinations of recent values (outputs at the end), so most values are used.
    acc: [Value; 5],
}

impl G {
    fn push(&mut self, n: Node) -> Value {
        self.p.push(n)
    }
    fn pick(&mut self, which: u8) -> Value {
        let len = match which {
            0 => self.floats.len(),
            1 => self.ints.len(),
            _ => self.bools.len(),
        };
        // mostly one of the last few values; sometimes anything earlier
        let k = if self.r.chance(85) {
            len - 1 - self.r.below(len.min(6))
        } else {
            self.r.below(len)
        };
        match which {
            0 => self.floats[k],
            1 => self.ints[k],
            _ => self.bools[k],
        }
    }
    fn f(&mut self) -> Value {
        self.pick(0)
    }
    fn i(&mut self) -> Value {
        self.pick(1)
    }
    fn b(&mut self) -> Value {
        self.pick(2)
    }
    fn lit(&mut self) -> f32 {
        match self.r.below(4) {
            // fits the 20-bit immediate
            0 => [1.0, 0.5, 2.0, -1.0, 0.25, 4.0, -0.5, 0.0][self.r.below(8)],
            // needs 32 bits
            1 => self.r.float(-3.0, 3.0),
            2 => [std::f32::consts::PI, 0.159_154_94, 1.0 / 3.0, 255.0, 1e-3][self.r.below(5)],
            _ => (self.r.below(16) as f32) - 8.0,
        }
    }
    fn cmp(&mut self) -> Cmp {
        [Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge, Cmp::Eq, Cmp::Ne][self.r.below(6)]
    }
    fn bank(&mut self) -> u8 {
        match self.kind {
            Kind::Vertex => [8, 9, 9, 9, 10, 16, 13][self.r.below(7)],
            Kind::Pixel => [9, 16, 16, 8, 13, 14][self.r.below(6)],
        }
    }
    fn input(&mut self) {
        let n = match (self.kind, self.r.below(5)) {
            (_, 0 | 1) => {
                let bank = self.bank();
                let offset = 4 * self.r.below(0x100) as u32;
                Node::Cbuf { bank, offset }
            }
            (Kind::Vertex, 2) => Node::VertexId,
            (Kind::Vertex, _) => Node::Attr {
                name: ATTRS[self.r.below(ATTRS.len())].into(),
                comp: self.r.below(4) as u8,
            },
            (Kind::Pixel, _) => Node::Varying {
                location: self.r.below(6) as u8,
                comp: self.r.below(4) as u8,
            },
        };
        let int = matches!(n, Node::VertexId);
        let v = self.push(n);
        if int {
            self.ints.push(v);
        } else {
            self.floats.push(v);
        }
    }

    /// Fold a recent value into one of the accumulators.
    fn fold(&mut self) {
        let k = self.r.below(5);
        let a = self.acc[k];
        self.acc[k] = match k {
            0 | 1 => {
                let v = self.f();
                self.push(Node::Fadd(a, v))
            }
            2 => {
                let (v, w) = (self.f(), self.f());
                self.push(Node::Ffma(v, w, a))
            }
            3 => {
                let v = self.i();
                self.push(Node::Xor(a, v))
            }
            _ => {
                let v = self.b();
                let n = self.push(Node::Not(a));
                self.push(Node::BoolOr(n, v))
            }
        };
    }

    fn step(&mut self) {
        if self.r.chance(35) {
            self.fold();
        }
        let k = self.r.below(46);
        match k {
            0..=3 => self.input(),
            4 => {
                let x = self.lit();
                let v = self.push(Node::F(x));
                self.floats.push(v);
            }
            5 => {
                let x = [0u32, 1, 3, 16, 0xff, 0x8000_0000, 0x1234_5678, 7][self.r.below(8)];
                let v = self.push(Node::I(x));
                self.ints.push(v);
            }
            6..=8 => {
                let (a, b) = (self.f(), self.f());
                let v = self.push(Node::Fadd(a, b));
                self.floats.push(v);
            }
            9..=11 => {
                let (a, b) = (self.f(), self.f());
                let v = self.push(Node::Fmul(a, b));
                self.floats.push(v);
            }
            12 | 13 => {
                let (a, b, c) = (self.f(), self.f(), self.f());
                let v = self.push(Node::Ffma(a, b, c));
                self.floats.push(v);
            }
            14 => {
                let a = self.f();
                let v = self.push(Node::Fneg(a));
                self.floats.push(v);
            }
            15 => {
                let a = self.f();
                let v = self.push(Node::Fabs(a));
                self.floats.push(v);
            }
            16 | 17 => {
                let (a, b) = (self.f(), self.f());
                let v = self.push(if k == 16 {
                    Node::Fmin(a, b)
                } else {
                    Node::Fmax(a, b)
                });
                self.floats.push(v);
            }
            18 => {
                let a = self.f();
                let v = self.push(Node::Sat(a));
                self.floats.push(v);
            }
            19..=21 => {
                let a = self.f();
                let n = match self.r.below(8) {
                    0 => Node::Rcp(a),
                    1 => Node::Rsq(a),
                    2 => Node::Sqrt(a),
                    3 => Node::Sin(a),
                    4 => Node::Cos(a),
                    5 => Node::Ex2(a),
                    6 => Node::Lg2(a),
                    _ => Node::Rcp(a),
                };
                let v = self.push(n);
                self.floats.push(v);
            }
            22 => {
                let a = self.f();
                let fl = self.r.chance(50);
                let v = self.push(if fl { Node::Floor(a) } else { Node::Trunc(a) });
                self.floats.push(v);
            }
            23 => {
                let a = self.f();
                // scale up so the integer part is interesting
                let s = self.push(Node::F(16.0));
                let m = self.push(Node::Fmul(a, s));
                let signed = self.r.chance(50);
                let v = self.push(Node::F2I { value: m, signed });
                self.floats.push(m);
                self.ints.push(v);
            }
            24 => {
                let a = self.i();
                let signed = self.r.chance(50);
                let v = self.push(Node::I2F { value: a, signed });
                self.floats.push(v);
            }
            25 | 26 => {
                let (a, b) = (self.i(), self.i());
                let v = self.push(Node::Iadd(a, b));
                self.ints.push(v);
            }
            27 => {
                let (a, b) = (self.i(), self.i());
                let v = self.push(Node::Imul(a, b));
                self.ints.push(v);
            }
            28 => {
                let a = self.i();
                let by = [1u8, 2, 4, 16, 31, 32, 40][self.r.below(7)];
                let (left, signed) = (self.r.chance(40), self.r.chance(50));
                let v = if left {
                    self.push(Node::Shl(a, by))
                } else {
                    self.push(Node::Shr {
                        value: a,
                        by,
                        signed,
                    })
                };
                self.ints.push(v);
            }
            29..=31 => {
                let (a, b) = (self.i(), self.i());
                let v = self.push(match k {
                    29 => Node::And(a, b),
                    30 => Node::Or(a, b),
                    _ => Node::Xor(a, b),
                });
                self.ints.push(v);
            }
            32..=34 => {
                let c = self.cmp();
                let v = if self.r.chance(70) {
                    let (a, b) = (self.f(), self.f());
                    self.push(Node::Fcmp(c, a, b))
                } else {
                    let (a, b) = (self.i(), self.i());
                    let signed = self.r.chance(50);
                    self.push(Node::Icmp {
                        cmp: c,
                        signed,
                        a,
                        b,
                    })
                };
                self.bools.push(v);
            }
            35 => {
                let a = self.b();
                let v = self.push(Node::Not(a));
                self.bools.push(v);
            }
            36 => {
                let (a, b) = (self.b(), self.b());
                let and = self.r.chance(50);
                let v = self.push(if and {
                    Node::BoolAnd(a, b)
                } else {
                    Node::BoolOr(a, b)
                });
                self.bools.push(v);
            }
            37..=39 => {
                let cond = if self.r.chance(85) {
                    self.b()
                } else {
                    self.i()
                };
                if self.r.chance(75) {
                    let (a, b) = (self.f(), self.f());
                    let v = self.push(Node::Select { cond, a, b });
                    self.floats.push(v);
                } else {
                    let (a, b) = (self.i(), self.i());
                    let v = self.push(Node::Select { cond, a, b });
                    self.ints.push(v);
                }
            }
            40 => {
                // per-particle table pick: c9[(index & 7) * 16 + o]
                let a = self.i();
                let m = self.push(Node::I(7));
                let x = self.push(Node::And(a, m));
                let base = self.push(Node::Shl(x, 4));
                let bank = self.bank();
                let offset = 4 * self.r.below(64) as i32;
                let v = self.push(Node::CbufAt { bank, base, offset });
                self.ints.push(x);
                self.floats.push(v);
            }
            41 | 42 => {
                let (u, v) = (self.f(), self.f());
                let pick = self.r.below(3);
                let lod = match (self.kind, pick) {
                    (Kind::Pixel, 0) => None,
                    (_, 1) => Some(self.push(Node::F(0.0))),
                    _ => Some(self.f()),
                };
                // now and then a 2D array layer (an integer), at the implicit level or level 0
                let array = (lod.is_none() || pick == 1) && self.r.below(4) == 0;
                let slot = [0u8, 0, 1, 2, 3, 4][self.r.below(6)];
                let layer = array.then(|| self.i());
                let t = self.push(Node::Tex {
                    slot,
                    u,
                    v,
                    lod,
                    layer,
                });
                let mask = 1 + self.r.below(15);
                for lane in 0..4u8 {
                    if mask >> lane & 1 != 0 {
                        let l = self.push(Node::Lane(t, lane));
                        self.floats.push(l);
                    }
                }
            }
            43 if self.kind == Kind::Pixel => {
                let c = self.b();
                self.push(Node::Kill(c));
            }
            44 if self.kind == Kind::Pixel => {
                // a level query, used the way the game clamps a level (I2F, * 1/256)
                let (u, v) = (self.f(), self.f());
                let slot = [0u8, 0, 1, 2][self.r.below(4)];
                let l = self.push(Node::TexLod { slot, u, v });
                self.ints.push(l);
                let f = self.push(Node::I2F {
                    value: l,
                    signed: false,
                });
                let k = self.push(Node::F(1.0 / 256.0));
                let x = self.push(Node::Fmul(f, k));
                self.floats.push(x);
            }
            _ => self.input(),
        }
    }
}

/// A random `kind` half with about `size` nodes.
pub fn program(seed: u64, kind: Kind, size: usize) -> Program {
    let mut g = G {
        r: Rng(seed ^ 0x5eed),
        p: Program::default(),
        kind,
        floats: vec![],
        ints: vec![],
        bools: vec![],
        acc: [Value(0); 5],
    };
    // seed every pool
    for _ in 0..3 {
        g.input();
    }
    let one = g.push(Node::F(1.0));
    g.floats.push(one);
    let i = g.push(Node::I(3));
    g.ints.push(i);
    let c = g.f();
    let b = g.push(Node::Fcmp(Cmp::Gt, c, one));
    g.bools.push(b);
    g.acc = [one, one, one, i, b];
    while g.p.nodes.len() < size {
        g.step();
    }
    // outputs: mostly late values, a few early ones, sometimes an integer or boolean word
    let mut outs: BTreeMap<Output, Value> = BTreeMap::new();
    let n_out = match kind {
        Kind::Vertex => 4 + g.r.below(16),
        Kind::Pixel => 1 + g.r.below(4),
    };
    for k in 0..n_out {
        let o = match kind {
            Kind::Vertex if k < 4 => Output::Position(k as u8),
            Kind::Vertex => Output::Varying {
                location: g.r.below(8) as u8,
                comp: g.r.below(4) as u8,
            },
            Kind::Pixel => Output::Color(g.r.below(4) as u8),
        };
        let v = match g.r.below(10) {
            0 => g.i(),
            1 => g.b(),
            2 => {
                let n = g.floats.len();
                g.floats[g.r.below(n)]
            }
            _ => g.f(),
        };
        outs.insert(o, v);
    }
    // the accumulators: vertex position xyz + a varying, pixel colour
    let acc = g.acc;
    match kind {
        Kind::Vertex => {
            outs.insert(Output::Position(0), acc[0]);
            outs.insert(Output::Position(1), acc[1]);
            outs.insert(Output::Position(2), acc[2]);
            outs.insert(
                Output::Varying {
                    location: 9,
                    comp: 0,
                },
                acc[3],
            );
            outs.insert(
                Output::Varying {
                    location: 9,
                    comp: 1,
                },
                acc[4],
            );
        }
        Kind::Pixel => {
            let t = g.push(Node::I2F {
                value: acc[3],
                signed: true,
            });
            let s = g.push(Node::Select {
                cond: acc[4],
                a: acc[2],
                b: t,
            });
            outs.insert(Output::Color(0), acc[0]);
            outs.insert(Output::Color(1), acc[1]);
            outs.insert(Output::Color(3), s);
        }
    }
    g.p.outputs = outs;
    g.p
}

/// Whether two output words agree: equal bits, or both NaN.
pub fn same_word(a: u32, b: u32) -> bool {
    a == b || (f32::from_bits(a).is_nan() && f32::from_bits(b).is_nan())
}
