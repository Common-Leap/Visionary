//! `stripe_check [--e2e] [--perturb] [--samples N] [--filter SUBSTR] [--show K] [--mutate]`:
//! generate every plugin corpus part's vertex half (stripes EP01-EP03, area loop EP04) from its
//! own settings and compare it with the part's game vertex half (run by `interp`) on the
//! harness's samples: clip position and every varying component the pixel half reads.
//!
//! `--e2e` also lowers each generated half with the backend and runs the Maxwell result;
//! `--perturb` replaces the static block's float parameters by random plausible values; with
//! `FLAGS=1` in the environment the runtime flag bits (`stripe::check::RUNTIME_FLAGS`, Flags2
//! bit 0) are set at random too.
//! Prints parts matched per plugin and stripe shape, distinct halves matched, and the first
//! failing output of each failing settings tuple.
//!
//! `--mutate [--every N]`: for every N-th stripe part, change one setting at a time (plugin
//! and stripe shape, emitter-space history, each texture's transform / rotation / pattern,
//! array pattern, shader type, colour 1, ink, normal mapping, fresnel, distance alpha, soft
//! particles), generate, lower and run the Maxwell result against the generated IR.
//!
//! `--dump FILE PROG [SAMPLE]` prints the generated half and the lifted game half with each
//! named value on a sample (`PERTURB=1` / `FLAGS=1` for the perturbed inputs);
//! `--bytes LO HI` prints emitter data bytes LO..HI (hex) of every stripe part.
use eff_shadergen::backend;
use eff_shadergen::harness::{self, compare_fallible, Comparison, CorpusFile, Tolerance};
use eff_shadergen::interp::{Kind, Machine};
use eff_shadergen::ir::{self, Output};
use eff_shadergen::stripe::{self, Plugin, StripeConfig};
use eff_shadergen::vertex::{self, Config};
use std::collections::{BTreeMap, HashMap};

#[derive(Default, Clone, Copy)]
struct Tally {
    ok: usize,
    all: usize,
}

fn out_name(o: &Output) -> String {
    match o {
        Output::Position(c) => format!("pos.{}", b"xyzw"[*c as usize & 3] as char),
        Output::Varying { location, comp } => {
            format!("o{location}.{}", b"xyzw"[*comp as usize & 3] as char)
        }
        Output::Color(c) => format!("col{c}"),
    }
}

fn tuple(c: &Config, s: &StripeConfig) -> String {
    let tex: Vec<String> = c
        .tex
        .iter()
        .map(|t| {
            if t.present {
                format!(
                    "{}{}{}",
                    u8::from(t.transform),
                    u8::from(t.rotate),
                    u8::from(t.pattern != 0)
                )
            } else {
                "-".into()
            }
        })
        .collect();
    format!(
        "{:?} shape {} tex {} comb {}/{} st {} custom {}/{} soft {} fresnel {}",
        s.plugin,
        s.shape,
        tex.join(","),
        c.color_combiner,
        c.alpha_combiner,
        c.shader_type,
        c.custom,
        c.custom_flag,
        c.soft,
        c.fresnel
    )
}

/// `inputs`, or `inputs` with the static float parameters perturbed (seeded by the sample),
/// and with `FLAGS` set the runtime flag bits too.
fn with_inputs<R>(perturb: bool, i: &dyn ir::Inputs, f: &dyn Fn(&dyn ir::Inputs) -> R) -> R {
    let seed = u64::from(i.cbuf(10, 0x20)) ^ (u64::from(i.cbuf(12, 0x00)) << 32);
    let flags = std::env::var_os("FLAGS").is_some();
    match (perturb, flags) {
        (false, false) => f(i),
        (true, false) => f(&vertex::check::Perturbed { inner: i, seed }),
        (false, true) => f(&stripe::check::FlagsPerturbed { inner: i, seed }),
        (true, true) => {
            let p = vertex::check::Perturbed { inner: i, seed };
            f(&stripe::check::FlagsPerturbed { inner: &p, seed })
        }
    }
}

fn describe(c: &Comparison) -> String {
    if let Some((o, e)) = c.worst() {
        let (s, x, y) = e.first_failure.unwrap();
        format!(
            "{} game {} gen {} (sample {s}, {} fails)",
            out_name(&o),
            f32::from_bits(x),
            f32::from_bits(y),
            e.failures
        )
    } else if !c.only_a.is_empty() {
        format!(
            "game-only {:?}",
            c.only_a.iter().map(out_name).collect::<Vec<_>>()
        )
    } else if !c.only_b.is_empty() {
        format!(
            "gen-only {:?}",
            c.only_b.iter().map(out_name).collect::<Vec<_>>()
        )
    } else {
        format!("errors {}/{} {:?}", c.errors_a, c.errors_b, c.first_error)
    }
}

/// A named change to a part's settings.
type Mutation = (String, Box<dyn Fn(&mut Config, &mut StripeConfig)>);

fn mutations() -> Vec<Mutation> {
    let mut v: Vec<Mutation> = Vec::new();
    for shape in 0..4u8 {
        v.push((
            format!("EP03 shape {shape}"),
            Box::new(move |_, s| {
                s.plugin = Plugin::Super;
                s.shape = shape;
            }),
        ));
    }
    for shape in 0..4u8 {
        v.push((
            format!("EP01 shape {shape}"),
            Box::new(move |_, s| {
                s.plugin = Plugin::Connection;
                s.shape = shape;
                s.local = false;
            }),
        ));
    }
    v.push((
        "EP03 local".into(),
        Box::new(|_, s| {
            s.plugin = Plugin::Super;
            s.local = true;
        }),
    ));
    for f in [1u8, 2] {
        v.push((format!("fresnel {f}"), Box::new(move |c, _| c.fresnel = f)));
    }
    v.push((
        "near+far alpha".into(),
        Box::new(|c, _| {
            c.near_alpha = true;
            c.far_alpha = true;
        }),
    ));
    v.push((
        "normal mapping".into(),
        Box::new(|c, _| {
            c.custom = 4;
            c.custom_flag = 0x81;
        }),
    ));
    v.push((
        "array pattern".into(),
        Box::new(|c, _| {
            c.tex[0].present = true;
            c.tex[0].transform = true;
            c.tex[0].pattern = 5;
        }),
    ));
    for k in 0..3usize {
        v.push((
            format!("tex{k} plain"),
            Box::new(move |c, _| {
                c.tex[k].present = true;
                c.tex[k].transform = false;
                c.tex[k].rotate = false;
                c.tex[k].pattern = 0;
            }),
        ));
        v.push((
            format!("tex{k} scroll"),
            Box::new(move |c, _| {
                c.tex[k].present = true;
                c.tex[k].transform = true;
            }),
        ));
        v.push((
            format!("tex{k} rotate"),
            Box::new(move |c, _| {
                c.tex[k].present = true;
                c.tex[k].transform = true;
                c.tex[k].rotate = true;
            }),
        ));
        v.push((
            format!("tex{k} pattern"),
            Box::new(move |c, _| {
                c.tex[k].present = true;
                c.tex[k].transform = true;
                c.tex[k].pattern = 1;
            }),
        ));
    }
    v.push((
        "tex1 absent".into(),
        Box::new(|c, _| c.tex[1].present = false),
    ));
    for st in [1u8, 2] {
        v.push((
            format!("shader type {st}"),
            Box::new(move |c, _| c.shader_type = st),
        ));
    }
    v.push(("colour 1".into(), Box::new(|c, _| c.color_combiner = 2)));
    v.push((
        "ink".into(),
        Box::new(|c, _| {
            c.custom = 4;
            c.custom_flag = 1;
        }),
    ));
    v.push(("soft 2".into(), Box::new(|c, _| c.soft = 2)));
    v
}

/// Every varying component a generated half could write, as the reads of a mutated config:
/// a mutated half has no pixel half, so all its components count.
fn read_everything(c: &mut Config) {
    c.reads = (0..12u8)
        .flat_map(|l| (0..4u8).map(move |k| (l, k)))
        .collect();
}

fn mutate(every: usize, samples: usize) {
    let root = harness::corpus_root();
    let muts = mutations();
    let mut tally: BTreeMap<String, [usize; 2]> = BTreeMap::new();
    let mut errors: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut k = 0usize;
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        for part in &file.parts {
            let Some((base_c, base_s)) = stripe::check::config_of(&file, part) else {
                continue;
            };
            k += 1;
            if !k.is_multiple_of(every) {
                continue;
            }
            let vs = file.vertex(part).unwrap();
            let inputs = part.inputs(7);
            for (name, m) in &muts {
                let (mut c, mut s) = (base_c.clone(), base_s);
                m(&mut c, &mut s);
                // An area-loop part keeps its plugin: only its emitter settings change.
                if !base_s.is_stripe() && s != base_s {
                    continue;
                }
                read_everything(&mut c);
                let t = tally.entry(name.clone()).or_default();
                t[1] += 1;
                let gen = stripe::generate(&c, &s);
                let low = match backend::lower(&gen, backend::Kind::Vertex) {
                    Ok(l) => l,
                    Err(e) => {
                        let key = e.to_string().split(':').next().unwrap_or("").to_string();
                        errors
                            .entry(key)
                            .or_insert((
                                0,
                                format!("{} prog {} {name}: {e}", file.rel, part.shader_index),
                            ))
                            .0 += 1;
                        continue;
                    }
                };
                let st = backend::assemble(&low, backend::Kind::Vertex, vs);
                let Ok(mach) = Machine::new(&st, Kind::Vertex) else {
                    errors
                        .entry("interp".into())
                        .or_insert((0, format!("{} {name}", file.rel)))
                        .0 += 1;
                    continue;
                };
                let cmp = compare_fallible(
                    &inputs,
                    &|i| Ok(ir::eval(&gen, i)),
                    &|i| mach.run(i).map_err(|e| e.to_string()),
                    samples,
                    &Tolerance {
                        dead_varyings: true,
                        ..Tolerance::default()
                    },
                );
                if cmp.ok() {
                    t[0] += 1;
                } else {
                    errors
                        .entry(format!("lowered differs from IR ({name})"))
                        .or_insert((
                            0,
                            format!(
                                "{} prog {}: {}",
                                file.rel,
                                part.shader_index,
                                describe(&cmp)
                            ),
                        ))
                        .0 += 1;
                }
            }
        }
    }
    println!("mutation             lowered&agrees  tried");
    let (mut l, mut n) = (0, 0);
    for (name, t) in &tally {
        println!("{name:20} {:6} {:6}", t[0], t[1]);
        l += t[0];
        n += t[1];
    }
    println!("total                {l:6} {n:6}");
    for (k, (c, ex)) in &errors {
        println!("{c:6} {k}   e.g. {ex}");
    }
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
    let samples: usize = opt("--samples").map(|s| s.parse().unwrap()).unwrap_or(24);
    if let Some(at) = a.iter().position(|x| x == "--dump") {
        // --dump FILE PROG [SAMPLE]: the generated half with each named value on a sample.
        let root = harness::corpus_root();
        let file = CorpusFile::load(&root, &root.join(&a[at + 1])).unwrap();
        let prog: i32 = a[at + 2].parse().unwrap();
        let si: usize = a.get(at + 3).and_then(|x| x.parse().ok()).unwrap_or(0);
        let part = file.parts.iter().find(|p| p.shader_index == prog).unwrap();
        let (c, s) = stripe::check::config_of(&file, part).unwrap();
        println!("# {s:?}\n# {c:?}");
        let gen = stripe::generate(&c, &s);
        let inputs = part.inputs(1);
        let sample = inputs.sample(si);
        let names = vertex::print::Names::load();
        let perturb = std::env::var_os("PERTURB").is_some();
        with_inputs(perturb, &sample, &|i| {
            print!("{}", vertex::print::print_with(&gen, &names, Some(i)));
            if let Ok(game) = vertex::lift::lift(file.vertex(part).unwrap()) {
                println!("\n# game");
                print!("{}", vertex::print::print_with(&game, &names, Some(i)));
            }
        });
        return;
    }
    if let Some(at) = a.iter().position(|x| x == "--bytes") {
        // --bytes LO HI: the emitter data bytes LO..HI of every stripe part, with its half.
        let lo = usize::from_str_radix(&a[at + 1], 16).unwrap();
        let hi = usize::from_str_radix(&a[at + 2], 16).unwrap();
        let root = harness::corpus_root();
        for path in harness::corpus_files(&root) {
            let Ok(file) = CorpusFile::load(&root, &path) else {
                continue;
            };
            for part in &file.parts {
                let Some((_, s)) = stripe::check::config_of(&file, part) else {
                    continue;
                };
                let d = &part.raw.data;
                let hex: String = d
                    .get(lo..hi)
                    .unwrap_or(&[])
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                println!(
                    "{:016x} {:?} {hex} {} {}",
                    harness::instruction_key(file.vertex(part).unwrap()),
                    s.plugin,
                    file.rel,
                    part.shader_index
                );
            }
        }
        return;
    }
    if flag("--mutate") {
        let every: usize = opt("--every").map(|s| s.parse().unwrap()).unwrap_or(5);
        mutate(every, samples.min(12));
        return;
    }
    let e2e = flag("--e2e");
    let inputs = stripe::check::Inputs {
        perturb: flag("--perturb"),
        flags: std::env::var_os("FLAGS").is_some(),
    };
    let filter = opt("--filter");
    let show: usize = opt("--show").map(|s| s.parse().unwrap()).unwrap_or(30);
    let verbose = flag("--verbose");
    let root = harness::corpus_root();

    let mut parts: BTreeMap<String, Tally> = BTreeMap::new();
    let mut e2e_parts: BTreeMap<String, Tally> = BTreeMap::new();
    let mut halves: HashMap<u64, bool> = HashMap::new();
    let mut e2e_halves: HashMap<u64, bool> = HashMap::new();
    let mut fail_tuples: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut e2e_fail: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut first_out: BTreeMap<String, usize> = BTreeMap::new();
    let mut oracle_errors = 0usize;
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        if let Some(f) = &filter {
            if !file.rel.contains(f.as_str()) {
                continue;
            }
        }
        for part in &file.parts {
            let Some((c, s)) = stripe::check::config_of(&file, part) else {
                continue;
            };
            let vs = file.vertex(part).unwrap();
            let pi = part.shader_index;
            let gen = stripe::generate(&c, &s);
            let Some(cmp) = stripe::check::compare_part(
                &file,
                part,
                &|i| Ok(ir::eval(&gen, i)),
                samples,
                inputs,
            ) else {
                oracle_errors += 1;
                continue;
            };
            let ok = cmp.ok();
            let key = if s.is_stripe() {
                format!(
                    "{:?} shape {}{}",
                    s.plugin,
                    s.shape,
                    if s.local { " local" } else { "" }
                )
            } else {
                "AreaLoop".to_string()
            };
            let t = parts.entry(key.clone()).or_default();
            t.all += 1;
            t.ok += usize::from(ok);
            let h = harness::instruction_key(vs);
            *halves.entry(h).or_insert(true) &= ok;
            if verbose && !ok {
                println!(
                    "{} prog {pi} part {}/{}: {}",
                    file.rel,
                    part.set,
                    part.index,
                    describe(&cmp)
                );
                for (o, e) in cmp.per_output.iter().filter(|(_, e)| e.failures > 0) {
                    let (s, x, y) = e.first_failure.unwrap();
                    println!(
                        "   {:6} fails {:3}/{:3} max_rel {:.2e} sample {s}: game {} gen {}",
                        out_name(o),
                        e.failures,
                        e.compared,
                        e.max_rel,
                        f32::from_bits(x),
                        f32::from_bits(y)
                    );
                }
            }
            if !ok {
                let what = describe(&cmp);
                *first_out
                    .entry(what.split(' ').next().unwrap_or("").to_string())
                    .or_default() += 1;
                fail_tuples
                    .entry(tuple(&c, &s))
                    .or_insert((
                        0,
                        format!(
                            "{} prog {pi} part {}/{}: {what}",
                            file.rel, part.set, part.index
                        ),
                    ))
                    .0 += 1;
            }
            if e2e {
                let t = e2e_parts.entry(key).or_default();
                t.all += 1;
                let res = backend::lower(&gen, backend::Kind::Vertex)
                    .map_err(|e| e.to_string())
                    .and_then(|low| {
                        let st = backend::assemble(&low, backend::Kind::Vertex, vs);
                        Machine::new(&st, Kind::Vertex).map_err(|e| format!("interp: {e}"))
                    });
                let ok2 = match res {
                    Ok(gm) => {
                        let run = |i: &dyn ir::Inputs| gm.run(i).map_err(|e| e.to_string());
                        let c2 = stripe::check::compare_part(&file, part, &run, samples, inputs)
                            .unwrap();
                        if ok && !c2.ok() {
                            let what = describe(&c2);
                            e2e_fail
                                .entry(format!("mismatch {}", what.split(' ').next().unwrap_or("")))
                                .or_insert((0, format!("{} prog {pi}: {what}", file.rel)))
                                .0 += 1;
                        }
                        c2.ok()
                    }
                    Err(e) => {
                        let k: String = e.split(['(', ':']).take(2).collect::<Vec<_>>().join(":");
                        e2e_fail
                            .entry(k)
                            .or_insert((0, format!("{} prog {pi}: {e}", file.rel)))
                            .0 += 1;
                        false
                    }
                };
                t.ok += usize::from(ok2);
                *e2e_halves.entry(h).or_insert(true) &= ok2;
            }
        }
    }
    let sum = |m: &BTreeMap<String, Tally>| {
        m.values().fold(Tally::default(), |a, t| Tally {
            ok: a.ok + t.ok,
            all: a.all + t.all,
        })
    };
    let pct = |t: Tally| 100.0 * t.ok as f64 / t.all.max(1) as f64;
    let hok = halves.values().filter(|x| **x).count();
    let all = sum(&parts);
    println!(
        "inputs: {}{}",
        if inputs.perturb {
            "perturbed static block"
        } else {
            "part's own"
        },
        if inputs.flags {
            ", random runtime flags"
        } else {
            ""
        }
    );
    println!(
        "IR: plugin parts matched {}/{} ({:.1}%), distinct vertex halves {}/{}, oracle errors {oracle_errors}",
        all.ok,
        all.all,
        pct(all),
        hok,
        halves.len()
    );
    for (k, t) in &parts {
        println!("   {k:24} {:4}/{:4}", t.ok, t.all);
    }
    if e2e {
        let all = sum(&e2e_parts);
        let hok = e2e_halves.values().filter(|x| **x).count();
        println!(
            "lowered Maxwell: plugin parts matched {}/{} ({:.1}%), distinct vertex halves {}/{}",
            all.ok,
            all.all,
            pct(all),
            hok,
            e2e_halves.len()
        );
        for (k, t) in &e2e_parts {
            println!("   {k:24} {:4}/{:4}", t.ok, t.all);
        }
        for (k, (n, ex)) in &e2e_fail {
            println!("  {n:6} {k}   e.g. {ex}");
        }
    }
    println!("\nfirst failing output (worst per part):");
    let mut fo: Vec<_> = first_out.into_iter().collect();
    fo.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (k, n) in fo.iter().take(20) {
        println!("  {n:6} {k}");
    }
    println!("\nfailing tuples: {} (largest first)", fail_tuples.len());
    let mut ft: Vec<_> = fail_tuples.into_iter().collect();
    ft.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    for (t, (n, ex)) in ft.iter().take(show) {
        println!("  {n:5} {ex}\n        {t}");
    }
}
