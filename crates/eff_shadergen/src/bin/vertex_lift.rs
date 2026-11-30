//! `vertex_lift all`: lift every distinct corpus vertex half and count failures by reason.
//! `vertex_lift <file> <program>` / `vertex_lift hash <inst hash>`: print one part's lifted
//! vertex half (live-particle path).
//!
//! Environment: `FULL=1` keeps the cull exits; `CONSTS="16:0x28=0.5,9:0x50=0x10"` folds those
//! constant words; `GEN=1` prints the generated half for the part's settings instead;
//! `EVAL=i` appends each named value on harness sample `i`.
use eff_shadergen::harness::{self, CorpusFile};
use eff_shadergen::vertex::{self, lift, print};
use std::collections::{BTreeMap, HashSet};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let names = print::Names::load();
    let root = harness::corpus_root();
    if a.get(1).map(String::as_str) == Some("all") {
        let mut seen = HashSet::new();
        let mut fails: BTreeMap<String, (usize, String)> = BTreeMap::new();
        let (mut n, mut ok) = (0, 0);
        for path in harness::corpus_files(&root) {
            let Ok(file) = CorpusFile::load(&root, &path) else {
                continue;
            };
            for part in &file.parts {
                let Some(vs) = file.vertex(part) else {
                    continue;
                };
                if !seen.insert(harness::instruction_key(vs)) {
                    continue;
                }
                n += 1;
                match lift::lift(vs) {
                    Ok(_) => ok += 1,
                    Err(e) => {
                        let k = e.split(" (at").next().unwrap().to_string();
                        let k = if k.starts_with("unknown") {
                            "unknown".into()
                        } else {
                            k
                        };
                        let ent = fails
                            .entry(k)
                            .or_insert((0, format!("{} {} {}", file.rel, part.shader_index, e)));
                        ent.0 += 1;
                    }
                }
            }
        }
        println!("halves {n} lifted {ok}");
        for (k, (c, ex)) in fails {
            println!("{c:6} {k}   e.g. {ex}");
        }
        return;
    }
    let want_hash = if a[1] == "hash" {
        Some(u64::from_str_radix(&a[2], 16).unwrap())
    } else {
        None
    };
    let files: Vec<std::path::PathBuf> = if want_hash.is_some() {
        harness::corpus_files(&root)
    } else {
        vec![root.join(&a[1])]
    };
    let prog: Option<i32> = if want_hash.is_some() {
        None
    } else {
        Some(a[2].parse().unwrap())
    };
    let mut consts = BTreeMap::new();
    if let Ok(c) = std::env::var("CONSTS") {
        for kv in c.split(',') {
            let (k, v) = kv.split_once('=').unwrap();
            let (b, o) = k.split_once(':').unwrap();
            let o = u32::from_str_radix(o.trim_start_matches("0x"), 16).unwrap();
            let w = if let Some(h) = v.strip_prefix("0x") {
                u32::from_str_radix(h, 16).unwrap()
            } else {
                v.parse::<f32>().unwrap().to_bits()
            };
            consts.insert((b.parse::<u8>().unwrap(), o), w);
        }
    }
    let eval: Option<usize> = std::env::var("EVAL").ok().map(|s| s.parse().unwrap());
    for path in files {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        for part in &file.parts {
            let (Some(vs), Some(fs)) = (file.vertex(part), file.pixel(part)) else {
                continue;
            };
            if let Some(h) = want_hash {
                if harness::instruction_key(vs) != h {
                    continue;
                }
            } else if Some(part.shader_index) != prog {
                continue;
            }
            println!(
                "# {} prog {} part {}/{} inst {:016x}",
                file.rel,
                part.shader_index,
                part.set,
                part.index,
                harness::instruction_key(vs)
            );
            println!(
                "# in {:?}",
                vs.reflection
                    .inputs
                    .iter()
                    .map(|b| format!("{}@{}", b.name, b.slot))
                    .collect::<Vec<_>>()
            );
            let inputs = part.inputs(1);
            let sample = eval.map(|i| inputs.sample(i));
            let pert = sample.as_ref().map(|s| {
                let i: &dyn eff_shadergen::ir::Inputs = s;
                vertex::check::Perturbed {
                    inner: i,
                    seed: u64::from(i.cbuf(10, 0x20))
                        ^ (u64::from(i.attr("sysRandomAttr", 0)) << 32),
                }
            });
            let si: Option<&dyn eff_shadergen::ir::Inputs> = if std::env::var("PERTURB").is_ok() {
                pert.as_ref().map(|s| s as &dyn eff_shadergen::ir::Inputs)
            } else {
                sample.as_ref().map(|s| s as &dyn eff_shadergen::ir::Inputs)
            };
            if std::env::var("GEN").is_ok() {
                let magics: Vec<String> = part
                    .raw
                    .attributes
                    .iter()
                    .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
                    .collect();
                let cfg = vertex::Config::from_corpus(&part.raw.data, &magics, vs, fs);
                println!("# {cfg:?}");
                print!("{}", print::print_with(&vertex::generate(&cfg), &names, si));
            } else {
                match lift::lift_opts(vs, std::env::var("FULL").is_err(), &consts) {
                    Ok(p) => print!("{}", print::print_with(&p, &names, si)),
                    Err(e) => println!("lift failed: {e}"),
                }
            }
            return;
        }
    }
}
