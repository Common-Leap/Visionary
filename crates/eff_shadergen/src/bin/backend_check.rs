//! `backend_check [programs per kind] [out dir]`: lower random IR programs (backend::gen) and check
//! every one three ways:
//! - scheduling: the ISA probe's checker (backend::check), violations per rule;
//! - semantics: INTERP's interpreter on the assembled stage vs `ir::eval` on 4 input sets;
//! - decoding: words eff_wgpu's decoder does not know; all code is written to `<out>/all.bin`
//!   for `envydis -m gm107 -V sm52 -i -n` (sm52: GM20B's MUFU.SQRT).

use std::collections::BTreeMap;
use std::io::Write;

use eff_shadergen::backend::{self, check, gen, Kind};
use eff_shadergen::{interp, ir};

fn node_name(n: &ir::Node) -> &'static str {
    use ir::Node::*;
    match n {
        F(_) => "F",
        I(_) => "I",
        Cbuf { .. } => "Cbuf",
        CbufAt { .. } => "CbufAt",
        Attr { .. } => "Attr",
        VertexId => "VertexId",
        Varying { .. } => "Varying",
        Fadd(..) => "Fadd",
        Fmul(..) => "Fmul",
        Ffma(..) => "Ffma",
        Fneg(_) => "Fneg",
        Fabs(_) => "Fabs",
        Fmin(..) => "Fmin",
        Fmax(..) => "Fmax",
        Sat(_) => "Sat",
        Rcp(_) => "Rcp",
        Rsq(_) => "Rsq",
        Sqrt(_) => "Sqrt",
        Sin(_) => "Sin",
        Cos(_) => "Cos",
        Ex2(_) => "Ex2",
        Lg2(_) => "Lg2",
        Floor(_) => "Floor",
        Trunc(_) => "Trunc",
        F2I { .. } => "F2I",
        I2F { .. } => "I2F",
        Iadd(..) => "Iadd",
        Imul(..) => "Imul",
        Shl(..) => "Shl",
        Shr { .. } => "Shr",
        And(..) => "And",
        Or(..) => "Or",
        Xor(..) => "Xor",
        Fcmp(..) => "Fcmp",
        Icmp { .. } => "Icmp",
        Not(_) => "Not",
        BoolAnd(..) => "BoolAnd",
        BoolOr(..) => "BoolOr",
        Select { .. } => "Select",
        Tex { .. } => "Tex",
        TexLod { .. } => "TexLod",
        Lane(..) => "Lane",
        Kill(_) => "Kill",
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: u64 = a.get(1).and_then(|x| x.parse().ok()).unwrap_or(300);
    let out = std::path::PathBuf::from(a.get(2).cloned().unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out).unwrap();
    let mutate = std::env::var_os("BACKEND_MUTATE").is_some();
    let mut all = std::fs::File::create(out.join("all.bin")).unwrap();
    let mut rep = check::Report::default();
    let mut nodes: BTreeMap<&str, u64> = BTreeMap::new();
    let mut errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut stats: BTreeMap<&str, u64> = BTreeMap::new();
    let mut mism: Vec<String> = Vec::new();
    let mut max_regs = [0u32; 2];
    let mut max_inst = [0usize; 2];
    let template = {
        let mut control = vec![0u8; 0x850];
        control[0..4].copy_from_slice(&0x9876_1234u32.to_le_bytes());
        eff_wgpu::bnsh::Stage {
            control,
            ..Default::default()
        }
    };
    let mut jobs: Vec<(u64, Kind, usize)> = Vec::new();
    for seed in 0..n {
        for kind in [Kind::Vertex, Kind::Pixel] {
            let size = 20 + (seed as usize * 37) % 220;
            jobs.push((seed, kind, size));
        }
    }
    // a few as large as real vertex halves
    for seed in 0..8 {
        jobs.push((10_000 + seed, Kind::Vertex, 600));
        jobs.push((20_000 + seed, Kind::Pixel, 300));
    }
    for seed in 0..4 {
        jobs.push((30_000 + seed, Kind::Vertex, 1200));
    }
    for (seed, kind, size) in jobs {
        let p = gen::program(seed, kind, size);
        for nd in &p.nodes {
            *nodes.entry(node_name(nd)).or_default() += 1;
        }
        *stats.entry("programs").or_default() += 1;
        *stats.entry("ir nodes").or_default() += p.nodes.len() as u64;
        let l = match backend::lower(&p, kind) {
            Ok(l) => l,
            Err(e) => {
                let k = match e {
                    backend::Error::TooManyRegisters(n) => format!(
                        "too many registers (seed {seed}, {} nodes, needs {n})",
                        p.nodes.len()
                    ),
                    e => format!("{e} (seed {seed}, {} nodes)", p.nodes.len()),
                };
                *errors.entry(k).or_default() += 1;
                continue;
            }
        };
        *stats.entry("lowered").or_default() += 1;
        *stats.entry("instructions").or_default() += l.instructions as u64;
        let ki = (kind == Kind::Pixel) as usize;
        max_regs[ki] = max_regs[ki].max(l.registers);
        max_inst[ki] = max_inst[ki].max(l.instructions);
        all.write_all(&l.code).unwrap();
        let r = check::check(&l.code);
        rep.add(&r);
        let mut l = l;
        if mutate {
            // flip the negate bit (48) of the last FADD/FMUL/FFMA: the comparison must see it
            let mut at = None;
            for (k, w) in l.code.chunks_exact(8).enumerate() {
                let w = u64::from_le_bytes(w.try_into().unwrap());
                if k % 4 != 0
                    && matches!(
                        w >> 48 & 0xfff8,
                        0x5c58
                            | 0x4c58
                            | 0x5c68
                            | 0x4c68
                            | 0x5980
                            | 0x5988
                            | 0x4980
                            | 0x4988
                            | 0x5180
                            | 0x5188
                    )
                {
                    at = Some(k);
                }
            }
            if let Some(k) = at {
                l.code[8 * k + 6] ^= 1;
                *stats.entry("mutated programs").or_default() += 1;
            }
        }
        let st = backend::assemble(&l, kind, &template);
        let ik = match kind {
            Kind::Vertex => interp::Kind::Vertex,
            Kind::Pixel => interp::Kind::Pixel,
        };
        let m = match interp::Machine::new(&st, ik) {
            Ok(m) => m,
            Err(e) => {
                *errors.entry(format!("interp: {e}")).or_default() += 1;
                continue;
            }
        };
        let mut caught = false;
        for is in 0..4 {
            let inp = gen::TestInputs {
                seed: seed * 4 + is,
            };
            let want = ir::eval(&p, &inp);
            let got = match m.run(&inp) {
                Ok(g)
                    if mutate
                        && !caught
                        && g.outputs.iter().any(|(o, w)| {
                            want.outputs.get(o).is_some_and(|x| !gen::same_word(*x, *w))
                        }) =>
                {
                    caught = true;
                    *stats.entry("mutated programs caught").or_default() += 1;
                    g
                }
                Ok(g) => g,
                Err(e) => {
                    *errors.entry(format!("interp run: {e}")).or_default() += 1;
                    continue;
                }
            };
            *stats.entry("runs").or_default() += 1;
            for (o, w) in &want.outputs {
                *stats.entry("output words compared").or_default() += 1;
                match got.outputs.get(o) {
                    Some(g) if gen::same_word(*w, *g) => {}
                    g => {
                        *stats.entry("output words different").or_default() += 1;
                        if mism.len() < 20 {
                            mism.push(format!(
                                "seed {seed} {kind:?} inputs {is} {o:?}: eval {w:#010x} ({}) interp {g:x?}",
                                f32::from_bits(*w)
                            ));
                        }
                    }
                }
            }
            if want.killed != got.killed {
                *stats.entry("kill flags different").or_default() += 1;
            }
            if want.killed {
                *stats.entry("runs killed").or_default() += 1;
            }
        }
    }
    println!("== programs");
    for (k, v) in &stats {
        println!("{v:10} {k}");
    }
    println!(
        "max registers: vertex {} pixel {}; max instructions: vertex {} pixel {}",
        max_regs[0], max_regs[1], max_inst[0], max_inst[1]
    );
    println!("== lowering errors");
    for (k, v) in &errors {
        println!("{v:10} {k}");
    }
    println!(
        "== scheduling checker: {} instructions, {} violations, {} WAR warnings, {} unknown words",
        rep.instructions,
        rep.total(),
        rep.war_warnings,
        rep.unknown
    );
    for (k, v) in &rep.violations {
        println!("{v:10} {k}");
    }
    for e in rep.examples.iter().take(10) {
        println!("  ex {e}");
    }
    println!("== semantic mismatches (first 20)");
    for m in &mism {
        println!("  {m}");
    }
    println!("== IR nodes generated by kind");
    for (k, v) in &nodes {
        print!("{k}={v} ");
    }
    println!();
}
