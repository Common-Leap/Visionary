//! The compiled settings of a part's vertex half (generator.md 2a/2c), read from its emitter
//! data, and the varying components its pixel half reads.

use eff_wgpu::bnsh::Stage;
use eff_wgpu::maxwell::decode::{decode_program, Op};
use std::collections::BTreeSet;

/// How a key table is compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Keys {
    /// `n` keys (1..=8) interpolated over the particle's life (1 = key 0 only).
    N(u8),
    /// One key picked per particle at random (colour type 3).
    Pick,
}

impl Keys {
    /// The interpolated key count (1 for a pick).
    pub fn count(self) -> u8 {
        match self {
            Keys::N(n) => n,
            Keys::Pick => 1,
        }
    }
}

/// Per texture slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Tex {
    /// The sampler slot is used.
    pub present: bool,
    /// Scroll, scale, rotate or a pattern animation: the UV transform block.
    pub transform: bool,
    /// Texture rotation (TextureAnimK.IsRotate).
    pub rotate: bool,
    /// PatternAnimType (0 none; only zero / non-zero is compiled).
    pub pattern: u8,
    /// TextureAnimK.UvChannel.
    pub channel: u8,
    /// SamplerK.IsSphereMap.
    pub sphere: bool,
    /// SamplerK.IsDensityFixedU / V: the coordinate (mesh, or quad corner) scaled by the
    /// particle's X / Y scale.
    pub density: [bool; 2],
}

/// The compiled settings a vertex half is specialised on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Config {
    pub color0: Keys,
    pub alpha0: Keys,
    pub color1: Keys,
    pub alpha1: Keys,
    pub scale: Keys,
    /// BillboardType (0x8aa): 0 billboard, 1 complex, 2 Y billboard, 3/4 flat XY/XZ,
    /// 5 along motion, 6 flat along motion, 7 ...
    pub billboard: u8,
    /// OffsetType (0x8ac): 0 camera depth, 1 toward the eye, 2 none.
    pub offset: u8,
    /// FollowType (0x753): 0 emitter matrix from the dynamic block, 1/2 per-particle rows.
    pub follow: u8,
    /// CalcType (0x752): 1 GPU-integrated motion.
    pub calc: u8,
    /// IsWorldGravity (0x7f1): GPU gravity is given in world space.
    pub world_gravity: bool,
    /// The particle is a mesh (sysPosAttr) instead of the vertex-id quad.
    pub mesh: bool,
    /// PrimitiveVertexInfoFlags (0x8c4): the mesh's vertex streams (bit 1 normal; a trimmed
    /// quad, IsTriming, has none).
    pub prim_flags: u32,
    /// IsRotateX/Y/Z (0x8b0..): the initial rotation attribute per axis.
    pub rotate: [bool; 3],
    /// RotType (0x8ab).
    pub rot_type: u8,
    /// Fluctuation into alpha / scale / scale Y (0x9e4..0x9e6).
    pub fluct: [bool; 3],
    /// EnableAddScaleY (0x9da): stretch by velocity.
    pub stretch: bool,
    /// IsFresnelAlpha (0x995), IsNearDistAlpha, IsFarDistAlpha.
    pub fresnel: u8,
    pub near_alpha: bool,
    pub far_alpha: bool,
    /// IsSoftParticle (0x994).
    pub soft: u8,
    /// IsDecal (0x998): the pixel half reads the depth buffer at the vertex's screen position.
    pub decal: bool,
    /// ScalingByCameraDistNear/Far, LinkFovyToScale, ConnectPtclScaleAndZOffset, EnableAvoidZFighting.
    pub cam_scale: [bool; 3],
    pub connect_scale_z: bool,
    pub avoid_z: bool,
    /// ChildInheritance colour0/colour1/alpha0/alpha1.
    pub inherit: [bool; 4],
    /// ShaderType (0x908).
    pub shader_type: u8,
    /// CustomShaderIndex (0x924) and CustomShaderFlag (0x928).
    pub custom: u32,
    pub custom_flag: u32,
    /// CustomShaderSwitch (0x930).
    pub custom_switch: u32,
    /// Stripe plugin parts (EP01-04).
    pub stripe: bool,
    /// Area-loop parts (EP04): the particle centre is wrapped by [`crate::stripe::area`].
    pub area_loop: bool,
    pub tex: [Tex; 3],
    /// Pixel combiners (0x8f8, 0x8f9): they decide whether colour 1 / alpha 1 are passed.
    pub color_combiner: u8,
    pub alpha_combiner: u8,
    /// PrimitiveColorInputType / PrimitiveAlphaInputType (0x906, 0x907): whether the pixel half
    /// uses the primitive's vertex colour (colour 1 and alpha 2 leave it out).
    pub prim_color: u8,
    pub prim_alpha: u8,
    /// The varying components the pixel half reads: (location, component).
    pub reads: BTreeSet<(u8, u8)>,
    /// The texture slots the pixel half samples: a slot it never samples gets no coordinate.
    pub samples: [bool; 3],
    /// The part's primitive supplies a vertex colour (sysVertexColor0Attr).
    pub vertex_color: bool,
}

fn u8_at(d: &[u8], o: usize) -> u8 {
    d.get(o).copied().unwrap_or(0)
}
fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .unwrap_or(0)
}

fn color_keys(d: &[u8], ty: usize, count: usize) -> Keys {
    match u8_at(d, ty) {
        0 => Keys::N(1),
        3 => Keys::Pick,
        _ => Keys::N(u32_at(d, count).clamp(1, 8) as u8),
    }
}

/// The texture slots a pixel half samples (texture handle 8 + 2 * slot).
pub fn pixel_samples(fs: &Stage) -> [bool; 3] {
    let mut out = [false; 3];
    for i in decode_program(super::lift::body(fs)) {
        let h = match i.op {
            Op::Texs { handle, .. } | Op::Tmml { handle, .. } => handle,
            _ => continue,
        };
        if let Some(s) = h.checked_sub(8).filter(|h| h % 2 == 0).map(|h| h / 2) {
            if let Some(x) = out.get_mut(s as usize) {
                *x = true;
            }
        }
    }
    out
}

/// The varying components a pixel half reads (`IPA` of generic attributes).
pub fn pixel_reads(fs: &Stage) -> BTreeSet<(u8, u8)> {
    let mut out = BTreeSet::new();
    for i in decode_program(super::lift::body(fs)) {
        if let Op::Ipa { attr, .. } = i.op {
            if (0x80..0x280).contains(&attr) {
                out.insert((((attr - 0x80) / 16) as u8, ((attr - 0x80) % 16 / 4) as u8));
            }
        }
    }
    out
}

impl Config {
    /// The settings of a part: its emitter data (effect_library `binary_data`, v22 layout),
    /// sub-section magics, and the varying components its pixel half reads.
    pub fn from_part(data: &[u8], subsections: &[String], reads: BTreeSet<(u8, u8)>) -> Config {
        let d = data;
        let mut tex = [Tex::default(); 3];
        for (k, t) in tex.iter_mut().enumerate() {
            let s = 0x9f0 + 0x20 * k;
            let a = 0xa50 + 0x10 * k;
            t.present = !d
                .get(s..s + 8)
                .is_some_and(|b| b.iter().all(|x| *x == 0xff));
            t.pattern = u8_at(d, a);
            t.rotate = u8_at(d, a + 2) != 0;
            t.transform =
                u8_at(d, a + 1) != 0 || u8_at(d, a + 3) != 0 || t.rotate || t.pattern != 0;
            t.channel = u8_at(d, a + 8);
            t.sphere = u8_at(d, s + 0xb) != 0;
            t.density = [u8_at(d, s + 0x15) != 0, u8_at(d, s + 0x16) != 0];
        }
        Config {
            color0: color_keys(d, 0x99c, 0x60),
            alpha0: color_keys(d, 0x99e, 0x64),
            color1: color_keys(d, 0x99d, 0x68),
            alpha1: color_keys(d, 0x99f, 0x6c),
            scale: Keys::N(u32_at(d, 0x70).clamp(1, 8) as u8),
            billboard: u8_at(d, 0x8aa),
            offset: u8_at(d, 0x8ac),
            follow: u8_at(d, 0x753),
            calc: u8_at(d, 0x752),
            world_gravity: u8_at(d, 0x7f1) != 0,
            mesh: u32_at(d, 0x8c4) != 0 || u8_at(d, 0x8a9) != 0,
            prim_flags: u32_at(d, 0x8c4),
            rotate: [
                u8_at(d, 0x8b0) != 0,
                u8_at(d, 0x8b1) != 0,
                u8_at(d, 0x8b2) != 0,
            ],
            rot_type: u8_at(d, 0x8ab),
            fluct: [
                u8_at(d, 0x9e4) != 0,
                u8_at(d, 0x9e5) != 0,
                u8_at(d, 0x9e6) != 0,
            ],
            stretch: u8_at(d, 0x9da) != 0,
            fresnel: u8_at(d, 0x995),
            near_alpha: u8_at(d, 0x996) != 0,
            far_alpha: u8_at(d, 0x997) != 0,
            soft: u8_at(d, 0x994),
            decal: u8_at(d, 0x998) != 0,
            cam_scale: [
                u8_at(d, 0x9d8) != 0,
                u8_at(d, 0x9d9) != 0,
                u8_at(d, 0x9db) != 0,
            ],
            connect_scale_z: u8_at(d, 0x8b5) != 0,
            avoid_z: u8_at(d, 0x8b6) != 0,
            inherit: [
                u8_at(d, 0x7dc) != 0,
                u8_at(d, 0x7dd) != 0,
                u8_at(d, 0x7de) != 0,
                u8_at(d, 0x7df) != 0,
            ],
            shader_type: u8_at(d, 0x908),
            custom: u32_at(d, 0x924),
            custom_flag: u32_at(d, 0x928),
            custom_switch: u32_at(d, 0x930),
            stripe: subsections.iter().any(|s| s.starts_with("EP")),
            area_loop: subsections.iter().any(|s| s == "EP04"),
            tex,
            color_combiner: u8_at(d, 0x8f8),
            alpha_combiner: u8_at(d, 0x8f9),
            prim_color: u8_at(d, 0x906),
            prim_alpha: u8_at(d, 0x907),
            reads,
            samples: [0, 1, 2].map(|k| tex[k].present),
            vertex_color: false,
        }
    }

    /// [`Config::from_part`] for a part with game halves at hand: the pixel half gives the
    /// reads and the sampled textures, the vertex half's reflection whether the primitive has
    /// a vertex colour.
    pub fn from_corpus(data: &[u8], subsections: &[String], vs: &Stage, fs: &Stage) -> Config {
        let mut c = Config::from_part(data, subsections, pixel_reads(fs));
        c.samples = pixel_samples(fs);
        c.vertex_color = vs
            .reflection
            .inputs
            .iter()
            .any(|b| b.name == "sysVertexColor0Attr");
        c
    }
}
