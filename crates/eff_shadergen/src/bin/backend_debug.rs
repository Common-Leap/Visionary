//! `backend_debug <seed> <v|p> <input seed> [size]`: find the first node of a generated program
//! whose value differs between `ir::eval` and the lowered code on INTERP, and print that prefix
//! program and its code.

use eff_shadergen::backend::{self, check, gen, Kind};
use eff_shadergen::interp;
use eff_shadergen::ir::{self, Output, Program, Value};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let seed: u64 = a[1].parse().unwrap();
    let kind = if a[2] == "v" {
        Kind::Vertex
    } else {
        Kind::Pixel
    };
    let is: u64 = a[3].parse().unwrap();
    let size: usize = a
        .get(4)
        .and_then(|x| x.parse().ok())
        .unwrap_or(20 + (seed as usize * 37) % 220);
    let p = gen::program(seed, kind, size);
    let inp = gen::TestInputs { seed: is };
    let template = {
        let mut control = vec![0u8; 0x850];
        control[0..4].copy_from_slice(&0x9876_1234u32.to_le_bytes());
        eff_wgpu::bnsh::Stage {
            control,
            ..Default::default()
        }
    };
    let ik = if kind == Kind::Vertex {
        interp::Kind::Vertex
    } else {
        interp::Kind::Pixel
    };
    let out = if kind == Kind::Vertex {
        Output::Position(0)
    } else {
        Output::Color(0)
    };
    for k in 0..p.nodes.len() {
        if matches!(p.nodes[k], ir::Node::Kill(_) | ir::Node::Tex { .. }) {
            continue;
        }
        let mut q = Program {
            nodes: p.nodes[..=k]
                .iter()
                .filter(|n| kind == Kind::Vertex || !matches!(n, ir::Node::Kill(_)))
                .cloned()
                .collect(),
            ..Default::default()
        };
        if q.nodes.len() != k + 1 {
            // dropped kills shift values: keep them instead
            q.nodes = p.nodes[..=k].to_vec();
        }
        q.write(out, Value(k as u32));
        let Ok(l) = backend::lower(&q, kind) else {
            continue;
        };
        let st = backend::assemble(&l, kind, &template);
        let want = ir::eval(&q, &inp).outputs[&out];
        let got = interp::run(&st, ik, &inp).unwrap().outputs[&out];
        if !gen::same_word(want, got) {
            println!(
                "first differing node {k}: eval {want:#x} ({}) code {got:#x} ({})",
                f32::from_bits(want),
                f32::from_bits(got)
            );
            for (i, n) in q.nodes.iter().enumerate() {
                let w = ir::eval(
                    &Program {
                        nodes: q.nodes[..=i].to_vec(),
                        outputs: [(out, Value(i as u32))].into(),
                        kills: vec![],
                    },
                    &inp,
                )
                .outputs[&out];
                println!("  {i:4} {n:?} = {w:#x} ({})", f32::from_bits(w));
            }
            let m = interp::Machine::new(&st, ik).unwrap();
            m.run_traced(&inp, &mut |s| {
                println!(
                    "    {:#06x} {:016x} {} {:x?}",
                    s.addr, s.word, s.text, s.writes
                )
            })
            .unwrap();
            let r = check::check(&l.code);
            println!("checker violations {}", r.total());
            return;
        }
    }
    println!("no differing prefix");
}
