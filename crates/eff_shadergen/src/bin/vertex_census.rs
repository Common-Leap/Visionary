//! `vertex_census <feature> <field>...`: for corpus parts grouped by emitter fields, how many
//! have a vertex half with `feature`.
//!
//! feature: `c<bank>:<offset>` (the half reads that constant word), `a:<name>` (reads that
//! attribute), `vid` (reads gl_VertexID), `o<loc>.<comp>` (writes that varying).
//! field: `u8:<offset>`, `u32:<offset>`, `f32:<offset>` (emitter data), `nz8:<offset>` (byte != 0),
//! `tex<k>` (texture slot present), `ep` (stripe plugin), `has:<feature>` (another feature).
use eff_shadergen::harness::{self, CorpusFile};
use eff_shadergen::ir::{Node, Output};
use eff_shadergen::vertex::lift;
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn feats(p: &eff_shadergen::ir::Program) -> BTreeSet<String> {
    let mut s = BTreeSet::new();
    for n in &p.nodes {
        match n {
            Node::Cbuf { bank, offset } => {
                s.insert(format!("c{bank}:{offset:#x}"));
            }
            Node::CbufAt { bank, offset, .. } => {
                s.insert(format!("c{bank}:{offset:#x}"));
                s.insert(format!("ldc{bank}:{offset:#x}"));
            }
            Node::Attr { name, .. } => {
                s.insert(format!("a:{name}"));
            }
            Node::VertexId => {
                s.insert("vid".into());
            }
            _ => {}
        }
    }
    for o in p.outputs.keys() {
        if let Output::Varying { location, comp } = o {
            s.insert(format!("o{location}.{}", b"xyzw"[*comp as usize] as char));
        }
    }
    s
}

fn num(s: &str) -> usize {
    usize::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let feature = a[1].clone();
    let fields = a[2..].to_vec();
    let root = harness::corpus_root();
    let mut groups: BTreeMap<String, (usize, usize, BTreeSet<u64>, String)> = BTreeMap::new();
    for path in harness::corpus_files(&root) {
        let Ok(file) = CorpusFile::load(&root, &path) else {
            continue;
        };
        let mut cache: HashMap<usize, Option<BTreeSet<String>>> = HashMap::new();
        for part in &file.parts {
            let Some(vs) = file.vertex(part) else {
                continue;
            };
            let fs = cache
                .entry(part.shader_index as usize)
                .or_insert_with(|| lift::lift(vs).ok().map(|p| feats(&p)));
            let Some(fs) = fs else { continue };
            let d = &part.raw.data;
            let key: Vec<String> = fields
                .iter()
                .map(|f| {
                    let (k, v) = f.split_once(':').unwrap_or((f.as_str(), ""));
                    match k {
                        "u8" => d.get(num(v)).copied().unwrap_or(0).to_string(),
                        "nz8" => u8::from(d.get(num(v)).copied().unwrap_or(0) != 0).to_string(),
                        "u32" => d
                            .get(num(v)..num(v) + 4)
                            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                            .unwrap_or(0)
                            .to_string(),
                        "f32" => d
                            .get(num(v)..num(v) + 4)
                            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                            .unwrap_or(0.0)
                            .to_string(),
                        "tex0" | "tex1" | "tex2" => {
                            let s = 0x9f0 + 0x20 * (k.as_bytes()[3] - b'0') as usize;
                            u8::from(!d[s..s + 8].iter().all(|x| *x == 0xff)).to_string()
                        }
                        "ep" => u8::from(
                            part.raw
                                .attributes
                                .iter()
                                .any(|(m, _)| m.starts_with(b"EP")),
                        )
                        .to_string(),
                        "has" => u8::from(fs.contains(v)).to_string(),
                        _ => panic!("field {f}"),
                    }
                })
                .collect();
            let g = groups
                .entry(key.join(" "))
                .or_insert((0, 0, BTreeSet::new(), String::new()));
            g.0 += 1;
            if fs.contains(&feature) {
                g.1 += 1;
            } else if g.3.is_empty() {
                g.3 = format!("{} {}", file.rel, part.shader_index);
            }
            g.2.insert(harness::instruction_key(vs));
        }
    }
    println!("{feature} by {}", fields.join(" "));
    for (k, (n, h, hs, ex)) in groups {
        println!(
            "{k:>30}: {h:6}/{n:6} parts ({} halves)  {}",
            hs.len(),
            if h < n {
                format!("without e.g. {ex}")
            } else {
                String::new()
            }
        );
    }
}
