//! A generated stripe half against the part's own game half, on the harness's samples.

use super::config::StripeConfig;
use crate::harness::{compare_fallible, Comparison, CorpusFile, CorpusPart, Tolerance};
use crate::interp::{Kind, Machine};
use crate::ir::{self, Output};
use crate::vertex::{self, Config};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// The settings of a stripe corpus part (`None` for a part without an EP section).
pub fn config_of(file: &CorpusFile, part: &CorpusPart) -> Option<(Config, StripeConfig)> {
    let s = StripeConfig::from_sections(&part.raw.attributes)?;
    Some((vertex::check::config_of(file, part)?, s))
}

/// Which inputs a comparison runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Inputs {
    /// The static block's float parameters at random ([`vertex::check::Perturbed`]).
    pub perturb: bool,
    /// The runtime flag bits at random ([`FlagsPerturbed`]).
    pub flags: bool,
}

/// Compare `program` with `part`'s game vertex half (run by [`crate::interp`]) on `samples`
/// samples of `inputs`: clip position and every varying component the pixel half reads.
pub fn compare_part(
    file: &CorpusFile,
    part: &CorpusPart,
    program: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>,
    samples: usize,
    inputs: Inputs,
) -> Option<Comparison> {
    let (vs, fs) = (file.vertex(part)?, file.pixel(part)?);
    let keep: BTreeSet<Output> = vertex::config::pixel_reads(fs)
        .iter()
        .map(|&(l, c)| Output::Varying {
            location: l,
            comp: c,
        })
        .chain((0..4).map(Output::Position))
        .collect();
    let game = Machine::new(vs, Kind::Vertex).ok()?;
    let written: RefCell<BTreeSet<Output>> = Default::default();
    let with = |i: &dyn ir::Inputs, f: &dyn Fn(&dyn ir::Inputs) -> Result<ir::Result, String>| {
        let seed = u64::from(i.cbuf(10, 0x20)) ^ (u64::from(i.cbuf(12, 0x00)) << 32);
        let p = vertex::check::Perturbed { inner: i, seed };
        let i: &dyn ir::Inputs = if inputs.perturb { &p } else { i };
        if inputs.flags {
            f(&FlagsPerturbed { inner: i, seed })
        } else {
            f(i)
        }
    };
    Some(compare_fallible(
        &part.inputs(1),
        &|i| {
            let r = with(i, &|j| game.run(j).map_err(|e| e.to_string()))?;
            let outputs: BTreeMap<_, _> = r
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
            let r = with(i, program)?;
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

/// Generate `part`'s stripe half from its settings and compare it with the game's (IR
/// evaluation of the generated program) on the part's own inputs.
pub fn check_part(file: &CorpusFile, part: &CorpusPart, samples: usize) -> Option<Comparison> {
    let (c, s) = config_of(file, part)?;
    let gen = super::generate(&c, &s);
    compare_part(
        file,
        part,
        &|i| Ok(ir::eval(&gen, i)),
        samples,
        Inputs::default(),
    )
}

/// The Flags1 bits a stripe half tests at run time: pattern types (0x10..0x8000), random
/// flips (0x80000..0x1000000), pattern random starts (0x2000000..0x8000000), depth offset
/// (0x20000000) and offset toward the eye (0x40000000).
pub const RUNTIME_FLAGS: u32 = 0x6ff8_fff0;

/// Inputs with the runtime flag words (static Flags1 under [`RUNTIME_FLAGS`], Flags2 bit 0)
/// set at random, so code paths every corpus part leaves off are exercised too.
pub struct FlagsPerturbed<'a> {
    pub inner: &'a dyn ir::Inputs,
    pub seed: u64,
}

impl ir::Inputs for FlagsPerturbed<'_> {
    fn cbuf(&self, bank: u8, offset: u32) -> u32 {
        let w = self.inner.cbuf(bank, offset);
        let mut z = self.seed ^ 0x2545_f491_4f6c_dd1d;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        match (bank, offset) {
            (9, 0x50) => (w & !RUNTIME_FLAGS) | (z as u32 & RUNTIME_FLAGS),
            (9, 0x54) => (w & !1) | ((z >> 32) as u32 & 1),
            _ => w,
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness;

    fn load(file: &str) -> Option<CorpusFile> {
        let root = harness::corpus_root();
        let path = root.join(file);
        if !path.exists() {
            eprintln!("corpus file {file} not found; skipped");
            return None;
        }
        Some(CorpusFile::load(&root, &path).unwrap())
    }

    /// Every part of `file` drawn with program `prog` matches its game vertex half on its own,
    /// perturbed and random-flag inputs; with `lowered`, the backend's Maxwell for the
    /// generated half matches too.
    fn parts_match(file: &str, prog: i32, lowered: bool) {
        let Some(f) = load(file) else { return };
        let mut n = 0;
        for part in f.parts.iter().filter(|p| p.shader_index == prog) {
            let (c, s) = config_of(&f, part).unwrap();
            let gen = super::super::generate(&c, &s);
            let low = lowered.then(|| {
                let low = crate::backend::lower(&gen, crate::backend::Kind::Vertex).unwrap();
                let st = crate::backend::assemble(
                    &low,
                    crate::backend::Kind::Vertex,
                    f.vertex(part).unwrap(),
                );
                Machine::new(&st, Kind::Vertex).unwrap()
            });
            for inputs in [
                Inputs::default(),
                Inputs {
                    perturb: true,
                    flags: true,
                },
            ] {
                let c = compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, inputs).unwrap();
                assert!(
                    c.ok(),
                    "{file} prog {prog} part {}/{} {inputs:?}: {:?}",
                    part.set,
                    part.index,
                    c.worst()
                );
                if let Some(m) = &low {
                    let run = |i: &dyn ir::Inputs| m.run(i).map_err(|e| e.to_string());
                    let c = compare_part(&f, part, &run, 24, inputs).unwrap();
                    assert!(
                        c.ok(),
                        "lowered {file} prog {prog} {inputs:?}: {:?}",
                        c.worst()
                    );
                }
            }
            n += 1;
        }
        assert!(n > 0, "{file} has no part with program {prog}");
    }

    #[test]
    fn every_stripe_shape_matches() {
        parts_match("fighter/lucas/ef_lucas.eff", 35, true); // EP01 camera axis
        parts_match("fighter/rosetta/ef_rosetta.eff", 165, false); // EP01 shape 2
        parts_match("fighter/rosetta/ef_rosetta.eff", 252, false); // EP02
        parts_match("fighter/link/ef_link.eff", 8, true); // EP03 0, toward the eye
        parts_match("fighter/younglink/ef_younglink.eff", 52, false); // EP03 1
        parts_match("fighter/falco/ef_falco.eff", 92, false); // EP03 2
        parts_match("enemy/metalface/ef_metalface.eff", 33, true); // EP03 3, the acos blend
        parts_match("fighter/miigunner/ef_miigunner.eff", 390, false); // emitter space
    }

    #[test]
    fn stripe_texture_transforms_and_patterns_match() {
        parts_match("fighter/edge/ef_edge.eff", 627, false); // two rotating transforms
        parts_match("system/item/ef_item.eff", 893, true); // EP01 texture 1 pattern
        parts_match("fighter/jack/ef_jack.eff", 45, false); // EP03 patterns, custom 8
        parts_match("system/item/ef_item.eff", 337, false); // array pattern
        parts_match("assist/wilycapsule/ef_wilycapsule.eff", 14, false); // EP01 random index
    }

    #[test]
    fn stripe_fresnel_distance_alpha_and_normal_mapping_match() {
        parts_match("boss/darz/ef_darz.eff", 199, false); // fresnel 1
        parts_match("fighter/cloud/ef_cloud.eff", 380, true); // fresnel 2
        parts_match("fighter/inkling/ef_inkling.eff", 190, false); // near distance alpha
        parts_match("fighter/inkling/ef_inkling.eff", 81, false); // custom 4 normal mapping
    }

    #[test]
    fn area_loop_parts_match() {
        parts_match("fighter/zelda/ef_zelda.eff", 370, true); // the height cut, quads
        parts_match("stage/mg_shadowmoses/ef_mg_shadowmoses.eff", 0, false); // mesh, stretch
        parts_match("stage/mario_pastx/ef_mario_pastx.eff", 0, false); // lit at the new place
                                                                       // The paired negative: the same part without the area loop does not match.
        let Some(f) = load("fighter/zelda/ef_zelda.eff") else {
            return;
        };
        let part = f.parts.iter().find(|p| p.shader_index == 370).unwrap();
        let (mut c, _) = config_of(&f, part).unwrap();
        c.area_loop = false;
        let gen = crate::vertex::generate(&c);
        let cmp =
            compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, Inputs::default()).unwrap();
        assert!(!cmp.ok(), "the area loop is not needed to match");
    }

    /// The paired negative: each changed stripe setting makes the same part fail, on the
    /// inputs where the unchanged settings pass.
    #[test]
    fn a_changed_stripe_setting_is_caught() {
        for (file, prog) in [
            ("fighter/link/ef_link.eff", 8),
            ("fighter/lucas/ef_lucas.eff", 35),
        ] {
            let Some(f) = load(file) else { return };
            let part = f.parts.iter().find(|p| p.shader_index == prog).unwrap();
            let (c, base) = config_of(&f, part).unwrap();
            let inputs = Inputs {
                perturb: true,
                flags: true,
            };
            let run = |s: &StripeConfig, c: &Config| {
                let gen = super::super::generate(c, s);
                compare_part(&f, part, &|i| Ok(ir::eval(&gen, i)), 24, inputs).unwrap()
            };
            assert!(run(&base, &c).ok(), "{file}: the unchanged settings fail");
            let mut changes: Vec<StripeConfig> = (0..4u8)
                .filter(|k| *k != base.shape)
                .map(|shape| StripeConfig { shape, ..base })
                .collect();
            changes.push(StripeConfig {
                local: !base.local,
                ..base
            });
            changes.push(StripeConfig {
                plugin: if base.plugin == super::super::Plugin::Super {
                    super::super::Plugin::Connection
                } else {
                    super::super::Plugin::Super
                },
                ..base
            });
            for s in changes {
                // EP01 shapes 0 and 3 are the same half, and EP01 has no emitter-space flag.
                if s.plugin != super::super::Plugin::Super
                    && (s.local || (s.shape == 3 && base.shape == 0))
                {
                    continue;
                }
                assert!(!run(&s, &c).ok(), "{file}: {s:?} was not caught");
            }
            let mut c2 = c.clone();
            c2.tex[0].transform = !c2.tex[0].transform;
            assert!(
                !run(&base, &c2).ok(),
                "{file}: a texture transform change was not caught"
            );
        }
    }
}
