//! `pixel_pair [--every N] [--samples N] [--filter SUBSTR] [--mutate]`: whole programs.
//!
//! Default: for every N-th corpus part, generate both halves together from the part's own
//! settings (`rebuild::pair`), lower them, and run the pair (vertex, then pixel on the varyings
//! the vertex half wrote) against the game's own pair: proves the two generators agree on
//! where every varying goes, as the game's halves do.
//!
//! `--mutate`: for every N-th part, edit one pixel setting at a time in the emitter data
//! (combiners, input types, blends, primitive inputs, shader type, soft particle, fresnel,
//! decal, alpha test, mip limit, squared rgb, ApplyAlpha / by camera), ask `rebuild::program`
//! for the program the edit needs, and run the stages it returns, paired with the part's own
//! vertex half where it returns a pixel half only, against the generators' IR for the same
//! edit. Tallies what each edit needed and why a rebuild was refused.
use eff_shadergen::harness::{self, compare_fallible, CorpusFile, Tolerance};
use eff_shadergen::interp::{Kind, Machine};
use eff_shadergen::ir;
use eff_shadergen::pixel::{self, check};
use eff_shadergen::rebuild::{self, Part, Whole};
use eff_shadergen::{archive, backend, vertex};
use eff_wgpu::bnsh;
use std::collections::BTreeMap;

fn to_bnsh(s: &archive::Stage) -> bnsh::Stage {
    let list = |d: &Option<Vec<archive::Binding>>| {
        d.iter()
            .flatten()
            .map(|b| bnsh::Binding {
                name: b.name.clone(),
                slot: b.slot,
            })
            .collect()
    };
    let r = s.reflection.clone().unwrap_or_default();
    bnsh::Stage {
        code: s.code[0x30..].to_vec(),
        control: s.control.clone(),
        reflection: bnsh::Reflection {
            inputs: list(&r.inputs),
            outputs: list(&r.outputs),
            samplers: list(&r.samplers),
            constant_buffers: list(&r.constant_buffers),
        },
        prefix: 0x30,
    }
}

/// Pixel edits as (name, byte offset, value).
fn mutations(c: &pixel::Config) -> Vec<(String, usize, u8)> {
    let mut v = Vec::new();
    for x in 0..4 {
        v.push((format!("color combiner {x}"), 0x8f8, x));
    }
    for x in 0..5 {
        v.push((format!("alpha combiner {x}"), 0x8f9, x));
    }
    for k in 0..3 {
        if !c.tex[k].present {
            continue;
        }
        for x in 0..5 {
            v.push((format!("tex{k} color input {x}"), 0x900 + k, x));
            v.push((format!("tex{k} alpha input {x}"), 0x903 + k, x));
        }
        v.push((format!("tex{k} mip limit"), 0xa04 + 0x20 * k, 1));
        v.push((format!("tex{k} square rgb"), 0xa07 + 0x20 * k, 1));
        if k > 0 {
            for x in 0..3 {
                v.push((format!("tex{k} color blend {x}"), 0x8f9 + k, x));
                v.push((format!("tex{k} alpha blend {x}"), 0x8fc + k, x));
            }
        }
    }
    if c.mesh {
        for x in 0..5 {
            v.push((format!("prim color input {x}"), 0x906, x));
            v.push((format!("prim alpha input {x}"), 0x907, x));
        }
    }
    for x in 0..3 {
        v.push((format!("shader type {x}"), 0x908, x));
    }
    v.push(("apply alpha 0".into(), 0x909, 0));
    v.push(("by camera 1".into(), 0x90a, 1));
    v.push(("soft 2".into(), 0x994, 2));
    v.push(("soft 0".into(), 0x994, 0));
    v.push(("fresnel 2".into(), 0x995, 2));
    v.push(("fresnel 0".into(), 0x995, 0));
    v.push(("decal on".into(), 0x998, 1));
    v.push(("decal off".into(), 0x998, 0));
    v.push(("alpha test off".into(), 0x89c, 0));
    v.push(("alpha test on".into(), 0x89c, 1));
    v
}

#[derive(Default)]
struct Tally {
    ok: usize,
    all: usize,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let flag = |n: &str| a.iter().any(|x| x == n);
    let opt = |n: &str| {
        a.iter()
            .position(|x| x == n)
            .and_then(|i| a.get(i + 1))
            .cloned()
    };
    let every: usize = opt("--every").map(|s| s.parse().unwrap()).unwrap_or(1);
    let samples: usize = opt("--samples").map(|s| s.parse().unwrap()).unwrap_or(24);
    let filter = opt("--filter");
    let mutate = flag("--mutate");
    let debug = flag("--debug");
    let root = harness::corpus_root();
    let tol = Tolerance::default();

    let mut pairs = Tally::default();
    let mut pair_errors: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    let mut per_edit: BTreeMap<String, Tally> = BTreeMap::new();
    let mut refused: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut mismatched: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut n = 0usize;
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        if filter
            .as_ref()
            .is_some_and(|f| !file.rel.contains(f.as_str()))
        {
            continue;
        }
        for part in &file.parts {
            let (Some(prog), Some(vs), Some(fs)) =
                (file.program(part), file.vertex(part), file.pixel(part))
            else {
                continue;
            };
            n += 1;
            if !n.is_multiple_of(every) {
                continue;
            }
            let (Ok(gv), Ok(gp)) = (
                Machine::new(vs, Kind::Vertex),
                Machine::new(fs, Kind::Pixel),
            ) else {
                continue;
            };
            let inputs = part.inputs(1);
            let game_vs = |i: &dyn ir::Inputs| gv.run(i).map_err(|e| e.to_string());
            let game_fs = |i: &dyn ir::Inputs| gp.run(i).map_err(|e| e.to_string());
            let magics: Vec<String> = part
                .raw
                .attributes
                .iter()
                .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
                .collect();
            let where_ = format!(
                "{} prog {} part {}/{}",
                file.rel,
                prog_index(part),
                part.set,
                part.index
            );
            if !mutate {
                let was = vertex::check::config_of(&file, part).unwrap();
                let now = rebuild::edited_vertex(&part.raw.data, &magics, &was);
                let pc = check::config_of(part);
                pairs.all += 1;
                let res = match pixel::unsupported(&pc) {
                    Some(why) => Err(format!("unsupported: {why}")),
                    None => {
                        rebuild::pair(now, rebuild::stripe_of(&part.raw.attributes).as_ref(), &pc)
                    }
                }
                .and_then(|(v, p)| {
                    let lv =
                        backend::lower(&v, backend::Kind::Vertex).map_err(|e| e.to_string())?;
                    let lp = backend::lower(&p, backend::Kind::Pixel).map_err(|e| e.to_string())?;
                    let sv = backend::assemble(&lv, backend::Kind::Vertex, vs);
                    let sp = backend::assemble(&lp, backend::Kind::Pixel, fs);
                    let mv = Machine::new(&sv, Kind::Vertex).map_err(|e| e.to_string())?;
                    let mp = Machine::new(&sp, Kind::Pixel).map_err(|e| e.to_string())?;
                    let ours_vs = |i: &dyn ir::Inputs| mv.run(i).map_err(|e| e.to_string());
                    let ours_fs = |i: &dyn ir::Inputs| mp.run(i).map_err(|e| e.to_string());
                    // A vertex the game sends away (it writes position only) draws no pixel:
                    // such samples are not compared.
                    let culled: std::cell::RefCell<Option<ir::Result>> = Default::default();
                    let reads = eff_shadergen::vertex::config::pixel_reads(fs);
                    let c = compare_fallible(
                        &inputs,
                        &|i| {
                            let v = game_vs(i)?;
                            let r = game_fs(&check::Chained {
                                inner: i,
                                varyings: &v.outputs,
                            })?;
                            let gone = reads.iter().any(|&(location, comp)| {
                                !v.outputs
                                    .contains_key(&ir::Output::Varying { location, comp })
                            });
                            *culled.borrow_mut() = gone.then(|| r.clone());
                            Ok(r)
                        },
                        &|i| match culled.borrow().clone() {
                            Some(r) => Ok(r),
                            None => check::chain(i, &ours_vs, &ours_fs),
                        },
                        samples,
                        &tol,
                    );
                    if !c.ok() && debug {
                        if let Some((o, e)) = c.worst() {
                            let (si, x, y) = e.first_failure.unwrap();
                            let smp = inputs.sample(si);
                            let g = gv.run(&smp).unwrap();
                            let u = mv.run(&smp).unwrap();
                            println!(
                                "{where_} {o:?} sample {si}: game {} ours {}",
                                f32::from_bits(x),
                                f32::from_bits(y)
                            );
                            println!(
                                "  pixel reads {:?}",
                                eff_shadergen::vertex::config::pixel_reads(fs)
                            );
                            println!("  pixel layout {:?}", pixel::layout(&pc));
                            for (k, gw) in &g.outputs {
                                let uw = u.outputs.get(k).copied();
                                println!(
                                    "  {k:?} game {} ours {:?}",
                                    f32::from_bits(*gw),
                                    uw.map(f32::from_bits)
                                );
                            }
                        }
                    }
                    if c.ok() {
                        Ok(())
                    } else {
                        Err(match c.worst() {
                            Some((o, _)) => format!("mismatch {o:?}"),
                            None => {
                                format!("kills {} errors {:?}", c.kill_mismatches, c.first_error)
                            }
                        })
                    }
                });
                match res {
                    Ok(()) => pairs.ok += 1,
                    Err(e) => {
                        // Which half alone already differs from the game's.
                        let v_ok =
                            vertex::check::check_part(&file, part, samples).is_some_and(|c| c.ok());
                        let p_ok =
                            check::check_part(&file, part, samples, false).is_some_and(|c| c.ok());
                        let k: String = format!(
                            "[vertex alone {} pixel alone {}] {}",
                            if v_ok { "ok" } else { "differs" },
                            if p_ok { "ok" } else { "differs" },
                            e.chars().take(48).collect::<String>()
                        );
                        pair_errors.entry(k).or_insert((0, where_.clone())).0 += 1;
                    }
                }
                continue;
            }
            let pc = check::config_of(part);
            for (name, at, value) in mutations(&pc) {
                if part.raw.data.get(at) == Some(&value) {
                    continue;
                }
                let mut edited = part.raw.data.clone();
                edited[at] = value;
                let p = Part {
                    original: &part.raw.data,
                    edited: &edited,
                    subsections: &part.raw.attributes,
                };
                let t = per_edit.entry(name.clone()).or_default();
                t.all += 1;
                let whole = match rebuild::program(&p, prog) {
                    Ok(w) => w,
                    Err(e) => {
                        let k: String = e.split(" (").next().unwrap_or("").to_string();
                        refused
                            .entry(k)
                            .or_insert((0, format!("{where_}: {name}")))
                            .0 += 1;
                        *outcomes.entry("refused".into()).or_default() += 1;
                        continue;
                    }
                };
                let pnow = pixel::Config::from_part(&edited, &magics);
                let pir = pixel::generate(&pnow);
                let pir_fs = |i: &dyn ir::Inputs| Ok(ir::eval(&pir, i));
                let (kind, cmp) = match &whole {
                    Whole::Same => ("same", None),
                    Whole::Vertex(_) => ("vertex", None),
                    Whole::Pixel(sp) => {
                        let mp = Machine::new(&to_bnsh(sp), Kind::Pixel).unwrap();
                        let new_fs = |i: &dyn ir::Inputs| mp.run(i).map_err(|e| e.to_string());
                        let c = compare_fallible(
                            &inputs,
                            &|i| check::chain(i, &game_vs, &pir_fs),
                            &|i| check::chain(i, &game_vs, &new_fs),
                            samples,
                            &tol,
                        );
                        ("pixel", Some(c))
                    }
                    Whole::Both {
                        vertex: sv,
                        pixel: sp,
                    } => {
                        let was = vertex::check::config_of(&file, part).unwrap();
                        let now = rebuild::edited_vertex(&edited, &magics, &was);
                        let (vir, _) = rebuild::pair(
                            now,
                            rebuild::stripe_of(&part.raw.attributes).as_ref(),
                            &pnow,
                        )
                        .unwrap();
                        let vir_vs = |i: &dyn ir::Inputs| Ok(ir::eval(&vir, i));
                        let mv = Machine::new(&to_bnsh(sv), Kind::Vertex).unwrap();
                        let mp = Machine::new(&to_bnsh(sp), Kind::Pixel).unwrap();
                        let new_vs = |i: &dyn ir::Inputs| mv.run(i).map_err(|e| e.to_string());
                        let new_fs = |i: &dyn ir::Inputs| mp.run(i).map_err(|e| e.to_string());
                        let c = compare_fallible(
                            &inputs,
                            &|i| check::chain(i, &vir_vs, &pir_fs),
                            &|i| check::chain(i, &new_vs, &new_fs),
                            samples,
                            &tol,
                        );
                        ("both", Some(c))
                    }
                };
                *outcomes.entry(kind.into()).or_default() += 1;
                match cmp {
                    Some(c) if !c.ok() => {
                        let what = match c.worst() {
                            Some((o, _)) => format!("{o:?}"),
                            None => format!("kills {} err {:?}", c.kill_mismatches, c.first_error),
                        };
                        mismatched
                            .entry(format!("{kind}: {what}"))
                            .or_insert((0, format!("{where_}: {name}")))
                            .0 += 1;
                    }
                    _ => t.ok += 1,
                }
            }
        }
    }
    if !mutate {
        println!(
            "pairs generated together and run against the game's pair: {}/{} ({:.1}%)",
            pairs.ok,
            pairs.all,
            100.0 * pairs.ok as f64 / pairs.all.max(1) as f64
        );
        let mut v: Vec<_> = pair_errors.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
        for (k, (n, ex)) in v.iter().take(20) {
            println!("  {n:6} {k}   e.g. {ex}");
        }
        return;
    }
    println!("edits by what they needed: {outcomes:?}");
    println!("\nrefused (the part's own half is not reproduced yet, or a slot is missing):");
    let mut v: Vec<_> = refused.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    for (k, (n, ex)) in v.iter().take(15) {
        println!("  {n:6} {k}   e.g. {ex}");
    }
    println!("\nrebuilt stages that differ from the generators' IR:");
    let mut v: Vec<_> = mismatched.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    for (k, (n, ex)) in v.iter().take(15) {
        println!("  {n:6} {k}   e.g. {ex}");
    }
    println!("\nper edit (served and matching / tried):");
    for (k, t) in &per_edit {
        println!("  {k:24} {:6}/{:6}", t.ok, t.all);
    }
}

fn prog_index(part: &harness::CorpusPart) -> i32 {
    part.shader_index
}
