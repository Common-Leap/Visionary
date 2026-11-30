//! The vertex uber-shader, written out block by block from the game's compiled halves
//! (lifted with [`super::lift`]) and specialised on a [`Config`].

// Component loops index several arrays at once, as the shader math does.
#![allow(clippy::needless_range_loop)]

use super::build::Builder;
use super::config::{Config, Keys};
use crate::ir::{Cmp, Node, Output, Program, Value};

/// Constant banks (hardware numbering).
pub const VIEW: u8 = 8;
pub const STATIC: u8 = 9;
pub const DYN: u8 = 10;
pub const C16: u8 = 16;

/// Static block offsets of the key tables (8 keys of 16 bytes: x, y, z, time).
pub const COLOR0_KEYS: u32 = 0x3c0;
pub const ALPHA0_KEYS: u32 = 0x440;
pub const COLOR1_KEYS: u32 = 0x4c0;
pub const ALPHA1_KEYS: u32 = 0x540;
pub const SCALE_KEYS: u32 = 0x600;

/// Static block: loop rate (and +0x14 loop random) per table.
const LOOP_RATE: [u32; 5] = [0x80, 0x84, 0x88, 0x8c, 0x90];

/// Vertex soft particle (IsSoftParticle 3): depth samples around the particle centre, in units
/// of SoftEdgeParam2 in screen space, and their weights. The inner ring counts three times
/// against the centre's five over 7, the outer ring over 35.
const SOFT_INNER: [(f64, f64, f32); 8] = [
    (0.48000001907348633, -0.24000000953674316, 1.0),
    (0.24000000953674316, 0.48000001907348633, 1.0),
    (-0.24000000953674316, -0.48000001907348633, 1.0),
    (-0.48000001907348633, 0.24000000953674316, 1.0),
    (-0.10000000149011612, -0.20000000298023224, 1.0),
    (0.10000000149011612, 0.20000000298023224, 1.0),
    (0.20000000298023224, -0.10000000149011612, 1.0),
    (-0.20000000298023224, 0.10000000149011612, 1.0),
];
const SOFT_OUTER: [(f64, f64, f32); 24] = [
    (0.320000022649765, 0.2800000011920929, 2.0),
    (0.2800000011920929, -0.320000022649765, 2.0),
    (0.2800000011920929, 0.320000022649765, 2.0),
    (-0.320000022649765, -0.2800000011920929, 2.0),
    (0.5600000023841858, 0.4899999797344208, 2.0),
    (0.4899999797344208, -0.5600000023841858, 2.0),
    (0.4899999797344208, 0.5600000023841858, 2.0),
    (-0.5600000023841858, -0.4899999797344208, 2.0),
    (0.800000011920929, 0.699999988079071, 2.0),
    (0.699999988079071, -0.800000011920929, 2.0),
    (0.699999988079071, 0.800000011920929, 2.0),
    (-0.800000011920929, -0.699999988079071, 2.0),
    (-1.0, 0.0, 1.0),
    (0.0, -1.0, 1.0),
    (0.0, 1.0, 1.0),
    (1.0, 0.0, 1.0),
    (-0.699999988079071, 0.0, 1.0),
    (0.0, -0.699999988079071, 1.0),
    (0.0, 0.699999988079071, 1.0),
    (0.699999988079071, 0.0, 1.0),
    (-0.4000000059604645, 0.0, 1.0),
    (0.0, -0.4000000059604645, 1.0),
    (0.0, 0.4000000059604645, 1.0),
    (0.4000000059604645, 0.0, 1.0),
];

/// The per-part input attribute names.
pub const LOCAL_POS: &str = "sysLocalPosAttr";
pub const LOCAL_VEC: &str = "sysLocalVecAttr";
pub const LOCAL_DIFF: &str = "sysLocalDiffAttr";
pub const SCALE: &str = "sysScaleAttr";
pub const RANDOM: &str = "sysRandomAttr";
pub const INIT_ROTATE: &str = "sysInitRotateAttr";
pub const POS: &str = "sysPosAttr";
pub const TEX_COORD: &str = "sysTexCoordAttr";
pub const VERTEX_COLOR: &str = "sysVertexColor0Attr";
pub const NORMAL: &str = "sysNormalAttr";

/// A semantic varying the uber-shader can pass, in the game's packing order (runtime.md 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Slot {
    Color0,
    Color1,
    /// uv0 in xy, uv1 in zw.
    Uv01,
    Uv2,
    /// The clip position mapped to [0, 1] screen space (depth / frame-buffer fetches).
    Screen,
    /// x: fade alpha; y: the refraction / distortion strength.
    Fade,
    /// The primitive's vertex colour (1.0 when it has none).
    VertexColor,
    /// y: world height (the pixel half's height cut).
    Aux,
    /// Per-pixel fresnel: the world normal, then the eye-to-vertex vector.
    Normal,
    View,
    /// Custom shader 4 flag 0x80 (normal mapping): the world tangent and binormal (the
    /// images of local x and y) after the normal, then the CSDP light direction.
    Tangent,
    Binormal,
    Light,
    /// Custom shader 4 flag 0x400: the view-space normal's x and y over its length, then uv 0
    /// at the mesh coordinate's origin.
    ViewNormal,
    UvOrigin,
    /// x: age / life, from which the pixel half picks an array texture's layer (pattern
    /// animation type 5).
    LifeRatio,
}

/// The slots a config passes, in location order.
pub fn layout(c: &Config) -> Vec<Slot> {
    let mut v = vec![Slot::Color0];
    if uses_color1(c) {
        v.push(Slot::Color1);
    }
    // With flag 0x400 uv 0 moves to its own slot at the end, and uv 1 is passed only for a
    // distortion shader (outside one the pixel half samples texture 1 at the screen position).
    let uv1 = uv_passed(c, 1) && !(view_normal(c) && c.shader_type != 2);
    if (uv_passed(c, 0) && !view_normal(c)) || uv1 {
        v.push(Slot::Uv01);
    }
    if uv_passed(c, 2) && !tbn(c) {
        v.push(Slot::Uv2);
    }
    if c.soft == 2
        || c.shader_type == 1
        || c.decal
        || view_normal(c)
        || (c.custom == 7 && c.custom_switch & 6 != 0)
    {
        v.push(Slot::Screen);
    }
    v.push(Slot::Fade);
    if (0..3).any(|k| uv_passed(c, k) && c.tex[k].pattern == 5) {
        v.push(Slot::LifeRatio);
    }
    if c.mesh && vertex_color(c) {
        v.push(Slot::VertexColor);
    }
    v.push(Slot::Aux);
    if c.fresnel == 2 {
        v.push(Slot::Normal);
        v.push(Slot::View);
    }
    if tbn(c) {
        v.extend([Slot::Normal, Slot::Tangent, Slot::Binormal, Slot::Light]);
    }
    if view_normal(c) {
        v.push(Slot::ViewNormal);
        if uv_passed(c, 0) {
            v.push(Slot::UvOrigin);
        }
    }
    v
}

/// Texture `k`'s coordinate is passed: the slot is used and the pixel half samples it.
pub fn uv_passed(c: &Config, k: usize) -> bool {
    c.tex[k].present && c.samples[k]
}

/// Custom shader 4 with flag 0x400: the screen position, the view-space normal and uv 0 at
/// the mesh coordinate's origin are passed.
pub fn view_normal(c: &Config) -> bool {
    c.custom == 4 && c.custom_flag & 0x400 != 0
}

/// Custom shader 4 with flag 0x80: normal mapping. The vertex half passes the world normal,
/// tangent and binormal and the light direction; texture 2 is the normal map, read at uv 0, so
/// its own coordinate is not passed.
pub fn tbn(c: &Config) -> bool {
    c.custom == 4 && c.custom_flag & 0x80 != 0
}

/// Whether a game half's per-location classes (from `vertex_layout`: lists of
/// `comp:class+class`) fit [`layout`] for `c`.
pub fn layout_matches(c: &Config, locs: &[(u8, Vec<String>)]) -> bool {
    let slots = layout(c);
    locs.iter().all(|(l, comps)| {
        let Some(s) = slots.get(*l as usize) else {
            return false;
        };
        let want: &[&str] = match s {
            Slot::Color0 => &["C0"],
            Slot::Color1 => &["C1"],
            Slot::Uv01 => &["T0", "T1", "tc"],
            Slot::Uv2 => &["T2", "tc"],
            Slot::Fade => &["fade", "param"],
            Slot::VertexColor => &["vcol", "const"],
            Slot::Aux => &["other"],
            Slot::Screen
            | Slot::Normal
            | Slot::View
            | Slot::Tangent
            | Slot::Binormal
            | Slot::Light
            | Slot::ViewNormal => &["other"],
            Slot::UvOrigin => &["T0", "tc"],
            Slot::LifeRatio => &["other"],
        };
        comps.iter().all(|x| want.iter().any(|w| x.contains(w)))
    })
}

/// The order the axis rotations apply in, per RotType (0 = X, 1 = Y, 2 = Z): type 4 is
/// Y then Z then X, 5 is X, Y, Z, 6 is Z, X, Y.
pub fn rotation_order(rot_type: u8) -> [usize; 3] {
    let t: Vec<usize> = std::env::var(format!("ROT{rot_type}"))
        .ok()
        .map(|s| s.bytes().map(|b| (b - b'0') as usize).collect())
        .unwrap_or_default();
    if t.len() == 3 {
        return [t[0], t[1], t[2]];
    }
    match rot_type {
        5 => [0, 1, 2],
        6 => [2, 0, 1],
        _ => [1, 2, 0],
    }
}

/// Whether the half reads the mesh normal: vertex fresnel (1) or the normal / view varyings
/// (2).
pub fn needs_normal(c: &Config) -> bool {
    c.fresnel != 0
        || lit(c)
        || normal_out(c)
        || tbn(c)
        || view_normal(c)
        || c.tex.iter().any(|t| t.present && t.sphere)
}

/// Custom shader 6: the world normal takes the world position's place in the last varying.
pub fn normal_out(c: &Config) -> bool {
    c.custom == 6
}

/// Custom shader 4 with flag bit 1: colour 0 lit by a CSDP light direction.
pub fn lit(c: &Config) -> bool {
    c.custom == 4 && c.custom_flag & 2 != 0
}

/// Whether the rotation block is compiled: any IsRotate axis, or a billboard that always
/// carries it (types 0, 2, 7).
pub fn has_rotation(c: &Config) -> bool {
    c.rotate.iter().any(|x| *x) || matches!(c.billboard, 0 | 2 | 7)
}

/// Whether the pixel half reads colour 1 / alpha 1 (generator.md 2b).
/// Custom shader 8 reads alpha 1 whatever the combiners.
pub fn uses_color1(c: &Config) -> bool {
    matches!(c.color_combiner, 2 | 3) || matches!(c.alpha_combiner, 1 | 3 | 4) || c.custom == 8
}

/// Whether the pixel half uses the primitive's vertex colour: not when the primitive colour
/// and alpha input types both leave it out.
fn vertex_color(c: &Config) -> bool {
    !(c.prim_color == 1 && c.prim_alpha == 2)
}

struct Gen<'a> {
    b: Builder,
    c: &'a Config,
    /// The particle's X and Y scale (key, attribute and emitter scale) the density-fixed
    /// texture coordinates take.
    uv_scale: Option<[Value; 2]>,
}

type V3 = [Value; 3];

/// A rotation matrix entry: known zero, known one, or a value.
#[derive(Clone, Copy)]
enum E {
    Zero,
    One,
    V(Value),
}

impl<'a> Gen<'a> {
    fn cb(&mut self, bank: u8, o: u32) -> Value {
        self.b.cb(bank, o)
    }
    fn s(&mut self, o: u32) -> Value {
        self.b.cb(STATIC, o)
    }
    fn a(&mut self, name: &str, comp: u8) -> Value {
        self.b.attr(name, comp)
    }
    fn f(&mut self, x: f32) -> Value {
        self.b.f(x)
    }
    fn i(&mut self, x: u32) -> Value {
        self.b.i(x)
    }
    /// `cond ? 1.0 : 0.0`.
    fn step(&mut self, cond: Value) -> Value {
        let (one, zero) = (self.f(1.0), self.f(0.0));
        self.b.sel(cond, one, zero)
    }
    /// `x . row.xyz + row.w` with the game's association: `((z*r.z + (y*r.y + x*r.x)) + r.w)`.
    fn dot4(&mut self, p: V3, bank: u8, row: u32) -> Value {
        let rx = self.cb(bank, row);
        let ry = self.cb(bank, row + 4);
        let rz = self.cb(bank, row + 8);
        let rw = self.cb(bank, row + 12);
        let t = self.b.mul(p[0], rx);
        let t = self.b.fma(p[1], ry, t);
        let t = self.b.fma(p[2], rz, t);
        self.b.add(t, rw)
    }
    fn dot4_attr(&mut self, p: V3, name: &str) -> Value {
        let r: Vec<Value> = (0..4).map(|k| self.a(name, k)).collect();
        let t = self.b.mul(p[0], r[0]);
        let t = self.b.fma(p[1], r[1], t);
        let t = self.b.fma(p[2], r[2], t);
        self.b.add(t, r[3])
    }

    /// The key-table time: the loop phase when the table's loop rate is set, else age / life.
    fn key_time(&mut self, table: usize, age: Value, inv_life: Value) -> Value {
        let rate = self.s(LOOP_RATE[table]);
        let rnd = self.s(LOOP_RATE[table] + 0x14);
        let zero = self.f(0.0);
        let looping = self.b.fcmp(Cmp::Lt, zero, rate);
        let rx = self.a(RANDOM, 0);
        let r = self.b.mul(rx, rnd);
        let x = self.b.fma(r, rate, age);
        let ir = self.b.rcp(rate);
        let x = self.b.mul(x, ir);
        let fl = self.b.floor(x);
        let ph = self.b.sub(x, fl);
        let lin = self.b.mul(age, inv_life);
        self.b.sel(looping, ph, lin)
    }

    /// Piecewise-linear interpolation of `n` keys of `comps` components at `t`.
    fn interp(&mut self, base: u32, comps: usize, n: u8, t: Value) -> Vec<Value> {
        let key = |g: &mut Self, k: u32, c: u32| g.s(base + 16 * k + 4 * c);
        if n <= 1 {
            return (0..comps as u32).map(|c| key(self, 0, c)).collect();
        }
        let n = n as u32;
        // s_k = t >= T_k
        let s: Vec<Value> = (0..n)
            .map(|k| {
                let tk = key(self, k, 3);
                let ge = self.b.fcmp(Cmp::Ge, t, tk);
                self.step(ge)
            })
            .collect();
        // w_k = s_k - s_k s_{k+1}
        let w: Vec<Value> = (0..n - 1)
            .map(|k| {
                let ns = self.b.neg(s[k as usize + 1]);
                self.b.fma(s[k as usize], ns, s[k as usize])
            })
            .collect();
        // segment factors: (t - T_k), 1 / (T_{k+1} - T_k)
        let seg: Vec<(Value, Value)> = (0..n - 1)
            .map(|k| {
                let tk = key(self, k, 3);
                let tk1 = key(self, k + 1, 3);
                let dt = self.b.sub(t, tk);
                let span = self.b.sub(tk1, tk);
                let inv = self.b.rcp(span);
                (dt, inv)
            })
            .collect();
        (0..comps as u32)
            .map(|c| {
                let k0 = key(self, 0, c);
                let ns0 = self.b.neg(k0);
                let mut acc = self.b.fma(s[0], ns0, k0);
                for k in 0..n - 1 {
                    let a = key(self, k, c);
                    let b1 = key(self, k + 1, c);
                    let d = self.b.sub(b1, a);
                    let (dt, inv) = seg[k as usize];
                    let slope = self.b.mul(d, inv);
                    let v = self.b.fma(slope, dt, a);
                    acc = self.b.fma(v, w[k as usize], acc);
                }
                let last = key(self, n - 1, c);
                self.b.fma(s[n as usize - 1], last, acc)
            })
            .collect()
    }

    fn keys(
        &mut self,
        table: usize,
        base: u32,
        comps: usize,
        k: Keys,
        age: Value,
        inv_life: Value,
    ) -> Vec<Value> {
        match k {
            Keys::N(n) if n > 1 => {
                let t = self.key_time(table, age, inv_life);
                self.interp(base, comps, n, t)
            }
            Keys::Pick => {
                // One key per particle: c9[key(int(NumKeys * Random.x))].
                let count = self.s([0x60u32, 0x64, 0x68, 0x6c, 0x70][table]);
                let n = self.i2f(count);
                let rx = self.a(RANDOM, 0);
                let x = self.b.mul(n, rx);
                let k = self.f2i(x);
                let row = self.ii(Node::Shl(k, 4));
                (0..comps as i32)
                    .map(|c| {
                        self.ii(Node::CbufAt {
                            bank: STATIC,
                            base: row,
                            offset: base as i32 + 4 * c,
                        })
                    })
                    .collect()
            }
            _ => self.interp(base, comps, 1, age),
        }
    }

    /// `flags & bit` as 0.0 / 1.0 times `sign(floor(rnd * 2))`: the random rotation reversal.
    fn reverse(&mut self, bit: u32, rnd: Value) -> Value {
        let flags = self.s(0x50);
        let m = self.i(bit);
        let f = self.b.node(Node::And(flags, m));
        let two = self.f(2.0);
        let r2 = self.b.mul(rnd, two);
        let fl = self.b.floor(r2);
        let zero = self.f(0.0);
        let gt = self.b.fcmp(Cmp::Gt, fl, zero);
        let lt = self.b.fcmp(Cmp::Lt, fl, zero);
        let gt = self.step(gt);
        let lt = self.step(lt);
        let sign = self.b.sub(gt, lt);
        // |float(sign(int(f)))|: 1 when the bit is set.
        let zi = self.i(0);
        let set = self.b.node(Node::Icmp {
            cmp: Cmp::Ne,
            signed: false,
            a: f,
            b: zi,
        });
        let one = self.step(set);
        self.b.mul(sign, one)
    }

    /// The particle's emitter-space point in world space (emitter matrix per follow type).
    fn emitter_point(&mut self, p: V3) -> V3 {
        match self.c.follow {
            0 => [
                self.dot4(p, DYN, 0x40),
                self.dot4(p, DYN, 0x50),
                self.dot4(p, DYN, 0x60),
            ],
            // Follow type 2: the birth rotation, the emitter's current translation.
            2 => {
                let d = self.emitter_dir(p);
                [0, 1, 2].map(|k| {
                    let n = ["sysEmtMat0Attr", "sysEmtMat1Attr", "sysEmtMat2Attr"][k];
                    let r: Vec<Value> = (0..3).map(|j| self.a(n, j)).collect();
                    let t = self.b.mul(r[0], p[0]);
                    let t = self.b.fma(r[1], p[1], t);
                    let t = self.b.fma(r[2], p[2], t);
                    let w = self.cb(DYN, 0x4c + 16 * k as u32);
                    let _ = d;
                    self.b.add(t, w)
                })
            }
            _ => [
                self.dot4_attr(p, "sysEmtMat0Attr"),
                self.dot4_attr(p, "sysEmtMat1Attr"),
                self.dot4_attr(p, "sysEmtMat2Attr"),
            ],
        }
    }
    /// A direction through the emitter matrix's 3x3 part, plus `0 * w`.
    fn emitter_dir(&mut self, d: V3) -> V3 {
        let rows: Vec<[Value; 3]> = (0..3)
            .map(|k| {
                if self.c.follow == 0 {
                    [0, 1, 2].map(|j| self.cb(DYN, 0x40 + 16 * k + 4 * j))
                } else {
                    let n = ["sysEmtMat0Attr", "sysEmtMat1Attr", "sysEmtMat2Attr"][k as usize];
                    [0, 1, 2].map(|j| self.a(n, j))
                }
            })
            .collect();
        [0, 1, 2].map(|k| {
            let t = self.b.mul(d[0], rows[k][0]);
            let t = self.b.fma(d[1], rows[k][1], t);
            let t = self.b.fma(d[2], rows[k][2], t);
            let z = self.f(0.0);
            self.b.add(z, t)
        })
    }
    /// Sphere-map coordinates: the eye-to-vertex direction reflected about the view-space
    /// normal (its z kept at least 0.2), `0.5 + r.xy / (2 |r + (0, 0, 1)|)` with v flipped.
    fn sphere_uv(&mut self, n: V3, world: V3) -> [Value; 2] {
        let z = self.f(0.0);
        let nv = [0u32, 1, 2].map(|k| {
            let r = [0u32, 1, 2, 3].map(|j| self.cb(VIEW, 16 * k + 4 * j));
            let t = self.b.mul(n[0], r[0]);
            let t = self.b.fma(n[1], r[1], t);
            let t = self.b.fma(n[2], r[2], t);
            self.b.fma(z, r[3], t)
        });
        let inv = self.len2(nv);
        let inv = self.b.rsq(inv);
        let nv = nv.map(|x| self.b.mul(x, inv));
        let pv = [0u32, 1, 2].map(|k| self.dot4(world, VIEW, 16 * k));
        let ip = self.len2(pv);
        let ip = self.b.rsq(ip);
        let ev = pv.map(|x| self.b.mul(x, ip));
        let lo = self.f(0.2);
        let nzc = self.b.max(nv[2], lo);
        let nz0 = self.f(-0.0);
        let nzc = self.b.add(nzc, nz0);
        let nzc = self.b.sat(nzc);
        let n2 = [nv[0], nv[1], nzc];
        let d = self.b.mul(nv[0], ev[0]);
        let d = self.b.fma(nv[1], ev[1], d);
        let d = self.b.fma(ev[2], nzc, d);
        let m2 = self.f(-2.0);
        let r = [0, 1, 2].map(|k| {
            let t = self.b.mul(n2[k], d);
            self.b.fma(t, m2, ev[k])
        });
        let one = self.f(1.0);
        let rx = self.b.add(z, r[0]);
        let ry = self.b.add(z, r[1]);
        let rz = self.b.add(r[2], one);
        let l = self.len2([rx, ry, rz]);
        let l = self.b.node(Node::Sqrt(l));
        let two = self.f(2.0);
        let l = self.b.mul(l, two);
        let m = self.b.rcp(l);
        let h = self.f(0.5);
        let u = self.b.fma(r[0], m, h);
        let nm = self.b.neg(m);
        let v = self.b.fma(r[1], nm, h);
        [u, v]
    }

    /// Custom shader 4 lighting: the normal bent toward the direction from the emitter by
    /// CSDP word 2 (roundness), lit by the view-space light direction in CSDP words 3..5:
    /// `max(0, L . -n)`.
    fn light(&mut self, n: V3, world: V3) -> Value {
        let n = n.map(|x| {
            let z = self.f(0.0);
            let zx = self.b.mul(z, x);
            let _ = zx;
            x
        });
        // From the emitter's origin: the RT matrix's translation, or the particle's own
        // emitter matrix for follow types 1 and 2.
        let p = [0u32, 1, 2].map(|k| {
            let t = if self.c.follow != 0 {
                self.a(
                    ["sysEmtMat0Attr", "sysEmtMat1Attr", "sysEmtMat2Attr"][k as usize],
                    3,
                )
            } else {
                self.cb(DYN, 0x8c + 16 * k)
            };
            self.b.sub(world[k as usize], t)
        });
        let lp = self.len2(p);
        let ip = self.b.rsq(lp);
        let round = self.cb(13, 8);
        let nb = [0, 1, 2].map(|k| {
            let pn = self.b.mul(p[k], ip);
            let d = self.b.sub(pn, n[k]);
            self.b.fma(d, round, n[k])
        });
        let l = [0u32, 1, 2].map(|k| self.cb(13, 0xc + 4 * k));
        let ll = self.len2(l);
        let z = self.f(0.0);
        let ll = self.b.add(z, ll);
        let il = self.b.rsq(ll);
        let lv = l.map(|x| self.b.mul(il, x));
        let zw = self.b.mul(z, il);
        let lw = [0u32, 1, 2].map(|k| {
            let r = [0u32, 1, 2, 3].map(|j| self.cb(VIEW, 0xc0 + 16 * k + 4 * j));
            let t = self.b.mul(lv[0], r[0]);
            let t = self.b.fma(lv[1], r[1], t);
            let t = self.b.fma(lv[2], r[2], t);
            self.b.fma(zw, r[3], t)
        });
        let ln = self.len2(nb);
        let inv = self.b.rsq(ln);
        let mut acc = None;
        for k in 0..3 {
            let nn = self.b.neg(nb[k]);
            let t = self.b.mul(nn, inv);
            acc = Some(match acc {
                None => self.b.mul(lw[k], t),
                Some(a) => self.b.fma(lw[k], t, a),
            });
        }
        let d = acc.unwrap();
        self.b.max(z, d)
    }

    /// A clip position mapped to [0, 1] screen space: (x / 2 + w / 2, w / 2 - y / 2, z, w),
    /// with the zero terms the game's matrix product keeps.
    fn screen_of(&mut self, pos: [Value; 4]) -> [Value; 4] {
        let h = self.f(0.5);
        let mh = self.f(-0.5);
        let z0 = self.f(0.0);
        let zy = self.b.mul(z0, pos[1]);
        let zx = self.b.fma(z0, pos[0], zy);
        let x = self.b.fma(pos[0], h, zy);
        let x = self.b.fma(z0, pos[2], x);
        let x = self.b.fma(pos[3], h, x);
        let y = self.b.mul(pos[1], mh);
        let y = self.b.fma(z0, pos[0], y);
        let y = self.b.fma(z0, pos[2], y);
        let y = self.b.fma(pos[3], h, y);
        let zz = self.b.add(pos[2], zx);
        let zz = self.b.fma(z0, pos[3], zz);
        let w = self.b.fma(z0, pos[2], zx);
        let w = self.b.add(pos[3], w);
        [x, y, zz, w]
    }

    /// Custom shader 4 normal mapping: the CSDP light direction (words 3..5, normalised, w 0)
    /// taken out of view space by the view rows, then through the billboard matrix.
    fn light_dir(&mut self) -> V3 {
        let l = [0u32, 1, 2].map(|k| self.cb(13, 0xc + 4 * k));
        let ll = self.len2(l);
        let z = self.f(0.0);
        let ll = self.b.add(z, ll);
        let il = self.b.rsq(ll);
        let lv = [l[0], l[1], l[2]].map(|x| self.b.mul(il, x));
        let lw = self.b.mul(z, il);
        let l4 = [lv[0], lv[1], lv[2], lw];
        let m = [0u32, 1, 2, 3].map(|c| {
            let t = self.cb(VIEW, 0x10 + 4 * c);
            let t = self.b.mul(l4[1], t);
            let r0 = self.cb(VIEW, 4 * c);
            let t = self.b.fma(l4[0], r0, t);
            let r2 = self.cb(VIEW, 0x20 + 4 * c);
            let t = self.b.fma(l4[2], r2, t);
            let r3 = self.cb(VIEW, 0x30 + 4 * c);
            self.b.fma(l4[3], r3, t)
        });
        [0u32, 1, 2].map(|k| {
            let r = [0u32, 1, 2, 3].map(|j| self.cb(VIEW, 0xc0 + 16 * k + 4 * j));
            let t = self.b.mul(m[0], r[0]);
            let t = self.b.fma(m[1], r[1], t);
            let t = self.b.fma(m[2], r[2], t);
            self.b.fma(m[3], r[3], t)
        })
    }

    /// Custom shader 4 (ink): rgb toward `rgb * c14[0] + c14[1]` by the CSDP word 0 when it
    /// is positive, else by c14 row 0.w.
    fn ink(&mut self, c: [Value; 4]) -> [Value; 4] {
        let z = self.f(0.0);
        let p = self.cb(13, 0);
        let pos = self.b.fcmp(Cmp::Lt, z, p);
        let alt = self.cb(14, 0xc);
        let k = self.b.sel(pos, p, alt);
        let mut out = c;
        for i in 0..3 {
            let m = self.cb(14, 4 * i as u32);
            let a = self.cb(14, 0x10 + 4 * i as u32);
            let ink = self.b.fma(c[i], m, a);
            let nc = self.b.neg(c[i]);
            let d = self.b.add(nc, ink);
            out[i] = self.b.fma(d, k, c[i]);
        }
        out
    }

    /// `atan2(y, x)` as the compiler expands it: a rational approximation on the reduced
    /// argument, the octant fixes, and the zero / infinite special cases.
    fn atan2(&mut self, y: Value, x: Value) -> Value {
        let z = self.f(0.0);
        let pi = self.f(std::f32::consts::PI);
        let ax = self.b.abs(x);
        let ay = self.b.abs(y);
        let zx = self.b.fcmp(Cmp::Eq, z, ax);
        let zy = self.b.fcmp(Cmp::Eq, z, ay);
        let both0 = self.b.and(zx, zy);
        let xneg = self.b.fcmp(Cmp::Gt, z, x);
        let yneg = self.b.fcmp(Cmp::Gt, z, y);
        let r0 = self.b.sel(xneg, pi, z);
        let inf = self.i(0x7f80_0000);
        let ix = self.b.fcmp(Cmp::Eq, ax, inf);
        let iy = self.b.fcmp(Cmp::Eq, ay, inf);
        let bothinf = self.b.and(ix, iy);
        let a3 = self.f(2.3561945);
        let a1 = self.f(std::f32::consts::FRAC_PI_4);
        let r1 = self.b.sel(xneg, a3, a1);
        let mx = self.b.max(ay, ax);
        let mn = self.b.min(ay, ax);
        let sixteen = self.f(16.0);
        let big = self.b.fcmp(Cmp::Ge, mx, sixteen);
        let k = self.f(0.0625);
        let mxs = self.b.mul(mx, k);
        let mns = self.b.mul(mn, k);
        let mx = self.b.sel(big, mxs, mx);
        let mn = self.b.sel(big, mns, mn);
        let imx = self.b.rcp(mx);
        let t = self.b.mul(imx, mn);
        let t2 = self.b.mul(t, t);
        let c1 = self.f(-0.82336295);
        let c2 = self.f(-5.674867);
        let c3 = self.f(-6.565555);
        let n = self.b.fma(t2, c1, c2);
        let n = self.b.fma(t2, n, c3);
        let d1 = self.f(11.335388);
        let d2 = self.f(28.842468);
        let d3 = self.f(19.69667);
        let d = self.b.add(t2, d1);
        let d = self.b.fma(t2, d, d2);
        let d = self.b.fma(t2, d, d3);
        let id = self.b.rcp(d);
        let p = self.b.mul(t2, n);
        let p = self.b.mul(t, p);
        let r = self.b.fma(id, p, t);
        let steep = self.b.fcmp(Cmp::Gt, ay, ax);
        let h = self.f(std::f32::consts::FRAC_PI_2);
        let nr = self.b.neg(r);
        let rs = self.b.add(nr, h);
        let r = self.b.sel(steep, rs, r);
        let nr = self.b.neg(r);
        let rb = self.b.add(nr, pi);
        let r = self.b.sel(xneg, rb, r);
        let r = self.b.sel(bothinf, r1, r);
        let r = self.b.sel(both0, r0, r);
        let nr = self.b.neg(r);
        self.b.sel(yneg, nr, r)
    }

    /// The emitter RT matrix's columns, each scaled by the inverse length of the matching
    /// row (0 when that row is zero): `m[row][col]`.
    fn emitter_axes(&mut self) -> [[Value; 3]; 3] {
        let follow = self.c.follow != 0;
        let row = |g: &mut Self, k: u32| {
            if follow {
                let n = ["sysEmtMat0Attr", "sysEmtMat1Attr", "sysEmtMat2Attr"][k as usize];
                [0u8, 1, 2].map(|j| g.a(n, j))
            } else {
                [0, 1, 2].map(|j| g.cb(DYN, 0x80 + 16 * k + 4 * j))
            }
        };
        let rows = [row(self, 0), row(self, 1), row(self, 2)];
        let mut inv = [rows[0][0]; 3];
        let mut ok = [rows[0][0]; 3];
        for j in 0..3 {
            // The dynamic RT matrix is scaled by its row lengths, a particle's emitter
            // matrix (scale included) by its column lengths.
            let r = if follow {
                [rows[0][j], rows[1][j], rows[2][j]]
            } else {
                rows[j]
            };
            let l = self.b.mul(r[0], r[0]);
            let l = self.b.fma(r[1], r[1], l);
            let l = self.b.fma(r[2], r[2], l);
            let sq = self.b.node(Node::Sqrt(l));
            let z = self.f(0.0);
            ok[j] = self.b.fcmp(Cmp::Gt, sq, z);
            inv[j] = self.b.rsq(l);
        }
        let mut m = [[rows[0][0]; 3]; 3];
        for k in 0..3 {
            for j in 0..3 {
                let v = self.b.mul(inv[j], rows[k][j]);
                let z = self.f(0.0);
                m[k][j] = self.b.sel(ok[j], v, z);
            }
        }
        m
    }
    /// The fluctuation wave (channel 0 = X, 1 = Y): 1 - Amplitude * wave, the wave picked at
    /// runtime by flag bits 0x1 (cosine), 0x2 (saw), 0x4 (square).
    fn fluct(&mut self, ch: u32, age: Value) -> Value {
        let amp = self.s(0xe0 + 4 * ch);
        let cyc = self.s(0xe8 + 4 * ch);
        let prnd = self.s(0xf0 + 4 * ch);
        let pinit = self.s(0xf8 + 4 * ch);
        let rx = self.a(RANDOM, 0);
        let a = self.b.add(age, pinit);
        let ic = self.b.rcp(cyc);
        let r = self.b.mul(rx, prnd);
        let x = self.b.fma(a, ic, r);
        let fl = self.b.floor(x);
        let ph = self.b.sub(x, fl);
        let na = self.b.neg(amp);
        let one = self.f(1.0);
        let half = self.f(0.5);
        let tau = self.f(std::f32::consts::TAU);
        let xt = self.b.mul(x, tau);
        let cs = self.b.node(Node::Cos(xt));
        let w = self.b.fma(cs, half, half);
        let sine = self.b.fma(w, na, one);
        let nz = self.f(-0.0);
        let saw = self.b.fma(ph, na, one);
        let saw = self.b.abs(saw);
        let saw = self.b.add(saw, nz);
        let hi = self.b.fcmp(Cmp::Ge, ph, half);
        let st = self.step(hi);
        let q = self.b.fma(st, na, amp);
        let nq = self.b.neg(q);
        let rect = self.b.add(nq, one);
        let rect = self.b.abs(rect);
        let rect = self.b.add(rect, nz);
        let b1 = self.flagf(1);
        let b2 = self.flagf(2);
        let b4 = self.flagf(4);
        let v = self.b.mul(sine, b1);
        let v = self.b.fma(b2, saw, v);
        self.b.fma(b4, rect, v)
    }

    /// `(flags & bit) != 0` as 0.0 / 1.0.
    fn flagf(&mut self, bit: u32) -> Value {
        let flags = self.s(0x50);
        let m = self.i(bit);
        let f = self.ii(Node::And(flags, m));
        let z = self.i(0);
        let ne = self.ii(Node::Icmp {
            cmp: Cmp::Ne,
            signed: false,
            a: f,
            b: z,
        });
        self.step(ne)
    }

    /// The motion over the last frame in world space: sysLocalDiffAttr through the emitter
    /// matrix, nudged by 1e-6 in z.
    fn world_diff(&mut self) -> V3 {
        let d = [0, 1, 2].map(|k| self.a(LOCAL_DIFF, k));
        let mut w = self.emitter_dir(d);
        let eps = self.i(0x3586_37bd);
        w[2] = self.b.add(w[2], eps);
        w
    }

    fn len2(&mut self, v: V3) -> Value {
        let l = self.b.mul(v[0], v[0]);
        let l = self.b.fma(v[1], v[1], l);
        self.b.fma(v[2], v[2], l)
    }

    /// EnableAddScaleY: move the vertex along the velocity by AddVelToScale times the velocity,
    /// weighted by how much the vertex's offset `o` from the particle centre points along it.
    fn stretch(&mut self, world: V3, o: V3, age: Value) -> V3 {
        if self.c.calc == 1 {
            return self.stretch_gpu(world, o, age);
        }
        let lo = self.len2(o);
        let slo = self.b.node(Node::Sqrt(lo));
        let zero = self.f(0.0);
        let has = self.b.fcmp(Cmp::Gt, slo, zero);
        let dw = self.world_diff();
        let step = self.cb(DYN, 0x2c);
        let stepping = self.b.fcmp(Cmp::Lt, zero, step);
        let istep = self.b.rcp(step);
        let ld = self.len2(dw);
        let ild = self.b.rsq(ld);
        let lv = [0, 1, 2].map(|k| self.a(LOCAL_VEC, k));
        let llv = self.len2(lv);
        let speed = self.b.node(Node::Sqrt(llv));
        let sw = self.a(SCALE, 3);
        let avs = self.s(0x5f0);
        let ilo = self.b.rsq(lo);
        let sld = self.b.node(Node::Sqrt(ld));
        let moving = self.b.fcmp(Cmp::Gt, sld, zero);
        let mut proj = None;
        for k in 0..3 {
            let dn = self.b.mul(dw[k], ild);
            let on = self.b.mul(o[k], ilo);
            proj = Some(match proj {
                None => self.b.mul(dn, on),
                Some(p) => self.b.fma(dn, on, p),
            });
        }
        let proj = proj.unwrap();
        let on = self.b.and(has, moving);
        [0, 1, 2].map(|k| {
            let a = self.b.mul(dw[k], istep);
            let dn = self.b.mul(dw[k], ild);
            let b = self.b.mul(dn, speed);
            let b = self.b.mul(b, sw);
            let v = self.b.sel(stepping, a, b);
            let v = self.b.mul(v, avs);
            let moved = self.b.fma(proj, v, world[k]);
            self.b.sel(on, moved, world[k])
        })
    }

    /// [`Self::stretch`] for GPU-integrated motion: the velocity is the displacement over the
    /// last frame step divided by it, or over the next whole frame when the step is 0.
    fn stretch_gpu(&mut self, world: V3, o: V3, age: Value) -> V3 {
        let lo = self.len2(o);
        let slo = self.b.node(Node::Sqrt(lo));
        let zero = self.f(0.0);
        let has = self.b.fcmp(Cmp::Gt, slo, zero);
        let step = self.cb(DYN, 0x2c);
        let stepping = self.b.fcmp(Cmp::Lt, zero, step);
        let now = self.gpu_disp(age);
        let t0 = self.b.sub(age, step);
        let before = self.gpu_disp(t0);
        let d = [0, 1, 2].map(|k| self.b.sub(now[k], before[k]));
        let dw = self.emitter_dir(d);
        let istep = self.b.rcp(step);
        let one = self.f(1.0);
        let t1 = self.b.add(age, one);
        let next = self.gpu_disp(t1);
        let d1 = [0, 1, 2].map(|k| self.b.sub(next[k], now[k]));
        let dn = self.emitter_dir(d1);
        let v = [0, 1, 2].map(|k| {
            let a = self.b.mul(dw[k], istep);
            self.b.sel(stepping, a, dn[k])
        });
        let lv = self.len2(v);
        let slv = self.b.node(Node::Sqrt(lv));
        let moving = self.b.fcmp(Cmp::Gt, slv, zero);
        let ilv = self.b.rsq(lv);
        let ilo = self.b.rsq(lo);
        let mut proj = None;
        for k in 0..3 {
            let a = self.b.mul(o[k], ilo);
            let b = self.b.mul(v[k], ilv);
            proj = Some(match proj {
                None => self.b.mul(a, b),
                Some(p) => self.b.fma(a, b, p),
            });
        }
        let proj = proj.unwrap();
        let avs = self.s(0x5f0);
        let on = self.b.and(has, moving);
        [0, 1, 2].map(|k| {
            let s = self.b.mul(v[k], avs);
            let moved = self.b.fma(proj, s, world[k]);
            self.b.sel(on, moved, world[k])
        })
    }

    /// GPU-integrated displacement at age `t` (calc type 1): velocity with air resistance
    /// `k = AirRes` and gravity `GravityDir * GravityScale`.
    fn gpu_disp(&mut self, t: Value) -> V3 {
        let k = self.s(0xc0);
        let one = self.f(1.0);
        let unit = self.b.fcmp(Cmp::Eq, k, one);
        let gs = self.s(0xbc);
        let gd = [0, 1, 2].map(|j| self.s(0xb0 + 4 * j));
        let ak = self.b.abs(k);
        let lak = self.b.node(Node::Lg2(ak));
        let e = self.b.mul(t, lak);
        let kt = self.b.node(Node::Ex2(e));
        let nk = self.b.neg(k);
        let omk = self.b.add(nk, one);
        let inv = self.b.rcp(omk);
        let ninv = self.b.neg(inv);
        let fv = self.b.fma(kt, ninv, inv);
        let fv = self.b.sel(unit, t, fv);
        // Gravity: t^2 / 2 without resistance, (t - (k^t - 1) / ln k) / (1 - k) with it.
        let tt = self.b.mul(t, t);
        let g1 = self.b.mul(tt, gs);
        let lk = self.b.node(Node::Lg2(k));
        let ilk = self.b.rcp(lk);
        let ln2 = self.f(std::f32::consts::LOG2_E);
        let l = self.b.mul(ilk, ln2);
        let nl = self.b.neg(l);
        let q = self.b.fma(l, kt, nl);
        let g = self.b.sub(t, q);
        let g = self.b.mul(g, inv);
        let g2 = self.b.mul(g, gs);
        let lv = [0, 1, 2].map(|j| self.a(LOCAL_VEC, j));
        let half = self.f(0.5);
        let mut gt = [0, 1, 2].map(|j| {
            let a = self.b.mul(g1, gd[j]);
            let a = self.b.mul(a, half);
            let b = self.b.mul(g2, gd[j]);
            self.b.sel(unit, a, b)
        });
        if self.c.world_gravity {
            // World-space gravity into emitter space: the emitter axes transposed.
            let m = self.emitter_axes();
            gt = [0, 1, 2].map(|j| {
                let t = self.b.mul(m[1][j], gt[1]);
                let t = self.b.fma(m[0][j], gt[0], t);
                self.b.fma(m[2][j], gt[2], t)
            });
        }
        [0, 1, 2].map(|j| self.b.fma(fv, lv[j], gt[j]))
    }

    /// The particle's emitter-space position: sysLocalPosAttr, plus the GPU-integrated motion
    /// (scaled by sysScaleAttr.w) for calc type 1.
    fn local_pos(&mut self, age: Value) -> V3 {
        let lp = [0, 1, 2].map(|k| self.a(LOCAL_POS, k));
        if self.c.calc != 1 {
            return lp;
        }
        let d = self.gpu_disp(age);
        let sw = self.a(SCALE, 3);
        [0, 1, 2].map(|k| self.b.fma(d[k], sw, lp[k]))
    }

    /// The unit direction of motion over the last frame (sysLocalDiffAttr through the emitter
    /// matrix, nudged by 1e-6 in z so a still particle has one).
    /// GPU-integrated motion over the last frame step in world space; the whole displacement
    /// when that is under 0.001.
    fn gpu_motion(&mut self, age: Value) -> V3 {
        let now = self.gpu_disp(age);
        let step = self.cb(DYN, 0x2c);
        let t0 = self.b.sub(age, step);
        let before = self.gpu_disp(t0);
        let d = [0, 1, 2].map(|k| self.b.sub(now[k], before[k]));
        let w = self.emitter_dir(d);
        let l = self.len2(w);
        let l = self.b.node(Node::Sqrt(l));
        let eps = self.f(0.001);
        let small = self.b.fcmp(Cmp::Lt, l, eps);
        let alt = self.emitter_dir(now);
        [0, 1, 2].map(|k| self.b.sel(small, alt[k], w[k]))
    }

    fn motion_dir(&mut self, age: Value) -> V3 {
        if self.c.calc == 1 {
            // Displacement over the last frame step; the whole displacement when that is tiny.
            let now = self.gpu_disp(age);
            let step = self.cb(DYN, 0x2c);
            let t0 = self.b.sub(age, step);
            let before = self.gpu_disp(t0);
            let d = [0, 1, 2].map(|k| self.b.sub(now[k], before[k]));
            let w = self.emitter_dir(d);
            let l = self.b.mul(w[0], w[0]);
            let l = self.b.fma(w[1], w[1], l);
            let l = self.b.fma(w[2], w[2], l);
            let l = self.b.node(Node::Sqrt(l));
            let eps = self.f(0.001);
            let small = self.b.fcmp(Cmp::Lt, l, eps);
            let alt = self.emitter_dir(now);
            let w = [0, 1, 2].map(|k| self.b.sel(small, alt[k], w[k]));
            return self.normalize(w);
        }
        let d = [0, 1, 2].map(|k| self.a(LOCAL_DIFF, k));
        let mut w = self.emitter_dir(d);
        let eps = self.i(0x3586_37bd);
        w[2] = self.b.add(w[2], eps);
        self.normalize(w)
    }
    fn normalize(&mut self, v: V3) -> V3 {
        let l = self.b.mul(v[0], v[0]);
        let l = self.b.fma(v[1], v[1], l);
        let l = self.b.fma(v[2], v[2], l);
        let r = self.b.rsq(l);
        v.map(|x| self.b.mul(x, r))
    }
    /// `a x b`, as `fma(a.y, b.z, -(a.z * b.y))` per component.
    fn cross(&mut self, a: V3, b: V3) -> V3 {
        let c = |g: &mut Self, i: usize, j: usize| {
            let t = g.b.mul(a[j], b[i]);
            let nt = g.b.neg(t);
            g.b.fma(a[i], b[j], nt)
        };
        [c(self, 1, 2), c(self, 2, 0), c(self, 0, 1)]
    }

    /// The rotation matrix for the angles' sines / cosines; RotType gives the order the axis
    /// rotations apply in.
    fn rot_matrix(&mut self, sn: &[Value], cs: &[Value]) -> [[E; 3]; 3] {
        let order: [usize; 3] = rotation_order(self.c.rot_type);
        let axis = |g: &mut Self, k: usize| -> [[E; 3]; 3] {
            let (s, c) = (sn[k], cs[k]);
            let ns = E::V(g.b.neg(s));
            let (s, c) = (E::V(s), E::V(c));
            match k {
                0 => [
                    [E::One, E::Zero, E::Zero],
                    [E::Zero, c, ns],
                    [E::Zero, s, c],
                ],
                1 => [
                    [c, E::Zero, s],
                    [E::Zero, E::One, E::Zero],
                    [ns, E::Zero, c],
                ],
                _ => [
                    [c, ns, E::Zero],
                    [s, c, E::Zero],
                    [E::Zero, E::Zero, E::One],
                ],
            }
        };
        let mul = |g: &mut Self, a: E, b: E| -> E {
            match (a, b) {
                (E::Zero, _) | (_, E::Zero) => E::Zero,
                (E::One, x) | (x, E::One) => x,
                (E::V(x), E::V(y)) => E::V(g.b.mul(x, y)),
            }
        };
        let add = |g: &mut Self, a: E, b: E| -> E {
            match (a, b) {
                (E::Zero, x) | (x, E::Zero) => x,
                (x, y) => {
                    let x = g.e(x);
                    let y = g.e(y);
                    E::V(g.b.add(x, y))
                }
            }
        };
        // M = A_last ... A_first.
        let mut m = axis(self, order[0]);
        for &k in &order[1..] {
            let a = axis(self, k);
            let mut r = [[E::Zero; 3]; 3];
            for i in 0..3 {
                for j in 0..3 {
                    let mut acc = E::Zero;
                    for t in 0..3 {
                        let p = mul(self, a[i][t], m[t][j]);
                        acc = add(self, acc, p);
                    }
                    r[i][j] = acc;
                }
            }
            m = r;
        }
        m
    }

    fn e(&mut self, x: E) -> Value {
        match x {
            E::V(v) => v,
            E::One => self.f(1.0),
            E::Zero => self.f(0.0),
        }
    }

    /// Column `j` of the rotation (the image of local axis `j`), the identity's when the
    /// rotation block is not compiled.
    fn rot_axis(&mut self, j: usize, sn: &[Value], cs: &[Value]) -> V3 {
        if !has_rotation(self.c) {
            let (z, o) = (self.f(0.0), self.f(1.0));
            let mut v = [z; 3];
            v[j] = o;
            return v;
        }
        let m = self.rot_matrix(sn, cs);
        [0, 1, 2].map(|i| self.e(m[i][j]))
    }

    /// `R . v` for the rotation angles' sines / cosines.
    fn rotate(&mut self, v: V3, sn: &[Value], cs: &[Value]) -> V3 {
        let m = self.rot_matrix(sn, cs);
        [0, 1, 2].map(|i| {
            let mut acc: Option<Value> = None;
            for j in [1usize, 0, 2] {
                let t = match m[i][j] {
                    E::Zero => continue,
                    E::One => v[j],
                    E::V(x) => {
                        if let Some(a) = acc {
                            acc = Some(self.b.fma(v[j], x, a));
                            continue;
                        }
                        self.b.mul(v[j], x)
                    }
                };
                acc = Some(match acc {
                    None => t,
                    Some(a) => self.b.add(a, t),
                });
            }
            acc.unwrap_or_else(|| self.f(0.0))
        })
    }

    /// The billboard basis: `axes[row][col]` and an extra translation (the billboard matrix's
    /// w column for type 0).
    fn basis(&mut self, e: V3, age: Value, c18: Value) -> ([[Value; 3]; 3], Option<V3>) {
        let c = self.c;
        let col =
            |a: V3, b: V3, d: V3| [[a[0], b[0], d[0]], [a[1], b[1], d[1]], [a[2], b[2], d[2]]];
        match c.billboard {
            0 => {
                let m = [0u32, 1, 2]
                    .map(|k| [0u32, 1, 2].map(|j| self.cb(VIEW, 0xc0 + 16 * k + 4 * j)));
                let w = [0u32, 1, 2].map(|k| self.cb(VIEW, 0xcc + 16 * k));
                (m, Some(w))
            }
            1 => {
                let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
                let dv = [0, 1, 2].map(|k| {
                    let ne = self.b.neg(e[k]);
                    self.b.add(ne, eye[k])
                });
                let d = self.normalize(dv);
                let up = [0u32, 1, 2].map(|k| {
                    let u = self.cb(VIEW, 0x10 + 4 * k);
                    self.b.neg(u)
                });
                let s = self.cross(d, up);
                let s = self.normalize(s);
                let u = self.cross(d, s);
                (col(s, u, d), None)
            }
            3 => (self.emitter_axes(), None),
            // The vertex was turned into XZ before the rotation.
            4 => (self.emitter_axes(), None),
            6 => {
                // Flat along the motion: the emitter's Y axis crossed with the motion.
                let m = self.emitter_axes();
                let (ey, ez) = ([m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]);
                let w = if c.calc == 1 {
                    self.gpu_motion(age)
                } else {
                    self.world_diff()
                };
                let par = {
                    let a = self.b.mul(ey[1], w[2]);
                    let b = self.b.mul(ey[2], w[1]);
                    self.b.fcmp(Cmp::Eq, a, b)
                };
                let k = self.f(0.001);
                let ey = [0, 1, 2].map(|j| {
                    let n = self.b.fma(ez[j], k, ey[j]);
                    self.b.sel(par, n, ey[j])
                });
                let d = self.normalize(w);
                let sd = self.cross(d, ey);
                let s = self.normalize(sd);
                let t3 = self.cross(s, d);
                (col(s, d, t3), None)
            }
            5 => {
                let dir = self.motion_dir(age);
                let cf = [0u32, 1, 2].map(|k| {
                    let f = self.cb(VIEW, 0x100 + 4 * k);
                    let nf = self.b.neg(f);
                    self.b.mul(c18, nf)
                });
                let s = self.cross(cf, dir);
                let s = self.normalize(s);
                let t3 = self.cross(s, dir);
                (col(s, dir, t3), None)
            }
            _ => {
                let o = self.f(1.0);
                let z = self.f(0.0);
                ([[o, z, z], [z, o, z], [z, z, o]], None)
            }
        }
    }

    fn run(mut self) -> Program {
        let c = self.c;
        let time = self.cb(DYN, 0x20);
        let lvw = self.a(LOCAL_VEC, 3);
        let nlvw = self.b.neg(lvw);
        let age = self.b.add(nlvw, time);
        let lpw = self.a(LOCAL_POS, 3);
        let lpt = self.b.trunc(lpw);
        let lpi = self.b.node(Node::F2I {
            value: lpt,
            signed: true,
        });
        let life = self.b.node(Node::I2F {
            value: lpi,
            signed: true,
        });
        let inv_life = self.b.rcp(life);
        let unborn = self.b.fcmp(Cmp::Gt, lvw, time);
        let dead = self.b.fcmp(Cmp::Ge, age, life);
        let mut culled = self.b.or(unborn, dead);

        // Scale.
        let sk = self.keys(4, SCALE_KEYS, 3, c.scale, age, inv_life);
        let sx = {
            let rx = self.a(RANDOM, 0);
            let zero = self.f(0.0);
            let m = self.b.min(zero, rx);
            let nz = self.f(-0.0);
            let m = self.b.add(m, nz);
            let m = self.b.sat(m);
            let scx = self.a(SCALE, 0);
            let base = self.b.add(m, scx);
            self.b.mul(base, sk[0])
        };
        let scy = self.a(SCALE, 1);
        let sy = self.b.mul(sk[1], scy);
        let scz = self.a(SCALE, 2);
        let sz = self.b.mul(sk[2], scz);
        // Fluctuation of the scale (X wave; Y its own wave with IsApplyScaleY).
        let fluct_x = if c.fluct[0] || c.fluct[1] {
            Some(self.fluct(0, age))
        } else {
            None
        };
        let (sx, sy, sz) = if c.fluct[1] {
            let fx = fluct_x.unwrap();
            // With IsApplyScaleY, Y takes its own wave and Z none.
            if c.fluct[2] {
                let fy = self.fluct(1, age);
                (self.b.mul(fx, sx), self.b.mul(fy, sy), sz)
            } else {
                (self.b.mul(fx, sx), self.b.mul(fx, sy), self.b.mul(fx, sz))
            }
        } else {
            (sx, sy, sz)
        };

        // Emitter position of the particle.
        let lp = self.local_pos(age);
        let e: V3 = self.emitter_point(lp);
        // Area loop (EP04): the centre wrapped into the plugin's box.
        let area = c
            .area_loop
            .then(|| crate::stripe::area::wrap(&mut self.b, e));

        // Rotation angles.
        let regist = self.s(0x72c);
        let one = self.f(1.0);
        let is_one = self.b.fcmp(Cmp::Eq, regist, one);
        let rt = {
            let ar = self.b.abs(regist);
            let lg = self.b.node(Node::Lg2(ar));
            let e = self.b.mul(age, lg);
            let ex = self.b.node(Node::Ex2(e));
            let nr = self.b.neg(regist);
            let omr = self.b.add(nr, one);
            let inv = self.b.rcp(omr);
            let ninv = self.b.neg(inv);
            let decay = self.b.fma(ex, ninv, inv);
            self.b.sel(is_one, age, decay)
        };
        let rnd: Vec<Value> = (0..4).map(|k| self.a(RANDOM, k)).collect();
        // axis k: reverse bit, random for the reversal, the random pair for the speed.
        let axes = [
            (0x10000u32, 1usize, (0usize, 1usize)),
            (0x20000, 2, (1, 2)),
            (0x40000, 0, (0, 2)),
        ];
        let mut ang = [rnd[0]; 3];
        for (k, (bit, rr, (p, q))) in axes.iter().enumerate() {
            let flip = self.reverse(*bit, rnd[*rr]);
            let add = self.s(0x720 + 4 * k as u32);
            let addr = self.s(0x730 + 4 * k as u32);
            let sum = self.b.add(rnd[*p], rnd[*q]);
            let half = self.f(0.5);
            let mh = self.f(-0.5);
            let avg = self.b.fma(sum, half, mh);
            let t = self.b.mul(avg, addr);
            let two = self.f(2.0);
            let speed = self.b.fma(t, two, add);
            let m2 = self.f(-2.0);
            let sf = self.b.mul(speed, flip);
            let speed = self.b.fma(sf, m2, speed);
            let initr = self.s(0x710 + 4 * k as u32);
            let rk = self.b.add(rnd[k], mh);
            let mut base = self.b.mul(rk, initr);
            if c.rotate.iter().any(|x| *x) {
                let ir = self.a(INIT_ROTATE, k as u8);
                let fi = self.b.mul(flip, ir);
                let init = self.b.fma(fi, m2, ir);
                base = self.b.fma(rk, initr, init);
            }
            ang[k] = self.b.fma(speed, rt, base);
        }
        let c24 = self.cb(C16, 0x24);
        let c18 = self.cb(C16, 0x18);
        if c.billboard == 0 {
            // The screen rotation of billboards.
            let z = self.b.add(ang[2], c24);
            ang[2] = self.b.mul(z, c18);
        }
        // Y billboards turn about Y toward the eye (2) or against the camera axis (7).
        if c.billboard == 2 {
            let ex = self.cb(VIEW, 0x110);
            let ez = self.cb(VIEW, 0x118);
            let nx = self.b.neg(e[0]);
            let dx = self.b.add(nx, ex);
            let nz = self.b.neg(e[2]);
            let dz = self.b.add(nz, ez);
            let t = self.atan2(dx, dz);
            ang[1] = self.b.add(ang[1], t);
        } else if c.billboard == 7 {
            let fx = self.cb(VIEW, 0x100);
            let fz = self.cb(VIEW, 0x108);
            let t = self.atan2(fx, fz);
            ang[1] = self.b.add(ang[1], t);
        }
        let sn: Vec<Value> = ang.iter().map(|a| self.b.node(Node::Sin(*a))).collect();
        let cs: Vec<Value> = ang.iter().map(|a| self.b.node(Node::Cos(*a))).collect();

        // The local vertex: quad corner from the vertex id or the mesh position, about the pivot.
        let (corner, cz) = if c.mesh {
            let p: Vec<Value> = (0..3).map(|k| self.a(POS, k)).collect();
            ([p[0], p[1]], Some(p[2]))
        } else {
            let vid = self.b.node(Node::VertexId);
            let mut xy = [vid; 2];
            for (k, slot) in xy.iter_mut().enumerate() {
                let sh = self.b.node(Node::Shr {
                    value: vid,
                    by: k as u8,
                    signed: false,
                });
                let m1 = self.i(1);
                let bit = self.b.node(Node::And(sh, m1));
                let z0 = self.i(0);
                let on = self.b.node(Node::Icmp {
                    cmp: Cmp::Ne,
                    signed: false,
                    a: bit,
                    b: z0,
                });
                let (p, n) = (self.f(0.5), self.f(-0.5));
                *slot = self.b.sel(on, p, n);
            }
            (xy, None)
        };
        let half = self.f(0.5);
        let cxs = self.s(0xd0);
        let cys = self.s(0xd4);
        let px = self.b.fma(half, cxs, corner[0]);
        let py = self.b.fma(half, cys, corner[1]);
        let d1 = self.cb(DYN, 0x34);
        let d2 = self.cb(DYN, 0x38);
        let d3 = self.cb(DYN, 0x3c);
        let sxd = self.b.mul(sx, d1);
        // ConnectPtclScaleAndZOffset: the depth offset grows with the particle's X scale.
        let offset_v = {
            let o = self.s(0xd8);
            if c.connect_scale_z {
                self.b.mul(sxd, o)
            } else {
                o
            }
        };
        // Offset type 3: the particle moves Offset along the eye-to-centre direction (turned by
        // c16 row 1.z's sign). Its local vertex is scaled by the new over the old eye distance
        // and its placed offset by the inverse (dir, moved centre, inverse).
        let mut grow = None;
        let shift3 = (c.offset == 3).then(|| {
            let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
            let d = [0, 1, 2].map(|k| self.b.sub(e[k], eye[k]));
            let nc18 = self.b.neg(c18);
            let dd = d.map(|x| self.b.mul(x, nc18));
            let l = self.len2(dd);
            let il = self.b.rsq(l);
            let dir = dd.map(|x| self.b.mul(x, il));
            let d2 = [0, 1, 2].map(|k| self.b.fma(dir[k], offset_v, d[k]));
            let l1 = self.len2(d);
            let il1 = self.b.rsq(l1);
            let l2 = self.len2(d2);
            let s2 = self.b.node(Node::Sqrt(l2));
            let r = self.b.mul(il1, s2);
            grow = Some(r);
            let k = self.b.rcp(r);
            let e2 = [0, 1, 2].map(|j| self.b.fma(dir[j], offset_v, e[j]));
            (dir, e2, k)
        });
        let grown = |g: &mut Self, t: Value| match grow {
            Some(r) => g.b.mul(t, r),
            None => t,
        };
        let vx = {
            let mut t = sxd;
            if c.billboard == 0 {
                t = self.b.mul(t, c18);
            }
            let t = grown(&mut self, t);
            self.b.mul(t, px)
        };
        let syd = self.b.mul(sy, d2);
        self.uv_scale = Some([sxd, syd]);
        let vy = {
            let t = grown(&mut self, syd);
            self.b.mul(t, py)
        };
        let vz = match cz {
            Some(z) => {
                let t = self.b.mul(sz, d3);
                let t = grown(&mut self, t);
                self.b.mul(t, z)
            }
            None => self.f(0.0),
        };
        // Rotate (x, then y, then z angle), when the rotation block is compiled.
        let rotated = has_rotation(c);
        // Flat XZ quads lie in XZ: local (x, y, z) -> (x, z, -y).
        let (vx, vy, vz) = if c.billboard == 4 {
            let ny = self.b.neg(vy);
            (vx, vz, ny)
        } else {
            (vx, vy, vz)
        };
        let r: V3 = if rotated {
            self.rotate([vx, vy, vz], &sn, &cs)
        } else {
            [vx, vy, vz]
        };

        // The basis the local vertex is placed in: world = e + axes . r (+ shift).
        let c28 = self.cb(C16, 0x28);
        let c38 = self.cb(C16, 0x38);
        let full = self.b.fcmp(Cmp::Ge, c28, one);
        let (axes, shift) = self.basis(e, age, c18);
        let place = |g: &mut Self, r: V3| -> V3 {
            [0, 1, 2].map(|k| {
                let t = g.b.mul(r[0], axes[k][0]);
                let t = g.b.fma(r[1], axes[k][1], t);
                let t = g.b.fma(r[2], axes[k][2], t);
                match shift {
                    Some(s) => g.b.add(t, s[k]),
                    None => t,
                }
            })
        };
        let rv = place(&mut self, r);
        let mut world = [0, 1, 2].map(|k| self.b.add(e[k], rv[k]));
        if let Some(a) = &area {
            world = [0, 1, 2].map(|k| {
                let w = self.b.add(a.delta[k], world[k]);
                self.b.sel(a.cull, a.cut[k], w)
            });
        }
        let e = area.map_or(e, |a| a.center);
        // The vertex's offset from the particle centre as stretching reads it: the placed
        // offset itself, or world - centre after the billboard's flat select.
        let mut rel = rv;
        if let Some(a) = &area {
            // Inside an area loop the placed vertex (or the cut position, for a cut particle)
            // less the wrapped centre: a cut particle stretches toward where it was cut to.
            for k in 0..3 {
                let ne = self.b.neg(a.center[k]);
                rel[k] = self.b.add(ne, world[k]);
            }
        }
        if c.billboard == 0 {
            // Flat, without the view rotation, when c16 row 2.z < 1.
            for k in 0..3 {
                let off = self.b.add(e[k], r[k]);
                world[k] = self.b.sel(full, world[k], off);
                let ne = self.b.neg(e[k]);
                rel[k] = self.b.add(ne, world[k]);
            }
        }
        // The mesh normal in world space (fresnel, sphere maps).
        let normal = if needs_normal(c) {
            let n = if c.mesh && c.prim_flags & 2 != 0 {
                [0, 1, 2].map(|k| self.a(NORMAL, k))
            } else {
                // A quad (or a mesh without normals) faces local +z.
                let (z, o) = (self.f(0.0), self.f(1.0));
                [z, z, o]
            };
            let n = if c.billboard == 4 {
                let ny = self.b.neg(n[1]);
                [n[0], n[2], ny]
            } else {
                n
            };
            let n = if rotated { self.rotate(n, &sn, &cs) } else { n };
            let shift_saved = shift;
            let nw = [0, 1, 2].map(|k| {
                let t = self.b.mul(n[0], axes[k][0]);
                let t = self.b.fma(n[1], axes[k][1], t);
                self.b.fma(n[2], axes[k][2], t)
            });
            let _ = shift_saved;
            Some(nw)
        } else {
            None
        };
        // The world tangent and binormal (normal mapping).
        let frame = if tbn(c) {
            let tx = self.rot_axis(0, &sn, &cs);
            let ty = if c.billboard == 4 {
                let z = self.rot_axis(2, &sn, &cs);
                z.map(|x| self.b.neg(x))
            } else {
                self.rot_axis(1, &sn, &cs)
            };
            [tx, ty].map(|t| {
                [0, 1, 2].map(|k| {
                    let v = self.b.mul(t[0], axes[k][0]);
                    let v = self.b.fma(t[1], axes[k][1], v);
                    self.b.fma(t[2], axes[k][2], v)
                })
            })
        } else {
            [[one; 3]; 2]
        };
        // Offset type 3: the particle moves Offset along the eye-to-centre direction (turned by
        // c16 row 1.z's sign), its vertex offsets shrunk by the old over the new eye distance
        // so it keeps its size on screen.
        let e = match shift3 {
            Some((dir, e2, k)) => {
                for j in 0..3 {
                    let w = self.b.fma(dir[j], offset_v, world[j]);
                    let ne = self.b.neg(e2[j]);
                    let o = self.b.add(ne, w);
                    let o = self.b.mul(o, k);
                    rel[j] = o;
                    world[j] = self.b.add(e2[j], o);
                }
                e2
            }
            None => e,
        };
        // Stretch with speed: vertices facing the motion move along it (before the
        // camera-distance scaling, which scales the stretched offset).
        if c.stretch {
            world = self.stretch(world, rel, age);
        }
        // Camera-distance scaling (ScalingByCameraDistNear / Far): the vertex offset scaled by
        // distance / ScaleLimitDistNear up to Near and distance / ScaleLimitDistFar past Far
        // (the far ramp only past Near when both are on); LinkFovyToScale also scales it by
        // misc.y / misc.x.
        let [cs_near, cs_far, fovy] = c.cam_scale;
        if cs_near || cs_far {
            let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
            let dv = [0, 1, 2].map(|k| self.b.sub(e[k], eye[k]));
            let l = self.len2(dv);
            let d = self.b.node(Node::Sqrt(l));
            let near = self.s(0x740);
            let far = self.s(0x744);
            let f1 = cs_near.then(|| {
                let mn = self.b.min(d, near);
                let inear = self.b.rcp(near);
                self.b.mul(mn, inear)
            });
            let f2 = cs_far.then(|| {
                let mx = self.b.max(d, far);
                let ifar = self.b.rcp(far);
                self.b.mul(mx, ifar)
            });
            let past = self.b.fcmp(Cmp::Gt, d, near);
            let k = fovy.then(|| {
                let m0 = self.cb(VIEW, 0x130);
                let m1 = self.cb(VIEW, 0x134);
                let im0 = self.b.rcp(m0);
                self.b.mul(im0, m1)
            });
            for j in 0..3 {
                let ne = self.b.neg(e[j]);
                let o = self.b.add(ne, world[j]);
                world[j] = match k {
                    Some(k) => {
                        let t = match (f1, f2) {
                            (Some(f1), Some(f2)) => {
                                let a = self.b.mul(f1, o);
                                let b = self.b.mul(o, f2);
                                self.b.sel(past, b, a)
                            }
                            (Some(f), None) | (None, Some(f)) => self.b.mul(o, f),
                            (None, None) => unreachable!(),
                        };
                        self.b.fma(k, t, e[j])
                    }
                    None => {
                        let f = match (f1, f2) {
                            (Some(f1), Some(f2)) => self.b.sel(past, f2, f1),
                            (Some(f), None) | (None, Some(f)) => f,
                            (None, None) => unreachable!(),
                        };
                        self.b.fma(o, f, e[j])
                    }
                };
            }
        }
        // Offset toward the eye (type 1); the centre the depth-buffer fade samples around moves
        // with it.
        let mut centre_view = e;
        if c.offset == 1 {
            // Flag bit 30: the loader's "offset type 1".
            let flags = self.s(0x50);
            let two = self.i(0x4000_0000);
            let f = self.b.node(Node::And(two, flags));
            let on = self.b.node(Node::Icmp {
                cmp: Cmp::Eq,
                signed: true,
                a: f,
                b: two,
            });
            let eye: Vec<Value> = (0..3).map(|k| self.cb(VIEW, 0x110 + 4 * k)).collect();
            let d: Vec<Value> = (0..3)
                .map(|k| {
                    let ne = self.b.neg(e[k]);
                    self.b.add(ne, eye[k])
                })
                .collect();
            let l = self.b.mul(d[0], d[0]);
            let l = self.b.fma(d[1], d[1], l);
            let l = self.b.fma(d[2], d[2], l);
            let inv = self.b.rsq(l);
            let offv = offset_v;
            for k in 0..3 {
                let n = self.b.mul(d[k], inv);
                let o = self.b.mul(n, offv);
                let zero = self.f(0.0);
                let o = self.b.sel(on, o, zero);
                world[k] = self.b.fma(o, c18, world[k]);
                centre_view[k] = self.b.fma(o, c18, e[k]);
            }
        }
        let squashed = {
            let d = self.b.sub(world[2], c38);
            self.b.fma(d, c28, c38)
        };
        world[2] = self.b.sel(full, world[2], squashed);

        // Clip position.
        let mut pos = [world[0]; 4];
        for k in 0..4 {
            pos[k] = self.dot4(world, VIEW, 0x80 + 16 * k as u32);
        }
        if c.offset == 0 {
            let vv: Vec<Value> = (0..4).map(|k| self.dot4(world, VIEW, 16 * k)).collect();
            let offv = offset_v;
            let so = self.b.mul(offv, c28);
            let so = self.b.sel(full, offv, so);
            let vz = self.b.add(vv[2], so);
            let v4 = [vv[0], vv[1], vz, vv[3]];
            let dotp = |g: &mut Self, row: u32| {
                let r: Vec<Value> = (0..4).map(|k| g.cb(VIEW, row + 4 * k)).collect();
                let t = g.b.mul(v4[0], r[0]);
                let t = g.b.fma(v4[1], r[1], t);
                let t = g.b.fma(v4[2], r[2], t);
                g.b.fma(v4[3], r[3], t)
            };
            let z = dotp(&mut self, 0x60);
            let w = dotp(&mut self, 0x70);
            let iw = self.b.rcp(w);
            let t = self.b.mul(pos[3], z);
            pos[2] = self.b.mul(t, iw);
        }
        // EnableAvoidZFighting: clip z pulled forward by view misc.z.
        if c.avoid_z {
            let mz = self.cb(VIEW, 0x138);
            pos[2] = self.b.sub(pos[2], mz);
        }

        // Colours.
        let cs0 = self.s(0x3b0);
        let c0 = self.keys(0, COLOR0_KEYS, 3, c.color0, age, inv_life);
        let a0 = self.keys(1, ALPHA0_KEYS, 1, c.alpha0, age, inv_life);
        let mut col0 = [c0[0], c0[1], c0[2], a0[0]];
        // Colours inherited from the parent particle (sysColor0Attr / sysColor1Attr).
        for k in 0..4 {
            if c.inherit[if k < 3 { 0 } else { 2 }] {
                let p = self.a("sysColor0Attr", k as u8);
                col0[k] = self.b.mul(p, col0[k]);
            }
        }
        for k in 0..4 {
            let d = self.cb(DYN, 4 * k as u32);
            col0[k] = self.b.mul(col0[k], d);
            if k < 3 {
                col0[k] = self.b.mul(col0[k], cs0);
            }
        }
        let light = if lit(c) {
            normal.map(|n| {
                let lam = self.light(n, world);
                [0u32, 1, 2].map(|i| {
                    let k = self.cb(13, 0x18 + 4 * i);
                    let a = self.cb(13, 0x24 + 4 * i);
                    self.b.fma(lam, k, a)
                })
            })
        } else {
            None
        };
        if let Some(f) = light {
            for i in 0..3 {
                col0[i] = self.b.mul(col0[i], f[i]);
            }
        }
        if c.custom == 4 && c.custom_flag & 1 != 0 {
            col0 = self.ink(col0);
        }
        let slots = layout(c);
        let mut col1 = None;
        if slots.contains(&Slot::Color1) {
            let c1 = self.keys(2, COLOR1_KEYS, 3, c.color1, age, inv_life);
            let a1 = self.keys(3, ALPHA1_KEYS, 1, c.alpha1, age, inv_life);
            let mut v = [c1[0], c1[1], c1[2], a1[0]];
            for k in 0..4 {
                if k < 3 && c.inherit[1] {
                    let p = self.a("sysColor1Attr", k as u8);
                    v[k] = self.b.mul(p, v[k]);
                }
            }
            for k in 0..4 {
                let d = self.cb(DYN, 0x10 + 4 * k as u32);
                v[k] = self.b.mul(v[k], d);
                if k < 3 {
                    v[k] = self.b.mul(v[k], cs0);
                }
            }
            if let Some(f) = light {
                for i in 0..3 {
                    v[i] = self.b.mul(v[i], f[i]);
                }
            }
            col1 = Some(if c.custom == 4 && c.custom_flag & 1 != 0 {
                self.ink(v)
            } else {
                v
            });
        }

        // UV 0 (no transform yet).
        let sphere = match normal {
            Some(n) if c.tex.iter().any(|t| t.present && t.sphere) => {
                Some(self.sphere_uv(n, world))
            }
            _ => None,
        };
        let mut uvs: Vec<Option<[Value; 2]>> = (0..3)
            .map(|k| {
                if c.tex[k].present {
                    Some(self.uv(k, corner, age, life, sphere, false))
                } else {
                    None
                }
            })
            .collect();
        // Custom shader 4 flags 0x100 / 0x200: uv 0 shifted by custom block 2 words 0x40 / 0x44
        // or 0x48 / 0x4c.
        for (bit, at) in [(0x100u32, 0x40u32), (0x200, 0x48)] {
            if c.custom != 4 || c.custom_flag & bit == 0 {
                continue;
            }
            if let Some(uv) = &mut uvs[0] {
                for a in 0..2 {
                    let o = self.cb(14, at + 4 * a as u32);
                    uv[a] = self.b.add(uv[a], o);
                }
            }
        }
        let mut fade = self.cb(DYN, 0x30);
        if let Some(a) = &area {
            fade = self.b.mul(a.fade, fade);
        }
        if c.fluct[0] {
            fade = self.b.mul(fluct_x.unwrap(), fade);
        }
        // Refraction / distortion strength: the 8-key ParamAnim table over the life.
        let param = if matches!(c.shader_type, 1 | 2) {
            let t = self.b.mul(age, inv_life);
            Some(self.interp(0x680, 1, 8, t)[0])
        } else {
            None
        };

        // Vertex fresnel: fade times smoothstep of |n . v| between FresnelAlphaParam1 and 2.
        let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
        let to_vertex = [0, 1, 2].map(|k| self.b.sub(world[k], eye[k]));
        if c.fresnel == 1 {
            if let Some(n) = normal {
                let v = self.normalize(to_vertex);
                let z = self.f(0.0);
                let n = n.map(|x| self.b.add(z, x));
                let d = self.b.mul(n[0], v[0]);
                let d = self.b.fma(n[1], v[1], d);
                let d = self.b.fma(n[2], v[2], d);
                let d = self.b.abs(d);
                let p1 = self.s(0x5c8);
                let p2 = self.s(0x5cc);
                let t = self.b.sub(d, p1);
                let np1 = self.b.neg(p1);
                let span = self.b.add(np1, p2);
                let is = self.b.rcp(span);
                let t = self.b.mul(t, is);
                let t = self.b.sat(t);
                let m2 = self.f(-2.0);
                let three = self.f(3.0);
                let a = self.b.fma(t, m2, three);
                let t2 = self.b.mul(t, t);
                let sm = self.b.mul(a, t2);
                fade = self.b.mul(sm, fade);
            }
        }
        // Near / far distance alpha: from the particle centre's view depth, rebuilt from its
        // clip z / w; a vertex whose distance alpha is 0 is sent away like a dead one.
        if c.near_alpha || c.far_alpha {
            let pz = self.dot4(e, VIEW, 0xa0);
            let pw = self.dot4(e, VIEW, 0xb0);
            let z0 = self.f(0.0);
            let zz = self.b.fma(z0, pw, pz);
            let ww = self.b.fma(z0, pz, pw);
            let iw = self.b.rcp(ww);
            let x = if c.offset == 0 {
                // The camera-depth offset moves the depth: z - Offset (1 - z / w).
                let offv = offset_v;
                let zo = self.b.mul(zz, offv);
                let niw = self.b.neg(iw);
                let zo = self.b.fma(zo, niw, offv);
                let dz = self.b.sub(zz, zo);
                self.b.mul(iw, dz)
            } else {
                self.b.mul(zz, iw)
            };
            let fmn = self.cb(VIEW, 0x12c);
            let far = self.cb(VIEW, 0x124);
            let nfar = self.b.neg(far);
            let d = self.b.fma(x, fmn, nfar);
            let d = self.b.rcp(d);
            let nf = self.cb(VIEW, 0x128);
            let nnf = self.b.neg(nf);
            let ramp = |g: &mut Self, at: u32| {
                let p1 = g.s(at);
                let p2 = g.s(at + 4);
                let np1 = g.b.neg(p1);
                let t = g.b.fma(d, nnf, np1);
                let span = g.b.add(np1, p2);
                let is = g.b.rcp(span);
                let t = g.b.mul(t, is);
                g.b.sat(t)
            };
            if c.near_alpha {
                let a = ramp(&mut self, 0x5d0);
                let gone = self.b.fcmp(Cmp::Le, a, z0);
                culled = self.b.or(culled, gone);
                fade = self.b.mul(a, fade);
            }
            if c.far_alpha {
                let a = ramp(&mut self, 0x5d8);
                let na = self.b.neg(a);
                let m1 = self.f(-1.0);
                let gone = self.b.fcmp(Cmp::Le, na, m1);
                culled = self.b.or(culled, gone);
                let one = self.f(1.0);
                let a = self.b.add(na, one);
                fade = self.b.mul(a, fade);
            }
        }
        // Vertex soft particle: the fade times how much of a ring of depth-buffer samples
        // around the particle centre lies behind it.
        if c.soft == 3 {
            let pe = [0u32, 1, 2, 3].map(|k| self.dot4(centre_view, VIEW, 0x80 + 16 * k));
            let sc = self.screen_of(pe);
            let z0 = self.f(0.0);
            let w0 = self.b.add(z0, sc[3]);
            let iw = self.b.rcp(w0);
            let iw2 = self.b.rcp(sc[3]);
            let x = if c.offset == 0 {
                let zo = self.b.mul(sc[2], offset_v);
                let niw = self.b.neg(iw2);
                let zo = self.b.fma(zo, niw, offset_v);
                let dz = self.b.sub(sc[2], zo);
                self.b.mul(iw2, dz)
            } else {
                self.b.mul(sc[2], iw2)
            };
            let fmn = self.cb(VIEW, 0x12c);
            let far = self.cb(VIEW, 0x124);
            let nfar = self.b.neg(far);
            let nf = self.cb(VIEW, 0x128);
            let nnf = self.b.neg(nf);
            let lin = |g: &mut Self, d: Value| {
                let t = g.b.fma(d, fmn, nfar);
                let t = g.b.rcp(t);
                g.b.mul(t, nnf)
            };
            let depth = lin(&mut self, x);
            let p2 = self.s(0x5c4);
            let behind = |g: &mut Self, u: Value, v: Value| {
                let lod = g.f(0.0);
                let t = g.b.node(Node::Tex {
                    slot: 4,
                    u,
                    v,
                    lod: Some(lod),
                    layer: None,
                });
                let d = g.b.node(Node::Lane(t, 0));
                let l = lin(g, d);
                let ge = g.b.fcmp(Cmp::Ge, l, depth);
                g.step(ge)
            };
            let ring = |g: &mut Self, set: &[(f64, f64, f32)]| {
                let mut acc: Option<Value> = None;
                for &(a, b, w) in set {
                    let ka = g.f(a as f32);
                    let kb = g.f(b as f32);
                    let u = g.b.fma(p2, ka, sc[0]);
                    let u = g.b.mul(iw, u);
                    let v = g.b.fma(p2, kb, sc[1]);
                    let v = g.b.mul(iw, v);
                    let s = behind(g, u, v);
                    acc = Some(match acc {
                        None if w == 1.0 => s,
                        None => {
                            let w = g.f(w);
                            g.b.mul(s, w)
                        }
                        Some(a) if w == 1.0 => g.b.add(a, s),
                        Some(a) => {
                            let w = g.f(w);
                            g.b.fma(s, w, a)
                        }
                    });
                }
                acc.unwrap()
            };
            let inner = ring(&mut self, &SOFT_INNER);
            let outer = ring(&mut self, &SOFT_OUTER);
            let cu = self.b.mul(sc[0], iw2);
            let cv = self.b.mul(sc[1], iw2);
            let centre = behind(&mut self, cu, cv);
            let five = self.f(5.0);
            let centre = self.b.mul(centre, five);
            let three = self.f(3.0);
            let a = self.b.fma(inner, three, centre);
            let k7 = self.f(1.0 / 7.0);
            let a = self.b.mul(a, k7);
            let a = self.b.sat(a);
            let k35 = self.f(1.0 / 35.0);
            let b = self.b.mul(outer, k35);
            let b = self.b.sat(b);
            let ab = self.b.mul(a, b);
            fade = self.b.mul(ab, fade);
        }
        let screen = layout(c)
            .contains(&Slot::Screen)
            .then(|| self.screen_of(pos));

        // Varyings.
        let mut outs: Vec<(Output, Value)> = Vec::new();
        for (loc, slot) in slots.iter().enumerate() {
            let loc = loc as u8;
            let vals: [Option<Value>; 4] = match slot {
                Slot::Color0 => col0.map(Some),
                Slot::Color1 => col1.unwrap().map(Some),
                Slot::Uv01 => {
                    let a = uvs[0];
                    let b = uvs[1];
                    [
                        a.map(|x| x[0]),
                        a.map(|x| x[1]),
                        b.map(|x| x[0]),
                        b.map(|x| x[1]),
                    ]
                }
                Slot::Uv2 => {
                    let a = uvs[2];
                    [a.map(|x| x[0]), a.map(|x| x[1]), None, None]
                }
                Slot::Fade => [Some(fade), param, None, None],
                Slot::VertexColor => {
                    if c.vertex_color {
                        let v: Vec<Value> = (0..4).map(|k| self.a(VERTEX_COLOR, k)).collect();
                        [Some(v[0]), Some(v[1]), Some(v[2]), Some(v[3])]
                    } else {
                        let one = self.f(1.0);
                        [Some(one); 4]
                    }
                }
                Slot::Aux => match normal {
                    Some(n) if normal_out(c) => [Some(n[0]), Some(n[1]), Some(n[2]), None],
                    _ => [Some(world[0]), Some(world[1]), Some(world[2]), None],
                },
                Slot::Screen => screen.unwrap().map(Some),
                Slot::Normal => {
                    let n = normal.unwrap_or([world[0]; 3]);
                    [Some(n[0]), Some(n[1]), Some(n[2]), None]
                }
                Slot::View => [
                    Some(to_vertex[0]),
                    Some(to_vertex[1]),
                    Some(to_vertex[2]),
                    None,
                ],
                Slot::Tangent | Slot::Binormal => {
                    let t = frame[usize::from(*slot == Slot::Binormal)];
                    [Some(t[0]), Some(t[1]), Some(t[2]), None]
                }
                Slot::ViewNormal => {
                    let n = normal.unwrap_or([world[0]; 3]);
                    let nv = [0u32, 1, 2].map(|k| {
                        let r = [0u32, 1, 2, 3].map(|j| self.cb(VIEW, 16 * k + 4 * j));
                        let t = self.b.mul(n[0], r[0]);
                        let t = self.b.fma(n[1], r[1], t);
                        let t = self.b.fma(n[2], r[2], t);
                        let z = self.f(0.0);
                        self.b.fma(z, r[3], t)
                    });
                    let l = self.len2(nv);
                    let il = self.b.rsq(l);
                    [
                        Some(self.b.mul(nv[0], il)),
                        Some(self.b.mul(nv[1], il)),
                        None,
                        None,
                    ]
                }
                Slot::LifeRatio => [Some(self.b.mul(age, inv_life)), None, None, None],
                Slot::UvOrigin => {
                    let uv = self.uv(0, corner, age, life, None, true);
                    [Some(uv[0]), Some(uv[1]), None, None]
                }
                Slot::Light => {
                    let l = self.light_dir();
                    [Some(l[0]), Some(l[1]), Some(l[2]), None]
                }
            };
            for (comp, v) in vals.iter().enumerate() {
                if let Some(v) = v {
                    if c.reads.contains(&(loc, comp as u8)) {
                        outs.push((
                            Output::Varying {
                                location: loc,
                                comp: comp as u8,
                            },
                            *v,
                        ));
                    }
                }
            }
        }

        // Dead or unborn: x = y = 0, z = far * 5, fade = 0.
        let far = self.cb(VIEW, 0x124);
        let five = self.f(5.0);
        let fz = self.b.mul(far, five);
        let zero = self.i(0);
        let culled_pos = [zero, zero, fz];
        for k in 0..4 {
            let v = if k < 3 {
                self.b.sel(culled, culled_pos[k], pos[k])
            } else {
                pos[k]
            };
            self.b.out(Output::Position(k as u8), v);
        }
        let fade_loc = slots.iter().position(|s| *s == Slot::Fade).unwrap() as u8;
        for (o, v) in outs {
            let v = if o
                == (Output::Varying {
                    location: fade_loc,
                    comp: 0,
                }) {
                self.b.sel(culled, zero, v)
            } else {
                v
            };
            self.b.out(o, v);
        }
        self.b.finish()
    }

    /// Integer helpers, in the compiler's own sequences so results agree bit for bit.
    fn ii(&mut self, n: Node) -> Value {
        self.b.node(n)
    }
    fn iadd(&mut self, a: Value, b: Value) -> Value {
        self.ii(Node::Iadd(a, b))
    }
    fn imul(&mut self, a: Value, b: Value) -> Value {
        self.ii(Node::Imul(a, b))
    }
    fn ineg(&mut self, a: Value) -> Value {
        let m = self.i(u32::MAX);
        self.imul(a, m)
    }
    fn ieq0(&mut self, a: Value) -> Value {
        let z = self.i(0);
        self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: false,
            a,
            b: z,
        })
    }
    fn iabs(&mut self, a: Value) -> Value {
        let z = self.i(0);
        let lt = self.ii(Node::Icmp {
            cmp: Cmp::Lt,
            signed: true,
            a,
            b: z,
        });
        let n = self.ineg(a);
        self.b.sel(lt, n, a)
    }
    /// `int(trunc(x))`.
    fn f2i(&mut self, x: Value) -> Value {
        let t = self.b.trunc(x);
        self.ii(Node::F2I {
            value: t,
            signed: true,
        })
    }
    fn i2f(&mut self, x: Value) -> Value {
        self.ii(Node::I2F {
            value: x,
            signed: true,
        })
    }
    /// `(flags & bit) != 0` as the integer 0 / 1.
    fn flag01(&mut self, bit: u32) -> Value {
        let flags = self.s(0x50);
        let m = self.i(bit);
        let f = self.ii(Node::And(flags, m));
        let z = self.i(0);
        let ne = self.ii(Node::Icmp {
            cmp: Cmp::Ne,
            signed: false,
            a: f,
            b: z,
        });
        let one = self.i(1);
        self.b.sel(ne, one, z)
    }
    /// Unsigned `a / b` (b != 0) by the reciprocal estimate and two corrections.
    fn udiv(&mut self, a: Value, b: Value) -> Value {
        let bf = self.ii(Node::I2F {
            value: b,
            signed: false,
        });
        let r = self.b.rcp(bf);
        let m2 = self.i(0xffff_fffe);
        let r = self.iadd(r, m2);
        let af = self.ii(Node::I2F {
            value: a,
            signed: false,
        });
        let q0 = self.b.mul(r, af);
        let q0 = self.b.trunc(q0);
        let q = self.ii(Node::F2I {
            value: q0,
            signed: false,
        });
        let qb = self.imul(q, b);
        let nqb = self.ineg(qb);
        let rem = self.iadd(a, nqb);
        let remf = self.ii(Node::I2F {
            value: rem,
            signed: false,
        });
        let q1 = self.b.mul(r, remf);
        let q1 = self.b.trunc(q1);
        let q1 = self.ii(Node::F2I {
            value: q1,
            signed: false,
        });
        let q = self.iadd(q, q1);
        let qb = self.imul(q, b);
        let nqb = self.ineg(qb);
        let rem = self.iadd(a, nqb);
        let ge = self.ii(Node::Icmp {
            cmp: Cmp::Ge,
            signed: false,
            a: rem,
            b,
        });
        let one = self.i(1);
        let z = self.i(0);
        let inc = self.b.sel(ge, one, z);
        self.iadd(q, inc)
    }
    /// Unsigned `a % b`, all ones when b == 0.
    fn urem(&mut self, a: Value, b: Value) -> Value {
        let q = self.udiv(a, b);
        let qb = self.imul(q, b);
        let nqb = self.ineg(qb);
        let r = self.iadd(a, nqb);
        let zero = self.ieq0(b);
        let ones = self.i(u32::MAX);
        self.b.sel(zero, ones, r)
    }
    /// Signed `a / b` (truncating), all ones when b == 0.
    fn sdiv(&mut self, a: Value, b: Value) -> Value {
        let aa = self.iabs(a);
        let ab = self.iabs(b);
        let q = self.udiv(aa, ab);
        let x = self.ii(Node::Xor(a, b));
        let m = self.ii(Node::Shr {
            value: x,
            by: 31,
            signed: true,
        });
        let qx = self.ii(Node::Xor(q, m));
        let nm = self.ineg(m);
        let q = self.iadd(qx, nm);
        let zero = self.ieq0(b);
        let ones = self.i(u32::MAX);
        self.b.sel(zero, ones, q)
    }

    /// The pattern-table entry a particle shows for texture `k` (runtime pattern type from flag
    /// bits: 0x10 fit to life, 0x20 play once, 0x40 loop (+ random start), 0x80 random).
    fn pattern(&mut self, k: usize, age: Value, life: Value, rx: Value) -> Value {
        let pat = 0x110 + 0x90 * k as u32;
        let shift = 4 * k as u32;
        let numf = self.s(pat);
        let num = self.f2i(numf);
        let freqf = self.s(pat + 4);
        let freq = self.f2i(freqf);
        let freq = self.i2f(freq);
        let ifreq = self.b.rcp(freq);
        let fr = self.b.mul(age, ifreq);
        let frame = self.f2i(fr);
        let r1 = self.urem(frame, num);
        let framef = self.i2f(frame);
        let numfl = self.i2f(num);
        let ge = self.b.fcmp(Cmp::Ge, framef, numfl);
        let one = self.i(1);
        let zero = self.i(0);
        let ge = self.b.sel(ge, one, zero);
        let lt = {
            let n = self.ineg(ge);
            self.iadd(n, one)
        };
        let m1 = self.i(u32::MAX);
        let last = self.iadd(num, m1);
        let a = self.imul(ge, last);
        let b2 = self.imul(lt, r1);
        let clamp = self.iadd(a, b2);
        let lf = self.b.mul(age, numfl);
        let ilife = self.b.rcp(life);
        let lf = self.b.mul(lf, ilife);
        let lifei = self.f2i(lf);
        let rn = self.b.mul(numfl, rx);
        let rndi = self.f2i(rn);
        let b10 = self.flag01(0x10 << shift);
        let b20 = self.flag01(0x20 << shift);
        let b40 = self.flag01(0x40 << shift);
        let b80 = self.flag01(0x80 << shift);
        let bstart = self.flag01(0x200_0000 << k);
        let t = self.imul(b20, clamp);
        let u = self.imul(b10, lifei);
        let acc = self.iadd(u, t);
        let st = self.imul(bstart, rndi);
        let st = self.iadd(st, frame);
        let lp = self.imul(b40, st);
        let acc = self.iadd(lp, acc);
        let rr = self.imul(b80, rndi);
        let idx = self.iadd(rr, acc);
        let e = self.urem(idx, num);
        // Table[e]: the 16-byte row e / 4, lane e & 3.
        let ae = self.iabs(e);
        let q = self.ii(Node::Shr {
            value: ae,
            by: 2,
            signed: false,
        });
        let m = self.ii(Node::Shr {
            value: e,
            by: 31,
            signed: true,
        });
        let qx = self.ii(Node::Xor(q, m));
        let nm = self.ineg(m);
        let q = self.iadd(qx, nm);
        let row = self.ii(Node::Shl(q, 4));
        let three = self.i(3);
        let lane = self.ii(Node::And(e, three));
        let mut acc = None;
        for w in [0u32, 1, 2, 3] {
            let word = self.ii(Node::CbufAt {
                bank: STATIC,
                base: row,
                offset: (pat + 0x10 + 4 * w) as i32,
            });
            let kk = self.i(w);
            let nk = self.ineg(kk);
            let d = self.iadd(lane, nk);
            let is = self.ieq0(d);
            let wgt = self.b.sel(is, one, zero);
            let p = self.imul(wgt, word);
            acc = Some(match acc {
                None => p,
                Some(a) => self.iadd(a, p),
            });
        }
        acc.unwrap()
    }

    /// The two randoms texture `k`'s scroll and scale use: (x, y) for slot 0; for slots 1 and 2
    /// (y, z) / (z, x) unless the textures share their random (Flags2 bit 0).
    fn tex_randoms(&mut self, k: usize) -> [Value; 2] {
        self.tex_randoms_for(k, false)
    }

    /// [`Self::tex_randoms`]; with `scale`, the pair the UV scale uses, which is (x, y) again
    /// for random index 2 (the game's code).
    fn tex_randoms_for(&mut self, k: usize, scale: bool) -> [Value; 2] {
        let r = [0, 1, 2].map(|c| self.a(RANDOM, c));
        if k == 0 {
            return [r[0], r[1]];
        }
        let f2 = self.s(0x54);
        let one = self.i(1);
        let b = self.ii(Node::And(one, f2));
        let own = self.ii(Node::Icmp {
            cmp: Cmp::Ne,
            signed: true,
            a: b,
            b: one,
        });
        let kk = self.i(k as u32);
        let z = self.i(0);
        let idx = self.b.sel(own, kk, z);
        let two = self.i(2);
        let is1 = self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: true,
            a: idx,
            b: one,
        });
        let i2 = self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: true,
            a: idx,
            b: two,
        });
        let n1 = self.b.not(is1);
        let is2 = self.b.and(n1, i2);
        let u = self.b.sel(is1, r[1], r[0]);
        let u = self.b.sel(is2, if scale { r[0] } else { r[2] }, u);
        let v = self.b.sel(is1, r[2], r[1]);
        let v = self.b.sel(is2, if scale { r[1] } else { r[0] }, v);
        [u, v]
    }

    /// The random texture `k`'s rotation uses: z for slot 0; z / x / y by the random index.
    fn tex_random3(&mut self, k: usize) -> Value {
        let r = [0, 1, 2].map(|c| self.a(RANDOM, c));
        if k == 0 {
            return r[2];
        }
        let f2 = self.s(0x54);
        let one = self.i(1);
        let b = self.ii(Node::And(one, f2));
        let own = self.ii(Node::Icmp {
            cmp: Cmp::Ne,
            signed: true,
            a: b,
            b: one,
        });
        let kk = self.i(k as u32);
        let z = self.i(0);
        let idx = self.b.sel(own, kk, z);
        let two = self.i(2);
        let is1 = self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: true,
            a: idx,
            b: one,
        });
        let i2 = self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: true,
            a: idx,
            b: two,
        });
        let n1 = self.b.not(is1);
        let is2 = self.b.and(n1, i2);
        let v = self.b.sel(is1, r[0], r[2]);
        self.b.sel(is2, r[1], v)
    }

    /// Texture coordinates of slot `k`: the quad corner (or the mesh's coordinate) with the
    /// random flips, then (with a transform) pattern cell, scroll, scale and rotation, and the
    /// repeat over the cell size.
    fn uv(
        &mut self,
        k: usize,
        corner: [Value; 2],
        age: Value,
        life: Value,
        sphere: Option<[Value; 2]>,
        origin: bool,
    ) -> [Value; 2] {
        let c = self.c;
        let t = c.tex[k];

        let base = [0x2c0u32, 0x310, 0x360][k];
        let flags = self.s(0x50);
        let mut src = [corner[0]; 2];
        for a in 0..2 {
            let bit = [0x80000u32, 0x100000][a] << (2 * k);
            let m = self.i(bit);
            let f = self.ii(Node::And(m, flags));
            let on = self.ii(Node::Icmp {
                cmp: Cmp::Eq,
                signed: true,
                a: f,
                b: m,
            });
            let r = self.a(RANDOM, [[0u8, 1], [2, 3], [1, 2]][k][a]);
            let half = self.f(0.5);
            let big = self.b.fcmp(Cmp::Gt, r, half);
            let flip = self.b.and(on, big);
            let (s, flipped) = if c.mesh {
                // UvChannel 1: the mesh's second coordinate set, in zw; a sphere map's
                // coordinate from the view-space reflection.
                let tc = match (t.sphere, sphere) {
                    (true, Some(sp)) => sp[a],
                    _ => self.a(TEX_COORD, a as u8 + 2 * u8::from(t.channel != 0)),
                };
                let tc = match self.uv_scale {
                    Some(sc) if t.density[a] => self.b.mul(sc[a], tc),
                    _ => tc,
                };
                let nt = self.b.neg(tc);
                let one = self.f(1.0);
                (tc, self.b.add(nt, one))
            } else {
                // A quad's sphere-map coordinate stands in for its corner.
                let p = match (t.sphere, sphere) {
                    (true, Some(sp)) => sp[a],
                    _ => corner[a],
                };
                let p = match self.uv_scale {
                    Some(sc) if t.density[a] => self.b.mul(sc[a], p),
                    _ => p,
                };
                let nc = self.b.neg(p);
                let nz = self.f(-0.0);
                (p, self.b.add(nc, nz))
            };
            src[a] = self.b.sel(flip, flipped, s);
        }
        let us = {
            let d = self.s(base + 0x48);
            let s = self.s(base + 0x40);
            let r = self.b.rcp(d);
            self.b.mul(r, s)
        };
        let vs = {
            let d = self.s(base + 0x4c);
            let s = self.s(base + 0x44);
            let r = self.b.rcp(d);
            self.b.mul(r, s)
        };
        // uv 0 at the origin always takes the transform (pattern cell, scroll, scale).
        if !t.transform && !origin {
            if c.mesh {
                return [self.b.mul(us, src[0]), self.b.mul(src[1], vs)];
            }
            let h = self.f(0.5);
            let u = self.b.add(src[0], h);
            let mh = self.f(-0.5);
            let v = self.b.add(src[1], mh);
            let nvs = self.b.neg(vs);
            return [self.b.mul(u, us), self.b.mul(v, nvs)];
        }
        // Rotation of the coordinates (the corner, or the centred mesh coordinate below).
        let rot = if t.rotate {
            let ra = self.s(base + 0x30);
            let r0 = self.s(base + 0x34);
            let rr = self.s(base + 0x38);
            let rz = self.tex_random3(k);
            let s0 = self.b.add(rr, r0);
            let s0 = self.b.fma(rz, rr, s0);
            let th = self.b.fma(age, ra, s0);
            let th = self.b.neg(th);
            Some((self.b.node(Node::Cos(th)), self.b.node(Node::Sin(th))))
        } else {
            None
        };
        if let (Some((cs, sn)), false) = (rot, c.mesh) {
            let nsn = self.b.neg(sn);
            let u = self.b.mul(cs, src[0]);
            let u = self.b.fma(nsn, src[1], u);
            let v = self.b.mul(cs, src[1]);
            let v = self.b.fma(sn, src[0], v);
            src = [u, v];
        }
        // Pattern cell.
        let cell = if t.pattern != 0 {
            let rnd = self.tex_randoms(k);
            self.pattern(k, age, life, rnd[0])
        } else {
            self.i(0)
        };
        let divf = self.s(base + 0x48);
        let div = self.f2i(divf);
        let iu = self.urem(cell, div);
        let iv = self.sdiv(cell, div);
        let iu = self.i2f(iu);
        let iv = self.i2f(iv);
        let rnd = self.tex_randoms(k);
        let rnd_s = self.tex_randoms_for(k, true);
        let mut off = [age; 2];
        let mut scl = [age; 2];
        for a in 0..2 {
            let o = a as u32 * 4;
            let sadd = self.s(base + o);
            let s0 = self.s(base + 8 + o);
            let sr = self.s(base + 0x10 + o);
            let m2 = self.f(-2.0);
            let base_s = self.b.add(sr, s0);
            let rs = self.b.mul(rnd[a], sr);
            let scroll = self.b.fma(rs, m2, base_s);
            let cadd = self.s(base + 0x18 + o);
            let c0 = self.s(base + 0x20 + o);
            let cr = self.s(base + 0x28 + o);
            let cb = self.b.add(cr, c0);
            let cb = self.b.fma(rnd_s[a], cr, cb);
            scl[a] = self.b.fma(age, cadd, cb);
            if a == 0 {
                let nadd = self.b.neg(sadd);
                let ns = self.b.neg(scroll);
                let x = self.b.fma(age, nadd, ns);
                off[0] = self.b.fma(us, iu, x);
            } else {
                let x = self.b.fma(age, sadd, scroll);
                let niv = self.b.neg(iv);
                off[1] = self.b.fma(vs, niv, x);
            }
        }
        if c.mesh || origin {
            let mh = self.f(-0.5);
            let h = self.f(0.5);
            // At the origin the centred coordinate is -0.5 itself.
            let (mut cu, mut cv) = if origin {
                (mh, mh)
            } else {
                (self.b.fma(us, src[0], mh), self.b.fma(vs, src[1], mh))
            };
            if let Some((cs, sn)) = rot {
                let t = self.b.mul(cv, sn);
                let nt = self.b.neg(t);
                let u = self.b.fma(cu, cs, nt);
                let t = self.b.mul(cs, cv);
                let v = self.b.fma(cu, sn, t);
                cu = u;
                cv = v;
            }
            let u = self.b.fma(scl[0], cu, off[0]);
            let noff = self.b.neg(off[1]);
            let v = self.b.fma(scl[1], cv, noff);
            return [self.b.add(u, h), self.b.add(v, h)];
        }
        let h = self.f(0.5);
        let uc = self.b.add(src[0], h);
        let u = self.b.fma(us, uc, off[0]);
        let ns = self.b.neg(scl[0]);
        let du = self.b.fma(src[0], ns, src[0]);
        let u = self.b.sub(u, du);
        let mh = self.f(-0.5);
        let vc = self.b.add(src[1], mh);
        let nvc = self.b.neg(vc);
        let noff = self.b.neg(off[1]);
        let v = self.b.fma(vs, nvc, noff);
        let ns = self.b.neg(scl[1]);
        let dv = self.b.fma(src[1], ns, src[1]);
        let v = self.b.add(v, dv);
        [u, v]
    }
}

/// The vertex half for `c`.
pub fn generate(c: &Config) -> Program {
    Gen {
        b: Builder::new(),
        c,
        uv_scale: None,
    }
    .run()
}
