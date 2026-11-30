//! `pixel_check [--samples N] [--filter SUBSTR] [--where k=v&k=v] [--perturb] [--e2e] [--show K]`:
//! generate every corpus part's pixel half from its own settings and compare it with the part's
//! game pixel half (run by `interp`) on the harness's samples: every colour component and the
//! kill. Prints the share of parts and of distinct pixel halves that match, per switch value,
//! and the first failing output of each failing tuple.
//!
//! - `--perturb`: replace the pixel parameters (static block, block 2) by random values.
//! - `--e2e`: also lower each generated half with the backend and run the Maxwell result.
//! - `--dump`: print each selected part's settings, game listing and generated IR instead
//!   (with `--hash H` to pick a pixel half by instruction hash, `--limit N` halves).
//! - `--layout`: also count parts whose pixel layout differs from the vertex generator's.
use eff_shadergen::harness::{self, compare_fallible, CorpusFile};
use eff_shadergen::interp::{Kind, Machine};
use eff_shadergen::ir::{self, Output};
use eff_shadergen::pixel::{self, check};
use eff_shadergen::{backend, vertex};
use std::collections::{BTreeMap, HashMap, HashSet};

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
        Output::Color(c) => format!("col.{}", b"rgba"[*c as usize & 3] as char),
    }
}

fn compact(s: &str) -> String {
    let mut s = s.to_string();
    for (a, b) in [
        (", ma: FMod { neg: false, abs: false }", ""),
        (", mb: FMod { neg: false, abs: false }", ""),
        (", m: FMod { neg: false, abs: false }", ""),
        ("FMod { neg: true, abs: false }", "neg"),
        ("FMod { neg: false, abs: true }", "abs"),
        ("FMod { neg: true, abs: true }", "negabs"),
        (", neg_b: false", ""),
        (", neg_c: false", ""),
        (", sat: false", ""),
        (", scale: 0", ""),
        (", base: 255", ""),
        (", mul: 255", ""),
        ("Pred { reg: 7, not: false }", "PT"),
        ("IntType { bytes: 4, signed: false }", "u32"),
        ("IntType { bytes: 4, signed: true }", "s32"),
    ] {
        s = s.replace(a, b);
    }
    // name constant words and float immediates
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(at) = rest.find("Imm(") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 4..];
        let end = tail.find(')').unwrap_or(0);
        let v: u32 = tail[..end].parse().unwrap_or(0);
        out.push_str(&format!("Imm({v:#x}={})", f32::from_bits(v)));
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

fn dump(file: &CorpusFile, part: &eff_shadergen::harness::CorpusPart) {
    let fs = file.pixel(part).unwrap();
    let cfg = check::config_of(part);
    println!(
        "=== {} prog {} part {}/{} hash {:016x}",
        file.rel,
        part.shader_index,
        part.set,
        part.index,
        harness::instruction_key(fs)
    );
    println!(
        "  {}",
        cfg.features()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" | ")
    );
    println!("  layout {:?}", pixel::layout(&cfg));
    let lits = fs.literals();
    let words: Vec<String> = lits
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let w = u32::from_le_bytes(*c);
            format!("{w:#x}={}", f32::from_bits(w))
        })
        .collect();
    println!("  c1: {}", words.join(" "));
    let m = Machine::new(fs, Kind::Pixel).unwrap();
    for (inst, _) in m.listing() {
        println!("    {:4x} {}", inst.addr, compact(&format!("{inst}")));
        if matches!(inst.op, eff_wgpu::maxwell::decode::Op::Exit(_)) && inst.guard.is_always() {
            break;
        }
    }
    let gen = pixel::generate(&cfg);
    println!("  generated:");
    print!(
        "{}",
        vertex::print::print(&gen, &vertex::print::Names::load())
    );
    if std::env::var_os("TRACE").is_some() {
        let inputs = part.inputs(1);
        let smp = inputs.sample(0);
        println!("  game trace (sample 0):");
        let _ = m.run_traced(&smp, &mut |st| {
            if st.executed {
                let w: Vec<String> = st
                    .writes
                    .iter()
                    .map(|(r, b)| format!("{r}={}", f32::from_bits(*b)))
                    .collect();
                println!(
                    "    {:4x} {:60} {}",
                    st.addr,
                    compact(&st.text),
                    w.join(" ")
                );
            }
        });
        println!("  generated on sample 0:");
        print!(
            "{}",
            vertex::print::print_with(&gen, &vertex::print::Names::load(), Some(&smp))
        );
    }
    if let Some(c) = check::check_part(file, part, 24, false) {
        println!(
            "  ok={} kills {} only_game={:?} only_gen={:?} err={:?}",
            c.ok(),
            c.kill_mismatches,
            c.only_a.iter().map(out_name).collect::<Vec<_>>(),
            c.only_b.iter().map(out_name).collect::<Vec<_>>(),
            c.first_error
        );
        for (o, e) in &c.per_output {
            if let Some((s, x, y)) = e.first_failure {
                println!(
                    "    {} fails {}/{} sample {s}: game {} gen {}",
                    out_name(o),
                    e.failures,
                    e.compared,
                    f32::from_bits(x),
                    f32::from_bits(y)
                );
            }
        }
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
    let e2e = flag("--e2e");
    let perturb = flag("--perturb");
    let dumping = flag("--dump");
    let check_layout = flag("--layout");
    let samples: usize = opt("--samples").map(|s| s.parse().unwrap()).unwrap_or(24);
    let filter = opt("--filter");
    let only_hash = opt("--hash").map(|h| u64::from_str_radix(&h, 16).unwrap());
    let only_prog: Option<i32> = opt("--prog").map(|s| s.parse().unwrap());
    let limit: usize = opt("--limit").map(|s| s.parse().unwrap()).unwrap_or(3);
    let failing_only = flag("--failing");
    let wh: Vec<(String, String)> = opt("--where")
        .map(|w| {
            w.split('&')
                .map(|kv| {
                    let (k, v) = kv.split_once('=').unwrap();
                    (k.to_string(), v.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let show: usize = opt("--show").map(|s| s.parse().unwrap()).unwrap_or(30);
    let root = harness::corpus_root();

    let mut parts = Tally::default();
    let mut halves: HashMap<u64, bool> = HashMap::new();
    let mut e2e_parts = Tally::default();
    let mut e2e_halves: HashMap<u64, bool> = HashMap::new();
    let mut e2e_errors: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut by_feature: BTreeMap<(String, String), Tally> = BTreeMap::new();
    let mut fail_tuples: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut first_out: BTreeMap<String, usize> = BTreeMap::new();
    let mut layout_diff: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut oracle_errors = 0usize;
    let mut dumped: HashSet<u64> = HashSet::new();
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        if let Some(f) = &filter {
            if !file.rel.contains(f.as_str()) {
                continue;
            }
        }
        let mut machines: HashMap<usize, Result<Machine, String>> = HashMap::new();
        for part in &file.parts {
            let Some(fs) = file.pixel(part) else {
                continue;
            };
            let pi = part.shader_index as usize;
            let h = harness::instruction_key(fs);
            if only_hash.is_some_and(|x| x != h)
                || only_prog.is_some_and(|x| x != part.shader_index)
            {
                continue;
            }
            let cfg = check::config_of(part);
            let feats = cfg.features();
            if !wh
                .iter()
                .all(|(k, v)| feats.iter().any(|(a, b)| a == k && b == v))
            {
                continue;
            }
            if dumping {
                if dumped.len() >= limit || dumped.contains(&h) {
                    continue;
                }
                if failing_only
                    && check::check_part(&file, part, samples, perturb).is_none_or(|c| c.ok())
                {
                    continue;
                }
                dumped.insert(h);
                dump(&file, part);
                continue;
            }
            let m = machines
                .entry(pi)
                .or_insert_with(|| Machine::new(fs, Kind::Pixel).map_err(|e| e.to_string()));
            let Ok(m) = m else {
                oracle_errors += 1;
                continue;
            };
            let gen = pixel::generate(&cfg);
            let inputs = part.inputs(1);
            let game = |i: &dyn ir::Inputs| {
                check::with_inputs(perturb, i, &|j| m.run(j)).map_err(|e| e.to_string())
            };
            let cmp = compare_fallible(
                &inputs,
                &game,
                &|i| Ok(check::with_inputs(perturb, i, &|j| ir::eval(&gen, j))),
                samples,
                &check::TOLERANCE,
            );
            // An unsupported config does not count as matched even where the oracle cannot
            // tell (the interpreter drops an array texture's layer).
            let unsupported = pixel::unsupported(&cfg);
            let ok = cmp.ok() && unsupported.is_none();
            if check_layout {
                let mut vc = vertex::Config::from_part(
                    &part.raw.data,
                    &part
                        .raw
                        .attributes
                        .iter()
                        .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
                        .collect::<Vec<_>>(),
                    Default::default(),
                );
                vc.vertex_color = true;
                let vl: Vec<String> = vertex::gen::layout(&vc)
                    .iter()
                    .map(|s| format!("{s:?}"))
                    .collect();
                let pl: Vec<String> = pixel::layout(&cfg)
                    .iter()
                    .map(|s| format!("{:?}", s.vertex_slot()))
                    .collect();
                if vl != pl {
                    let k = format!("vertex {vl:?} pixel {pl:?}");
                    layout_diff
                        .entry(k)
                        .or_insert((0, format!("{} prog {pi}", file.rel)))
                        .0 += 1;
                }
            }
            if e2e {
                let res = backend::lower(&gen, backend::Kind::Pixel)
                    .map_err(|e| e.to_string())
                    .and_then(|low| {
                        let st = backend::assemble(&low, backend::Kind::Pixel, fs);
                        Machine::new(&st, Kind::Pixel).map_err(|e| format!("interp: {e}"))
                    });
                e2e_parts.all += 1;
                let ok2 = match res {
                    Ok(gm) => {
                        let c2 = compare_fallible(
                            &inputs,
                            &game,
                            &|i| {
                                check::with_inputs(perturb, i, &|j| gm.run(j))
                                    .map_err(|e| e.to_string())
                            },
                            samples,
                            &check::TOLERANCE,
                        );
                        if ok && !c2.ok() {
                            let what = match c2.worst() {
                                Some((o, e)) => {
                                    let (s, x, y) = e.first_failure.unwrap();
                                    format!(
                                        "{} game {} lowered {} (sample {s})",
                                        out_name(&o),
                                        f32::from_bits(x),
                                        f32::from_bits(y)
                                    )
                                }
                                None => format!(
                                    "other: kills {} only {:?}/{:?} err {:?}",
                                    c2.kill_mismatches, c2.only_a, c2.only_b, c2.first_error
                                ),
                            };
                            let k = what.split(' ').next().unwrap_or("").to_string();
                            e2e_errors
                                .entry(format!("mismatch {k}"))
                                .or_insert((0, format!("{} prog {pi}: {what}", file.rel)))
                                .0 += 1;
                        }
                        c2.ok()
                    }
                    Err(e) => {
                        let k: String = e.split(['(', ':']).take(2).collect::<Vec<_>>().join(":");
                        e2e_errors
                            .entry(k)
                            .or_insert((0, format!("{} prog {pi}: {e}", file.rel)))
                            .0 += 1;
                        false
                    }
                };
                let ok2 = ok2 && unsupported.is_none();
                e2e_parts.ok += usize::from(ok2);
                *e2e_halves.entry(h).or_insert(true) &= ok2;
            }
            parts.all += 1;
            parts.ok += usize::from(ok);
            *halves.entry(h).or_insert(true) &= ok;
            for f in &feats {
                let t = by_feature.entry(f.clone()).or_default();
                t.all += 1;
                t.ok += usize::from(ok);
            }
            if !ok {
                let what = if let Some(why) = unsupported {
                    format!("unsupported: {why}")
                } else if let Some((o, e)) = cmp.worst() {
                    let (s, x, y) = e.first_failure.unwrap();
                    format!(
                        "{} game {} gen {} (sample {s}, {} fails)",
                        out_name(&o),
                        f32::from_bits(x),
                        f32::from_bits(y),
                        e.failures
                    )
                } else if cmp.kill_mismatches > 0 {
                    format!("kill {} samples", cmp.kill_mismatches)
                } else if !cmp.only_a.is_empty() {
                    format!(
                        "game-only {:?}",
                        cmp.only_a.iter().map(out_name).collect::<Vec<_>>()
                    )
                } else if !cmp.only_b.is_empty() {
                    format!(
                        "gen-only {:?}",
                        cmp.only_b.iter().map(out_name).collect::<Vec<_>>()
                    )
                } else {
                    format!(
                        "errors {}/{} {:?}",
                        cmp.errors_a, cmp.errors_b, cmp.first_error
                    )
                };
                let key = what.split(' ').next().unwrap_or("").to_string();
                *first_out.entry(key).or_default() += 1;
                let tuple = feats
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                fail_tuples
                    .entry(tuple)
                    .or_insert((
                        0,
                        format!(
                            "{} prog {pi} part {}/{} hash {h:016x}: {what}",
                            file.rel, part.set, part.index
                        ),
                    ))
                    .0 += 1;
            }
        }
    }
    if dumping {
        return;
    }
    let pct = |a: usize, b: usize| 100.0 * a as f64 / b.max(1) as f64;
    let hok = halves.values().filter(|x| **x).count();
    println!(
        "inputs: {}",
        if perturb { "perturbed" } else { "realistic" }
    );
    println!(
        "parts matched {}/{} ({:.1}%), distinct pixel halves matched {hok}/{} ({:.1}%), oracle errors {oracle_errors}",
        parts.ok,
        parts.all,
        pct(parts.ok, parts.all),
        halves.len(),
        pct(hok, halves.len())
    );
    if e2e {
        let hok = e2e_halves.values().filter(|x| **x).count();
        println!(
            "end to end (lowered Maxwell in interp): parts matched {}/{} ({:.1}%), distinct pixel halves matched {hok}/{} ({:.1}%)",
            e2e_parts.ok,
            e2e_parts.all,
            pct(e2e_parts.ok, e2e_parts.all),
            e2e_halves.len(),
            pct(hok, e2e_halves.len())
        );
        let mut v: Vec<_> = e2e_errors.iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
        for (k, (n, ex)) in v.iter().take(15) {
            println!("  {n:6} {k}   e.g. {ex}");
        }
    }
    if check_layout {
        println!("\nlayout differences from the vertex generator:");
        let mut v: Vec<_> = layout_diff.iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
        for (k, (n, ex)) in v.iter().take(15) {
            println!("  {n:6} {k}   e.g. {ex}");
        }
    }
    println!("\nfirst failing output (worst per part):");
    let mut fo: Vec<_> = first_out.into_iter().collect();
    fo.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (k, n) in fo.iter().take(20) {
        println!("  {n:6} {k}");
    }
    println!("\nby switch value (parts ok/all):");
    let mut last = String::new();
    for ((k, v), t) in &by_feature {
        if *k != last {
            println!("  {k}:");
            last = k.clone();
        }
        println!(
            "      {v:>14}  {:6}/{:6} {:5.1}%",
            t.ok,
            t.all,
            pct(t.ok, t.all)
        );
    }
    println!("\nfailing tuples: {} (largest first)", fail_tuples.len());
    let mut ft: Vec<_> = fail_tuples.into_iter().collect();
    ft.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    for (t, (n, ex)) in ft.iter().take(show) {
        println!("  {n:5} {ex}\n        {t}");
    }
}
