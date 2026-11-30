//! `vertex_mutate [--every N] [--samples N]`: halves for settings no game half was built for.
//! For every N-th corpus part, change one compiled switch at a time (each billboard type,
//! stretch, every key count 1-8 and the random pick for each table, offset, follow and calc
//! type, rotation, fluctuation, distance alpha, vertex soft particle, camera-distance scale,
//! custom shaders and flags), generate the vertex half, lower it with the backend and run the
//! Maxwell result in `interp` against the generated IR on the part's samples. There is no game
//! half to compare with; this proves the edited halves build and that the lowered code computes
//! what the generator wrote.
use eff_shadergen::backend;
use eff_shadergen::harness::{self, compare_fallible, CorpusFile, Tolerance};
use eff_shadergen::interp::{Kind, Machine};
use eff_shadergen::ir;
use eff_shadergen::vertex::{self, check::config_of, config::Keys, Config};
use std::collections::BTreeMap;

/// A named change to a part's settings.
type Mutation = (String, Box<dyn Fn(&mut Config)>);

fn mutations() -> Vec<Mutation> {
    let mut v: Vec<Mutation> = Vec::new();
    for b in 0..8u8 {
        v.push((format!("billboard {b}"), Box::new(move |c| c.billboard = b)));
    }
    v.push(("stretch on".into(), Box::new(|c| c.stretch = true)));
    v.push(("stretch off".into(), Box::new(|c| c.stretch = false)));
    for t in 0..5usize {
        for n in (1..=8u8).map(Keys::N).chain([Keys::Pick]) {
            if t == 4 && n == Keys::Pick {
                continue;
            }
            let name = ["color0", "alpha0", "color1", "alpha1", "scale"][t];
            if t % 2 == 1 && n == Keys::Pick {
                continue;
            }
            v.push((
                format!("{name} {n:?}"),
                Box::new(move |c| match t {
                    0 => c.color0 = n,
                    1 => c.alpha0 = n,
                    2 => c.color1 = n,
                    3 => c.alpha1 = n,
                    _ => c.scale = n,
                }),
            ));
        }
    }
    for o in 0..3u8 {
        v.push((format!("offset {o}"), Box::new(move |c| c.offset = o)));
        v.push((format!("follow {o}"), Box::new(move |c| c.follow = o)));
    }
    v.push(("calc 1".into(), Box::new(|c| c.calc = 1)));
    v.push(("calc 0".into(), Box::new(|c| c.calc = 0)));
    v.push((
        "rotate z".into(),
        Box::new(|c| c.rotate = [false, false, true]),
    ));
    v.push(("rotate xyz".into(), Box::new(|c| c.rotate = [true; 3])));
    v.push((
        "fluct scale".into(),
        Box::new(|c| c.fluct = [true, true, true]),
    ));
    v.push(("fresnel 1".into(), Box::new(|c| c.fresnel = 1)));
    v.push((
        "fluct scale y".into(),
        Box::new(|c| c.fluct = [false, true, true]),
    ));
    v.push(("offset 3".into(), Box::new(|c| c.offset = 3)));
    v.push(("near alpha".into(), Box::new(|c| c.near_alpha = true)));
    v.push(("far alpha".into(), Box::new(|c| c.far_alpha = true)));
    v.push(("soft 3".into(), Box::new(|c| c.soft = 3)));
    for (name, cs) in [
        ("cam near", [true, false, false]),
        ("cam far", [false, true, false]),
        ("cam near far", [true, true, false]),
        ("cam all", [true, true, true]),
    ] {
        v.push((name.into(), Box::new(move |c| c.cam_scale = cs)));
    }
    v.push(("avoid z".into(), Box::new(|c| c.avoid_z = true)));
    v.push(("connect z".into(), Box::new(|c| c.connect_scale_z = true)));
    v.push((
        "density uv".into(),
        Box::new(|c| c.tex.iter_mut().for_each(|t| t.density = [true; 2])),
    ));
    v.push((
        "sphere map".into(),
        Box::new(|c| c.tex.iter_mut().for_each(|t| t.sphere = true)),
    ));
    v.push((
        "pattern 5".into(),
        Box::new(|c| c.tex.iter_mut().for_each(|t| t.pattern = 5)),
    ));
    for k in [6u32, 7, 8] {
        v.push((
            format!("custom {k}"),
            Box::new(move |c| {
                c.custom = k;
                c.custom_switch = 2;
            }),
        ));
    }
    for f in [0x80u32, 0x100, 0x200, 0x400, 0x783] {
        v.push((
            format!("custom 4 {f:#x}"),
            Box::new(move |c| {
                c.custom = 4;
                c.custom_flag = f;
            }),
        ));
    }
    v
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let opt = |n: &str| {
        a.iter()
            .position(|x| x == n)
            .and_then(|i| a.get(i + 1))
            .cloned()
    };
    let every: usize = opt("--every").map(|s| s.parse().unwrap()).unwrap_or(50);
    let samples: usize = opt("--samples").map(|s| s.parse().unwrap()).unwrap_or(8);
    let root = harness::corpus_root();
    let muts = mutations();
    let mut tally: BTreeMap<String, [usize; 3]> = BTreeMap::new(); // built, lowered+agree, tried
    let mut errors: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut k = 0usize;
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        for part in &file.parts {
            let Some(base) = config_of(&file, part) else {
                continue;
            };
            if base.stripe {
                continue;
            }
            k += 1;
            if !k.is_multiple_of(every) {
                continue;
            }
            let vs = file.vertex(part).unwrap();
            let inputs = part.inputs(7);
            for (name, m) in &muts {
                let mut cfg = base.clone();
                m(&mut cfg);
                let t = tally.entry(name.clone()).or_default();
                t[2] += 1;
                let gen = vertex::generate(&cfg);
                t[0] += 1;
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
                let c = compare_fallible(
                    &inputs,
                    &|i| Ok(ir::eval(&gen, i)),
                    &|i| mach.run(i).map_err(|e| e.to_string()),
                    samples,
                    &Tolerance::default(),
                );
                if c.ok() {
                    t[1] += 1;
                } else {
                    let w = c
                        .worst()
                        .map(|(o, e)| format!("{o:?} {:?}", e.first_failure))
                        .unwrap_or_else(|| {
                            format!("{:?} {:?} {:?}", c.only_a, c.only_b, c.first_error)
                        });
                    errors
                        .entry("lowered differs from IR".into())
                        .or_insert((
                            0,
                            format!("{} prog {} {name}: {w}", file.rel, part.shader_index),
                        ))
                        .0 += 1;
                }
            }
        }
    }
    println!("mutation        built  lowered&agrees  tried");
    let (mut b, mut l, mut n) = (0, 0, 0);
    for (name, t) in &tally {
        println!("{name:16} {:6} {:6} {:6}", t[0], t[1], t[2]);
        b += t[0];
        l += t[1];
        n += t[2];
    }
    println!("total            {b:6} {l:6} {n:6}");
    for (k, (c, ex)) in &errors {
        println!("{c:6} {k}   e.g. {ex}");
    }
}
