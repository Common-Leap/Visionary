//! A generated pixel half against the part's own game half, on the harness's samples.

use super::config::Config;
use crate::harness::{compare_fallible, Comparison, CorpusFile, CorpusPart, Tolerance};
use crate::interp::{Kind, Machine};
use crate::ir;

/// Inputs with the pixel half's float parameters replaced by random plausible values, so blocks
/// whose data is zero or one in the corpus are exercised too: the static block's pixel words
/// (alpha threshold, soft particle, decal, fresnel, refraction / distortion coefficients) and
/// the game-wide block 2 (colour multipliers, clip step).
pub struct Perturbed<'a> {
    pub inner: &'a dyn ir::Inputs,
    pub seed: u64,
}

fn unit(seed: u64, at: u32) -> f32 {
    let mut z = seed ^ (u64::from(at) << 20) ^ 0x9e37_79b9_7f4a_7c15;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}

/// The range a perturbed word of `bank` takes, or `None` to keep it.
pub fn perturb_range(bank: u8, o: u32) -> Option<(f32, f32)> {
    match bank {
        9 => Some(match o {
            0x100 | 0x104 => (-1.0, 1.0),
            0x5c0 | 0x5c4 => (0.0, 2.0),
            0x5c8 => (0.0, 0.4),
            0x5cc => (0.6, 1.0),
            0x5e0 | 0x5e4 => (0.0, 2.0),
            0x5e8 => (0.0, 0.6),
            0x5f4 => (1.0, 60.0),
            0x5f8 => (0.0, 2.0),
            _ => return None,
        }),
        16 => Some(match o {
            0x00..=0x0f | 0x20..=0x2f => (0.5, 1.5),
            0x44 => (-20.0, 20.0),
            0x48 | 0x4c => (0.0, 1.0),
            _ => return None,
        }),
        _ => None,
    }
}

impl ir::Inputs for Perturbed<'_> {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        if let Some((lo, hi)) = perturb_range(bank, offset) {
            let at = offset | u32::from(bank) << 16;
            return (lo + (hi - lo) * unit(self.seed, at)).to_bits();
        }
        self.inner.cbuf(bank, offset)
    }
    fn attr(&self, name: &str, comp: u8) -> u32 {
        self.inner.attr(name, comp)
    }
    fn vertex_id(&self) -> u32 {
        self.inner.vertex_id()
    }
    fn varying(&self, location: u8, comp: u8) -> u32 {
        self.inner.varying(location, comp)
    }
    fn tex(&self, slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        self.inner.tex(slot, u, v, lod)
    }
    fn tex_layer(&self, slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        self.inner.tex_layer(slot, layer, u, v, lod)
    }
    fn lod(&self, slot: u8, u: f32, v: f32) -> f32 {
        self.inner.lod(slot, u, v)
    }
}

/// `inputs`, or `inputs` perturbed with a seed taken from the sample.
pub fn with_inputs<R>(perturb: bool, i: &dyn ir::Inputs, f: &dyn Fn(&dyn ir::Inputs) -> R) -> R {
    if perturb {
        let seed = u64::from(i.cbuf(10, 0x20)) ^ (u64::from(i.varying(0, 0)) << 32);
        f(&Perturbed { inner: i, seed })
    } else {
        f(i)
    }
}

/// The settings of a corpus part.
pub fn config_of(part: &CorpusPart) -> Config {
    let magics: Vec<String> = part
        .raw
        .attributes
        .iter()
        .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
        .collect();
    Config::from_part(&part.raw.data, &magics)
}

/// Compare `program` with `part`'s game pixel half (run by [`crate::interp`]) on `samples`
/// samples (perturbed with `perturb`): every colour component and the kill.
pub fn compare_part(
    file: &CorpusFile,
    part: &CorpusPart,
    program: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    samples: usize,
    perturb: bool,
) -> Option<Comparison> {
    let fs = file.pixel(part)?;
    let game = Machine::new(fs, Kind::Pixel).ok()?;
    let inputs = part.inputs(1);
    Some(compare_fallible(
        &inputs,
        &|i| with_inputs(perturb, i, &|j| game.run(j)).map_err(|e| e.to_string()),
        &|i| with_inputs(perturb, i, program),
        samples,
        &TOLERANCE,
    ))
}

/// Pixel halves have no dead particles: every sample's colour is compared.
pub const TOLERANCE: Tolerance = Tolerance {
    rel: 1e-4,
    abs: 1e-5,
    dead_varyings: true,
};

/// Generate `part`'s pixel half from its settings and compare it with the game's.
pub fn check_part(
    file: &CorpusFile,
    part: &CorpusPart,
    samples: usize,
    perturb: bool,
) -> Option<Comparison> {
    let gen = super::gen::generate(&config_of(part));
    compare_part(file, part, &|i| Ok(ir::eval(&gen, i)), samples, perturb)
}

/// A pixel half's inputs with the varyings a vertex half wrote (the rest of `inner` as is).
pub struct Chained<'a> {
    pub inner: &'a dyn ir::Inputs,
    pub varyings: &'a std::collections::BTreeMap<crate::ir::Output, u32>,
}

impl ir::Inputs for Chained<'_> {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        self.inner.cbuf(bank, offset)
    }
    fn attr(&self, name: &str, comp: u8) -> u32 {
        self.inner.attr(name, comp)
    }
    fn vertex_id(&self) -> u32 {
        self.inner.vertex_id()
    }
    fn varying(&self, location: u8, comp: u8) -> u32 {
        self.varyings
            .get(&crate::ir::Output::Varying { location, comp })
            .copied()
            .unwrap_or(0)
    }
    fn tex(&self, slot: u8, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        self.inner.tex(slot, u, v, lod)
    }
    fn tex_layer(&self, slot: u8, layer: u32, u: f32, v: f32, lod: Option<f32>) -> [f32; 4] {
        self.inner.tex_layer(slot, layer, u, v, lod)
    }
    fn lod(&self, slot: u8, u: f32, v: f32) -> f32 {
        self.inner.lod(slot, u, v)
    }
}

/// Run `vertex` then `pixel` on the varyings it wrote: a whole program on one sample.
pub fn chain(
    i: &dyn ir::Inputs,
    vertex: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    pixel: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
) -> Result<ir::Result, String> {
    let v = vertex(i)?;
    pixel(&Chained {
        inner: i,
        varyings: &v.outputs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness;

    fn file(rel: &str) -> Option<CorpusFile> {
        let root = harness::corpus_root();
        let path = root.join(rel);
        if !path.exists() {
            eprintln!("corpus file {rel} not found; skipped");
            return None;
        }
        Some(CorpusFile::load(&root, &path).unwrap())
    }

    /// Every part of `rel` drawn with program `prog` matches its game pixel half, realistic and
    /// perturbed, and so does the backend's Maxwell for the generated half.
    fn parts_match(rel: &str, prog: i32) {
        let Some(f) = file(rel) else { return };
        let mut n = 0;
        for part in f.parts.iter().filter(|p| p.shader_index == prog) {
            for perturb in [false, true] {
                let c = check_part(&f, part, 24, perturb).unwrap();
                assert!(
                    c.ok(),
                    "{rel} prog {prog} perturb {perturb}: {:?}",
                    c.worst()
                );
            }
            let gen = super::super::generate(&config_of(part));
            let low = crate::backend::lower(&gen, crate::backend::Kind::Pixel).unwrap();
            let st =
                crate::backend::assemble(&low, crate::backend::Kind::Pixel, f.pixel(part).unwrap());
            let m = Machine::new(&st, Kind::Pixel).unwrap();
            let c =
                compare_part(&f, part, &|i| m.run(i).map_err(|e| e.to_string()), 24, true).unwrap();
            assert!(c.ok(), "lowered {rel} prog {prog}: {:?}", c.worst());
            n += 1;
        }
        assert!(n > 0, "{rel} has no part with program {prog}");
    }

    #[test]
    fn a_mip_limited_mesh_half_with_an_alpha_test_matches() {
        parts_match("fighter/mario/ef_mario.eff", 0);
    }

    #[test]
    fn soft_particle_and_decal_depth_fetches_match() {
        parts_match("assist/hebigarasu/ef_hebigarasu.eff", 8);
        parts_match("boss/darz/ef_darz.eff", 173);
    }

    #[test]
    fn refraction_and_distortion_match() {
        parts_match("assist/lioleus/ef_lioleus.eff", 41); // ApplyAlpha, colour term one
        parts_match("assist/wilycapsule/ef_wilycapsule.eff", 83); // by camera distance
        parts_match("assist/lioleus/ef_lioleus.eff", 46); // distortion
    }

    #[test]
    fn per_pixel_fresnel_squared_rgb_and_custom_shaders_match() {
        parts_match("assist/jiro/ef_jiro.eff", 12); // fresnel 2
        parts_match("assist/ghirahim/ef_ghirahim.eff", 5); // IsSquareRgb
        parts_match("assist/jiro/ef_jiro.eff", 7); // custom 8 dissolve
        parts_match("assist/lioleus/ef_lioleus.eff", 1); // custom 4 flag 32 box fade
        parts_match("fighter/daisy/ef_daisy.eff", 100); // custom 4 flag 64 premultiplied
        parts_match("assist/alucard/ef_alucard.eff", 38); // custom 7
        parts_match("fighter/ness/ef_ness.eff", 136); // custom 7 over the frame buffer
        parts_match("boss/masterhand/ef_masterhand.eff", 208); // custom 4 normal map
        parts_match("boss/crazyhand/ef_crazyhand.eff", 143); // custom 4 screen uv
        parts_match("boss/dracula/ef_dracula.eff", 189); // custom 5 offset
        parts_match("assist/lioleus/ef_lioleus.eff", 12); // custom 6 offset
    }

    /// Array textures match, the crossfaded one (item 223) and a distorted one (darz 64), and
    /// for the right reason: the same halves fetching without the layer, or without the
    /// crossfade's second layer, do not match.
    #[test]
    fn array_texture_layers_match_and_matter() {
        parts_match("system/item/ef_item.eff", 223);
        parts_match("boss/darz/ef_darz.eff", 64);
        let Some(f) = file("system/item/ef_item.eff") else {
            return;
        };
        let part = f.parts.iter().find(|p| p.shader_index == 223).unwrap();
        let base = config_of(part);
        assert!(base.tex[0].array && base.tex[0].crossfade);
        for change in [
            |c: &mut Config| c.tex[0].array = false,
            |c: &mut Config| c.tex[0].crossfade = false,
        ] {
            let mut cfg = base.clone();
            change(&mut cfg);
            let gen = super::super::generate(&cfg);
            let c = compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, false).unwrap();
            assert!(!c.ok(), "{cfg:?} matched");
        }
    }

    /// A texture whose colour and alpha terms are both one is never sampled, so its UV takes
    /// no location and every later varying moves up (lioleus 48: colour combiner 0, alpha
    /// input 2).
    #[test]
    fn an_unsampled_texture_passes_no_uv() {
        let Some(f) = file("assist/lioleus/ef_lioleus.eff") else {
            return;
        };
        let part = f.parts.iter().find(|p| p.shader_index == 48).unwrap();
        let c = config_of(part);
        assert!(c.tex[0].present);
        use super::super::Varying::*;
        assert_eq!(
            super::super::layout(&c),
            vec![Color0, Fade, VertexColor, Aux]
        );
        parts_match("assist/lioleus/ef_lioleus.eff", 48);
    }

    /// The paired negative: the same part with one compiled pixel setting changed does not
    /// match, so the comparisons above can fail.
    #[test]
    fn a_changed_pixel_setting_is_caught() {
        let Some(f) = file("fighter/mario/ef_mario.eff") else {
            return;
        };
        let part = f.parts.iter().find(|p| p.shader_index == 0).unwrap();
        let base = config_of(part);
        type Change = Box<dyn Fn(&mut Config)>;
        let changes: Vec<Change> = vec![
            Box::new(|c| c.color_combiner = 3),
            Box::new(|c| c.alpha_combiner = 2),
            Box::new(|c| c.tex[0].alpha_input = 1),
            Box::new(|c| c.tex[0].mip_limit = false),
            Box::new(|c| c.alpha_test = false),
            Box::new(|c| c.prim_alpha_input = 2),
        ];
        for (k, change) in changes.iter().enumerate() {
            let mut cfg = base.clone();
            change(&mut cfg);
            let gen = super::super::generate(&cfg);
            let c = compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, false).unwrap();
            assert!(!c.ok(), "change {k} was not caught");
        }
        // and unchanged it matches
        let gen = super::super::generate(&base);
        assert!(
            compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, false)
                .unwrap()
                .ok()
        );
    }

    /// The implicit level is modelled: a mip-limited fetch and a plain one differ, and the
    /// clamp to level 2 is both reached and not reached over the samples.
    #[test]
    fn the_mip_limit_clamp_is_exercised() {
        let (mut below, mut above) = (0, 0);
        for i in 0..200 {
            let u = i as f32 * 0.013 - 1.0;
            let l = harness::implicit_lod(0, u, 0.3 * u);
            if l < super::super::gen::MIP_LIMIT {
                below += 1;
            } else {
                above += 1;
            }
        }
        assert!(below > 20 && above > 20, "{below} below, {above} above");
    }
}
