//! The stripe vertex half (EP01-EP03), written out from the game's compiled stripe halves and
//! specialised on the part's [`Config`] and [`StripeConfig`].
//!
//! A stripe vertex is one side of one history point: Attr0.xyz the point, Attr0.w plus or minus
//! the half width; the side direction is built from Attr1 (the stripe direction) and Attr2 /
//! Attr4 or the camera by the stripe shape. Everything per stripe comes from the plugin block
//! (bank 12): randoms 0x00-0x0c, alpha and width at both ends 0x10-0x1c, colours 0x20 / 0x30,
//! age 0x40, history length 0x44, pass 0x48, life 0x4c.

// Component loops index several arrays at once, as the shader math does.
#![allow(clippy::needless_range_loop)]

use super::config::{Plugin, StripeConfig};
use crate::ir::{Cmp, Node, Output, Program, Value};
use crate::vertex::build::Builder;
use crate::vertex::config::Config;
use crate::vertex::gen::{layout, tbn, uv_passed, Slot, DYN, STATIC, VIEW};

/// The plugin block (hardware bank 12).
pub const PLUGIN: u8 = 12;
/// Plugin block words.
pub const RANDOM: u32 = 0x00;
pub const ALPHA: u32 = 0x10;
pub const WIDTH: u32 = 0x18;
pub const COLOR0: u32 = 0x20;
pub const COLOR1: u32 = 0x30;
pub const AGE: u32 = 0x40;
pub const LENGTH: u32 = 0x44;
pub const PASS: u32 = 0x48;
pub const LIFE: u32 = 0x4c;

const A0: &str = "sysEmitterPluginAttr0";
const A1: &str = "sysEmitterPluginAttr1";
const A2: &str = "sysEmitterPluginAttr2";
const A3: &str = "sysEmitterPluginAttr3";
const A4: &str = "sysEmitterPluginAttr4";

type V3 = [Value; 3];

struct Gen<'a> {
    b: Builder,
    c: &'a Config,
    s: &'a StripeConfig,
}

impl Gen<'_> {
    fn f(&mut self, x: f32) -> Value {
        self.b.f(x)
    }
    fn i(&mut self, x: u32) -> Value {
        self.b.i(x)
    }
    fn st(&mut self, o: u32) -> Value {
        self.b.cb(STATIC, o)
    }
    fn pl(&mut self, o: u32) -> Value {
        self.b.cb(PLUGIN, o)
    }
    fn cb(&mut self, bank: u8, o: u32) -> Value {
        self.b.cb(bank, o)
    }
    fn a(&mut self, name: &str, comp: u8) -> Value {
        self.b.attr(name, comp)
    }
    fn a3(&mut self, name: &str) -> V3 {
        [0, 1, 2].map(|k| self.a(name, k))
    }
    fn ii(&mut self, n: Node) -> Value {
        self.b.node(n)
    }
    /// `cond ? 1.0 : 0.0`.
    fn step(&mut self, cond: Value) -> Value {
        let (one, zero) = (self.f(1.0), self.f(0.0));
        self.b.sel(cond, one, zero)
    }
    /// `x + -0.0`, the compiler's canonical copy of a negation.
    fn nz(&mut self, x: Value) -> Value {
        let nz = self.f(-0.0);
        self.b.add(x, nz)
    }
    fn len2(&mut self, v: V3) -> Value {
        let l = self.b.mul(v[0], v[0]);
        let l = self.b.fma(v[1], v[1], l);
        self.b.fma(v[2], v[2], l)
    }
    fn normalize(&mut self, v: V3) -> V3 {
        let l = self.len2(v);
        let r = self.b.rsq(l);
        v.map(|x| self.b.mul(r, x))
    }
    /// `a x b` as `fma(a.y, b.z, -(a.z * b.y))` per component.
    fn cross(&mut self, a: V3, b: V3) -> V3 {
        let c = |g: &mut Self, i: usize, j: usize| {
            let t = g.b.mul(a[j], b[i]);
            let nt = g.b.neg(t);
            g.b.fma(a[i], b[j], nt)
        };
        [c(self, 1, 2), c(self, 2, 0), c(self, 0, 1)]
    }
    fn dot(&mut self, a: V3, b: V3) -> Value {
        let t = self.b.mul(a[0], b[0]);
        let t = self.b.fma(a[1], b[1], t);
        self.b.fma(a[2], b[2], t)
    }
    /// `x . row.xyz + row.w` as `((z*r.z + (y*r.y + x*r.x)) + r.w)`.
    fn dot4(&mut self, p: V3, bank: u8, row: u32) -> Value {
        let r = [0u32, 1, 2, 3].map(|k| self.cb(bank, row + 4 * k));
        let t = self.b.mul(p[0], r[0]);
        let t = self.b.fma(p[1], r[1], t);
        let t = self.b.fma(p[2], r[2], t);
        self.b.add(t, r[3])
    }
    /// `(Flags1 & bit) == bit`.
    fn flag(&mut self, bit: u32) -> Value {
        let flags = self.st(0x50);
        let m = self.i(bit);
        let f = self.ii(Node::And(m, flags));
        self.ii(Node::Icmp {
            cmp: Cmp::Eq,
            signed: true,
            a: f,
            b: m,
        })
    }
    /// `acos(x)` as the compiler expands it: `poly(|x|) * sqrt(1 - |x|)`, mirrored for x < 0.
    fn acos(&mut self, x: Value) -> Value {
        let ax = self.b.abs(x);
        let ax = self.nz(ax);
        let zero = self.f(0.0);
        let neg = self.b.fcmp(Cmp::Lt, x, zero);
        let neg = self.step(neg);
        let c0 = self.f(-0.0187293);
        let c1 = self.f(0.074261);
        let c2 = self.f(-0.2121144);
        let c3 = self.f(1.5707288);
        let p = self.b.fma(ax, c0, c1);
        let p = self.b.fma(p, ax, c2);
        let p = self.b.fma(p, ax, c3);
        let one = self.f(1.0);
        let nx = self.b.neg(x);
        let _ = nx;
        let nax = self.b.neg(ax);
        let om = self.b.add(nax, one);
        let sq = self.b.node(Node::Sqrt(om));
        let r = self.b.mul(p, sq);
        let rn = self.b.mul(r, neg);
        let m2 = self.f(-2.0);
        let r = self.b.fma(rn, m2, r);
        let pi = self.f(std::f32::consts::PI);
        self.b.fma(neg, pi, r)
    }

    /// The stripe's side direction (unit for every shape but 2), turned across the stripe
    /// direction on the second pass of EP03.
    fn side(&mut self, p: V3, d1: V3) -> V3 {
        let s = match (self.s.plugin, self.s.shape) {
            (Plugin::Super, 0) => {
                let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
                let e = [0, 1, 2].map(|k| {
                    let np = self.b.neg(p[k]);
                    self.b.add(np, eye[k])
                });
                let e = self.normalize(e);
                let a2 = self.a3(A2);
                let d2 = self.normalize(a2);
                let s = self.cross(e, d2);
                self.normalize(s)
            }
            (Plugin::Super, 1) => {
                let a4 = self.a3(A4);
                let s = self.cross(a4, d1);
                self.normalize(s)
            }
            (Plugin::Super, 2) => self.a3(A4),
            (Plugin::Super, _) => {
                let cf = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x100 + 4 * k));
                let cf = self.normalize(cf);
                let a2 = self.a3(A2);
                let d2 = self.normalize(a2);
                let a = self.cross(d1, cf);
                let a = self.normalize(a);
                let b = self.cross(d2, d1);
                let b = self.normalize(b);
                let ba = self.dot(b, a);
                let cd = self.dot(cf, d1);
                let k = std::f32::consts::FRAC_2_PI;
                let kk = self.f(k);
                let nkk = self.f(-k);
                let abs_ba = self.b.abs(ba);
                let t1 = self.acos(abs_ba);
                let t1 = self.b.mul(t1, kk);
                let abs_cd = self.b.abs(cd);
                let t2 = self.acos(abs_cd);
                let w = self.b.fma(t2, kk, t1);
                let nt1 = self.b.neg(t1);
                let wb = self.b.fma(t2, nkk, nt1);
                let two = self.f(2.0);
                let wb = self.b.add(wb, two);
                let m = [0, 1, 2].map(|j| {
                    let t = self.b.mul(d2[j], w);
                    self.b.fma(b[j], wb, t)
                });
                self.normalize(m)
            }
            (_, 1) => {
                let a2 = self.a3(A2);
                let s = self.cross(a2, d1);
                self.normalize(s)
            }
            (_, 2) => self.a3(A2),
            _ => {
                // EP01 / EP02: across the stripe direction and the camera axis, one pass.
                let cf = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x100 + 4 * k));
                let s = self.cross(cf, d1);
                return self.normalize(s);
            }
        };
        let pass = self.pl(PASS);
        let one = self.f(1.0);
        let second = self.b.fcmp(Cmp::Eq, pass, one);
        let t = self.cross(s, d1);
        let t = self.normalize(t);
        [0, 1, 2].map(|k| self.b.sel(second, t[k], s[k]))
    }

    fn run(mut self) -> Program {
        let c = self.c;
        let sup = self.s.plugin == Plugin::Super;
        // Position along the stripe, 0 at its head and 1 at its tail.
        let len = self.pl(LENGTH);
        let m1 = self.f(-1.0);
        let n1 = self.b.add(len, m1);
        let inv = self.b.rcp(n1);
        let index = self.a(if sup { A1 } else { A2 }, 3);
        let t = self.b.mul(inv, index);

        // Toward the eye from the emitter by the camera offset (flag bit 30).
        let toward = self.flag(0x4000_0000);
        let offv = self.st(0xd8);
        let d = [0u32, 1, 2].map(|k| {
            let e = self.cb(VIEW, 0x110 + 4 * k);
            let w = self.cb(DYN, 0x4c + 16 * k);
            self.b.sub(e, w)
        });
        let l = self.len2(d);
        let il = self.b.rsq(l);
        let off = [0, 1, 2].map(|k| {
            let n = self.b.mul(d[k], il);
            let o = self.b.mul(n, offv);
            let z = self.f(0.0);
            self.b.sel(toward, o, z)
        });

        let p = self.a3(A0);
        let half = self.a(A0, 3);
        let a1 = self.a3(A1);
        let d1 = self.normalize(a1);
        let side = self.side(p, d1);
        let width = if sup {
            let w0 = self.pl(WIDTH);
            let w1 = self.pl(WIDTH + 4);
            let nw0 = self.b.neg(w0);
            let dw = self.b.add(nw0, w1);
            Some(self.b.fma(t, dw, w0))
        } else {
            None
        };
        let mh = self.f(-0.5);
        let local = [0, 1, 2].map(|k| {
            let sw = self.b.mul(side[k], half);
            let sw = match width {
                Some(w) => self.b.mul(w, sw),
                None => sw,
            };
            self.b.fma(sw, mh, p[k])
        });
        // An emitter-space history goes through the emitter matrix.
        let placed = if self.s.local {
            [0u32, 1, 2].map(|k| self.dot4(local, DYN, 0x40 + 16 * k))
        } else {
            local
        };
        let mut world = [0, 1, 2].map(|k| self.b.add(off[k], placed[k]));
        if !sup {
            // Squashed toward z = c16 row 3.z by row 2.z when that is below 1.
            let c28 = self.cb(16, 0x28);
            let c38 = self.cb(16, 0x38);
            let one = self.f(1.0);
            let squash = self.b.fcmp(Cmp::Lt, c28, one);
            let dz = self.b.sub(world[2], c38);
            let z = self.b.fma(dz, c28, c38);
            world[2] = self.b.sel(squash, z, world[2]);
        }

        // Clip position, pushed back in depth by the camera offset (flag bit 29).
        let mut pos = [0u32, 1, 2, 3].map(|k| self.dot4(world, VIEW, 0x80 + 16 * k));
        let depth = self.flag(0x2000_0000);
        let iw = self.b.rcp(pos[3]);
        let q = self.b.mul(pos[2], iw);
        let noff = self.b.neg(offv);
        let f = self.b.fma(q, noff, offv);
        let z = self.b.sub(pos[2], f);
        pos[2] = self.b.sel(depth, z, pos[2]);

        // Colours: the stripe's own times the emitter's.
        let col0 = [0u32, 1, 2, 3].map(|k| {
            let s = self.pl(COLOR0 + 4 * k);
            let d = self.cb(DYN, 4 * k);
            self.b.mul(s, d)
        });
        let col1 = [0u32, 1, 2, 3].map(|k| {
            let s = self.pl(COLOR1 + 4 * k);
            let d = self.cb(DYN, 0x10 + 4 * k);
            self.b.mul(s, d)
        });
        let (col0, col1) = if c.custom == 4 && c.custom_flag & 1 != 0 {
            (self.ink(col0), self.ink(col1))
        } else {
            (col0, col1)
        };

        let uvs: Vec<Option<[Value; 2]>> = (0..3)
            .map(|k| uv_passed(c, k).then(|| self.uv(k)))
            .collect();

        // The stripe's normal: across its direction and its side (unit for fresnel, as the
        // cross product for normal mapping, whose tangent is the side and binormal the third
        // axis).
        let tbn = tbn(c);
        let normal_raw = (c.fresnel != 0 || tbn).then(|| self.cross(d1, side));
        let normal = normal_raw
            .filter(|_| c.fresnel != 0)
            .map(|n| self.normalize(n));
        let frame = if tbn {
            let tangent = self.normalize(side);
            let b = self.cross(tangent, normal_raw.unwrap());
            Some([tangent, self.normalize(b)])
        } else {
            None
        };
        let eye = [0u32, 1, 2].map(|k| self.cb(VIEW, 0x110 + 4 * k));
        let to_vertex = [0, 1, 2].map(|k| self.b.sub(world[k], eye[k]));

        let a0 = self.pl(ALPHA);
        let a1 = self.pl(ALPHA + 4);
        let na0 = self.b.neg(a0);
        let da = self.b.add(na0, a1);
        let along = self.b.fma(t, da, a0);
        let mut dfade = self.cb(DYN, 0x30);
        // Near / far distance alpha from the history point's view depth (rebuilt from its clip
        // z / w).
        if c.near_alpha || c.far_alpha {
            let pz = self.dot4(p, VIEW, 0xa0);
            let pw = self.dot4(p, VIEW, 0xb0);
            let z0 = self.f(0.0);
            let zz = self.b.fma(z0, pw, pz);
            let ww = self.b.fma(z0, pz, pw);
            let iw = self.b.rcp(ww);
            let x = self.b.mul(zz, iw);
            let fmn = self.cb(VIEW, 0x12c);
            let far = self.cb(VIEW, 0x124);
            let nfar = self.b.neg(far);
            let d = self.b.fma(x, fmn, nfar);
            let d = self.b.rcp(d);
            let nf = self.cb(VIEW, 0x128);
            let nnf = self.b.neg(nf);
            let ramp = |g: &mut Self, at: u32| {
                let p1 = g.st(at);
                let p2 = g.st(at + 4);
                let np1 = g.b.neg(p1);
                let t = g.b.fma(d, nnf, np1);
                let span = g.b.add(np1, p2);
                let is = g.b.rcp(span);
                let t = g.b.mul(t, is);
                g.b.sat(t)
            };
            if c.near_alpha {
                let a = ramp(&mut self, 0x5d0);
                dfade = self.b.mul(a, dfade);
            }
            if c.far_alpha {
                let a = ramp(&mut self, 0x5d8);
                let na = self.b.neg(a);
                let one = self.f(1.0);
                let a = self.b.add(na, one);
                dfade = self.b.mul(a, dfade);
            }
        }
        let fade = match normal {
            // Vertex fresnel: smoothstep of |n . v| between FresnelAlphaParam1 and 2.
            Some(n) if c.fresnel == 1 => {
                let v = self.normalize(to_vertex);
                let d = self.dot(n, v);
                let d = self.b.abs(d);
                let p1 = self.st(0x5c8);
                let p2 = self.st(0x5cc);
                let x = self.b.sub(d, p1);
                let span = self.b.sub(p2, p1);
                let is = self.b.rcp(span);
                let x = self.b.mul(x, is);
                let x = self.b.sat(x);
                let x2 = self.b.mul(x, x);
                let m2 = self.f(-2.0);
                let three = self.f(3.0);
                let a = self.b.fma(x, m2, three);
                let sm = self.b.mul(x2, a);
                let f = self.b.mul(sm, dfade);
                self.b.mul(f, along)
            }
            _ => self.b.mul(along, dfade),
        };
        let param = if matches!(c.shader_type, 1 | 2) {
            let life = self.pl(LIFE);
            let il = self.b.rcp(life);
            let age = self.pl(AGE);
            let tl = self.b.mul(il, age);
            Some(self.interp(0x680, 8, tl))
        } else {
            None
        };
        let screen = layout(c).contains(&Slot::Screen).then(|| self.screen(pos));

        // An array-texture pattern (type 5) passes the stripe's age over its life.
        let layer = layout(c).contains(&Slot::LifeRatio).then(|| {
            let life = self.pl(LIFE);
            let il = self.b.rcp(life);
            let age = self.pl(AGE);
            self.b.mul(il, age)
        });
        let mut outs: Vec<(Output, Value)> = Vec::new();
        for (loc, slot) in layout(c).iter().enumerate() {
            let vals: [Option<Value>; 4] = match slot {
                Slot::Color0 => col0.map(Some),
                Slot::Color1 => col1.map(Some),
                Slot::Uv01 => [
                    uvs[0].map(|x| x[0]),
                    uvs[0].map(|x| x[1]),
                    uvs[1].map(|x| x[0]),
                    uvs[1].map(|x| x[1]),
                ],
                Slot::Uv2 => [uvs[2].map(|x| x[0]), uvs[2].map(|x| x[1]), None, None],
                Slot::Fade => [Some(fade), param, None, None],
                Slot::LifeRatio => [layer, None, None, None],
                Slot::Aux => [Some(world[0]), Some(world[1]), Some(world[2]), None],
                Slot::Screen => screen.unwrap().map(Some),
                // A stripe has no primitive colour.
                Slot::VertexColor => {
                    let one = self.f(1.0);
                    [Some(one); 4]
                }
                Slot::Normal => match (normal, normal_raw) {
                    (Some(n), _) if !tbn => [Some(n[0]), Some(n[1]), Some(n[2]), None],
                    (_, Some(n)) => [Some(n[0]), Some(n[1]), Some(n[2]), None],
                    _ => [None; 4],
                },
                Slot::Tangent | Slot::Binormal => match frame {
                    Some(f) => {
                        let t = f[usize::from(*slot == Slot::Binormal)];
                        [Some(t[0]), Some(t[1]), Some(t[2]), None]
                    }
                    None => [None; 4],
                },
                Slot::Light => {
                    let l = self.light_dir();
                    [Some(l[0]), Some(l[1]), Some(l[2]), None]
                }
                Slot::View => [
                    Some(to_vertex[0]),
                    Some(to_vertex[1]),
                    Some(to_vertex[2]),
                    None,
                ],
                // Slots only particle halves pass (custom shader 4's view normal).
                _ => [None; 4],
            };
            for (comp, v) in vals.iter().enumerate() {
                if let Some(v) = v {
                    if c.reads.contains(&(loc as u8, comp as u8)) {
                        outs.push((
                            Output::Varying {
                                location: loc as u8,
                                comp: comp as u8,
                            },
                            *v,
                        ));
                    }
                }
            }
        }
        for k in 0..4 {
            self.b.out(Output::Position(k as u8), pos[k]);
        }
        for (o, v) in outs {
            self.b.out(o, v);
        }
        self.b.finish()
    }

    /// The CSDP light direction (custom shader 4 normal mapping) from view into world space.
    fn light_dir(&mut self) -> V3 {
        let l = [0u32, 1, 2].map(|k| self.cb(13, 0xc + 4 * k));
        let ll = self.len2(l);
        let z = self.f(0.0);
        let ll = self.b.add(z, ll);
        let il = self.b.rsq(ll);
        let lv = l.map(|x| self.b.mul(il, x));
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

    /// The clip position mapped to [0, 1] screen space, as the particle half writes it.
    fn screen(&mut self, pos: [Value; 4]) -> [Value; 4] {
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

    /// Piecewise-linear interpolation of the `n` one-component keys at `base` at time `t`.
    fn interp(&mut self, base: u32, n: u32, t: Value) -> Value {
        let key = |g: &mut Self, k: u32, c: u32| g.st(base + 16 * k + 4 * c);
        let s: Vec<Value> = (0..n)
            .map(|k| {
                let tk = key(self, k, 3);
                let ge = self.b.fcmp(Cmp::Ge, t, tk);
                self.step(ge)
            })
            .collect();
        let w: Vec<Value> = (0..n - 1)
            .map(|k| {
                let ns = self.b.neg(s[k as usize + 1]);
                self.b.fma(s[k as usize], ns, s[k as usize])
            })
            .collect();
        let k0 = key(self, 0, 0);
        let ns0 = self.b.neg(k0);
        let mut acc = self.b.fma(s[0], ns0, k0);
        for k in 0..n - 1 {
            let tk = key(self, k, 3);
            let tk1 = key(self, k + 1, 3);
            let dt = self.b.sub(t, tk);
            let span = self.b.sub(tk1, tk);
            let inv = self.b.rcp(span);
            let a = key(self, k, 0);
            let b1 = key(self, k + 1, 0);
            let d = self.b.sub(b1, a);
            let slope = self.b.mul(d, inv);
            let v = self.b.fma(slope, dt, a);
            acc = self.b.fma(v, w[k as usize], acc);
        }
        let last = key(self, n - 1, 0);
        self.b.fma(s[n as usize - 1], last, acc)
    }

    /// Plugin random `i` (0..4).
    fn rnd(&mut self, i: usize) -> Value {
        self.pl(RANDOM + 4 * i as u32)
    }

    /// The random index texture `k`'s scroll, scale and rotation use, and whether it is 1 / 2:
    /// its own unless Flags2 bit 0 is set, as for particles (EP01 / EP02); its own only when the
    /// bit is set (EP03).
    fn random_index(&mut self, k: usize) -> (Value, Value) {
        let f2 = self.st(0x54);
        let one = self.i(1);
        let b = self.ii(Node::And(one, f2));
        let own = self.ii(Node::Icmp {
            cmp: if self.s.plugin == Plugin::Super {
                Cmp::Eq
            } else {
                Cmp::Ne
            },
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
        (is1, is2)
    }

    /// The two randoms texture `k`'s scroll (or, with `scale`, its scale) uses.
    fn tex_randoms(&mut self, k: usize, scale: bool) -> [Value; 2] {
        let r = [0, 1, 2].map(|c| self.rnd(c));
        if k == 0 {
            return [r[0], r[1]];
        }
        let (is1, is2) = self.random_index(k);
        let u = self.b.sel(is1, r[1], r[0]);
        let u = self.b.sel(is2, if scale { r[0] } else { r[2] }, u);
        let v = self.b.sel(is1, r[2], r[1]);
        let v = self.b.sel(is2, if scale { r[1] } else { r[0] }, v);
        [u, v]
    }

    /// The random texture `k`'s rotation uses.
    fn tex_random3(&mut self, k: usize) -> Value {
        let r = [0, 1, 2].map(|c| self.rnd(c));
        if k == 0 {
            return r[2];
        }
        let (is1, is2) = self.random_index(k);
        let v = self.b.sel(is1, r[0], r[2]);
        self.b.sel(is2, r[1], v)
    }

    /// Texture coordinates of slot `k`: u 0 / 1 by the vertex's side, v the history
    /// coordinate, with the random flips; with a transform, rotation, pattern cell, scroll and
    /// scale as for particles.
    fn uv(&mut self, k: usize) -> [Value; 2] {
        let t = self.c.tex[k];
        let base = [0x2c0u32, 0x310, 0x360][k];
        let half = self.a(A0, 3);
        let zero = self.f(0.0);
        let outer = self.b.fcmp(Cmp::Gt, half, zero);
        let one = self.f(1.0);
        let side = self.b.sel(outer, zero, one);
        let vraw = if self.s.plugin == Plugin::Super {
            self.a(A3, k as u8)
        } else {
            self.a(A1, 3)
        };
        let nv = self.b.neg(vraw);
        let v0 = self.nz(nv);
        let mut src = [side, v0];
        for a in 0..2 {
            let bit = [0x80000u32, 0x100000][a] << (2 * k);
            let on = self.flag(bit);
            let r = self.rnd([[0usize, 1], [2, 3], [1, 2]][k][a]);
            let h = self.f(0.5);
            let big = self.b.fcmp(Cmp::Gt, r, h);
            let flip = self.b.and(on, big);
            let n = self.b.neg(src[a]);
            let flipped = if self.s.flip_from_one && t.transform {
                self.b.add(n, one)
            } else {
                self.nz(n)
            };
            src[a] = self.b.sel(flip, flipped, src[a]);
        }
        let sx = self.st(base + 0x40);
        let sy = self.st(base + 0x44);
        let dx = self.st(base + 0x48);
        let dy = self.st(base + 0x4c);
        if !t.transform {
            let u = self.b.mul(src[0], sx);
            let rx = self.b.rcp(dx);
            let u = self.b.mul(u, rx);
            let nsy = self.b.neg(sy);
            let v = self.b.mul(src[1], nsy);
            let ry = self.b.rcp(dy);
            let v = self.b.mul(v, ry);
            return [u, v];
        }
        let age = self.pl(AGE);
        let mh = self.f(-0.5);
        let h = self.f(0.5);
        let cu = self.b.add(src[0], mh);
        let cv = self.b.add(src[1], h);
        // A stripe's UV transform always carries the rotation (whatever IsRotate says).
        let (ru, rv) = if t.transform {
            let ra = self.st(base + 0x30);
            let r0 = self.st(base + 0x34);
            let rr = self.st(base + 0x38);
            let rz = self.tex_random3(k);
            let s0 = self.b.add(rr, r0);
            let s0 = self.b.fma(rr, rz, s0);
            let th = self.b.fma(age, ra, s0);
            let th = self.b.neg(th);
            let cs = self.b.node(Node::Cos(th));
            let sn = self.b.node(Node::Sin(th));
            let t1 = self.b.mul(sn, cv);
            let nt1 = self.b.neg(t1);
            let u = self.b.fma(cs, cu, nt1);
            let t2 = self.b.mul(cv, cs);
            let v = self.b.fma(sn, cu, t2);
            (u, v)
        } else {
            (cu, cv)
        };
        let cell = if t.pattern != 0 {
            // Texture k's own random: always (EP03), or without Flags2 bit 0, slot 0's with
            // it (EP01 / EP02).
            let r0 = self.rnd(0);
            let r = if k == 0 {
                r0
            } else if self.s.plugin == Plugin::Super {
                self.rnd(k)
            } else {
                let f2 = self.st(0x54);
                let one = self.i(1);
                let b = self.ii(Node::And(one, f2));
                let own = self.ii(Node::Icmp {
                    cmp: Cmp::Ne,
                    signed: true,
                    a: b,
                    b: one,
                });
                let rk = self.rnd(k);
                self.b.sel(own, rk, r0)
            };
            self.pattern(k, age, r)
        } else {
            self.i(0)
        };
        let div = self.f2i(dx);
        let iu = self.urem(cell, div);
        let iv = self.sdiv(cell, div);
        let iu = self.i2f(iu);
        let iv = self.i2f(iv);
        let rdx = self.b.rcp(dx);
        let us = self.b.mul(rdx, sx);
        let rdy = self.b.rcp(dy);
        let vs = self.b.mul(rdy, sy);
        let rnd = self.tex_randoms(k, false);
        let rnd_s = self.tex_randoms(k, true);
        let mut off = [age; 2];
        let mut scl = [age; 2];
        for a in 0..2 {
            let o = a as u32 * 4;
            let sadd = self.st(base + o);
            let s0 = self.st(base + 8 + o);
            let sr = self.st(base + 0x10 + o);
            let m2 = self.f(-2.0);
            let base_s = self.b.add(sr, s0);
            let rs = self.b.mul(sr, rnd[a]);
            let scroll = self.b.fma(rs, m2, base_s);
            let cadd = self.st(base + 0x18 + o);
            let c0 = self.st(base + 0x20 + o);
            let cr = self.st(base + 0x28 + o);
            let cb = self.b.add(cr, c0);
            let cb = self.b.fma(cr, rnd_s[a], cb);
            scl[a] = self.b.fma(age, cadd, cb);
            if a == 0 {
                let ns = self.b.neg(scroll);
                let x = self.b.fma(age, sadd, ns);
                off[0] = self.b.fma(us, iu, x);
            } else {
                let x = self.b.fma(age, sadd, scroll);
                let nvs = self.b.neg(vs);
                off[1] = self.b.fma(iv, nvs, x);
            }
        }
        let uc = self.b.add(ru, h);
        let u = self.b.fma(us, uc, off[0]);
        let ns = self.b.neg(scl[0]);
        let du = self.b.fma(ru, ns, ru);
        let u = self.b.sub(u, du);
        let ns = self.b.neg(rv);
        let dv = self.b.fma(scl[1], ns, rv);
        let vc = self.b.add(rv, mh);
        let nvc = self.b.neg(vc);
        let noff = self.b.neg(off[1]);
        let v = self.b.fma(vs, nvc, noff);
        let v = self.b.add(dv, v);
        [u, v]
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
    /// `(Flags1 & bit) != 0` as the integer 0 / 1.
    fn flag01(&mut self, bit: u32) -> Value {
        let flags = self.st(0x50);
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

    /// The pattern-table entry texture `k` shows (runtime pattern type from flag bits: 0x10
    /// fit to life, 0x20 play once, 0x40 loop (+ random start), 0x80 random); a stripe's life
    /// is 100.
    fn pattern(&mut self, k: usize, age: Value, rx: Value) -> Value {
        let pat = 0x110 + 0x90 * k as u32;
        let shift = 4 * k as u32;
        let numf = self.st(pat);
        let num = self.f2i(numf);
        let freqf = self.st(pat + 4);
        let freq = self.f2i(freqf);
        let freq = self.i2f(freq);
        let ifreq = self.b.rcp(freq);
        let fr = self.b.mul(ifreq, age);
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
        let lf = self.b.mul(numfl, age);
        let pc = self.f(0.01);
        let lf = self.b.mul(lf, pc);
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
}

/// The vertex half for a plugin part's settings `c` and stripe settings `s`: the stripe half
/// (EP01-EP03), or the particle half with the area loop (EP04).
pub fn generate(c: &Config, s: &StripeConfig) -> Program {
    if !s.is_stripe() {
        let mut c = c.clone();
        c.area_loop = true;
        return crate::vertex::generate(&c);
    }
    Gen {
        b: Builder::new(),
        c,
        s,
    }
    .run()
}
