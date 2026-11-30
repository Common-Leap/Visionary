//! `backend_roundtrip <effect root> [file step]`: for every distinct graphics stage of the corpus,
//! describe its own code as a `backend::Lowered` (instructions, literals, register count, what
//! the code reads and writes) and rebuild the stage with `backend::assemble`, the original as the
//! template. Counts stages whose SPH, set control words, whole code section and reflection come
//! out identical, with examples of the first differences.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use eff_shadergen::backend::{self, Attribute, Kind, Lowered, Summary};
use eff_shadergen::ir::Output;
use eff_wgpu::bnsh::Stage;
use eff_wgpu::maxwell::decode::{decode, Op, Src};

fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out)
        } else if p.extension().is_some_and(|x| x == "eff")
            && !p.file_name().unwrap().to_string_lossy().starts_with('_')
        {
            out.push(p)
        }
    }
}

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// The stage's own code described as a lowering.
fn describe(st: &Stage, kind: Kind) -> Lowered {
    let size = word(&st.control, 0x6f8) as usize;
    let code = st.code[0x50..size].to_vec();
    let s = Summary::of_code(&code);
    let mut banks = BTreeSet::new();
    let mut samplers = BTreeSet::new();
    for (i, w) in code.chunks_exact(8).enumerate() {
        if i % 4 == 0 {
            continue;
        }
        let w = u64::from_le_bytes(w.try_into().unwrap());
        let op = decode(w, 0).op;
        let mut cb = |s: &Src| {
            if let Src::Cbuf { bank, .. } = s {
                banks.insert(*bank);
            }
        };
        use Op::*;
        match &op {
            Mov { s, .. }
            | Rro { s, .. }
            | I2f { s, .. }
            | F2i { s, .. }
            | F2f { s, .. }
            | I2i { s, .. } => cb(s),
            Sel { b, .. }
            | Fmnmx { b, .. }
            | Fset { b, .. }
            | Fsetp { b, .. }
            | Isetp { b, .. }
            | Iset { b, .. }
            | Fmul { b, .. }
            | Fadd { b, .. }
            | Iscadd { b, .. }
            | Shl { b, .. }
            | Shr { b, .. }
            | Lop { b, .. }
            | Iadd { b, .. }
            | Iadd3 { b, .. }
            | Lop3 { b, .. } => cb(b),
            Ffma { b, c, .. } | Xmad { b, c, .. } => {
                cb(b);
                cb(c)
            }
            Ldc { bank, .. } => {
                banks.insert(*bank);
            }
            Texs { handle, .. } | Tmml { handle, .. } => {
                samplers.insert(((handle - 8) / 2) as u8);
            }
            _ => {}
        }
    }
    let attributes = st
        .reflection
        .inputs
        .iter()
        .filter(|b| b.slot >= 0)
        .map(|b| Attribute {
            name: b.name.clone(),
            slot: b.slot as u8,
            components: s.attributes[b.slot as usize],
        })
        .collect();
    let mut outputs = Vec::new();
    for loc in 0..32u8 {
        for c in 0..4u8 {
            if s.varyings_written[loc as usize] >> c & 1 != 0 {
                outputs.push(Output::Varying {
                    location: loc,
                    comp: c,
                });
            }
        }
    }
    let varyings_read = (0..32u8)
        .flat_map(|l| {
            (0..4u8)
                .filter(move |c| s.varyings_read[l as usize] >> c & 1 != 0)
                .map(move |c| (l, c))
        })
        .collect();
    Lowered {
        kind,
        code,
        literals: st.literals().to_vec(),
        registers: word(&st.control, 0x70c),
        attributes,
        vertex_id: s.vertex_id,
        constant_banks: banks.into_iter().filter(|&b| b >= 3).collect(),
        samplers: samplers.into_iter().collect(),
        outputs,
        varyings_read,
        kills: s.kills,
        instructions: 0,
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(
        a.get(1)
            .expect("usage: backend_roundtrip <effect root> [step]"),
    );
    let step: usize = a.get(2).and_then(|x| x.parse().ok()).unwrap_or(1);
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    let mut seen: HashSet<(Vec<u8>, Vec<u8>)> = HashSet::new();
    let mut stat: BTreeMap<String, u64> = BTreeMap::new();
    let mut ex: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let note = |stat: &mut BTreeMap<String, u64>,
                ex: &mut BTreeMap<String, Vec<String>>,
                k: String,
                e: String| {
        *stat.entry(k.clone()).or_default() += 1;
        let v = ex.entry(k).or_default();
        if v.len() < 3 {
            v.push(e);
        }
    };
    for path in files.iter().step_by(step) {
        let Ok(eff) =
            effect_library::namco_file::NamcoEffectFile::load(&std::fs::read(path).unwrap())
        else {
            continue;
        };
        let Some(ptcl) = eff.ptcl_file else { continue };
        let Some(bin) = ptcl
            .shader_info
            .as_ref()
            .and_then(|i| i.binary_data.as_ref())
        else {
            continue;
        };
        let Ok(sh) = eff_wgpu::bnsh::ShaderFile::read(bin) else {
            continue;
        };
        let name = path.strip_prefix(&root).unwrap().display().to_string();
        for (pi, prog) in sh.programs.iter().enumerate() {
            for (si, kind) in [(0usize, Kind::Vertex), (4, Kind::Pixel)] {
                let Some(st) = &prog.stages[si] else { continue };
                if st.prefix != 0x30 || st.control.len() != 0x850 {
                    continue;
                }
                if !seen.insert((st.code.clone(), st.control.clone())) {
                    continue;
                }
                let k = if kind == Kind::Vertex { "vs" } else { "fs" };
                *stat.entry(format!("{k} stages")).or_default() += 1;
                let l = describe(st, kind);
                let new = backend::assemble(&l, kind, st);
                let at = format!("{name}:{pi}");
                if new.code[..0x50] == st.code[..0x50] {
                    *stat.entry(format!("{k} SPH equal")).or_default() += 1;
                } else {
                    let d: Vec<String> = (0..0x50)
                        .filter(|&i| new.code[i] != st.code[i])
                        .map(|i| format!("{i:#x}: {:02x} vs {:02x}", new.code[i], st.code[i]))
                        .collect();
                    note(
                        &mut stat,
                        &mut ex,
                        format!("{k} SPH different"),
                        format!("{at} {d:?}"),
                    );
                }
                let (ws, wo) = (
                    backend::set_words(&new.control),
                    backend::set_words(&st.control),
                );
                if ws == wo && new.control == st.control {
                    *stat.entry(format!("{k} control equal")).or_default() += 1;
                } else {
                    let d: Vec<String> = ws
                        .iter()
                        .filter(|(o, v)| wo[o] != **v)
                        .map(|(o, v)| format!("{o:#x}: {v:#x} vs {:#x}", wo[o]))
                        .collect();
                    note(
                        &mut stat,
                        &mut ex,
                        format!("{k} control different"),
                        format!("{at} {d:?}"),
                    );
                }
                if new.code == st.code {
                    *stat.entry(format!("{k} code section equal")).or_default() += 1;
                } else {
                    note(
                        &mut stat,
                        &mut ex,
                        format!("{k} code section different"),
                        format!("{at} len {} vs {}", new.code.len(), st.code.len()),
                    );
                }
                let (r, o) = (&new.reflection, &st.reflection);
                if r.inputs == o.inputs
                    && r.outputs == o.outputs
                    && r.samplers == o.samplers
                    && r.constant_buffers == o.constant_buffers
                {
                    *stat.entry(format!("{k} reflection equal")).or_default() += 1;
                } else {
                    let set = |v: &Vec<eff_wgpu::bnsh::Binding>| {
                        v.iter()
                            .map(|b| (b.name.clone(), b.slot))
                            .collect::<BTreeSet<_>>()
                    };
                    let same_sets = set(&r.inputs) == set(&o.inputs)
                        && set(&r.outputs) == set(&o.outputs)
                        && set(&r.samplers) == set(&o.samplers)
                        && set(&r.constant_buffers) == set(&o.constant_buffers);
                    let k2 = if same_sets {
                        format!("{k} reflection same entries, other order")
                    } else {
                        format!("{k} reflection different")
                    };
                    note(
                        &mut stat,
                        &mut ex,
                        k2,
                        format!(
                            "{at} ours {:?}/{:?}/{:?}/{:?} game {:?}/{:?}/{:?}/{:?}",
                            r.inputs,
                            r.outputs,
                            r.samplers,
                            r.constant_buffers,
                            o.inputs,
                            o.outputs,
                            o.samplers,
                            o.constant_buffers
                        ),
                    );
                }
            }
        }
    }
    for (k, v) in &stat {
        println!("{v:8} {k}");
    }
    for (k, v) in &ex {
        println!("== {k}");
        for e in v {
            println!("  {e}");
        }
    }
}
