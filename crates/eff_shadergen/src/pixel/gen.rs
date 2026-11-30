//! The pixel uber-shader, specialised on a [`Config`].

use super::config::Config;
use crate::ir::{Cmp, Node, Output, Program, Value};
use crate::vertex::build::Builder;
use std::collections::BTreeSet;

/// A semantic varying the pair can pass, in the game's packing order (runtime.md 5; the vertex
/// generator's `vertex::gen::Slot` names the same slots).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Varying {
    Color0,
    Color1,
    /// uv0 in xy, uv1 in zw.
    Uv01,
    Uv2,
    /// The clip position mapped to [0, 1] screen space (depth / frame-buffer fetches).
    Screen,
    /// x: fade alpha; y: the refraction / distortion strength.
    Fade,
    /// x: age / life (an array texture's layer).
    LifeRatio,
    /// The primitive's vertex colour.
    VertexColor,
    /// y: world height (the global clip step).
    Aux,
    /// Per-pixel fresnel: the world normal, then the eye-to-vertex vector.
    Normal,
    View,
    /// Normal mapping (custom shader 4 flag 0x80): the world tangent and binormal, then the
    /// light direction.
    Tangent,
    Binormal,
    Light,
    /// Custom shader 4 flag 0x400: the view-space normal's x and y, then uv 0 at the mesh
    /// coordinate's origin.
    ViewNormal,
    UvOrigin,
}

impl Varying {
    /// Every slot, in packing order.
    pub const ALL: [Varying; 16] = [
        Varying::Color0,
        Varying::Color1,
        Varying::Uv01,
        Varying::Uv2,
        Varying::Screen,
        Varying::Fade,
        Varying::LifeRatio,
        Varying::VertexColor,
        Varying::Aux,
        Varying::Normal,
        Varying::View,
        Varying::Tangent,
        Varying::Binormal,
        Varying::Light,
        Varying::ViewNormal,
        Varying::UvOrigin,
    ];

    /// The vertex generator's name for the slot.
    pub fn vertex_slot(self) -> crate::vertex::gen::Slot {
        use crate::vertex::gen::Slot;
        match self {
            Varying::Color0 => Slot::Color0,
            Varying::Color1 => Slot::Color1,
            Varying::Uv01 => Slot::Uv01,
            Varying::Uv2 => Slot::Uv2,
            Varying::Screen => Slot::Screen,
            Varying::Fade => Slot::Fade,
            Varying::VertexColor => Slot::VertexColor,
            Varying::Aux => Slot::Aux,
            Varying::Normal => Slot::Normal,
            Varying::View => Slot::View,
            Varying::LifeRatio => Slot::LifeRatio,
            Varying::Tangent => Slot::Tangent,
            Varying::Binormal => Slot::Binormal,
            Varying::Light => Slot::Light,
            Varying::ViewNormal => Slot::ViewNormal,
            Varying::UvOrigin => Slot::UvOrigin,
        }
    }
}

/// Whether the combiners read colour 1 / alpha 1 (generator.md 2b), or a custom shader
/// alpha 1.
pub fn uses_color1(c: &Config) -> bool {
    matches!(c.color_combiner, 2 | 3) || matches!(c.alpha_combiner, 1 | 3 | 4) || dissolve(c)
}

/// Why the generator cannot build `c`'s pixel half, if it cannot: an array texture fetched
/// at a clamped level (MipLevelLimit) has no TEXS form (no game part has one).
pub fn unsupported(c: &Config) -> Option<&'static str> {
    c.tex
        .iter()
        .any(|t| t.present && t.array && t.mip_limit)
        .then_some("an array texture with MipLevelLimit")
}

/// Custom shader 4 flag 0x80: normal mapping (texture 1) with a reflection (texture 2).
pub fn normal_mapped(c: &Config) -> bool {
    c.custom == 4 && c.custom_flag & 0x80 != 0
}

/// Custom shader 8: texture 1's alpha against alpha 1 dissolves the particle.
pub fn dissolve(c: &Config) -> bool {
    c.custom == 8 && c.tex[1].present
}

/// The varyings `c`'s pair passes, in location order: the slots the pixel half reads, packed
/// (a slot nothing reads, such as the UV of a texture whose terms are all one, takes no
/// location, and every later slot moves up).
pub fn layout(c: &Config) -> Vec<Varying> {
    slots_read(&build(c))
}

fn slots_read(p: &Program) -> Vec<Varying> {
    let used: BTreeSet<u8> = reads(p).iter().map(|r| r.0).collect();
    used.into_iter().map(|k| Varying::ALL[k as usize]).collect()
}

/// The varying components the pixel half for `c` reads, by slot: what the vertex half must
/// write.
pub fn slot_reads(c: &Config) -> BTreeSet<(Varying, u8)> {
    reads(&build(c))
        .into_iter()
        .map(|(l, comp)| (Varying::ALL[l as usize], comp))
        .collect()
}

/// The varying components (location, component) the pixel half for `c` reads, located by
/// `vertex_layout` (the vertex generator's slot order): `vertex::Config::reads` for a vertex
/// half that pairs with it. A slot `vertex_layout` lacks is left out.
pub fn vertex_reads(c: &Config, vertex_layout: &[crate::vertex::gen::Slot]) -> BTreeSet<(u8, u8)> {
    slot_reads(c)
        .into_iter()
        .filter_map(|(slot, comp)| {
            let at = vertex_layout
                .iter()
                .position(|s| *s == slot.vertex_slot())?;
            Some((at as u8, comp))
        })
        .collect()
}

/// The varying components a program reads.
pub fn reads(p: &Program) -> BTreeSet<(u8, u8)> {
    p.nodes
        .iter()
        .filter_map(|n| match n {
            Node::Varying { location, comp } => Some((*location, *comp)),
            _ => None,
        })
        .collect()
}

/// Constant banks (hardware numbering).
pub const VIEW: u8 = 8;
pub const STATIC: u8 = 9;
pub const CSDP: u8 = 13;
pub const CUSTOM0: u8 = 14;
pub const C16: u8 = 16;

/// Static block: TexPatternAnim0.Num (Pad at +0xc; texture k at +0x90 k).
pub const PATTERN_NUM: u32 = 0x110;
/// Static block: Coefficient0 (Coefficient1 at +4).
pub const COEFFICIENT0: u32 = 0x100;
/// Static block: FresnelAlphaParam1 (Param2 at +4).
pub const FRESNEL_PARAM1: u32 = 0x5c8;
/// Static block: SoftPartcileDist, DecalParam1.
pub const SOFT_DIST: u32 = 0x5f4;
pub const DECAL_PARAM1: u32 = 0x5e0;
/// Static block: the alpha test's threshold.
pub const ALPHA_THRESHOLD: u32 = 0x5e8;

/// The level a MipLevelLimit fetch is clamped to.
pub const MIP_LIMIT: f32 = 2.0;

/// Sampler slots of the frame-buffer copy and the depth buffer (handles 14 and 16).
pub const FRAME: u8 = 3;
pub const DEPTH: u8 = 4;

type V4 = [Value; 4];

/// A texture's colour and alpha terms (`None`: one).
#[derive(Clone, Copy)]
struct Terms {
    color: [Option<Value>; 3],
    alpha: Option<Value>,
}

struct Gen<'a> {
    b: Builder,
    c: &'a Config,
}

impl Gen<'_> {
    fn f(&mut self, x: f32) -> Value {
        self.b.f(x)
    }
    fn cb(&mut self, bank: u8, offset: u32) -> Value {
        self.b.cb(bank, offset)
    }
    /// Component `comp` of varying `slot` (located by the slot's place in [`Varying::ALL`]
    /// until [`generate`] packs the locations).
    fn var(&mut self, slot: Varying, comp: u8) -> Value {
        let location = slot as u8;
        self.b.node(Node::Varying { location, comp })
    }
    fn var4(&mut self, slot: Varying) -> V4 {
        [0, 1, 2, 3].map(|k| self.var(slot, k))
    }

    /// Whether textures 0 and 1 are sampled at the screen position (custom shader 4 flag
    /// 0x400).
    fn on_screen(&self) -> bool {
        self.c.custom == 4 && self.c.custom_flag & 0x400 != 0
    }

    /// Texture `k`'s UV.
    fn uv(&mut self, k: usize) -> [Value; 2] {
        if k < 2 && self.on_screen() {
            return self.screen_uv(k);
        }
        self.uv_varying(k)
    }

    /// Texture `k`'s UV varying.
    fn uv_varying(&mut self, k: usize) -> [Value; 2] {
        let (slot, cu, cv) = match k {
            0 => (Varying::Uv01, 0, 1),
            1 => (Varying::Uv01, 2, 3),
            _ => (Varying::Uv2, 0, 1),
        };
        [self.var(slot, cu), self.var(slot, cv)]
    }

    /// Custom shader 4 flag 0x400: textures 0 and 1 at the screen position (CSDP +0x3c, x
    /// times 16 / 9) pushed along the view-space normal (CSDP +0x40); texture 0 also offset by
    /// the UV at the mesh's origin.
    fn screen_uv(&mut self, k: usize) -> [Value; 2] {
        let sw = self.var(Varying::Screen, 3);
        let rw = self.b.rcp(sw);
        let k1 = self.cb(CSDP, 0x3c);
        let k2 = self.cb(CSDP, 0x40);
        let nx = self.var(Varying::ViewNormal, 0);
        let ny = self.var(Varying::ViewNormal, 1);
        let nx = self.b.mul(nx, k2);
        let sx = self.var(Varying::Screen, 0);
        let sy = self.var(Varying::Screen, 1);
        let x = self.b.mul(sx, rw);
        let y = self.b.mul(sy, rw);
        let x = self.b.mul(x, k1);
        let y = self.b.mul(y, k1);
        let aspect = self.f(f32::from_bits(0x3fe3_8e39));
        let u = self.b.fma(x, aspect, nx);
        let nk2 = self.b.neg(k2);
        let v = self.b.fma(ny, nk2, y);
        if k == 1 {
            return [u, v];
        }
        let ou = self.var(Varying::UvOrigin, 0);
        let ov = self.var(Varying::UvOrigin, 1);
        [self.b.add(u, ou), self.b.add(v, ov)]
    }

    /// Texture `k`'s fetch at `uv` (rgb squared with IsSquareRgb).
    fn fetch(&mut self, k: usize, uv: [Value; 2]) -> V4 {
        let mut t = if self.c.tex[k].array {
            self.array_fetch(k, uv)
        } else {
            self.sample(k as u8, uv[0], uv[1], self.c.tex[k].mip_limit)
        };
        if self.c.tex[k].square_rgb {
            for x in &mut t[..3] {
                *x = self.b.mul(*x, *x);
            }
        }
        t
    }

    /// An array texture (pattern animation type 5): the layer is the frame the particle's age /
    /// life ratio reaches over TexPatternAnimK.Num frames repeated Pad times, wrapped to Num.
    /// With IsCrossfade the ratio runs over one frame fewer, and the next layer is blended in
    /// by the frame's fraction.
    fn array_fetch(&mut self, k: usize, uv: [Value; 2]) -> V4 {
        let slot = k as u8;
        let ratio = self.var(Varying::LifeRatio, 0);
        let num = self.cb(STATIC, PATTERN_NUM + 0x90 * k as u32);
        let pad = self.cb(STATIC, PATTERN_NUM + 0x90 * k as u32 + 0xc);
        let crossfade = self.c.tex[k].crossfade;
        let x = if crossfade {
            let np = self.b.mul(num, pad);
            let nr = self.b.neg(ratio);
            self.b.fma(np, ratio, nr)
        } else {
            let x = self.b.mul(ratio, num);
            self.b.mul(x, pad)
        };
        let rn = self.b.rcp(num);
        let q = self.b.mul(x, rn);
        let q = self.b.node(Node::F2I {
            value: q,
            signed: true,
        });
        let q = self.b.node(Node::I2F {
            value: q,
            signed: true,
        });
        let nn = self.b.neg(num);
        let m = self.b.fma(q, nn, x);
        let frame = self.b.floor(m);
        let at = |g: &mut Self, f: Value| {
            let layer = g.b.node(Node::F2I {
                value: f,
                signed: false,
            });
            let t = g.b.node(Node::Tex {
                slot,
                u: uv[0],
                v: uv[1],
                lod: None,
                layer: Some(layer),
            });
            [0, 1, 2, 3].map(|l| g.b.node(Node::Lane(t, l)))
        };
        let t0 = at(self, frame);
        if !crossfade {
            return t0;
        }
        let one = self.f(1.0);
        let next = self.b.add(frame, one);
        let wrap = self.b.mul(next, rn);
        let wrap = self.b.floor(wrap);
        let next = self.b.fma(wrap, nn, next);
        let t1 = at(self, next);
        let nf = self.b.neg(frame);
        let f = self.b.add(m, nf);
        [0, 1, 2, 3].map(|l| {
            let n0 = self.b.neg(t0[l]);
            let d = self.b.add(n0, t1[l]);
            self.b.fma(d, f, t0[l])
        })
    }

    /// Distortion (shader type 2): texture 0's colour term's red and its alpha term,
    /// remapped to [-1, 1], offset texture 1's UV by the strength (fade.y) times
    /// Coefficient0 / Coefficient1.
    fn distorted_uv1(&mut self, t0: Terms) -> [Value; 2] {
        let s = self.var(Varying::Fade, 1);
        let uv1 = self.uv_varying(1);
        let mut out = uv1;
        for (k, t) in [t0.color[0], t0.alpha].into_iter().enumerate() {
            let coef = self.cb(STATIC, COEFFICIENT0 + 4 * k as u32);
            out[k] = match t {
                Some(t) => {
                    let sc = self.b.mul(s, coef);
                    let two = self.f(2.0);
                    let m1 = self.f(-1.0);
                    let d = self.b.fma(t, two, m1);
                    self.b.fma(sc, d, uv1[k])
                }
                None => self.b.fma(s, coef, uv1[k]),
            };
        }
        if self.on_screen() {
            // the screen position moved by the offset
            let base = self.screen_uv(1);
            for k in 0..2 {
                let n = self.b.neg(uv1[k]);
                let by = self.b.add(n, out[k]);
                out[k] = self.b.add(base[k], by);
            }
        }
        out
    }

    /// A fetch of sampler `slot` at (u, v); with `limit`, at the hardware's level clamped to
    /// [`MIP_LIMIT`].
    fn sample(&mut self, slot: u8, u: Value, v: Value, limit: bool) -> V4 {
        let lod = limit.then(|| {
            let q = self.b.node(Node::TexLod { slot, u, v });
            let l = self.b.node(Node::I2F {
                value: q,
                signed: false,
            });
            let k = self.f(1.0 / 256.0);
            let l = self.b.mul(l, k);
            let m = self.f(MIP_LIMIT);
            self.b.min(l, m)
        });
        let t = self.b.node(Node::Tex {
            slot,
            u,
            v,
            lod,
            layer: None,
        });
        [0, 1, 2, 3].map(|l| self.b.node(Node::Lane(t, l)))
    }

    /// The texture colour term (TexColorKInputType); `None` is one.
    fn color_term(&mut self, t: V4, input: u8) -> Option<[Value; 3]> {
        let one = self.f(1.0);
        Some(match input {
            1 => return None,
            2 => [0, 1, 2].map(|k| self.b.sub(one, t[k])),
            3 => [t[3]; 3],
            4 => {
                let x = self.b.sub(one, t[3]);
                [x; 3]
            }
            _ => [t[0], t[1], t[2]],
        })
    }

    /// The texture alpha term (TexAlphaKInputType); `None` is one.
    fn alpha_term(&mut self, t: V4, input: u8) -> Option<Value> {
        let one = self.f(1.0);
        Some(match input {
            1 => t[0],
            2 => return None,
            3 => self.b.sub(one, t[3]),
            4 => self.b.sub(one, t[0]),
            _ => t[3],
        })
    }

    /// A term that may be one.
    fn term(&mut self, x: Option<Value>) -> Value {
        x.unwrap_or_else(|| self.f(1.0))
    }

    /// `x * y`, either of which may be one.
    fn mul1(&mut self, x: Option<Value>, y: Option<Value>) -> Option<Value> {
        match (x, y) {
            (Some(x), Some(y)) => Some(self.b.mul(x, y)),
            (x, None) => x,
            (None, y) => y,
        }
    }

    /// `blend` of texture term `t` into the running term `acc` (TextureKColorBlend): 0
    /// multiply, 1 add, 2 subtract.
    fn blend(&mut self, blend: u8, t: Option<Value>, acc: Option<Value>) -> Option<Value> {
        match blend {
            1 => {
                let (t, acc) = (self.term(t), self.term(acc));
                Some(self.b.add(t, acc))
            }
            2 => {
                let (t, acc) = (self.term(t), self.term(acc));
                Some(self.b.sub(acc, t))
            }
            _ => self.mul1(t, acc),
        }
    }

    /// The screen-space position `(x, y) / w` of a [`Varying::Screen`]-style numerator, mapped
    /// into the frame's viewport (block 2 +0x10/+0x14 scale, +0x50/+0x54 offset) and clamped
    /// half a texel inside a 1920 x 1080 target.
    fn viewport(&mut self, x: Value, y: Value, rw: Value) -> [Value; 2] {
        let sx = self.cb(C16, 0x10);
        let sy = self.cb(C16, 0x14);
        let wx = self.f(1920.0);
        let wy = self.f(1080.0);
        let px = self.b.mul(sx, wx);
        let px = self.b.floor(px);
        let py = self.b.mul(sy, wy);
        let py = self.b.floor(py);
        let ox = self.cb(C16, 0x54);
        let eye_w = self.cb(VIEW, 0x11c);
        let ox = self.b.mul(ox, eye_w);
        let ix = self.f(f32::from_bits(0x3a08_8889));
        let iy = self.f(f32::from_bits(0x3a72_b9d6));
        let x = self.b.mul(x, rw);
        let y = self.b.mul(y, rw);
        let kx = self.cb(C16, 0x50);
        let x = self.b.fma(x, kx, ox);
        let nix = self.b.neg(ix);
        let niy = self.b.neg(iy);
        let mx = self.b.fma(px, ix, nix);
        let my = self.b.fma(py, iy, niy);
        let y = self.b.mul(y, sy);
        let y = self.b.min(y, my);
        let y = self.b.max(y, iy);
        let x = self.b.mul(x, sx);
        let x = self.b.min(x, mx);
        let x = self.b.max(x, ix);
        [x, y]
    }

    /// The depth buffer at the pixel against the pixel's own depth: the view-space distance
    /// between them, `(1 / (z K - n) - 1 / (d K - n)) m` with `K, n, m` from the view block.
    fn depth_gap(&mut self) -> Value {
        let sw = self.var(Varying::Screen, 3);
        let rw = self.b.rcp(sw);
        let sx = self.var(Varying::Screen, 0);
        let sy = self.var(Varying::Screen, 1);
        let [x, y] = self.viewport(sx, sy, rw);
        let d = self.sample(DEPTH, x, y, false)[0];
        let k = self.cb(VIEW, 0x12c);
        let n = self.cb(VIEW, 0x124);
        let m = self.cb(VIEW, 0x128);
        let nn = self.b.neg(n);
        let a1 = self.b.fma(d, k, nn);
        let a1 = self.b.rcp(a1);
        let sz = self.var(Varying::Screen, 2);
        let z = self.b.mul(sz, rw);
        let a2 = self.b.fma(z, k, nn);
        let a2 = self.b.rcp(a2);
        let nm = self.b.neg(m);
        let t = self.b.mul(a2, nm);
        let nt = self.b.neg(t);
        self.b.fma(a1, nm, nt)
    }

    /// `a . b` of two 3-vectors, as the compiler orders it (x first, then fused y and z).
    fn dot3(&mut self, a: [Value; 3], b: [Value; 3]) -> Value {
        let d = self.b.mul(a[0], b[0]);
        let d = self.b.fma(a[1], b[1], d);
        self.b.fma(a[2], b[2], d)
    }

    /// Row `r` (byte offset) of the view matrix applied to `v` (x, y, z), plus `w` when given.
    fn view_row(&mut self, r: u32, v: [Value; 3], w: bool) -> Value {
        let m = [0u32, 4, 8].map(|k| self.cb(VIEW, r + k));
        let x = self.b.mul(v[0], m[0]);
        let x = self.b.fma(v[1], m[1], x);
        let x = self.b.fma(v[2], m[2], x);
        if w {
            let t = self.cb(VIEW, r + 12);
            self.b.add(x, t)
        } else {
            x
        }
    }

    /// Custom shader 4 flag 0x80: texture 1's red and green are a tangent-space normal (z
    /// from their length). Lit: the world normal through the view matrix's columns against
    /// the light direction, clamped to [CSDP +0x34, 1]. Reflected: the eye ray off the
    /// view-space normal (z at least 0.2) picks texture 2 as a sphere map, added at CSDP
    /// +0x38.
    fn normal_map(&mut self, col: [Value; 3]) -> [Value; 3] {
        let uv1 = self.uv(1);
        let t1 = self.fetch(1, uv1);
        let (x, y) = (t1[0], t1[1]);
        let tg = [0, 1, 2].map(|k| self.var(Varying::Tangent, k));
        let bn = [0, 1, 2].map(|k| self.var(Varying::Binormal, k));
        let nm = [0, 1, 2].map(|k| self.var(Varying::Normal, k));
        let mut w = [0, 1, 2].map(|k| {
            let yb = self.b.mul(y, bn[k]);
            self.b.fma(x, tg[k], yb)
        });
        let mut v = [0u32, 0x10, 0x20].map(|r| {
            let m0 = self.cb(VIEW, r);
            let m1 = self.cb(VIEW, r + 4);
            let xm = self.b.mul(x, m0);
            self.b.fma(y, m1, xm)
        });
        let yy = self.b.mul(y, y);
        let l = self.b.fma(x, x, yy);
        let nl = self.b.neg(l);
        let one = self.f(1.0);
        let z = self.b.add(nl, one);
        let z = self.b.sat(z);
        let z = self.b.node(Node::Sqrt(z));
        for k in 0..3 {
            w[k] = self.b.fma(z, nm[k], w[k]);
            let m2 = self.cb(VIEW, 0x10 * k as u32 + 8);
            v[k] = self.b.fma(z, m2, v[k]);
        }
        let l = self.dot3(w, w);
        let r = self.b.rsq(l);
        let n = w.map(|x| self.b.mul(x, r));
        // the world normal through the view matrix's columns, plus its last row
        let e = [0u32, 4, 8].map(|k| {
            let m = [0u32, 0x10, 0x20].map(|r| self.cb(VIEW, r + k));
            let x = self.b.mul(n[1], m[1]);
            let x = self.b.fma(n[0], m[0], x);
            let x = self.b.fma(n[2], m[2], x);
            let t = self.cb(VIEW, 0x30 + k);
            self.b.add(x, t)
        });
        let l = self.dot3(e, e);
        let r = self.b.rsq(l);
        let e = e.map(|x| self.b.mul(x, r));
        let light = [0, 1, 2].map(|k| self.var(Varying::Light, k));
        let d = self.dot3(e, light);
        // the eye ray off the view-space normal
        let l = self.dot3(v, v);
        let rv = self.b.rsq(l);
        let aux = [0, 1, 2].map(|k| self.var(Varying::Aux, k));
        let p = [0u32, 0x10, 0x20].map(|r| self.view_row(r, aux, true));
        let l = self.dot3(p, p);
        let rp = self.b.rsq(l);
        let mut nv = v.map(|x| self.b.mul(x, rv));
        let lo = self.f(0.2);
        nv[2] = self.b.max(nv[2], lo);
        nv[2] = self.b.sat(nv[2]);
        let pn = p.map(|x| self.b.mul(x, rp));
        let dp = self.dot3(nv, pn);
        let m2 = self.f(-2.0);
        let rf = [0, 1, 2].map(|k| {
            let x = self.b.mul(nv[k], dp);
            self.b.fma(x, m2, pn[k])
        });
        let z1 = self.b.add(rf[2], one);
        let q = self.b.mul(rf[0], rf[0]);
        let q = self.b.fma(rf[1], rf[1], q);
        let q = self.b.fma(z1, z1, q);
        let q = self.b.node(Node::Sqrt(q));
        let two = self.f(2.0);
        let q = self.b.mul(q, two);
        let m = self.b.rcp(q);
        let half = self.f(0.5);
        let nm_ = self.b.neg(m);
        let tv = self.b.fma(rf[1], nm_, half);
        let tu = self.b.fma(rf[0], m, half);
        let t2 = self.fetch(2, [tu, tv]);
        let d = self.b.min(d, one);
        let floor = self.cb(CSDP, 0x34);
        let lit = self.b.max(d, floor);
        let k = self.cb(CSDP, 0x38);
        [0, 1, 2].map(|i| {
            let x = self.b.fma(t2[i], k, col[i]);
            self.b.mul(x, lit)
        })
    }

    /// Per-pixel fresnel (IsFresnelAlpha 2): smoothstep of |n . v| (v the normalised view
    /// varying) between FresnelAlphaParam1 and 2.
    fn fresnel(&mut self) -> Value {
        let v = [0, 1, 2].map(|k| self.var(Varying::View, k));
        let n = [0, 1, 2].map(|k| self.var(Varying::Normal, k));
        let l = self.b.mul(v[0], v[0]);
        let l = self.b.fma(v[1], v[1], l);
        let l = self.b.fma(v[2], v[2], l);
        let r = self.b.rsq(l);
        let v = v.map(|x| self.b.mul(x, r));
        let d = self.b.mul(v[0], n[0]);
        let d = self.b.fma(v[1], n[1], d);
        let d = self.b.fma(v[2], n[2], d);
        let p1 = self.cb(STATIC, FRESNEL_PARAM1);
        let p2 = self.cb(STATIC, FRESNEL_PARAM1 + 4);
        let np1 = self.b.neg(p1);
        let span = self.b.add(p2, np1);
        let d = self.b.abs(d);
        let t = self.b.add(d, np1);
        let is = self.b.rcp(span);
        let t = self.b.mul(t, is);
        let t = self.b.sat(t);
        let m2 = self.f(-2.0);
        let three = self.f(3.0);
        let a = self.b.fma(t, m2, three);
        let t2 = self.b.mul(t, t);
        self.b.mul(a, t2)
    }

    /// Refraction (shader type 1): the frame buffer at the pixel, offset by texture 0's red
    /// and green remapped to [-25, 25] (to [-w, w] by camera distance) times the strength
    /// (fade.y), Coefficient0 / 1, texture 0's alpha term, and with ApplyAlpha the later
    /// textures' alpha terms.
    fn refracted(&mut self, terms: &[Option<Terms>; 3]) -> [Value; 3] {
        let c = self.c;
        let sw = self.var(Varying::Screen, 3);
        let s = self.var(Varying::Fade, 1);
        let mut pos = [0u8, 1].map(|k| self.var(Varying::Screen, k));
        if let Some(t0) = terms[0] {
            let mut factors: Vec<Value> = t0.alpha.into_iter().collect();
            // (normal mapping spends textures 1 and 2 on the normal and the reflection)
            if c.apply_alpha != 0 && !normal_mapped(c) {
                factors.extend(terms[1..].iter().flatten().filter_map(|t| t.alpha));
            }
            for (k, p) in pos.iter_mut().enumerate() {
                let coef = self.cb(STATIC, COEFFICIENT0 + 4 * k as u32);
                let sc = self.b.mul(s, coef);
                let mut x = match (t0.color[k], c.by_camera != 0) {
                    (Some(t), false) => {
                        let fifty = self.f(50.0);
                        let m25 = self.f(-25.0);
                        let r = self.b.fma(t, fifty, m25);
                        self.b.mul(r, sc)
                    }
                    (None, false) => {
                        let k25 = self.f(25.0);
                        self.b.mul(sc, k25)
                    }
                    (Some(t), true) => {
                        let tw = self.b.mul(t, sw);
                        let two = self.f(2.0);
                        let nw = self.b.neg(sw);
                        let r = self.b.fma(tw, two, nw);
                        self.b.mul(r, sc)
                    }
                    (None, true) => self.b.mul(sc, sw),
                };
                *p = match factors.split_last() {
                    Some((last, rest)) => {
                        for f in rest {
                            x = self.b.mul(*f, x);
                        }
                        self.b.fma(*last, x, *p)
                    }
                    None => self.b.add(x, *p),
                };
            }
        }
        let rw = self.b.rcp(sw);
        let [x, y] = self.viewport(pos[0], pos[1], rw);
        let fb = self.sample(FRAME, x, y, false);
        [fb[0], fb[1], fb[2]]
    }

    fn run(&mut self) {
        let c = self.c;
        // Each texture's colour and alpha terms; distortion fetches texture 1 at a UV that
        // texture 0 offsets.
        let mut terms: [Option<Terms>; 3] = [None; 3];
        // Distortion with no texture 1 to offset draws texture 0 remapped to [-1, 1].
        let distort_alone = c.shader_type == 2 && !c.tex[1].present;
        for k in 0..3 {
            if !c.tex[k].present {
                continue;
            }
            let uv = match terms[0] {
                Some(t0) if k == 1 && c.shader_type == 2 => self.distorted_uv1(t0),
                _ => self.uv(k),
            };
            let mut t = self.fetch(k, uv);
            if k == 0 && distort_alone {
                let two = self.f(2.0);
                let m1 = self.f(-1.0);
                t = t.map(|x| self.b.fma(x, two, m1));
            }
            terms[k] = Some(Terms {
                color: match self.color_term(t, c.tex[k].color_input) {
                    Some(x) => x.map(Some),
                    None => [None; 3],
                },
                alpha: self.alpha_term(t, c.tex[k].alpha_input),
            });
        }
        // Refraction and distortion spend texture 0 on the offset; refraction's colour starts
        // from the frame buffer.
        let refraction = c.shader_type == 1;
        let first = usize::from(c.shader_type == 1 || c.shader_type == 2 && !distort_alone);
        let mut rgb: Option<[Option<Value>; 3]> = refraction.then(|| {
            let fb = self.refracted(&terms);
            fb.map(Some)
        });
        let mut alpha: Option<Option<Value>> = None;
        // Normal mapping spends texture 1 on the normal and texture 2 on a reflection.
        let mapped = normal_mapped(c);
        for (k, t) in terms.iter().enumerate().skip(first) {
            let Some(t) = t else { continue };
            if mapped && k > 0 {
                continue;
            }
            rgb = Some(match rgb {
                None => t.color,
                Some(acc) => {
                    let bl = c.color_blend[k - 1];
                    [0, 1, 2].map(|i| self.blend(bl, t.color[i], acc[i]))
                }
            });
            alpha = Some(match alpha {
                None => t.alpha,
                Some(acc) => self.blend(c.alpha_blend[k - 1], t.alpha, acc),
            });
        }
        let trgb = rgb.unwrap_or([None; 3]);
        let mut ta = alpha.flatten();

        // Primitive (vertex) colour.
        // Primitive (vertex) colour terms, with the texture input types' meanings.
        let prim = c.mesh.then(|| self.var4(Varying::VertexColor));
        let mut prim_rgb = [None; 3];
        if let Some(p) = prim {
            let pa = self.alpha_term(p, c.prim_alpha_input);
            ta = self.mul1(ta, pa);
            if let Some(x) = self.color_term(p, c.prim_color_input) {
                prim_rgb = x.map(Some);
            }
        }

        // Combiners.
        let c0 = self.var4(Varying::Color0);
        let c1 = uses_color1(c).then(|| self.var4(Varying::Color1));
        // Refraction doubles the texture's share.
        let two = refraction.then(|| self.f(2.0));
        let mut col: [Value; 3] = match c.color_combiner {
            0 => [c0[0], c0[1], c0[2]],
            1 => [0, 1, 2].map(|k| {
                let x = self.mul1(trgb[k], Some(c0[k])).unwrap();
                match two {
                    Some(two) => self.b.mul(x, two),
                    None => x,
                }
            }),
            2 => {
                let c1 = c1.unwrap();
                [0, 1, 2].map(|k| {
                    let d = self.b.sub(c0[k], c1[k]);
                    match (trgb[k], two) {
                        (Some(t), None) => self.b.fma(t, d, c1[k]),
                        (Some(t), Some(two)) => {
                            let x = self.b.mul(t, d);
                            self.b.fma(x, two, c1[k])
                        }
                        (None, None) => self.b.add(d, c1[k]),
                        (None, Some(two)) => self.b.fma(d, two, c1[k]),
                    }
                })
            }
            _ => {
                let c1 = c1.unwrap();
                [0, 1, 2].map(|k| match (trgb[k], two) {
                    (Some(t), None) => self.b.fma(t, c0[k], c1[k]),
                    (Some(t), Some(two)) => {
                        let x = self.b.mul(t, c0[k]);
                        self.b.fma(x, two, c1[k])
                    }
                    (None, None) => self.b.add(c0[k], c1[k]),
                    (None, Some(two)) => self.b.fma(c0[k], two, c1[k]),
                })
            }
        };
        for k in 0..3 {
            if let Some(p) = prim_rgb[k] {
                col[k] = self.b.mul(col[k], p);
            }
        }
        if mapped && c.tex[1].present && c.tex[2].present {
            col = self.normal_map(col);
        }
        let a = match c.alpha_combiner {
            1 => {
                let x = self.mul1(ta, Some(c0[3])).unwrap();
                let x = self.b.mul(x, c1.unwrap()[3]);
                self.b.sat(x)
            }
            2 => {
                let t = self.term(ta);
                let x = self.b.add(t, c0[3]);
                let two = self.f(2.0);
                let m2 = self.f(-2.0);
                let x = self.b.fma(x, two, m2);
                self.b.sat(x)
            }
            3 => {
                let t = self.term(ta);
                let x = self.b.sub(t, c0[3]);
                let x = self.b.mul(c1.unwrap()[3], x);
                self.b.sat(x)
            }
            4 => {
                let t = self.term(ta);
                let x = self.b.sub(t, c0[3]);
                let four = self.f(4.0);
                let x = self.b.mul(x, four);
                let x = self.b.sat(x);
                let x = self.b.mul(x, c1.unwrap()[3]);
                self.b.sat(x)
            }
            _ => {
                let x = self.mul1(ta, Some(c0[3])).unwrap();
                self.b.sat(x)
            }
        };
        // Soft particle: alpha fades out near the depth behind it (unless block 2 +0x1c or
        // +0x2c is negative). Decal: alpha is cut where the depth behind is DecalParam1 away.
        let mut a = a;
        if c.soft == 2 {
            let gap = self.depth_gap();
            let dist = self.cb(STATIC, SOFT_DIST);
            let r = self.b.rcp(dist);
            let soft = self.b.mul(gap, r);
            let soft = self.b.sat(soft);
            let z = self.f(0.0);
            let e0 = self.cb(C16, 0x1c);
            let e1 = self.cb(C16, 0x2c);
            let n0 = self.b.fcmp(Cmp::Gt, z, e0);
            let n1 = self.b.fcmp(Cmp::Gt, z, e1);
            let off = self.b.or(n0, n1);
            let one = self.f(1.0);
            let soft = self.b.sel(off, one, soft);
            a = self.b.mul(soft, a);
        }
        if c.decal {
            let gap = self.depth_gap();
            let g = self.b.abs(gap);
            let p = self.cb(STATIC, DECAL_PARAM1);
            let far = self.b.fcmp(Cmp::Ge, g, p);
            let one = self.f(1.0);
            let z = self.f(0.0);
            let step = self.b.sel(far, one, z);
            let ns = self.b.neg(step);
            a = self.b.fma(a, ns, a);
        }
        if c.fresnel == 2 {
            let f = self.fresnel();
            a = self.b.mul(f, a);
        }
        let fade = self.var(Varying::Fade, 0);
        let a = self.b.mul(a, fade);

        // Alpha test.
        if c.alpha_test {
            let th = self.cb(STATIC, ALPHA_THRESHOLD);
            let k = self.b.fcmp(Cmp::Le, a, th);
            self.b.node(Node::Kill(k));
        }

        // Custom shader 5: a screen-space offset, the colour's red and green around one half
        // scaled to CSDP +0x0 pixels of a 960 x 540 target, weighted by alpha.
        if c.custom == 5 {
            let px = self.cb(CSDP, 0);
            let inv = [0x3a88_8889u32, 0x3af2_b9d6].map(f32::from_bits);
            for k in 0..2 {
                let x = self.b.sat(col[k]);
                let h = self.f(-0.5);
                let x = self.b.add(x, h);
                let i = self.f(inv[k]);
                let s = self.b.mul(px, i);
                let x = self.b.mul(s, x);
                let x = self.b.mul(a, x);
                self.b.out(Output::Color(k as u8), x);
            }
            let z = self.f(0.0);
            let one = self.f(1.0);
            self.b.out(Output::Color(2), z);
            self.b.out(Output::Color(3), one);
            return;
        }

        // Custom shader 6: a screen-space offset along the view-space normal (the vertex half
        // passes the world normal in the world position's place), CSDP +0x0 pixels of a
        // 1920 x 1080 target times the colour's red; blue is CSDP +0x4.
        if c.custom == 6 {
            let n = [0, 1, 2].map(|k| self.var(Varying::Aux, k));
            let rows = [0u32, 0x10, 0x20].map(|r| {
                let m = [0u32, 4, 8].map(|k| self.cb(VIEW, r + k));
                let x = self.b.mul(n[1], m[1]);
                let x = self.b.fma(n[0], m[0], x);
                self.b.fma(n[2], m[2], x)
            });
            let l = self.b.mul(rows[0], rows[0]);
            let l = self.b.fma(rows[1], rows[1], l);
            let l = self.b.fma(rows[2], rows[2], l);
            let r = self.b.rsq(l);
            let px = self.cb(CSDP, 0);
            let npx = self.b.neg(px);
            let inv = [0x3a08_8889u32, 0x3a72_b9d6].map(f32::from_bits);
            for (k, scale) in [px, npx].into_iter().enumerate() {
                let x = self.b.mul(rows[k], r);
                let x = self.b.mul(x, scale);
                let i = self.f(inv[k]);
                let x = self.b.mul(x, i);
                let x = self.b.mul(col[0], x);
                self.b.out(Output::Color(k as u8), x);
            }
            let blue = self.cb(CSDP, 4);
            self.b.out(Output::Color(2), blue);
            self.b.out(Output::Color(3), a);
            return;
        }

        // Dissolve: texture 1's alpha below alpha 1 is cut away, and within CSDP +0x0 above
        // it alpha ramps up.
        let mut a = a;
        if dissolve(c) {
            let uv = self.uv(1);
            let t1 = self.fetch(1, uv)[3];
            let a1 = self.var(Varying::Color1, 3);
            let cut = self.b.fcmp(Cmp::Lt, t1, a1);
            self.b.node(Node::Kill(cut));
            let gap = self.b.sub(t1, a1);
            let edge = self.cb(CSDP, 0);
            let z = self.f(0.0);
            let near = self.b.fcmp(Cmp::Lt, gap, edge);
            let set = self.b.fcmp(Cmp::Ne, z, edge);
            let ramp = self.b.and(near, set);
            let r = self.b.rcp(edge);
            let x = self.b.mul(a, gap);
            let x = self.b.mul(x, r);
            a = self.b.sel(ramp, x, a);
        }

        // Custom shader 4, flag bit 5: alpha fades with the world position's distance from a
        // box (custom block 0 +0x20 centre offset, +0x30 bias, CSDP +0x30 the fade length).
        if c.custom == 4 && c.custom_flag & 32 != 0 {
            let len = self.cb(CSDP, 0x30);
            let r = self.b.rcp(len);
            let mut m = None;
            for k in 0..3u32 {
                let w = self.var(Varying::Aux, k as u8);
                let o = self.cb(CUSTOM0, 0x20 + 4 * k);
                let x = self.b.add(w, o);
                let x = self.b.abs(x);
                let bias = self.cb(CUSTOM0, 0x30 + 4 * k);
                let x = self.b.add(x, bias);
                let x = self.b.mul(x, r);
                m = Some(match m {
                    None => x,
                    Some(m) => self.b.max(m, x),
                });
            }
            let f = self.b.sat(m.unwrap());
            a = self.b.mul(a, f);
        }

        // Global clip step and colour multipliers (block 2).
        let one = self.f(1.0);
        let h = self.var(Varying::Aux, 1);
        let edge = self.cb(C16, 0x44);
        let ge = self.b.fcmp(Cmp::Ge, h, edge);
        let z = self.f(0.0);
        let step = self.b.sel(ge, one, z);
        let k1 = self.cb(C16, 0x4c);
        let k0 = self.cb(C16, 0x48);
        let clip = self.b.fma(step, k1, k0);
        let a = self.b.mul(a, clip);
        let g0 = self.cb(C16, 0x0);
        let g1 = self.cb(C16, 0x20);
        // Custom shader 4, flag bit 6: the colour premultiplied by alpha, doubled. Custom
        // shader 7: premultiplied, alpha written as one, and a pixel with no alpha left is
        // discarded.
        let doubled = c.custom == 4 && c.custom_flag & 64 != 0;
        let premultiplied = c.custom == 7;
        if premultiplied {
            let z = self.f(0.0);
            let k = self.b.fcmp(Cmp::Le, a, z);
            self.b.node(Node::Kill(k));
        }
        // Custom shader 7 with CustomShaderSwitch 2 / 4: blended over the doubled frame buffer
        // behind the pixel (the colour doubled too with 4).
        let behind = (premultiplied && c.custom_switch & 6 != 0).then(|| {
            let sw = self.var(Varying::Screen, 3);
            let rw = self.b.rcp(sw);
            let sx = self.var(Varying::Screen, 0);
            let sy = self.var(Varying::Screen, 1);
            let [x, y] = self.viewport(sx, sy, rw);
            self.sample(FRAME, x, y, false)
        });
        for (k, v) in col.into_iter().enumerate() {
            let v = self.b.mul(v, g0);
            let mut v = self.b.mul(v, g1);
            if doubled {
                let two = self.f(2.0);
                v = self.b.mul(a, v);
                v = self.b.mul(v, two);
            }
            if let Some(fb) = behind {
                let two = self.f(2.0);
                let f = self.b.mul(fb[k], two);
                let na = self.b.neg(a);
                let rest = self.b.fma(na, f, f);
                v = if c.custom_switch & 4 != 0 {
                    let x = self.b.mul(a, v);
                    self.b.fma(x, two, rest)
                } else {
                    self.b.fma(a, v, rest)
                };
            } else if premultiplied {
                v = self.b.mul(a, v);
            }
            self.b.out(Output::Color(k as u8), v);
        }
        let a = if premultiplied { self.f(1.0) } else { a };
        self.b.out(Output::Color(3), a);
    }
}

/// The pixel half for `c`, varyings located by [`Varying::ALL`].
fn build(c: &Config) -> Program {
    let mut g = Gen {
        b: Builder::new(),
        c,
    };
    g.run();
    g.b.finish()
}

/// The pixel half for `c`.
pub fn generate(c: &Config) -> Program {
    let mut p = build(c);
    let slots = slots_read(&p);
    for n in &mut p.nodes {
        if let Node::Varying { location, .. } = n {
            let slot = Varying::ALL[*location as usize];
            *location = slots.iter().position(|s| *s == slot).unwrap() as u8;
        }
    }
    p
}
