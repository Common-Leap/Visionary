use super::*;
use crate::ir::{Cmp, Node, Output, Program};

fn template() -> Stage {
    let mut control = vec![0u8; 0x850];
    control[0..4].copy_from_slice(&0x9876_1234u32.to_le_bytes());
    Stage {
        control,
        ..Default::default()
    }
}

fn ikind(kind: Kind) -> crate::interp::Kind {
    match kind {
        Kind::Vertex => crate::interp::Kind::Vertex,
        Kind::Pixel => crate::interp::Kind::Pixel,
    }
}

/// Lower, assemble, run on INTERP and compare with `ir::eval`; check the scheduling.
fn agrees(p: &Program, kind: Kind, seed: u64) -> Lowered {
    let l = lower(p, kind).unwrap();
    let st = assemble(&l, kind, &template());
    for s in 0..3 {
        let inp = gen::TestInputs { seed: seed * 3 + s };
        let want = ir::eval(p, &inp);
        let got = crate::interp::run(&st, ikind(kind), &inp).unwrap();
        assert!(!want.outputs.is_empty());
        for (o, w) in &want.outputs {
            assert!(
                gen::same_word(*w, got.outputs[o]),
                "seed {seed} {kind:?} {o:?}: eval {w:#x}, code {:#x}",
                got.outputs[o]
            );
        }
        assert_eq!(want.killed, got.killed, "seed {seed}");
    }
    let rep = check::check(&l.code);
    assert_eq!(rep.total(), 0, "{:?} {:?}", rep.violations, rep.examples);
    assert_eq!(rep.unknown, 0);
    l
}

#[test]
fn a_small_vertex_half_runs_as_evaluated() {
    let mut p = Program::default();
    let x = p.push(Node::Attr {
        name: "sysLocalPosAttr".into(),
        comp: 0,
    });
    let c = p.push(Node::Cbuf {
        bank: 9,
        offset: 0x10,
    });
    let m = p.push(Node::Ffma(x, c, x));
    let r = p.push(Node::Rcp(m));
    p.write(Output::Position(0), r);
    p.write(
        Output::Varying {
            location: 0,
            comp: 1,
        },
        m,
    );
    let l = agrees(&p, Kind::Vertex, 1);
    assert_eq!(l.constant_banks, vec![9]);
    assert_eq!(
        l.attributes,
        vec![Attribute {
            name: "sysLocalPosAttr".into(),
            slot: 0,
            components: 1
        }]
    );
}

#[test]
fn random_programs_match_eval() {
    for seed in 0..60 {
        for kind in [Kind::Vertex, Kind::Pixel] {
            agrees(
                &gen::program(seed, kind, 30 + (seed as usize * 13) % 200),
                kind,
                seed,
            );
        }
    }
}

#[test]
fn attribute_slots_follow_the_runtime_order() {
    let mut p = Program::default();
    let a = p.push(Node::Attr {
        name: "sysScaleAttr".into(),
        comp: 2,
    });
    let b = p.push(Node::Attr {
        name: "sysTexCoordAttr".into(),
        comp: 0,
    });
    let c = p.push(Node::Attr {
        name: "sysPosAttr".into(),
        comp: 1,
    });
    let s = p.push(Node::Fadd(a, b));
    let t = p.push(Node::Fadd(s, c));
    p.write(Output::Position(3), t);
    let l = agrees(&p, Kind::Vertex, 2);
    let slots: Vec<(&str, u8)> = l
        .attributes
        .iter()
        .map(|a| (a.name.as_str(), a.slot))
        .collect();
    assert_eq!(
        slots,
        vec![
            ("sysPosAttr", 0),
            ("sysTexCoordAttr", 1),
            ("sysScaleAttr", 2)
        ]
    );
    let st = assemble(&l, Kind::Vertex, &template());
    let names: Vec<&str> = st
        .reflection
        .inputs
        .iter()
        .map(|b| b.name.as_str())
        .collect();
    assert_eq!(names, vec!["sysPosAttr", "sysScaleAttr", "sysTexCoordAttr"]);
    // SPH imap: slot 0 reads y, slot 1 x, slot 2 z
    assert_eq!(st.code[0x18], 0x2 | 0x1 << 4);
    assert_eq!(st.code[0x19], 0x4);
}

#[test]
fn pixel_colour_ends_in_r0_to_r3_and_kill_sets_the_header_bit() {
    let mut p = Program::default();
    let u = p.push(Node::Varying {
        location: 2,
        comp: 0,
    });
    let v = p.push(Node::Varying {
        location: 2,
        comp: 1,
    });
    let t = p.push(Node::Tex {
        slot: 1,
        u,
        v,
        lod: None,
        layer: None,
    });
    let r = p.push(Node::Lane(t, 0));
    let a = p.push(Node::Lane(t, 3));
    let cut = p.push(Node::Cbuf {
        bank: 9,
        offset: 0x5e8,
    });
    let k = p.push(Node::Fcmp(Cmp::Le, a, cut));
    p.push(Node::Kill(k));
    // written out of order: blue <- red, alpha <- alpha, red <- constant
    let one = p.f(1.0);
    p.write(Output::Color(2), r);
    p.write(Output::Color(3), a);
    p.write(Output::Color(0), one);
    let l = agrees(&p, Kind::Pixel, 3);
    assert!(l.kills);
    assert_eq!(l.samplers, vec![1]);
    let st = assemble(&l, Kind::Pixel, &template());
    assert_eq!(
        u32::from_le_bytes(st.code[0..4].try_into().unwrap()),
        0x0006_d462
    );
    assert_eq!(st.code[0x17], 0x80);
    assert_eq!(st.code[0x18 + 2], 0b1010);
    assert_eq!(
        u32::from_le_bytes(st.code[0x48..0x4c].try_into().unwrap()),
        0xf
    );
    assert_eq!(
        u32::from_le_bytes(st.control[0x7f8..0x7fc].try_into().unwrap()),
        0x100
    );
    assert_eq!(st.control[0x804], 1);
    assert_eq!(st.reflection.outputs[0].name, "sysOutputColor0");
    assert_eq!(st.reflection.samplers[0].name, "sysTextureSampler1");
}

#[test]
fn literals_that_do_not_fit_twenty_bits_go_to_c1_or_32_bit_forms() {
    let mut p = Program::default();
    let x = p.push(Node::Attr {
        name: "sysLocalPosAttr".into(),
        comp: 0,
    });
    let k = p.f(0.1234);
    let y = p.push(Node::Ffma(x, x, k)); // c1 literal
    let z = p.push(Node::Fmul(y, k)); // FMUL32I
    let w = p.push(Node::Fadd(z, k)); // FADD32I
    let i = p.push(Node::I(0x1234_5678));
    let s = p.push(Node::Fcmp(Cmp::Gt, w, k)); // FSETP c1
    let sel = p.push(Node::Select {
        cond: s,
        a: w,
        b: i,
    }); // SEL c1
    p.write(Output::Position(0), sel);
    let l = agrees(&p, Kind::Vertex, 4);
    assert!(l.literals.chunks(4).any(|c| c == 0.1234f32.to_le_bytes()));
    let st = assemble(&l, Kind::Vertex, &template());
    assert_eq!(st.literals(), &l.literals[..]);
}

#[test]
fn more_booleans_than_predicates_are_held_as_words() {
    let mut p = Program::default();
    let mut bools = vec![];
    for k in 0..12u32 {
        let a = p.push(Node::Cbuf {
            bank: 9,
            offset: 4 * k,
        });
        let b = p.push(Node::Cbuf {
            bank: 10,
            offset: 4 * k,
        });
        bools.push(p.push(Node::Fcmp(Cmp::Lt, a, b)));
    }
    // all twelve live at once, combined in reverse
    let mut acc = bools[11];
    for &b in bools.iter().rev().skip(1) {
        acc = p.push(Node::BoolOr(acc, b));
        let n = p.push(Node::Not(acc));
        acc = p.push(Node::BoolAnd(n, b));
    }
    let one = p.f(1.0);
    let zero = p.f(0.0);
    let s = p.push(Node::Select {
        cond: acc,
        a: one,
        b: zero,
    });
    p.write(Output::Position(0), s);
    for (k, &b) in bools.iter().enumerate() {
        p.write(
            Output::Varying {
                location: k as u8,
                comp: 0,
            },
            b,
        );
    }
    let l = agrees(&p, Kind::Vertex, 5);
    // the fallback ran: conditions re-derived from held words by ISETP.NE
    let isetp = check::bundles(&l.code)
        .iter()
        .filter(|(i, _)| matches!(i.op, eff_wgpu::maxwell::decode::Op::Isetp { .. }))
        .count();
    assert!(isetp > 0);
}

#[test]
fn too_many_live_values_are_an_error_not_a_spill() {
    let mut p = Program::default();
    let mut v = vec![];
    for k in 0..80u32 {
        let a = p.push(Node::Attr {
            name: "sysRandomAttr".into(),
            comp: (k % 4) as u8,
        });
        let c = p.push(Node::Cbuf {
            bank: 9,
            offset: 4 * k,
        });
        v.push(p.push(Node::Fmul(a, c)));
    }
    // each value read early (forward sum) and late (backward sum): all 80 live at once
    let mut f = v[0];
    for &x in &v[1..] {
        f = p.push(Node::Fadd(f, x));
    }
    let mut b = f;
    for &x in v.iter().rev() {
        b = p.push(Node::Ffma(b, x, x));
    }
    p.write(Output::Position(0), b);
    assert!(matches!(lower(&p, Kind::Vertex), Err(Error::TooManyRegisters(n)) if n > MAX_GPRS));
}

#[test]
fn values_computed_long_before_use_are_sunk_when_registers_run_out() {
    let mut p = Program::default();
    let mut v = vec![];
    for k in 0..90u32 {
        let a = p.push(Node::Attr {
            name: "sysRandomAttr".into(),
            comp: (k % 4) as u8,
        });
        let c = p.push(Node::Cbuf {
            bank: 9,
            offset: 4 * k,
        });
        v.push(p.push(Node::Fmul(a, c)));
    }
    let mut f = v[0];
    for &x in &v[1..] {
        f = p.push(Node::Fadd(f, x));
    }
    p.write(Output::Position(0), f);
    let l = agrees(&p, Kind::Vertex, 6);
    assert!(l.registers <= 8, "{} registers", l.registers);
}

#[test]
fn stage_of_wrong_kind_is_refused() {
    let mut p = Program::default();
    let x = p.push(Node::Varying {
        location: 0,
        comp: 0,
    });
    p.write(Output::Position(0), x);
    assert!(matches!(lower(&p, Kind::Vertex), Err(Error::WrongStage(_))));
    let mut p = Program::default();
    let x = p.push(Node::Attr {
        name: "sysPosAttr".into(),
        comp: 0,
    });
    p.write(Output::Color(0), x);
    assert!(matches!(lower(&p, Kind::Pixel), Err(Error::WrongStage(_))));
}

#[test]
fn every_stage_ends_like_the_corpus() {
    let mut p = Program::default();
    let x = p.f(1.0);
    p.write(Output::Color(0), x);
    let l = lower(&p, Kind::Pixel).unwrap();
    assert_eq!(l.code.len() % 64, 0);
    let words: Vec<u64> = l
        .code
        .chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap()))
        .collect();
    let insts: Vec<u64> = words
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 4 != 0)
        .map(|(_, w)| *w)
        .collect();
    let exit = insts
        .iter()
        .position(|&w| w == encode::exit(0xf).0)
        .unwrap();
    assert_eq!(insts[exit + 1], 0xe240_0fff_ff87_000f);
    assert!(insts[exit + 2..].iter().all(|&w| w == encode::NOP));
}

/// The TMML encoder writes the corpus's own words: every TMML of a corpus file's pixel halves
/// re-encoded from its registers and handle gives the same word.
#[test]
fn level_queries_encode_as_the_corpus_writes_them() {
    let root = crate::harness::corpus_root();
    let path = root.join("fighter/mario/ef_mario.eff");
    if !path.exists() {
        return;
    }
    let file = crate::harness::CorpusFile::load(&root, &path).unwrap();
    let mut seen = 0;
    for program in &file.shaders.programs {
        let Some(fs) = program.stages[eff_wgpu::bnsh::STAGE_FRAGMENT].as_ref() else {
            continue;
        };
        let m = crate::interp::Machine::new(fs, crate::interp::Kind::Pixel).unwrap();
        for (inst, word) in m.listing() {
            if let eff_wgpu::maxwell::decode::Op::Tmml { d, a, handle, .. } = inst.op {
                assert_eq!(encode::tmml(d, a, handle).0, word, "{inst}");
                seen += 1;
            }
        }
    }
    assert!(seen > 0);
}

/// Array fetches encode as the corpus writes them: every 2D-array TEXS of darz's pixel halves
/// re-encoded from its fields gives the same word.
#[test]
fn array_fetches_encode_as_the_corpus_writes_them() {
    use eff_wgpu::maxwell::decode::{Op, TexTarget};
    let root = crate::harness::corpus_root();
    let path = root.join("boss/darz/ef_darz.eff");
    if !path.exists() {
        return;
    }
    let file = crate::harness::CorpusFile::load(&root, &path).unwrap();
    let mut seen = 0;
    for program in &file.shaders.programs {
        let Some(fs) = program.stages[eff_wgpu::bnsh::STAGE_FRAGMENT].as_ref() else {
            continue;
        };
        let m = crate::interp::Machine::new(fs, crate::interp::Kind::Pixel).unwrap();
        for (inst, word) in m.listing() {
            if let Op::Texs {
                d0,
                d1,
                a,
                b,
                handle,
                target: TexTarget::Array2D,
                mask,
            } = inst.op
            {
                let nodep = word >> 49 & 1 != 0;
                let w = encode::texs(d0, d1, a, b, handle, 7, mask, nodep).0;
                assert_eq!(w & !(0xf << 16), word & !(0xf << 16), "{inst}");
                seen += 1;
            }
        }
    }
    assert!(seen > 0);
}

/// A level query lowers to TMML and its clamp to an explicit-level fetch, and the result runs
/// the same in the interpreter as in `ir::eval`.
#[test]
fn a_clamped_level_fetch_lowers_and_agrees() {
    let mut p = Program::default();
    let u = p.push(Node::Varying {
        location: 0,
        comp: 0,
    });
    let v = p.push(Node::Varying {
        location: 0,
        comp: 1,
    });
    let q = p.push(Node::TexLod { slot: 0, u, v });
    let l = p.push(Node::I2F {
        value: q,
        signed: false,
    });
    let k = p.f(1.0 / 256.0);
    let l = p.push(Node::Fmul(l, k));
    let two = p.f(2.0);
    let l = p.push(Node::Fmin(l, two));
    let t = p.push(Node::Tex {
        slot: 0,
        u,
        v,
        lod: Some(l),
        layer: None,
    });
    let r = p.push(Node::Lane(t, 0));
    p.write(Output::Color(0), r);
    let low = agrees(&p, Kind::Pixel, 8);
    assert!(low.samplers.contains(&0));
}
