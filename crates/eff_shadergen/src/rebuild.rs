//! A part's shader rebuilt for edited settings: the entry points an editor uses.
//!
//! - [`vertex`]: the vertex half for edited vertex settings, paired with the part's own pixel
//!   half.
//! - [`program`]: the whole program for edited vertex and pixel settings: the pixel half, the
//!   vertex half, or both, generated together so the vertex half passes exactly the varyings
//!   the new pixel half reads, at the locations it reads them.
//!
//! The generators only replace a half after they have reproduced that part's own game half,
//! from the settings the part shipped with, on realistic and perturbed inputs. A part they
//! cannot reproduce keeps its own shader, and the caller is told why.

use std::cell::RefCell;
use std::collections::BTreeSet;

use eff_wgpu::{bnsh, ptcl};

use crate::harness::{self, PartInputs, Tolerance};
use crate::interp::{self, Machine};
use crate::ir::{self, Output};
use crate::stripe::{self, StripeConfig};
use crate::vertex::{self, check::Perturbed, config::Keys, Config};
use crate::{archive, backend, pixel};

/// Samples per input kind (realistic, then perturbed parameters) for the reproduction check.
const SAMPLES: usize = 48;

/// A part's settings before and after an edit.
pub struct Part<'a> {
    /// The emitter data the part's program was compiled for (effect_library's v22 data block).
    pub original: &'a [u8],
    /// The emitter data after the edit.
    pub edited: &'a [u8],
    /// The emitter's sub-sections (`EA__`, `CSDP`, `EP01`, ...) by magic, with their data.
    pub subsections: &'a [([u8; 4], Vec<u8>)],
}

/// What an edit needs from the part's shader.
pub enum Rebuild {
    /// No compiled setting changed: the part's own program still fits.
    Same,
    /// The vertex half for the edited settings, to pair with the part's own pixel half.
    Vertex(archive::Stage),
}

fn magics(part: &Part) -> Vec<String> {
    part.subsections
        .iter()
        .map(|(magic, _)| String::from_utf8_lossy(magic).into_owned())
        .collect()
}

/// The compiled settings of `data` for a part drawn with `vs` and `fs`.
fn config(data: &[u8], magics: &[String], vs: &bnsh::Stage, fs: &bnsh::Stage) -> Config {
    Config::from_corpus(data, magics, vs, fs)
}

/// The plugin settings of a part's sub-sections (EP01-EP04), if it draws through a plugin.
pub fn stripe_of(subsections: &[([u8; 4], Vec<u8>)]) -> Option<StripeConfig> {
    StripeConfig::from_sections(subsections)
}

/// The vertex half for `c`: [`stripe::generate`] for a plugin part (the stripe half for
/// EP01-EP03, the area-looped particle half for EP04), [`vertex::generate`] otherwise.
pub fn generate_vertex(c: &Config, stripe: Option<&StripeConfig>) -> ir::Program {
    match stripe {
        Some(s) => stripe::generate(c, s),
        None => vertex::generate(c),
    }
}

/// Whether [`generate_vertex`] reproduces `vs` for `was`: clip position and every varying
/// component the pixel half reads agree on every sample.
fn reproduces(was: &Config, part: &Part, vs: &bnsh::Stage, fs: &bnsh::Stage) -> Result<(), String> {
    let game = Machine::new(vs, interp::Kind::Vertex).map_err(|e| e.to_string())?;
    let ours = generate_vertex(was, stripe_of(part.subsections).as_ref());
    let keep: BTreeSet<Output> = vertex::config::pixel_reads(fs)
        .iter()
        .map(|&(location, comp)| Output::Varying { location, comp })
        .chain((0..4).map(Output::Position))
        .collect();
    let emitter = ptcl::Emitter {
        data: part.original.to_vec(),
        attributes: part.subsections.to_vec(),
        children: Vec::new(),
    };
    let inputs = PartInputs::new(&emitter, 0x5eed);
    for perturb in [None, Some(0x9e37_79b9u64)] {
        // The game leaves some outputs unwritten for dead particles; compare what it writes.
        let written: RefCell<BTreeSet<Output>> = RefCell::default();
        let wrap = |i: &dyn ir::Inputs, f: &dyn Fn(&dyn ir::Inputs) -> ir::Result| match perturb {
            Some(seed) => f(&Perturbed { inner: i, seed }),
            None => f(i),
        };
        let comparison = harness::compare_fallible(
            &inputs,
            &|i| {
                let run = |i: &dyn ir::Inputs| game.run(i).unwrap_or_default();
                let r = wrap(i, &run);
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
                let r = wrap(i, &|i| ir::eval(&ours, i));
                Ok(ir::Result {
                    outputs: r
                        .outputs
                        .into_iter()
                        .filter(|(o, _)| written.borrow().contains(o))
                        .collect(),
                    killed: r.killed,
                })
            },
            SAMPLES,
            &Tolerance::default(),
        );
        if !comparison.ok() {
            return Err(match comparison.worst() {
                Some((output, _)) => {
                    format!("the generator does not reproduce its shader yet ({output:?})")
                }
                None => "the generator does not reproduce its shader yet".into(),
            });
        }
    }
    Ok(())
}

/// The vertex half `part` needs after its edit, drawn with `program` (the part's own).
pub fn vertex(part: &Part, program: &bnsh::Program) -> Result<Rebuild, String> {
    let (Some(vs), Some(fs)) = (
        program.stages[bnsh::STAGE_VERTEX].as_ref(),
        program.stages[bnsh::STAGE_FRAGMENT].as_ref(),
    ) else {
        return Err("its shader has no vertex or pixel half".into());
    };
    let magics = magics(part);
    let was = config(part.original, &magics, vs, fs);
    let mut now = config(part.edited, &magics, vs, fs);
    keep_key_counts(&mut now, &was);
    if was == now {
        return Ok(Rebuild::Same);
    }
    reproduces(&was, part, vs, fs)?;
    Ok(Rebuild::Vertex(lower(
        &generate_vertex(&now, stripe_of(part.subsections).as_ref()),
        backend::Kind::Vertex,
        vs,
    )?))
}

/// Fewer keys than the shader runs through are data: the game fills the rest of a table with
/// copies of its last key. Not down to one: a constant colour is written into key 0 alone, and
/// a shader built for more keys would still run through the old ones.
fn keep_key_counts(now: &mut Config, was: &Config) {
    for (now, was) in [
        (&mut now.color0, was.color0),
        (&mut now.alpha0, was.alpha0),
        (&mut now.color1, was.color1),
        (&mut now.alpha1, was.alpha1),
        (&mut now.scale, was.scale),
    ] {
        if let (Keys::N(fewer), Keys::N(more)) = (*now, was) {
            if (2..more).contains(&fewer) {
                *now = was;
            }
        }
    }
}

/// `program` lowered as a `kind` half and laid out as an archive stage, `template` (the part's
/// own half) giving the control section's hashes.
fn lower(
    program: &ir::Program,
    kind: backend::Kind,
    template: &bnsh::Stage,
) -> Result<archive::Stage, String> {
    let lowered = backend::lower(program, kind)
        .map_err(|e| format!("the new shader could not be compiled: {e}"))?;
    let stage = backend::assemble(&lowered, kind, template);
    let dict = |list: &[bnsh::Binding]| {
        (!list.is_empty()).then(|| {
            list.iter()
                .map(|b| archive::Binding::new(&b.name, b.slot))
                .collect::<Vec<_>>()
        })
    };
    let reflection = archive::Reflection {
        inputs: match kind {
            backend::Kind::Vertex => dict(&stage.reflection.inputs).or(Some(Vec::new())),
            backend::Kind::Pixel => dict(&stage.reflection.inputs),
        },
        outputs: dict(&stage.reflection.outputs),
        samplers: dict(&stage.reflection.samplers),
        constant_buffers: dict(&stage.reflection.constant_buffers),
        storage_buffers: None,
        work_group: [0; 3],
    };
    Ok(archive::Stage {
        code: backend::code_section(&stage),
        control: stage.control.clone(),
        reflection: Some(reflection),
    })
}

/// What an edit needs from the part's whole program.
pub enum Whole {
    /// No compiled setting changed: the part's own program still fits.
    Same,
    /// A new vertex half, to pair with the part's own pixel half.
    Vertex(archive::Stage),
    /// A new pixel half, to pair with the part's own vertex half (it passes every varying the
    /// new half reads, where the new half reads it).
    Pixel(archive::Stage),
    /// Both halves, generated together.
    Both {
        vertex: archive::Stage,
        pixel: archive::Stage,
    },
}

/// Whether [`pixel::generate`] reproduces `fs` for `was`: every colour component and the kill
/// agree on every sample, realistic and with perturbed pixel parameters.
fn pixel_reproduces(was: &pixel::Config, part: &Part, fs: &bnsh::Stage) -> Result<(), String> {
    let game = Machine::new(fs, interp::Kind::Pixel).map_err(|e| e.to_string())?;
    let ours = pixel::generate(was);
    let emitter = ptcl::Emitter {
        data: part.original.to_vec(),
        attributes: part.subsections.to_vec(),
        children: Vec::new(),
    };
    let inputs = PartInputs::new(&emitter, 0x5eed);
    for perturb in [false, true] {
        let comparison = harness::compare_fallible(
            &inputs,
            &|i| pixel::check::with_inputs(perturb, i, &|j| game.run(j)).map_err(|e| e.to_string()),
            &|i| {
                Ok(pixel::check::with_inputs(perturb, i, &|j| {
                    ir::eval(&ours, j)
                }))
            },
            SAMPLES,
            &pixel::check::TOLERANCE,
        );
        if !comparison.ok() {
            return Err(match comparison.worst() {
                Some((output, _)) => {
                    format!("the generator does not reproduce its pixel shader yet ({output:?})")
                }
                None => "the generator does not reproduce its pixel shader yet".into(),
            });
        }
    }
    Ok(())
}

/// The vertex settings of `data` for a part whose own vertex half has `was` (it says whether
/// the primitive has a vertex colour); the pixel-side fields are left for [`pair`].
pub fn edited_vertex(data: &[u8], magics: &[String], was: &Config) -> Config {
    let mut now = Config::from_part(data, magics, BTreeSet::new());
    now.vertex_color = was.vertex_color;
    now
}

/// The texture slots (0..3) `p` samples.
fn sampled(p: &ir::Program) -> [bool; 3] {
    let mut out = [false; 3];
    for n in &p.nodes {
        if let ir::Node::Tex { slot, .. } | ir::Node::TexLod { slot, .. } = n {
            if let Some(x) = out.get_mut(usize::from(*slot)) {
                *x = true;
            }
        }
    }
    out
}

/// The vertex and pixel halves for `now` and `pixel_now`, generated together: the vertex
/// half's `reads` and `samples` come from the pixel half, and every varying is moved from the
/// vertex generator's location to the pixel half's (both name the same slots, each packs its
/// own way). No reproduction check: [`program`] makes it.
pub fn pair(
    mut now: Config,
    stripe: Option<&StripeConfig>,
    pixel_now: &pixel::Config,
) -> Result<(ir::Program, ir::Program), String> {
    let pixel_program = pixel::generate(pixel_now);
    let now = &mut now;
    let pixel_program = &pixel_program;
    now.samples = sampled(pixel_program);
    let vertex_layout = vertex::gen::layout(now);
    let pixel_layout = pixel::layout(pixel_now);
    for slot in &pixel_layout {
        if !vertex_layout.contains(&slot.vertex_slot()) {
            return Err(format!("the vertex shader cannot pass {slot:?} yet"));
        }
    }
    now.reads = pixel::vertex_reads(pixel_now, &vertex_layout);
    let mut program = generate_vertex(now, stripe);
    let outputs = std::mem::take(&mut program.outputs);
    for (output, value) in outputs {
        match output {
            Output::Varying { location, comp } => {
                let slot = vertex_layout[usize::from(location)];
                if let Some(at) = pixel_layout.iter().position(|s| s.vertex_slot() == slot) {
                    program.write(
                        Output::Varying {
                            location: at as u8,
                            comp,
                        },
                        value,
                    );
                }
            }
            other => program.write(other, value),
        }
    }
    let written: BTreeSet<(u8, u8)> = program
        .outputs
        .keys()
        .filter_map(|o| match o {
            Output::Varying { location, comp } => Some((*location, *comp)),
            _ => None,
        })
        .collect();
    if let Some(missing) = pixel::gen::reads(pixel_program)
        .into_iter()
        .find(|r| !written.contains(r))
    {
        return Err(format!(
            "the vertex shader does not write varying {}.{} yet",
            missing.0, missing.1
        ));
    }
    Ok((program, pixel_program.clone()))
}

/// The program `part` needs after its edit, drawn with `program` (the part's own): vertex and
/// pixel settings may both have changed.
pub fn program(part: &Part, program: &bnsh::Program) -> Result<Whole, String> {
    let (Some(vs), Some(fs)) = (
        program.stages[bnsh::STAGE_VERTEX].as_ref(),
        program.stages[bnsh::STAGE_FRAGMENT].as_ref(),
    ) else {
        return Err("its shader has no vertex or pixel half".into());
    };
    let magics = magics(part);
    let pixel_was = pixel::Config::from_part(part.original, &magics);
    let pixel_now = pixel::Config::from_part(part.edited, &magics);
    if pixel_was == pixel_now {
        return Ok(match vertex(part, program)? {
            Rebuild::Same => Whole::Same,
            Rebuild::Vertex(stage) => Whole::Vertex(stage),
        });
    }
    if let Some(why) = pixel::unsupported(&pixel_was).or(pixel::unsupported(&pixel_now)) {
        return Err(format!("the pixel shader generator cannot build {why} yet"));
    }
    pixel_reproduces(&pixel_was, part, fs)?;
    let pixel_program = pixel::generate(&pixel_now);
    let pixel_stage = lower(&pixel_program, backend::Kind::Pixel, fs)?;

    // The vertex settings as the new pixel half sees them.
    let was = config(part.original, &magics, vs, fs);
    let mut now = edited_vertex(part.edited, &magics, &was);
    keep_key_counts(&mut now, &was);

    // The part's own vertex half still fits when no vertex setting changed beyond the
    // combiner and primitive inputs, and the new pixel half reads a subset of what the old one
    // read, in the same layout.
    let mut same = now.clone();
    same.color_combiner = was.color_combiner;
    same.alpha_combiner = was.alpha_combiner;
    same.prim_color = was.prim_color;
    same.prim_alpha = was.prim_alpha;
    same.samples = was.samples;
    same.reads = was.reads.clone();
    // `was.reads` is what the part's own pixel half reads, which is all its vertex half writes:
    // a game half can leave a slot's location in place and skip reading it (a texture input
    // of one folds colour 1 away), where the generated half still reads it.
    let fits = pixel::layout(&pixel_now) == pixel::layout(&pixel_was)
        && pixel::slot_reads(&pixel_now).is_subset(&pixel::slot_reads(&pixel_was))
        && pixel::reads(&pixel_program).is_subset(&was.reads);
    if same == was && fits {
        return Ok(Whole::Pixel(pixel_stage));
    }
    reproduces(&was, part, vs, fs)?;
    let (vertex_program, _) = pair(now, stripe_of(part.subsections).as_ref(), &pixel_now)?;
    Ok(Whole::Both {
        vertex: lower(&vertex_program, backend::Kind::Vertex, vs)?,
        pixel: pixel_stage,
    })
}

/// The edited emitter data with every compiled setting the generator knows of: the part's
/// compiled settings for `data` (for an editor to tell what an edit changes in the shader).
pub fn compiled(
    data: &[u8],
    subsections: &[([u8; 4], Vec<u8>)],
    program: &bnsh::Program,
) -> Option<Config> {
    let vs = program.stages[bnsh::STAGE_VERTEX].as_ref()?;
    let fs = program.stages[bnsh::STAGE_FRAGMENT].as_ref()?;
    let magics: Vec<String> = subsections
        .iter()
        .map(|(magic, _)| String::from_utf8_lossy(magic).into_owned())
        .collect();
    Some(config(data, &magics, vs, fs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A corpus part rebuilt with another billboard type gives a stage that the interpreter runs
    /// and that matches the generator's own program; with no change it asks for nothing.
    #[test]
    fn a_billboard_change_rebuilds_and_no_change_does_not() {
        let root = harness::corpus_root();
        let path = root.join("fighter/mario/ef_mario.eff");
        if !path.exists() {
            eprintln!("corpus missing; skipped");
            return;
        }
        let file = harness::CorpusFile::load(&root, &path).unwrap();
        let mut rebuilt = 0;
        for part in file.parts.iter().take(40) {
            let Some(program) = file.program(part) else {
                continue;
            };
            let original = part.raw.data.clone();
            let subs = part.raw.attributes.clone();
            let same = vertex(
                &Part {
                    original: &original,
                    edited: &original,
                    subsections: &subs,
                },
                program,
            );
            assert!(matches!(same, Ok(Rebuild::Same)));
            let mut edited = original.clone();
            edited[0x8aa] = if edited[0x8aa] == 0 { 5 } else { 0 };
            if let Ok(Rebuild::Vertex(stage)) = vertex(
                &Part {
                    original: &original,
                    edited: &edited,
                    subsections: &subs,
                },
                program,
            ) {
                stage.validate().unwrap();
                rebuilt += 1;
            }
        }
        assert!(
            rebuilt > 20,
            "only {rebuilt} of 40 Mario parts were rebuilt"
        );
    }

    /// Pixel edits on Mario's parts: an alpha test turned off keeps the varying layout and
    /// gives a pixel half alone; soft particle on adds the screen varying and gives both
    /// halves; no edit gives nothing. Every returned stage validates, and the pixel stage's
    /// reflection has the game's shape (no input dictionary).
    #[test]
    fn pixel_edits_rebuild_the_halves_they_need() {
        let root = harness::corpus_root();
        let path = root.join("fighter/mario/ef_mario.eff");
        if !path.exists() {
            eprintln!("corpus missing; skipped");
            return;
        }
        let file = harness::CorpusFile::load(&root, &path).unwrap();
        // The game's pixel stages have no input dictionary either.
        let eff = std::fs::read(&path).unwrap();
        let ptcl = &eff[archive::eff_ptcl_range(&eff).unwrap()];
        let at = archive::ptcl_archives(ptcl).unwrap();
        let game = archive::Archive::read(&ptcl[at.graphics.clone()]).unwrap();
        for p in 0..game.program_count() {
            if let Some(r) = game.stage_reflection(p, bnsh::STAGE_FRAGMENT) {
                assert!(r.inputs.is_none(), "program {p}");
            }
        }
        let (mut pixel_only, mut both) = (0, 0);
        for part in file.parts.iter().take(40) {
            let Some(prog) = file.program(part) else {
                continue;
            };
            let original = part.raw.data.clone();
            let subs = part.raw.attributes.clone();
            let same = program(
                &Part {
                    original: &original,
                    edited: &original,
                    subsections: &subs,
                },
                prog,
            );
            assert!(matches!(same, Ok(Whole::Same)));
            let mut no_test = original.clone();
            no_test[0x89c] = 0;
            if original[0x89c] != 0 {
                if let Ok(w) = program(
                    &Part {
                        original: &original,
                        edited: &no_test,
                        subsections: &subs,
                    },
                    prog,
                ) {
                    let Whole::Pixel(stage) = w else {
                        panic!("an alpha test edit rebuilt more than the pixel half");
                    };
                    stage.validate().unwrap();
                    assert!(stage.reflection.as_ref().unwrap().inputs.is_none());
                    pixel_only += 1;
                }
            }
            let mut soft = original.clone();
            soft[0x994] = 2;
            if original[0x994] != 2 {
                if let Ok(Whole::Both { vertex, pixel }) = program(
                    &Part {
                        original: &original,
                        edited: &soft,
                        subsections: &subs,
                    },
                    prog,
                ) {
                    vertex.validate().unwrap();
                    pixel.validate().unwrap();
                    let samplers = pixel.reflection.as_ref().unwrap().samplers.clone().unwrap();
                    assert!(samplers.iter().any(|b| b.name == "sysDepthBufferTexture"));
                    both += 1;
                }
            }
        }
        assert!(
            pixel_only > 20,
            "only {pixel_only} alpha test edits rebuilt"
        );
        assert!(both > 20, "only {both} soft particle edits rebuilt");
    }

    /// Stripe parts (EP01-EP03) rebuild through the stripe generator: soft particles turned on
    /// give both halves, the vertex half a stripe half that reads the plugin attributes and
    /// writes the screen varying the new pixel half reads.
    #[test]
    fn stripe_parts_rebuild_with_the_stripe_generator() {
        let root = harness::corpus_root();
        let path = root.join("system/item/ef_item.eff");
        if !path.exists() {
            eprintln!("corpus missing; skipped");
            return;
        }
        let file = harness::CorpusFile::load(&root, &path).unwrap();
        let mut both = 0;
        for part in &file.parts {
            let subs = part.raw.attributes.clone();
            if !stripe_of(&subs).is_some_and(|s| s.is_stripe()) {
                continue;
            }
            let Some(prog) = file.program(part) else {
                continue;
            };
            let original = part.raw.data.clone();
            let mut soft = original.clone();
            soft[0x994] = 2;
            if original[0x994] == 2 {
                continue;
            }
            if let Ok(Whole::Both { vertex, pixel }) = program(
                &Part {
                    original: &original,
                    edited: &soft,
                    subsections: &subs,
                },
                prog,
            ) {
                vertex.validate().unwrap();
                pixel.validate().unwrap();
                let inputs = vertex.reflection.as_ref().unwrap().inputs.clone().unwrap();
                assert!(inputs
                    .iter()
                    .any(|b| b.name.starts_with("sysEmitterPluginAttr")));
                both += 1;
            }
        }
        assert!(both > 5, "only {both} stripe parts rebuilt");
    }

    /// A pixel half built alone reads only what the part's own vertex half writes. Mario parts
    /// whose texture colour input is one keep colour 1's location but never read it; turning
    /// their colour process to 3 needs colour 1, so they get both halves. Paired: the same edit
    /// on parts whose own half reads colour 1 is served by a pixel half alone.
    #[test]
    fn a_pixel_half_alone_reads_only_what_the_vertex_half_writes() {
        let root = harness::corpus_root();
        let path = root.join("fighter/mario/ef_mario.eff");
        if !path.exists() {
            eprintln!("corpus missing; skipped");
            return;
        }
        let file = harness::CorpusFile::load(&root, &path).unwrap();
        let (mut alone, mut both) = (0, 0);
        for part in &file.parts {
            let Some(program) = file.program(part) else {
                continue;
            };
            let fs = program.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap();
            let original = part.raw.data.clone();
            let mut edited = original.clone();
            edited[0x8f8] = 3;
            let r = super::program(
                &Part {
                    original: &original,
                    edited: &edited,
                    subsections: &part.raw.attributes,
                },
                program,
            );
            match r {
                Ok(Whole::Pixel(stage)) => {
                    // The lowered half as the game reads it, past the NVN prefix.
                    let ours = bnsh::Stage {
                        code: stage.code[0x30..].to_vec(),
                        control: stage.control.clone(),
                        reflection: Default::default(),
                        prefix: 0x30,
                    };
                    let read = crate::vertex::config::pixel_reads(&ours);
                    assert!(read.is_subset(&crate::vertex::config::pixel_reads(fs)));
                    alone += 1;
                }
                Ok(Whole::Both { .. }) => both += 1,
                _ => {}
            }
        }
        assert!(alone > 5 && both > 5, "pixel alone {alone}, both {both}");
    }
}
