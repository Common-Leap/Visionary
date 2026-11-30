//! Realistic inputs for a corpus part, the corpus itself, and comparing two programs on them.
//!
//! Public API (stable):
//! - [`PartInputs`]: a part's fixed blocks (static, CSDP, custom block 2) plus a seed;
//!   [`PartInputs::sample`] gives sample `i` as a [`Sample`], which is an [`ir::Inputs`].
//! - [`compare`] / [`compare_fallible`] / [`compare_with`]: run two programs on the same samples
//!   and report a [`Comparison`] under a [`Tolerance`].
//! - [`texture`]: the deterministic texture every sample reads ([`texture_layer`] for a layer
//!   of a 2D array); [`implicit_lod`] the level an implicit-level fetch takes.
//! - corpus: [`corpus_root`], [`corpus_files`], [`CorpusFile::load`] (with its [`CorpusPart`]s),
//!   [`instruction_key`] (the identity of a stage's instructions).
//!
//! What a sample holds (runtime.md 2, 3): the view block for a random camera looking at the
//! origin; the part's static block (eff_wgpu `fixed_emitter_data`); a dynamic block with
//! colours, time, frame step 1, fades and random emitter SRT / RT matrices; the CSDP block;
//! custom block 2 as the game binds it with scale 1 (`default_custom2`); every particle stream
//! with plausible values; vertex id `i % 4`; random varyings for pixel halves; the plugin
//! block (stripe or area-loop layout) and custom block 0 with plausible values. About 80% of
//! samples are alive particles (age in [0, life)), 10% dead and 10% not yet born.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use eff_wgpu::bnsh::{self, Stage};
use eff_wgpu::{ptcl, render, static_block, view_block};

use crate::ir::{self, Output};

/// Hardware constant banks (reflection slot + 3).
pub mod bank {
    pub const VIEW: u8 = 8;
    pub const STATIC: u8 = 9;
    pub const DYNAMIC: u8 = 10;
    pub const PLUGIN: u8 = 12;
    pub const CSDP: u8 = 13;
    pub const CUSTOM0: u8 = 14;
    pub const CUSTOM2: u8 = 16;
}

/// A small deterministic generator (SplitMix64).
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in [0, 1).
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Uniform in [lo, hi).
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }

    pub fn chance(&mut self, p: f32) -> bool {
        self.unit() < p
    }

    fn unit_vector(&mut self) -> [f32; 3] {
        loop {
            let v = [
                self.range(-1.0, 1.0),
                self.range(-1.0, 1.0),
                self.range(-1.0, 1.0),
            ];
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l > 0.1 && l <= 1.0 {
                return [v[0] / l, v[1] / l, v[2] / l];
            }
        }
    }

    /// A random rotation (from a uniform unit quaternion), row-major 3x3.
    fn rotation(&mut self) -> [[f32; 3]; 3] {
        let (u1, u2, u3) = (
            f64::from(self.unit()),
            f64::from(self.unit()),
            f64::from(self.unit()),
        );
        let tau = std::f64::consts::TAU;
        let (a, b) = ((1.0 - u1).sqrt(), u1.sqrt());
        let (x, y, z, w) = (
            a * (tau * u2).sin(),
            a * (tau * u2).cos(),
            b * (tau * u3).sin(),
            b * (tau * u3).cos(),
        );
        let m = [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ];
        m.map(|r| r.map(|v| v as f32))
    }
}

/// Mix several numbers into one seed.
fn mix(parts: &[u64]) -> u64 {
    let mut r = Rng::new(0x5eed);
    let mut h = 0u64;
    for &p in parts {
        r.0 ^= p.wrapping_mul(0x2545_f491_4f6c_dd1d).wrapping_add(h);
        h = r.next_u64();
    }
    h
}

/// Whether a sample's particle is drawn (the vertex half sends dead and unborn ones away).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Life {
    Alive,
    Dead,
    Unborn,
}

/// A part's blocks that do not change per sample, and the seed its samples come from.
#[derive(Debug, Clone)]
pub struct PartInputs {
    /// The 0x750-byte static block (bank 9).
    pub static_block: Vec<u8>,
    /// The CSDP block (bank 13), empty when the part has none.
    pub csdp: Vec<u8>,
    /// Custom block 2 (bank 16).
    pub custom2: Vec<u8>,
    pub seed: u64,
    /// Particle life in frames (res+0x8b8), its random share in percent (+0x8bc), and whether
    /// particles live forever (+0x8a8): samples draw life the way InitializeParticle does.
    pub life: (f32, i32, bool),
    /// The part draws through the area-loop plugin (EP04): its plugin block has the area-loop
    /// layout ([`area_block`]) instead of the stripe one.
    pub area_loop: bool,
}

impl PartInputs {
    /// Blocks for a raw emitter (`eff_wgpu::ptcl::Emitter`), as the runtime builds them.
    pub fn new(emitter: &ptcl::Emitter, seed: u64) -> Self {
        let fixed = static_block::fixed_emitter_data(emitter, &|_| None, None);
        Self::from_fixed(&fixed, static_block::custom_block(emitter), seed)
    }

    /// Blocks from emitter data already fixed by `static_block::fixed_emitter_data`.
    pub fn from_fixed(fixed: &[u8], csdp: Option<Vec<u8>>, seed: u64) -> Self {
        Self {
            static_block: static_block::static_block(fixed),
            csdp: csdp.unwrap_or_default(),
            custom2: render::default_custom2(),
            seed,
            life: (
                (read_word(fixed, 0x8b8) as i32).clamp(1, 100_000) as f32,
                read_word(fixed, 0x8bc) as i32,
                fixed.get(0x8a8).copied().unwrap_or(0) != 0,
            ),
            area_loop: false,
        }
    }

    /// Sample `index`: one vertex (or pixel) worth of inputs.
    pub fn sample(&self, index: usize) -> Sample<'_> {
        Sample::new(self, index)
    }
}

/// One invocation's inputs. Implements [`ir::Inputs`].
#[derive(Debug, Clone)]
pub struct Sample<'a> {
    pub part: &'a PartInputs,
    pub index: usize,
    pub view: Vec<u8>,
    pub dynamic: Vec<u8>,
    /// Per stream name, xyzw.
    pub attrs: BTreeMap<&'static str, [f32; 4]>,
    pub vertex_id: u32,
    pub varyings: [[f32; 4]; 32],
    pub life: Life,
    /// Plugin block (bank 12): stripe / AreaLoop values, 0xc0 bytes.
    pub plugin: Vec<u8>,
    /// Custom block 0 (bank 14): the game's ink colour rows, 0x50 bytes.
    pub custom0: Vec<u8>,
}

fn bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn read_word(block: &[u8], offset: u32) -> u32 {
    let at = offset as usize;
    match block.get(at..at.saturating_add(4)) {
        Some(b) => u32::from_le_bytes(b.try_into().unwrap()),
        None => 0,
    }
}

type Mat4 = [[f32; 4]; 4];

fn look_at(eye: [f32; 3], target: [f32; 3]) -> Mat4 {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let norm = |v: [f32; 3]| {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        [v[0] / l, v[1] / l, v[2] / l]
    };
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let back = norm(sub(eye, target));
    let right = norm(cross([0.0, 1.0, 0.0], back));
    let up = cross(back, right);
    [
        [right[0], right[1], right[2], -dot(right, eye)],
        [up[0], up[1], up[2], -dot(up, eye)],
        [back[0], back[1], back[2], -dot(back, eye)],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// The view block for a random camera looking at (near) the origin.
fn camera(rng: &mut Rng) -> Vec<u8> {
    let target = [
        rng.range(-5.0, 5.0),
        rng.range(-5.0, 5.0),
        rng.range(-5.0, 5.0),
    ];
    let yaw = rng.range(-std::f32::consts::PI, std::f32::consts::PI);
    let pitch = rng.range(-0.5, 1.0);
    let dist = rng.range(80.0, 400.0);
    let eye = [
        target[0] + dist * pitch.cos() * yaw.sin(),
        target[1] + dist * pitch.sin(),
        target[2] + dist * pitch.cos() * yaw.cos(),
    ];
    let view = look_at(eye, target);
    let near = rng.range(1.0, 20.0);
    let far = rng.range(2000.0, 20000.0);
    let aspect = 16.0 / 9.0;
    let proj = if rng.chance(0.8) {
        let f = 1.0 / (rng.range(0.25, 0.45)).tan();
        [
            [f / aspect, 0.0, 0.0, 0.0],
            [0.0, f, 0.0, 0.0],
            [
                0.0,
                0.0,
                (far + near) / (near - far),
                2.0 * far * near / (near - far),
            ],
            [0.0, 0.0, -1.0, 0.0],
        ]
    } else {
        // Orthographic, as in the captured training-stage frame.
        let h = rng.range(20.0, 60.0);
        [
            [1.0 / (h * aspect), 0.0, 0.0, 0.0],
            [0.0, 1.0 / h, 0.0, 0.0],
            [0.0, 0.0, -1.0 / (far - near), -near / (far - near)],
            [0.0, 0.0, 0.0, 1.0],
        ]
    };
    view_block::view_block(&view, &proj, eye, near, far, 1.0)
}

/// Rotation, optional per-axis scale and translation as row-major 4x4 (translation in .w).
fn srt(rot: &[[f32; 3]; 3], scale: [f32; 3], t: [f32; 3]) -> Mat4 {
    let mut m = [[0.0; 4]; 4];
    for r in 0..3 {
        for c in 0..3 {
            m[r][c] = rot[r][c] * scale[c];
        }
        m[r][3] = t[r];
    }
    m[3][3] = 1.0;
    m
}

/// The dynamic block (runtime.md 2.3) and the emitter time it holds.
fn dynamic(rng: &mut Rng) -> (Vec<u8>, f32) {
    let mut v = [0f32; 48];
    for row in 0..2 {
        for c in 0..3 {
            v[4 * row + c] = rng.range(0.0, 1.5);
        }
        v[4 * row + 3] = rng.range(0.0, 1.0);
    }
    let time = if rng.chance(0.75) {
        rng.range(0.0, 400.0).floor()
    } else {
        rng.range(0.0, 400.0)
    };
    v[8] = time;
    v[9] = rng.range(1.0, 64.0).floor();
    v[10] = 0.0;
    v[11] = 1.0;
    v[12] = if rng.chance(0.6) {
        1.0
    } else {
        rng.range(0.0, 1.0)
    };
    let fade_scale = if rng.chance(0.6) {
        1.0
    } else {
        rng.range(0.0, 1.0)
    };
    let set_scale = if rng.chance(0.5) {
        let s = rng.range(0.5, 2.0);
        [s; 3]
    } else {
        [
            rng.range(0.5, 2.0),
            rng.range(0.5, 2.0),
            rng.range(0.5, 2.0),
        ]
    };
    for c in 0..3 {
        v[13 + c] = fade_scale * set_scale[c];
    }
    let rot = rng.rotation();
    let scale = if rng.chance(0.5) {
        let s = rng.range(0.5, 2.0);
        [s; 3]
    } else {
        [
            rng.range(0.5, 2.0),
            rng.range(0.5, 2.0),
            rng.range(0.5, 2.0),
        ]
    };
    let t = [
        rng.range(-30.0, 30.0),
        rng.range(-30.0, 30.0),
        rng.range(-30.0, 30.0),
    ];
    let with_scale = srt(&rot, scale, t);
    let without = srt(&rot, [1.0; 3], t);
    for r in 0..4 {
        for c in 0..4 {
            v[16 + 4 * r + c] = with_scale[r][c];
            v[32 + 4 * r + c] = without[r][c];
        }
    }
    (bytes(&v), time)
}

/// Every particle and primitive stream (runtime.md 3), for one particle alive or not at `time`.
fn streams(
    rng: &mut Rng,
    time: f32,
    (life, life_random, infinite): (f32, i32, bool),
) -> (BTreeMap<&'static str, [f32; 4]>, Life) {
    let mut a: BTreeMap<&'static str, [f32; 4]> = BTreeMap::new();
    // InitializeParticle: life * (1 - randint(0..random) / 100), or 2^28 frames.
    let life_frames = if infinite {
        268_435_456.0
    } else {
        let draw = (rng.next_u64() % life_random.clamp(1, 100) as u64) as f32;
        (life * (1.0 - draw * 0.01)).max(1.0)
    };
    let roll = rng.unit();
    let (life, age) = if roll < 0.8 {
        (Life::Alive, rng.range(0.0, life_frames.min(time)))
    } else if roll < 0.9 {
        (Life::Dead, life_frames + rng.range(0.0, 60.0))
    } else {
        (Life::Unborn, -rng.range(1.0, 30.0))
    };
    // With a whole emitter time (frame step 1), ages are whole frames as in the game.
    let age = if time == time.floor() {
        age.floor()
    } else {
        age
    };
    let v3 = |rng: &mut Rng, r: f32| [rng.range(-r, r), rng.range(-r, r), rng.range(-r, r)];
    let p = v3(rng, 10.0);
    a.insert("sysLocalPosAttr", [p[0], p[1], p[2], life_frames]);
    let v = v3(rng, 3.0);
    a.insert("sysLocalVecAttr", [v[0], v[1], v[2], time - age]);
    let d = v3(rng, 0.5);
    a.insert("sysLocalDiffAttr", [d[0], d[1], d[2], 0.0]);
    let s = if rng.chance(0.5) {
        [rng.range(0.2, 3.0); 3]
    } else {
        [
            rng.range(0.2, 3.0),
            rng.range(0.2, 3.0),
            rng.range(0.2, 3.0),
        ]
    };
    a.insert("sysScaleAttr", [s[0], s[1], s[2], rng.range(0.5, 1.5)]);
    a.insert(
        "sysRandomAttr",
        [rng.unit(), rng.unit(), rng.unit(), rng.unit()],
    );
    let r = v3(rng, std::f32::consts::PI);
    a.insert("sysInitRotateAttr", [r[0], r[1], r[2], 0.0]);
    for name in ["sysColor0Attr", "sysColor1Attr", "sysVertexColor0Attr"] {
        a.insert(name, [rng.unit(), rng.unit(), rng.unit(), rng.unit()]);
    }
    let rot = rng.rotation();
    let t = v3(rng, 20.0);
    let m = srt(&rot, [1.0; 3], t);
    a.insert("sysEmtMat0Attr", m[0]);
    a.insert("sysEmtMat1Attr", m[1]);
    a.insert("sysEmtMat2Attr", m[2]);
    let p = v3(rng, 1.0);
    a.insert("sysPosAttr", [p[0], p[1], p[2], 1.0]);
    let n = rng.unit_vector();
    a.insert("sysNormalAttr", [n[0], n[1], n[2], 0.0]);
    let t = rng.unit_vector();
    a.insert("sysTangentAttr", [t[0], t[1], t[2], 1.0]);
    a.insert(
        "sysTexCoordAttr",
        [rng.unit(), rng.unit(), rng.unit(), rng.unit()],
    );
    let p = v3(rng, 10.0);
    let half = rng.range(0.5, 3.0) * if rng.chance(0.5) { 1.0 } else { -1.0 };
    a.insert("sysEmitterPluginAttr0", [p[0], p[1], p[2], half]);
    for (k, name) in [
        "sysEmitterPluginAttr1",
        "sysEmitterPluginAttr2",
        "sysEmitterPluginAttr3",
    ]
    .into_iter()
    .enumerate()
    {
        let x = v3(rng, 1.0);
        let w = if k < 2 {
            rng.range(0.0, 20.0).floor()
        } else {
            0.0
        };
        a.insert(name, [x[0], x[1], x[2], w]);
    }
    a.insert(
        "sysEmitterPluginAttr4",
        [rng.unit(), rng.unit(), rng.unit(), rng.unit()],
    );
    (a, life)
}

/// The plugin block (runtime.md 2.4), as the stripe halves read it: four randoms in [0, 1) at
/// +0x00, alpha at the stripe's head and tail +0x10 / +0x14, width scale at both ends +0x18 /
/// +0x1c, colour 0 and colour 1 at +0x20 / +0x30, the stripe's age in whole frames at +0x40 (less
/// than its life at +0x4c), the history length n + f(n-1) at +0x44, the pass (0 or 1) at +0x48,
/// instance words +0x50..0x58 and 0 at +0x5c; the AreaLoop words past 0x60 are plausible
/// scalars.
fn plugin_block(rng: &mut Rng) -> Vec<u8> {
    let mut v: Vec<f32> = (0..48).map(|_| rng.range(-1.0, 1.0)).collect();
    let n = rng.range(2.0, 32.0).floor();
    let f = rng.unit();
    let pass = rng.chance(0.5);
    let life = (60.0 * rng.range(0.5, 2.0)).floor();
    let unit = |x: f32| 0.5 * (x + 1.0);
    for x in &mut v[0..6] {
        *x = unit(*x);
    }
    for x in &mut v[6..16] {
        *x = 1.5 * unit(*x);
    }
    v[16] = (unit(v[16]) * life).floor();
    v[17] = n + f * (n - 1.0);
    v[18] = if pass { 0.0 } else { 1.0 };
    v[19] = life;
    v[23] = 0.0;
    for x in &mut v[24..] {
        *x = rng.range(0.25, 2.0);
    }
    bytes(&v)
}

/// The area-loop plugin block (EP04, 0xc0 bytes), as its vertex halves read it: an offset added
/// to the particle's world position at +0x00, the edge fade width per box axis at +0x10 (0: no
/// fade), the box-to-world matrix (column-major 4x4: column j at +0x20 + 16j) and at +0x60 its
/// inverse, the height cut (0 none, 1 above, 2 below) at +0xa0 and its height at +0xa4, the
/// box's half size at +0xb0. Takes as many draws from `rng` as [`plugin_block`].
fn area_block(rng: &mut Rng) -> Vec<u8> {
    let mut sub = Rng::new(rng.next_u64());
    for _ in 1..76 {
        rng.next_u64();
    }
    let mut v = [0f32; 48];
    for x in &mut v[0..3] {
        *x = sub.range(-20.0, 20.0);
    }
    for x in &mut v[4..7] {
        *x = if sub.chance(0.3) {
            0.0
        } else {
            sub.range(0.05, 0.5)
        };
    }
    let r = sub.rotation();
    let t = [
        sub.range(-30.0, 30.0),
        sub.range(-30.0, 30.0),
        sub.range(-30.0, 30.0),
    ];
    for j in 0..3 {
        for i in 0..3 {
            v[8 + 4 * j + i] = r[i][j];
            v[24 + 4 * j + i] = r[j][i];
        }
        v[20 + j] = t[j];
        v[36 + j] = -(r[0][j] * t[0] + r[1][j] * t[1] + r[2][j] * t[2]);
    }
    v[23] = 1.0;
    v[39] = 1.0;
    v[40] = (sub.next_u64() % 3) as f32;
    v[41] = sub.range(-20.0, 20.0);
    for x in &mut v[44..47] {
        *x = sub.range(20.0, 80.0);
    }
    bytes(&v)
}

/// The stripe history index a plugin attribute's w holds, kept below the block's history
/// length (+0x44).
fn clamp_history_index(attrs: &mut BTreeMap<&'static str, [f32; 4]>, plugin: &[u8]) {
    let last = (f32::from_bits(read_word(plugin, 0x44)) - 1.0)
        .floor()
        .max(0.0);
    for name in ["sysEmitterPluginAttr1", "sysEmitterPluginAttr2"] {
        if let Some(a) = attrs.get_mut(name) {
            a[3] = a[3].min(last);
        }
    }
}

impl<'a> Sample<'a> {
    fn new(part: &'a PartInputs, index: usize) -> Self {
        let mut rng = Rng::new(mix(&[part.seed, index as u64]));
        let view = camera(&mut rng);
        let (dynamic, time) = dynamic(&mut rng);
        let (attrs, life) = streams(&mut rng, time, part.life);
        let mut varyings = [[0f32; 4]; 32];
        for row in varyings.iter_mut() {
            for v in row.iter_mut() {
                *v = if rng.chance(0.7) {
                    rng.unit()
                } else {
                    rng.range(-1.0, 2.0)
                };
            }
        }
        let plugin = if part.area_loop {
            area_block(&mut rng)
        } else {
            plugin_block(&mut rng)
        };
        let mut attrs = attrs;
        clamp_history_index(&mut attrs, &plugin);
        let custom0: Vec<f32> = (0..20).map(|_| rng.range(0.0, 1.0)).collect();
        Self {
            part,
            index,
            view,
            dynamic,
            attrs,
            vertex_id: (index % 4) as u32,
            varyings,
            life,
            plugin,
            custom0: bytes(&custom0),
        }
    }

    /// The emitter time of the dynamic block.
    pub fn time(&self) -> f32 {
        f32::from_bits(read_word(&self.dynamic, 0x20))
    }
}

/// The level an implicit-level fetch of `slot` at (u, v) samples in every sample (and `TMML`
/// reports): smooth in (u, v), between 0.25 and 5.75, different per slot, so a level clamp
/// is sometimes reached and sometimes not.
pub fn implicit_lod(slot: u8, u: f32, v: f32) -> f32 {
    let (u, v) = (f64::from(u), f64::from(v));
    let s = f64::from(slot);
    (3.0 + 2.75 * (1.9 * u - 1.2 * v + 0.8 * s + 0.4).sin()) as f32
}

/// The texture every sample reads: smooth in (u, v), different per slot and level; an
/// implicit level (`None`) is [`implicit_lod`].
pub fn texture(slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
    texture_layer(slot, 0, u, v, lod)
}

/// Layer `layer` of a 2D array texture: [`texture`] with every lane shifted by the layer, so
/// each layer reads differently (layer 0 is [`texture`]).
pub fn texture_layer(slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
    let l = f64::from(lod.unwrap_or_else(|| implicit_lod(slot, u, v)));
    let (u, v) = (f64::from(u), f64::from(v));
    let s = f64::from(slot) + 2.3 * f64::from(layer);
    let wave = |x: f64| (0.5 + 0.5 * x.sin()) as f32;
    [
        wave(2.1 * u + 1.3 * v + 0.7 * s + 0.37 * l),
        wave(1.7 * u - 2.3 * v + 1.1 * s - 0.21 * l + 1.0),
        wave(3.1 * (u + v) + 0.5 * s + 0.29 * l + 2.0),
        wave(2.9 * u + 0.6 * v + 1.9 * s - 0.33 * l + 3.0),
    ]
}

impl ir::Inputs for Sample<'_> {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        match bank {
            bank::VIEW => read_word(&self.view, offset),
            bank::STATIC => read_word(&self.part.static_block, offset),
            bank::DYNAMIC => read_word(&self.dynamic, offset),
            bank::CSDP => read_word(&self.part.csdp, offset),
            bank::CUSTOM2 => read_word(&self.part.custom2, offset),
            bank::PLUGIN => read_word(&self.plugin, offset),
            bank::CUSTOM0 => read_word(&self.custom0, offset),
            _ => 0,
        }
    }

    fn attr(&self, name: &str, comp: u8) -> u32 {
        self.attrs
            .get(name)
            .map(|v| v[usize::from(comp & 3)].to_bits())
            .unwrap_or(0)
    }

    fn vertex_id(&self) -> u32 {
        self.vertex_id
    }

    fn varying(&self, location: u8, comp: u8) -> u32 {
        self.varyings
            .get(usize::from(location))
            .map(|v| v[usize::from(comp & 3)].to_bits())
            .unwrap_or(0)
    }

    fn tex(&self, slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        texture(slot, u, v, lod)
    }

    fn tex_layer(&self, slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        texture_layer(slot, layer, u, v, lod)
    }

    fn lod(&self, slot: u8, u: f32, v: f32) -> f32 {
        implicit_lod(slot, u, v)
    }
}

/// When two output words count as equal.
#[derive(Debug, Clone, Copy)]
pub struct Tolerance {
    pub rel: f32,
    pub abs: f32,
    /// Treat dead and unborn particles like alive ones. Off by default: the game sends those
    /// vertices away writing only clip x, y, z, so only position words both sides write are
    /// compared for them.
    pub dead_varyings: bool,
}

impl Default for Tolerance {
    fn default() -> Self {
        Self {
            rel: 1e-4,
            abs: 1e-5,
            dead_varyings: false,
        }
    }
}

impl Tolerance {
    /// Absolute and relative error of `a` against `b` as floats, and whether they pass.
    pub fn check(&self, a: u32, b: u32) -> (f32, f32, bool) {
        if a == b {
            return (0.0, 0.0, true);
        }
        let (x, y) = (f32::from_bits(a), f32::from_bits(b));
        if x.is_nan() && y.is_nan() {
            return (0.0, 0.0, true);
        }
        if !x.is_finite() || !y.is_finite() {
            return (f32::INFINITY, f32::INFINITY, false);
        }
        let abs = (x - y).abs();
        let rel = abs / x.abs().max(y.abs());
        (abs, rel, abs <= self.abs || rel <= self.rel)
    }
}

/// Error statistics for one output.
#[derive(Debug, Clone, Default)]
pub struct OutputError {
    pub max_abs: f32,
    pub max_rel: f32,
    /// Samples outside the tolerance.
    pub failures: usize,
    /// The first failing sample and both words there.
    pub first_failure: Option<(usize, u32, u32)>,
    pub compared: usize,
}

/// What [`compare`] found.
#[derive(Debug, Clone, Default)]
pub struct Comparison {
    pub samples: usize,
    pub per_output: BTreeMap<Output, OutputError>,
    /// Outputs written by one side only (over the samples where outputs are compared).
    pub only_a: BTreeSet<Output>,
    pub only_b: BTreeSet<Output>,
    /// Samples where one side killed the pixel and the other did not.
    pub kill_mismatches: usize,
    /// Samples a side could not run (fallible comparisons), and the first message.
    pub errors_a: usize,
    pub errors_b: usize,
    pub first_error: Option<String>,
    /// Samples with any output outside the tolerance.
    pub failing_samples: usize,
}

impl Comparison {
    /// No output differs, none is one-sided, kills agree and both sides ran.
    pub fn ok(&self) -> bool {
        self.failing_samples == 0
            && self.only_a.is_empty()
            && self.only_b.is_empty()
            && self.kill_mismatches == 0
            && self.errors_a == 0
            && self.errors_b == 0
    }

    /// The output with the largest relative error among the failing ones.
    pub fn worst(&self) -> Option<(Output, &OutputError)> {
        self.per_output
            .iter()
            .filter(|(_, e)| e.failures > 0)
            .max_by(|x, y| x.1.max_rel.total_cmp(&y.1.max_rel))
            .map(|(o, e)| (*o, e))
    }
}

/// Run `a` and `b` on samples `0..samples` of `part` and compare their outputs (default
/// tolerance: relative 1e-4 or absolute 1e-5).
pub fn compare(
    part: &PartInputs,
    a: &dyn Fn(&dyn ir::Inputs) -> ir::Result,
    b: &dyn Fn(&dyn ir::Inputs) -> ir::Result,
    samples: usize,
) -> Comparison {
    compare_with(part, a, b, samples, &Tolerance::default())
}

/// [`compare`] with a chosen tolerance.
pub fn compare_with(
    part: &PartInputs,
    a: &dyn Fn(&dyn ir::Inputs) -> ir::Result,
    b: &dyn Fn(&dyn ir::Inputs) -> ir::Result,
    samples: usize,
    tolerance: &Tolerance,
) -> Comparison {
    compare_fallible(part, &|i| Ok(a(i)), &|i| Ok(b(i)), samples, tolerance)
}

/// [`compare`] for programs that can fail (the interpreter): failures are counted, not compared.
pub fn compare_fallible(
    part: &PartInputs,
    a: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    b: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    samples: usize,
    tolerance: &Tolerance,
) -> Comparison {
    let mut out = Comparison {
        samples,
        ..Default::default()
    };
    for index in 0..samples {
        let sample = part.sample(index);
        let (ra, rb) = (a(&sample), b(&sample));
        let (ra, rb) = match (ra, rb) {
            (Ok(x), Ok(y)) => (x, y),
            (x, y) => {
                for (r, count) in [(x, &mut out.errors_a), (y, &mut out.errors_b)] {
                    if let Err(e) = r {
                        *count += 1;
                        out.first_error.get_or_insert(e);
                    }
                }
                continue;
            }
        };
        if ra.killed != rb.killed {
            out.kill_mismatches += 1;
        }
        // A dead or unborn particle's vertex is sent away with only clip x, y, z written: for
        // it, only position words both sides write are compared, and one-sided outputs are not
        // reported.
        let alive = tolerance.dead_varyings || sample.life == Life::Alive;
        let compared = |o: &Output| alive || matches!(o, Output::Position(_));
        let mut failed = false;
        for (o, &va) in ra.outputs.iter().filter(|(o, _)| compared(o)) {
            let Some(&vb) = rb.outputs.get(o) else {
                if alive {
                    out.only_a.insert(*o);
                }
                continue;
            };
            let (abs, rel, pass) = tolerance.check(va, vb);
            let e = out.per_output.entry(*o).or_default();
            e.compared += 1;
            e.max_abs = e.max_abs.max(abs);
            e.max_rel = e.max_rel.max(rel);
            if !pass {
                e.failures += 1;
                e.first_failure.get_or_insert((index, va, vb));
                failed = true;
            }
        }
        if alive {
            for o in rb.outputs.keys() {
                if !ra.outputs.contains_key(o) {
                    out.only_b.insert(*o);
                }
            }
        }
        if failed {
            out.failing_samples += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Corpus

/// The game's extracted `effect` folder: `EFF_CORPUS`, or `effect` under `VISIONARY_EFF_ROOT`
/// (the app's tests' variable). Empty when neither is set, so corpus tests skip.
pub fn corpus_root() -> PathBuf {
    std::env::var_os("EFF_CORPUS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("VISIONARY_EFF_ROOT").map(|r| PathBuf::from(r).join("effect")))
        .unwrap_or_default()
}

/// Every `.eff` under `root` whose name does not start with `_`, sorted.
pub fn corpus_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "eff")
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('_'))
            {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

/// One part (emitter) of a corpus file.
#[derive(Debug, Clone)]
pub struct CorpusPart {
    /// Emitter set index in the file.
    pub set: usize,
    /// Pre-order position of the emitter in its set.
    pub index: usize,
    /// 0 for top-level emitters.
    pub depth: usize,
    /// The program it draws with (`shader_references.shader_index`).
    pub shader_index: i32,
    /// The parsed emitter settings.
    pub data: effect_library::emitter::EmitterData,
    /// The raw emitter (children removed).
    pub raw: ptcl::Emitter,
    /// The emitter data after the runtime's load-time fixes.
    pub fixed: Vec<u8>,
}

impl CorpusPart {
    /// Inputs for this part; the seed mixes in `seed`, set and index.
    pub fn inputs(&self, seed: u64) -> PartInputs {
        let mut p = PartInputs::from_fixed(
            &self.fixed,
            static_block::custom_block(&self.raw),
            mix(&[seed, self.set as u64, self.index as u64]),
        );
        p.area_loop = self.raw.attributes.iter().any(|(m, _)| m == b"EP04");
        p
    }
}

/// A corpus file's shader programs and parts.
#[derive(Debug, Clone)]
pub struct CorpusFile {
    /// Path under the corpus root.
    pub rel: String,
    pub shaders: bnsh::ShaderFile,
    pub parts: Vec<CorpusPart>,
}

impl CorpusFile {
    /// Load `path` (a file under `root`).
    pub fn load(root: &Path, path: &Path) -> Result<Self, String> {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        let data = std::fs::read(path).map_err(|e| format!("{rel}: {e}"))?;
        let eff = effect_library::namco_file::NamcoEffectFile::load(&data)
            .map_err(|e| format!("{rel}: load: {e:?}"))?;
        let ptcl_file = eff.ptcl_file.ok_or_else(|| format!("{rel}: no ptcl"))?;
        let bin = ptcl_file
            .shader_info
            .as_ref()
            .and_then(|i| i.binary_data.as_ref())
            .ok_or_else(|| format!("{rel}: no shader binary"))?;
        let shaders = bnsh::ShaderFile::read(bin).map_err(|e| format!("{rel}: bnsh: {e}"))?;
        let raw_sets = ptcl::emitter_sets(&ptcl_file.base_bytes);
        let mut parts = Vec::new();
        fn each(
            parsed: &[effect_library::structs::Emitter],
            raw: &[ptcl::Emitter],
            set: usize,
            depth: usize,
            index: &mut usize,
            out: &mut Vec<CorpusPart>,
        ) {
            for (p, r) in parsed.iter().zip(raw) {
                let mut lone = r.clone();
                lone.children.clear();
                let fixed = static_block::fixed_emitter_data(&lone, &|_| None, None);
                out.push(CorpusPart {
                    set,
                    index: *index,
                    depth,
                    shader_index: p.data.shader_references.shader_index,
                    data: p.data.clone(),
                    raw: lone,
                    fixed,
                });
                *index += 1;
                each(&p.children, &r.children, set, depth + 1, index, out);
            }
        }
        for (si, set) in ptcl_file.emitter_list.emitter_sets.iter().enumerate() {
            let Some(raw) = raw_sets.get(si) else { break };
            let mut index = 0;
            each(&set.emitters, &raw.emitters, si, 0, &mut index, &mut parts);
        }
        Ok(Self {
            rel,
            shaders,
            parts,
        })
    }

    /// The part's program.
    pub fn program(&self, part: &CorpusPart) -> Option<&bnsh::Program> {
        usize::try_from(part.shader_index)
            .ok()
            .and_then(|i| self.shaders.programs.get(i))
    }

    pub fn vertex(&self, part: &CorpusPart) -> Option<&Stage> {
        self.program(part)?.stages[bnsh::STAGE_VERTEX].as_ref()
    }

    pub fn pixel(&self, part: &CorpusPart) -> Option<&Stage> {
        self.program(part)?.stages[bnsh::STAGE_FRAGMENT].as_ref()
    }
}

/// FNV-1a of a stage's instruction bytes (after the header, up to control +0x6f8): equal for
/// instruction-identical stages, whatever their literals and control hashes.
pub fn instruction_key(stage: &Stage) -> u64 {
    let size = stage
        .control
        .get(0x6f8..0x6fc)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
        .unwrap_or(0)
        .min(stage.code.len())
        .max(0x50.min(stage.code.len()));
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in &stage.code[0x50.min(stage.code.len())..size] {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interp::{Kind, Machine};

    fn marx() -> Option<(CorpusFile, usize)> {
        let root = corpus_root();
        let path = root.join("boss/marx/ef_marx.eff");
        if !path.exists() {
            eprintln!("corpus not found; skipped");
            return None;
        }
        let file = CorpusFile::load(&root, &path).unwrap();
        let at = file.parts.iter().position(|p| p.shader_index == 211)?;
        Some((file, at))
    }

    #[test]
    fn samples_are_the_same_for_the_same_seed_and_index() {
        let Some((file, at)) = marx() else { return };
        let (a, b) = (file.parts[at].inputs(9), file.parts[at].inputs(9));
        let (x, y) = (a.sample(3), b.sample(3));
        assert_eq!(x.view, y.view);
        assert_eq!(x.dynamic, y.dynamic);
        assert_eq!(x.attrs, y.attrs);
        assert_ne!(x.dynamic, a.sample(4).dynamic);
    }

    /// The game's half against itself passes; against a copy whose clip x is off by 1e-3 of
    /// its value it fails on that output only.
    #[test]
    fn compare_passes_a_half_against_itself_and_catches_a_perturbed_copy() {
        let Some((file, at)) = marx() else { return };
        let part = &file.parts[at];
        let m = Machine::new(file.vertex(part).unwrap(), Kind::Vertex).unwrap();
        let inputs = part.inputs(4);
        let game = |i: &dyn ir::Inputs| m.run(i).unwrap();
        let same = compare(&inputs, &game, &game, 32);
        assert!(same.ok(), "{same:?}");
        let off = |i: &dyn ir::Inputs| {
            let mut r = m.run(i).unwrap();
            if let Some(w) = r.outputs.get_mut(&Output::Position(0)) {
                *w = (f32::from_bits(*w) * 1.001 + 1e-3).to_bits();
            }
            r
        };
        let c = compare(&inputs, &game, &off, 32);
        assert!(!c.ok());
        assert_eq!(c.worst().map(|w| w.0), Some(Output::Position(0)));
        assert!(c
            .per_output
            .iter()
            .all(|(o, e)| (e.failures > 0) == (*o == Output::Position(0))));
    }
}
