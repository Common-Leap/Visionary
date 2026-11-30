//! A generated vertex half against the part's own game half, on the harness's samples.

use super::config::Config;
use crate::harness::{compare_fallible, Comparison, CorpusFile, CorpusPart, Tolerance};
use crate::interp::{Kind, Machine};
use crate::ir::{self, Output};
use std::cell::RefCell;
use std::collections::BTreeSet;

/// Compare `program` with `part`'s game vertex half (run by [`crate::interp`]) on `samples`
/// samples: clip position and every varying component the pixel half reads. Outputs the game
/// leaves unwritten on a sample (dead particles) are not compared.
pub fn compare_part(
    file: &CorpusFile,
    part: &CorpusPart,
    program: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    samples: usize,
) -> Option<Comparison> {
    let (vs, fs) = (file.vertex(part)?, file.pixel(part)?);
    let reads = super::config::pixel_reads(fs);
    let keep: BTreeSet<Output> = reads
        .iter()
        .map(|&(l, c)| Output::Varying {
            location: l,
            comp: c,
        })
        .chain((0..4).map(Output::Position))
        .collect();
    let game = Machine::new(vs, Kind::Vertex).ok()?;
    let written: RefCell<BTreeSet<Output>> = Default::default();
    let inputs = part.inputs(1);
    Some(compare_fallible(
        &inputs,
        &|i| {
            let r = game.run(i).map_err(|e| e.to_string())?;
            let outputs: std::collections::BTreeMap<_, _> = r
                .outputs
                .into_iter()
                .filter(|(o, _)| keep.contains(o))
                .collect();
            *written.borrow_mut() = outputs.keys().copied().collect();
            Ok(ir::Result {
                outputs,
                killed: r.killed,
            })
        },
        &|i| {
            let r = program(i)?;
            Ok(ir::Result {
                outputs: r
                    .outputs
                    .into_iter()
                    .filter(|(o, _)| written.borrow().contains(o))
                    .collect(),
                killed: r.killed,
            })
        },
        samples,
        &Tolerance::default(),
    ))
}

/// Inputs with the part's float parameters (static block) replaced by random plausible values,
/// so blocks whose data is zero in the corpus are exercised too. Structural words (flags, key
/// times and counts, pattern tables, UV repeat and division) are kept.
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

/// The range a perturbed static word takes, or `None` to keep it.
pub fn perturb_range(o: u32) -> Option<(f32, f32)> {
    let key =
        |base: u32| -> Option<u32> { (base..base + 0x80).contains(&o).then(|| (o - base) % 16) };
    Some(match o {
        0x80..=0x93 => return None, // loop rates: 0 or a frame count, kept
        0x94..=0xa7 => (0.0, 1.0),
        0xb0..=0xbb => (-1.0, 1.0),
        0xbc => (0.0, 0.3),
        0xd0 | 0xd4 => (-1.0, 1.0),
        0xd8 => (-5.0, 5.0),
        0xe0 | 0xe4 => (0.0, 1.0),
        0xe8 | 0xec => (5.0, 60.0),
        0xf0 | 0xf4 => (0.0, 1.0),
        0xf8 | 0xfc => (0.0, 30.0),
        0x3b0 => (0.5, 3.0),
        0x5c8 | 0x5d0 | 0x5d8 => (0.0, 0.4),
        0x5cc | 0x5d4 | 0x5dc => (0.6, 1.0),
        0x5f0 => (0.0, 3.0),
        0x710..=0x71b => (0.0, 3.0),
        0x720..=0x72b => (-0.2, 0.2),
        0x730..=0x73b => (0.0, 0.1),
        0x740 => (10.0, 60.0),
        0x744 => (80.0, 200.0),
        _ => {
            for (base, lo, hi) in [
                (0x3c0, 0.0, 2.0),
                (0x440, 0.0, 1.0),
                (0x4c0, 0.0, 2.0),
                (0x540, 0.0, 1.0),
                (0x600, 0.2, 3.0),
                (0x680, 0.0, 1.0),
            ] {
                if let Some(c) = key(base) {
                    return (c < 12).then_some((lo, hi));
                }
            }
            for k in 0..3u32 {
                let b = 0x2c0 + 0x50 * k;
                if (b..b + 0x50).contains(&o) {
                    return match o - b {
                        0x00..=0x07 => Some((-0.05, 0.05)),
                        0x08..=0x0f => Some((-1.0, 1.0)),
                        0x10..=0x17 => Some((0.0, 0.5)),
                        0x18..=0x1f => Some((-0.01, 0.01)),
                        0x20..=0x27 => Some((0.5, 2.0)),
                        0x28..=0x2f => Some((0.0, 0.3)),
                        0x30 => Some((-0.1, 0.1)),
                        0x34 => Some((-3.0, 3.0)),
                        0x38 => Some((0.0, 1.0)),
                        _ => None,
                    };
                }
            }
            return None;
        }
    })
}

impl ir::Inputs for Perturbed<'_> {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        if bank == 9 {
            if let Some((lo, hi)) = perturb_range(offset) {
                return (lo + (hi - lo) * unit(self.seed, offset)).to_bits();
            }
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

/// The settings of a corpus part.
pub fn config_of(file: &CorpusFile, part: &CorpusPart) -> Option<Config> {
    let (vs, fs) = (file.vertex(part)?, file.pixel(part)?);
    let magics: Vec<String> = part
        .raw
        .attributes
        .iter()
        .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
        .collect();
    Some(Config::from_corpus(&part.raw.data, &magics, vs, fs))
}

/// Generate `part`'s vertex half from its settings and compare it with the game's (IR
/// evaluation of the generated program).
pub fn check_part(file: &CorpusFile, part: &CorpusPart, samples: usize) -> Option<Comparison> {
    let cfg = config_of(file, part)?;
    // A plugin part's half is the stripe generator's.
    let gen = match crate::stripe::StripeConfig::from_sections(&part.raw.attributes) {
        Some(s) => crate::stripe::generate(&cfg, &s),
        None => super::gen::generate(&cfg),
    };
    compare_part(file, part, &|i| Ok(ir::eval(&gen, i)), samples)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness;

    /// Every part of `file` drawn with program `prog` matches its game vertex half; with
    /// `lowered`, the backend's Maxwell for the generated half matches too.
    fn parts_match(file: &str, prog: i32, lowered: bool) {
        let root = harness::corpus_root();
        let path = root.join(file);
        if !path.exists() {
            eprintln!("corpus file {file} not found; skipped");
            return;
        }
        let f = CorpusFile::load(&root, &path).unwrap();
        let mut n = 0;
        for part in f.parts.iter().filter(|p| p.shader_index == prog) {
            let c = check_part(&f, part, 24).unwrap();
            assert!(
                c.ok(),
                "{file} prog {prog} part {}/{}: {:?}",
                part.set,
                part.index,
                c.worst()
            );
            if lowered {
                let cfg = config_of(&f, part).unwrap();
                let gen = super::super::gen::generate(&cfg);
                let low = crate::backend::lower(&gen, crate::backend::Kind::Vertex).unwrap();
                let st = crate::backend::assemble(
                    &low,
                    crate::backend::Kind::Vertex,
                    f.vertex(part).unwrap(),
                );
                let m = Machine::new(&st, Kind::Vertex).unwrap();
                let c =
                    compare_part(&f, part, &|i| m.run(i).map_err(|e| e.to_string()), 24).unwrap();
                assert!(c.ok(), "lowered {file} prog {prog}: {:?}", c.worst());
            }
            n += 1;
        }
        assert!(n > 0, "{file} has no part with program {prog}");
    }

    /// The paired negative: the same parts with one compiled setting changed do not match, so
    /// the comparison above can fail.
    #[test]
    fn a_changed_setting_is_caught() {
        let root = harness::corpus_root();
        let path = root.join("assist/cyborg/ef_cyborg.eff");
        if !path.exists() {
            return;
        }
        let f = CorpusFile::load(&root, &path).unwrap();
        let part = f.parts.iter().find(|p| p.shader_index == 3).unwrap();
        let base = config_of(&f, part).unwrap();
        for change in [
            Box::new(|c: &mut Config| c.billboard = 0) as Box<dyn Fn(&mut Config)>,
            Box::new(|c: &mut Config| c.follow = 1),
            Box::new(|c: &mut Config| c.mesh = false),
        ]
        .into_iter()
        .enumerate()
        {
            let (k, change) = change;
            let mut cfg = base.clone();
            change(&mut cfg);
            let gen = super::super::gen::generate(&cfg);
            let c = compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24).unwrap();
            assert!(!c.ok(), "change {k} was not caught");
        }
    }

    #[test]
    fn the_most_common_half_matches_with_eight_scale_keys() {
        parts_match("boss/kiila/ef_kiila.eff", 250, true);
    }

    #[test]
    fn a_vertex_id_quad_billboard_with_a_pattern_table_matches() {
        parts_match("fighter/pickel/ef_pickel.eff", 40, true);
    }

    #[test]
    fn animated_colour_alpha_and_scale_keys_match() {
        // Colour0 3 keys, alpha0 3, colour1 2, scale 2, offset toward the eye.
        parts_match("assist/zero/ef_zero.eff", 18, false);
    }

    #[test]
    fn random_pick_colours_match() {
        parts_match("assist/lioleus/ef_lioleus.eff", 62, false);
    }

    #[test]
    fn every_billboard_type_matches_somewhere() {
        parts_match("assist/cyborg/ef_cyborg.eff", 3, false); // 3, mesh, vertex fresnel
        parts_match("stage/fe_siege/ef_fe_siege.eff", 44, false); // 4
        parts_match("fighter/ryu/ef_ryu.eff", 70, false); // 1, fluctuation
        parts_match("assist/sukapon/ef_sukapon.eff", 3, false); // 5, rotation
        parts_match("fighter/murabito/ef_murabito.eff", 62, false); // 6
        parts_match("campaign/map/ef_map.eff", 466, false); // 7, GPU motion
        parts_match("fighter/richter/ef_richter.eff", 114, false); // 2, distortion param
    }

    #[test]
    fn stretch_with_speed_matches() {
        parts_match("boss/galleom/ef_galleom.eff", 67, false); // along motion, follow 1
        parts_match("stage/demon_dojo/ef_demon_dojo.eff", 35, true); // billboard
    }

    #[test]
    fn gpu_motion_and_fluctuation_match() {
        parts_match("campaign/map/ef_map.eff", 511, false);
        parts_match("fighter/eflame/ef_eflame.eff", 83, false);
    }

    #[test]
    fn custom_shaders_match() {
        parts_match("assist/lioleus/ef_lioleus.eff", 12, true); // 6: world normal
        parts_match("stage/wreckingcrew/ef_wreckingcrew.eff", 2, true); // 4 0x80: normal map
        parts_match("fighter/pickel/ef_pickel.eff", 65, false); // 4 0x100: uv 0 shift
        parts_match("boss/marx/ef_marx.eff", 143, false); // 4 0x200: uv 0 shift
        parts_match("boss/darz/ef_darz.eff", 19, true); // 4 0x400: view normal
        parts_match("boss/crazyhand/ef_crazyhand.eff", 143, false); // 0x400 outside distortion
        parts_match("fighter/ryu/ef_ryu.eff", 190, false); // 7 switch 2: screen
        parts_match("fighter/metaknight/ef_metaknight.eff", 29, false); // 8: alpha 1
        parts_match("system/common/ef_common.eff", 1097, false); // lit, trimmed mesh
        parts_match("fighter/ptrainer/ef_ptrainer.eff", 48, false); // lit, follow 2
    }

    #[test]
    fn distance_alpha_and_vertex_soft_particle_match() {
        parts_match("fighter/demon/ef_demon.eff", 534, false); // near, offset 0
        parts_match("campaign/map/ef_map.eff", 289, false); // far
        parts_match("assist/shiokarazu/ef_shiokarazu.eff", 72, true); // soft 3
        parts_match("assist/shiokarazu/ef_shiokarazu.eff", 96, false); // soft 3, offset 1
        parts_match("fighter/tantan/ef_tantan.eff", 174, false); // offset 3
    }

    #[test]
    fn depth_offset_camera_scale_and_stretch_settings_match() {
        parts_match("fighter/krool/ef_krool.eff", 229, false); // offset grows with scale
        parts_match("boss/darz/ef_darz.eff", 322, false); // avoid z fighting
        parts_match("stage/stgcommon/ef_stgcommon.eff", 19, false); // far camera scale
        parts_match("stage/stgcommon/ef_stgcommon.eff", 0, false); // near + far
        parts_match("fighter/roy/ef_roy.eff", 236, false); // stretch, then camera scale
        parts_match("fighter/koopa/ef_koopa.eff", 80, false); // stretch from the offset
        parts_match("fighter/ptrainer/ef_ptrainer.eff", 29, false); // fluctuation on Y
    }

    #[test]
    fn texture_coordinate_settings_match() {
        parts_match("boss/ganonboss/ef_ganonboss.eff", 55, false); // density fixed, mesh
        parts_match("fighter/trail/ef_trail.eff", 637, false); // density fixed, quad
        parts_match("stage/brave_altar/ef_brave_altar.eff", 84, false); // sphere map, quad
        parts_match("boss/darz/ef_darz.eff", 81, false); // array texture pattern
        parts_match("fighter/dolly/ef_dolly.eff", 432, false); // texture never sampled
        parts_match("fighter/cloud/ef_cloud.eff", 22, false); // vertex colour unused
        parts_match("fighter/edge/ef_edge.eff", 660, false); // alpha 1 not inherited
    }

    /// The paired negative for the custom-shader varyings: without the setting's slots the
    /// same parts do not match.
    #[test]
    fn custom_shader_slots_are_needed() {
        let root = harness::corpus_root();
        for (file, prog, change) in [
            (
                "assist/lioleus/ef_lioleus.eff",
                12,
                Box::new(|c: &mut Config| c.custom = 0) as Box<dyn Fn(&mut Config)>,
            ),
            (
                "stage/wreckingcrew/ef_wreckingcrew.eff",
                2,
                Box::new(|c: &mut Config| c.custom_flag &= !0x80),
            ),
            (
                "fighter/edge/ef_edge.eff",
                660,
                Box::new(|c: &mut Config| c.inherit[1] = true),
            ),
        ] {
            let path = root.join(file);
            if !path.exists() {
                continue;
            }
            let f = CorpusFile::load(&root, &path).unwrap();
            let part = f.parts.iter().find(|p| p.shader_index == prog).unwrap();
            let mut cfg = config_of(&f, part).unwrap();
            change(&mut cfg);
            let gen = super::super::gen::generate(&cfg);
            let c = compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24).unwrap();
            assert!(!c.ok(), "{file} prog {prog}: the change was not caught");
        }
    }

    #[test]
    fn three_textures_and_soft_particle_screen_varying_match() {
        parts_match("fighter/eflame/ef_eflame.eff", 85, false);
        parts_match("assist/ashley/ef_ashley.eff", 1, false);
    }
}
