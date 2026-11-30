//! `vertex_layout [--where k=v]`: classify every varying component a game vertex half writes
//! (colour 0/1, texture 0/1/2, fade, param, vertex colour, constant, other) from what its
//! lifted expression reads, and compare the per-location classes with the generator's layout.
//! Prints the mismatching (game, generated) layouts by count, with an example part.
use eff_shadergen::harness::{self, CorpusFile};
use eff_shadergen::ir::{Node, Output, Program, Value};
use eff_shadergen::vertex::{self, build::node_operands, config::Config, lift};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn class(
    p: &Program,
    v: Value,
    memo: &mut HashMap<u32, BTreeSet<&'static str>>,
) -> BTreeSet<&'static str> {
    if let Some(s) = memo.get(&v.0) {
        return s.clone();
    }
    let n = &p.nodes[v.0 as usize];
    let mut s = BTreeSet::new();
    match n {
        Node::Cbuf { bank: 10, offset } if *offset < 0x10 => {
            s.insert("C0");
        }
        Node::Cbuf { bank: 10, offset } if (0x10..0x20).contains(offset) => {
            s.insert("C1");
        }
        Node::Cbuf {
            bank: 10,
            offset: 0x30,
        } => {
            s.insert("fade");
        }
        Node::Cbuf { bank: 9, offset } => {
            let o = *offset;
            if (0x2c0..0x310).contains(&o) || (0x110..0x1a0).contains(&o) {
                s.insert("T0");
            } else if (0x310..0x360).contains(&o) || (0x1a0..0x230).contains(&o) {
                s.insert("T1");
            } else if (0x360..0x3b0).contains(&o) || (0x230..0x2c0).contains(&o) {
                s.insert("T2");
            } else if (0x680..0x700).contains(&o) {
                s.insert("param");
            } else if (0x5c8..0x5e0).contains(&o) {
                s.insert("fresnel/dist");
            }
        }
        Node::Attr { name, .. } if name == "sysVertexColor0Attr" => {
            s.insert("vcol");
        }
        Node::Attr { name, .. } if name == "sysTexCoordAttr" => {
            s.insert("tc");
        }
        _ => {}
    }
    for o in node_operands(n) {
        s.extend(class(p, o, memo));
    }
    memo.insert(v.0, s.clone());
    s
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let wh: Vec<(String, String)> = a
        .iter()
        .position(|x| x == "--where")
        .and_then(|i| a.get(i + 1))
        .map(|w| {
            w.split('&')
                .map(|kv| {
                    let (k, v) = kv.split_once('=').unwrap();
                    (k.to_string(), v.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let root = harness::corpus_root();
    let mut tally: BTreeMap<(String, String), (usize, String)> = BTreeMap::new();
    let (mut n, mut same) = (0usize, 0usize);
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        let mut cache: HashMap<usize, Option<Program>> = HashMap::new();
        for part in &file.parts {
            let (Some(vs), Some(fs)) = (file.vertex(part), file.pixel(part)) else {
                continue;
            };
            let reads = vertex::config::pixel_reads(fs);
            let magics: Vec<String> = part
                .raw
                .attributes
                .iter()
                .map(|(m, _)| String::from_utf8_lossy(m).into_owned())
                .collect();
            let cfg = Config::from_corpus(&part.raw.data, &magics, vs, fs);
            if !wh.is_empty() {
                let d = format!("{cfg:?}");
                if !wh.iter().all(|(k, v)| d.contains(&format!("{k}: {v}"))) {
                    continue;
                }
            }
            let Some(p) = cache
                .entry(part.shader_index as usize)
                .or_insert_with(|| lift::lift_with(vs, true).ok())
                .clone()
            else {
                continue;
            };
            let mut memo = HashMap::new();
            let mut locs: BTreeMap<u8, Vec<String>> = BTreeMap::new();
            for (o, v) in &p.outputs {
                if let Output::Varying { location, comp } = o {
                    if !reads.contains(&(*location, *comp)) {
                        continue;
                    }
                    let c = class(&p, *v, &mut memo);
                    let mut c: Vec<&str> = c.into_iter().collect();
                    if c.is_empty() {
                        c.push(
                            if matches!(p.nodes[v.0 as usize], Node::F(_) | Node::I(_)) {
                                "const"
                            } else {
                                "other"
                            },
                        );
                    }
                    locs.entry(*location).or_default().push(format!(
                        "{}:{}",
                        b"xyzw"[*comp as usize] as char,
                        c.join("+")
                    ));
                }
            }
            let game: Vec<String> = locs
                .iter()
                .map(|(l, v)| format!("o{l}[{}]", v.join(" ")))
                .collect();
            let gen: Vec<String> = vertex::gen::layout(&cfg)
                .iter()
                .map(|s| format!("{s:?}"))
                .collect();
            let gl = game.join(" ");
            let ge = gen.join(" ");
            // Compare location count and the classes' order.
            let ok = vertex::gen::layout_matches(
                &cfg,
                &locs
                    .iter()
                    .map(|(l, v)| (*l, v.clone()))
                    .collect::<Vec<_>>(),
            );
            n += 1;
            if ok {
                same += 1;
                continue;
            }
            let e = tally.entry((gl, ge)).or_insert((0, format!("{} prog {} part {}/{} soft {} custom {} shader {} fresnel {} near/far {}{} comb {}/{} mesh {} vcol {}", file.rel, part.shader_index, part.set, part.index, cfg.soft, cfg.custom, cfg.shader_type, cfg.fresnel, u8::from(cfg.near_alpha), u8::from(cfg.far_alpha), cfg.color_combiner, cfg.alpha_combiner, cfg.mesh, cfg.vertex_color)));
            e.0 += 1;
        }
    }
    println!("parts {n}, layout agrees {same}");
    let mut v: Vec<_> = tally.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1 .0));
    for ((g, e), (c, ex)) in v.iter().take(60) {
        println!("{c:6}  game {g}\n        gen  {e}\n        e.g. {ex}");
    }
}
