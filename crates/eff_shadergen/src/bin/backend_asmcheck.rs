//! `backend_asmcheck <isa dir>`: re-encode every distinct corpus word of each form the backend
//! emits with `backend::encode`, from eff_wgpu's decoding plus the fields that decoder drops
//! (read from envydis's text, as the ISA probe's asm.rs does), and count words that differ.
//!
//! Input: `<isa dir>/words_env.tsv` (index, word hex, occurrences per stage kind, envydis text).

use eff_shadergen::backend::encode::*;
use eff_wgpu::maxwell::decode::{self as dec, decode, Op, Src};
use std::collections::BTreeMap;
use std::io::BufRead;

fn has(t: &[&str], x: &str) -> bool {
    t.contains(&x)
}
fn rnd_of(t: &[&str]) -> u8 {
    if has(t, "rm") {
        1
    } else if has(t, "rp") {
        2
    } else if has(t, "rz") {
        3
    } else {
        0
    }
}
fn ftz_of(t: &[&str]) -> u8 {
    if has(t, "fmz") {
        2
    } else if has(t, "ftz") {
        1
    } else {
        0
    }
}
fn hexv(s: &str) -> u64 {
    if s == "0x0" {
        0
    } else if let Some(r) = s.strip_prefix("$r") {
        r.parse().unwrap()
    } else {
        u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap_or(0)
    }
}
fn reg_or_rz(s: &str) -> u8 {
    if s == "0x0" {
        RZ
    } else {
        hexv(s) as u8
    }
}
fn bs(s: Src) -> B {
    match s {
        Src::Reg(r) => B::R(r),
        Src::Cbuf { bank, offset } => B::C(bank, offset),
        Src::Imm(v) => B::I(v),
    }
}
fn fm(m: dec::FMod) -> FMod {
    FMod {
        neg: m.neg,
        abs: m.abs,
    }
}
fn pr(p: dec::Pred) -> P {
    P {
        reg: p.reg,
        not: p.not,
    }
}
fn ftype(t: &str) -> u8 {
    match t {
        "f16" => 1,
        "f32" => 2,
        "f64" => 3,
        _ => 0,
    }
}
fn log2b(b: u8) -> u8 {
    match b {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    }
}
fn rnd(r: dec::Rounding) -> u8 {
    match r {
        dec::Rounding::Nearest => 0,
        dec::Rounding::Floor => 1,
        dec::Rounding::Ceil => 2,
        dec::Rounding::Trunc => 3,
    }
}
fn bop(b: &dec::BoolOp) -> u8 {
    match b {
        dec::BoolOp::And => 0,
        dec::BoolOp::Or => 1,
        dec::BoolOp::Xor => 2,
    }
}

/// Re-encode a corpus word; None when the form is not one the backend emits.
fn reencode(w: u64, env: &str) -> Option<(&'static str, u64)> {
    let inst = decode(w, 8);
    let t: Vec<&str> = env.split_whitespace().collect();
    let fl = Fl {
        ftz: ftz_of(&t),
        rnd: rnd_of(&t),
        sat: has(&t, "sat"),
        cc: has(&t, "cc"),
    };
    let top = (w >> 56) as u8;
    let (name, out): (&'static str, W) = match &inst.op {
        Op::Mov { d, s } if top == 0x01 => {
            let Src::Imm(v) = s else { return None };
            ("MOV32I", mov32i(*d, *v, hexv(t.last()?) as u8))
        }
        Op::Mov { d, s } => ("MOV", mov(*d, bs(*s), hexv(t.last()?) as u8)),
        Op::Fadd {
            d, a, b, ma, mb, ..
        } if top >> 2 == 0x02 => {
            let Src::Imm(v) = b else { return None };
            ("FADD32I", fadd32i(*d, *a, *v, fm(*ma), fm(*mb), &fl))
        }
        Op::Fadd {
            d, a, b, ma, mb, ..
        } => ("FADD", fadd(*d, *a, bs(*b), fm(*ma), fm(*mb), &fl)),
        Op::Fmul { d, a, b, .. } if top == 0x1e => {
            let Src::Imm(v) = b else { return None };
            ("FMUL32I", fmul32i(*d, *a, *v, &fl))
        }
        Op::Fmul {
            d,
            a,
            b,
            neg_b,
            scale,
            ..
        } => {
            let sc = match scale {
                -1 => 1,
                -2 => 2,
                -3 => 3,
                3 => 4,
                2 => 5,
                1 => 6,
                _ => 0,
            };
            ("FMUL", fmul(*d, *a, bs(*b), *neg_b, sc, &fl))
        }
        Op::Ffma {
            d,
            a,
            b,
            c,
            neg_b,
            neg_c,
            ..
        } => ("FFMA", ffma(*d, *a, bs(*b), bs(*c), *neg_b, *neg_c, &fl)),
        Op::Fmnmx { d, a, b, ma, mb, p } => (
            "FMNMX",
            fmnmx(*d, *a, bs(*b), fm(*ma), fm(*mb), pr(*p), fl.ftz != 0),
        ),
        Op::Mufu { d, a, op, m, sat } => {
            let o = match op {
                dec::MufuOp::Cos => 0,
                dec::MufuOp::Sin => 1,
                dec::MufuOp::Ex2 => 2,
                dec::MufuOp::Lg2 => 3,
                dec::MufuOp::Rcp => 4,
                dec::MufuOp::Rsq => 5,
                dec::MufuOp::Sqrt => ((w >> 20) & 15) as u8,
            };
            ("MUFU", mufu(*d, *a, o, fm(*m), *sat))
        }
        Op::Rro { d, s, m } => ("RRO", rro(*d, bs(*s), fm(*m), has(&t, "ex2"))),
        Op::F2f { d, s, m, round, .. } => {
            let ty: Vec<u8> = t.iter().map(|x| ftype(x)).filter(|x| *x != 0).collect();
            let r = round.map(rnd);
            let fl2 = Fl {
                rnd: if has(&t, "pass") { 3 } else { 0 },
                ..fl
            };
            ("F2F", f2f(*d, bs(*s), ty[1], ty[0], r, fm(*m), &fl2))
        }
        Op::F2i { d, s, to, m, round } => {
            let src = t.iter().map(|x| ftype(x)).find(|x| *x != 0)?;
            (
                "F2I",
                f2i(
                    *d,
                    bs(*s),
                    (log2b(to.bytes), to.signed),
                    src,
                    rnd(*round),
                    fm(*m),
                    &fl,
                ),
            )
        }
        Op::I2f {
            d,
            s,
            from,
            to_bytes,
            m,
            round,
            byte,
        } => {
            let dst = match to_bytes {
                2 => 1,
                4 => 2,
                _ => 3,
            };
            (
                "I2F",
                i2f(
                    *d,
                    bs(*s),
                    (log2b(from.bytes), from.signed),
                    dst,
                    rnd(*round),
                    *byte,
                    fm(*m),
                    fl.cc,
                ),
            )
        }
        Op::Fsetp {
            p0,
            p1,
            a,
            b,
            ma,
            mb,
            cmp,
            bop: bo,
            p,
        } => {
            use dec::FloatCmp as C;
            let c = [
                C::F,
                C::Lt,
                C::Eq,
                C::Le,
                C::Gt,
                C::Ne,
                C::Ge,
                C::Num,
                C::Nan,
                C::Ltu,
                C::Equ,
                C::Leu,
                C::Gtu,
                C::Neu,
                C::Geu,
                C::T,
            ]
            .iter()
            .position(|x| x == cmp)? as u8;
            (
                "FSETP",
                fsetp(
                    *p0,
                    *p1,
                    *a,
                    bs(*b),
                    c,
                    bop(bo),
                    pr(*p),
                    fm(*ma),
                    fm(*mb),
                    fl.ftz != 0,
                ),
            )
        }
        Op::Isetp {
            p0,
            p1,
            a,
            b,
            cmp,
            signed,
            bop: bo,
            p,
            x,
        } => {
            use dec::IntCmp as C;
            let c = [C::F, C::Lt, C::Eq, C::Le, C::Gt, C::Ne, C::Ge, C::T]
                .iter()
                .position(|y| y == cmp)? as u8;
            (
                "ISETP",
                isetp(*p0, *p1, *a, bs(*b), c, *signed, bop(bo), pr(*p), *x),
            )
        }
        Op::Psetp {
            p0,
            p1,
            a,
            b,
            op1,
            op2,
            c,
        } => (
            "PSETP",
            psetp(*p0, *p1, pr(*a), pr(*b), pr(*c), bop(op1), bop(op2)),
        ),
        Op::Sel { d, a, b, p } => ("SEL", sel(*d, *a, bs(*b), pr(*p))),
        Op::Iadd {
            d,
            a,
            b,
            neg_a,
            x,
            cc,
            ..
        } if top >> 1 == 0x0e => {
            let Src::Imm(v) = b else { return None };
            if (w >> 54) & 1 != 0 {
                return None; // .SAT: not emitted
            }
            ("IADD32I", iadd32i(*d, *a, *v, *neg_a, *x, *cc))
        }
        Op::Iadd {
            d,
            a,
            b,
            neg_a,
            neg_b,
            x,
            cc,
            sat,
        } => {
            if *sat {
                return None;
            }
            ("IADD", iadd(*d, *a, bs(*b), *neg_a, *neg_b, *x, *cc))
        }
        Op::Xmad {
            d,
            a,
            b: Src::Reg(b),
            c: Src::Reg(c),
            signed_a,
            signed_b,
            hi_a,
            hi_b,
            mode,
            psl,
            mrg,
            x,
            cc,
        } if top == 0x5b => (
            "XMAD",
            xmad(
                *d,
                *a,
                *b,
                *c,
                *hi_a,
                *hi_b,
                *mode,
                *psl,
                *mrg,
                (*signed_a, *signed_b),
                *x,
                *cc,
            ),
        ),
        Op::Shl { d, a, b, wrap } => ("SHL", shl(*d, *a, bs(*b), *wrap)),
        Op::Shr {
            d,
            a,
            b,
            signed,
            wrap,
        } => ("SHR", shr(*d, *a, bs(*b), *signed, *wrap)),
        Op::Lop {
            d,
            a,
            b,
            op,
            inv_a,
            inv_b,
            x,
            cc,
            p_out,
            p_mode,
        } => {
            let o = match op {
                dec::LogicOp::And => 0,
                dec::LogicOp::Or => 1,
                dec::LogicOp::Xor => 2,
                dec::LogicOp::PassB => 3,
            };
            if top >> 2 == 0x01 {
                let Src::Imm(v) = b else { return None };
                ("LOP32I", lop32i(*d, *a, *v, o, (*inv_a, *inv_b), *x, *cc))
            } else {
                (
                    "LOP",
                    lop(
                        *d,
                        *a,
                        bs(*b),
                        o,
                        (*inv_a, *inv_b),
                        *x,
                        *cc,
                        *p_out,
                        *p_mode,
                    ),
                )
            }
        }
        Op::Ldc {
            d,
            base,
            bank,
            offset,
            bytes,
            signed,
        } => {
            let size = match (bytes, signed) {
                (1, false) => 0,
                (1, true) => 1,
                (2, false) => 2,
                (2, true) => 3,
                (8, _) => 5,
                _ => 4,
            };
            ("LDC", ldc(*d, *base, *bank, *offset, size))
        }
        Op::Ald {
            d,
            base,
            offset,
            count,
            output,
        } => (
            "ALD",
            ald(
                *d,
                *base,
                *offset,
                *count,
                *output,
                has(&t, "p"),
                reg_or_rz(t.last()?),
            ),
        ),
        Op::Ast {
            s,
            base,
            offset,
            count,
        } => (
            "AST",
            ast(
                *s,
                *base,
                *offset,
                *count,
                has(&t, "p"),
                reg_or_rz(t.last()?),
            ),
        ),
        Op::Ipa {
            d,
            attr,
            base,
            mode,
            mul,
            sat,
        } => ("IPA", ipa(*d, *attr, *base, *mul, *mode, *sat)),
        Op::Texs {
            d0,
            d1,
            a,
            b,
            handle,
            target,
            mask,
        } => {
            use dec::TexTarget as T;
            let tg = [
                T::D1LodZero,
                T::D2,
                T::D2LodZero,
                T::D2LodLevel,
                T::D2DepthCompare,
                T::D2LodLevelDepthCompare,
                T::D2LodZeroDepthCompare,
                T::Array2D,
                T::Array2DLodZero,
                T::Array2DLodZeroDepthCompare,
                T::D3,
                T::D3LodZero,
                T::Cube,
                T::CubeLodLevel,
            ]
            .iter()
            .position(|x| x == target)? as u8;
            (
                "TEXS",
                texs(*d0, *d1, *a, *b, *handle, tg, *mask, has(&t, "nodep")),
            )
        }
        Op::Kil(cc) => ("KIL", kil(cc.0)),
        Op::Exit(cc) => ("EXIT", exit(cc.0)),
        Op::Bra { cc, .. } => {
            let off = ((w >> 20) & 0xff_ffff) as i64;
            let off = if off & 0x80_0000 != 0 {
                off - 0x100_0000
            } else {
                off
            };
            (
                "BRA",
                bra(8, (16 + off) as u32, cc.0)
                    .b(7, has(&t, "u"))
                    .b(6, has(&t, "lmt")),
            )
        }
        Op::Nop => (
            "NOP",
            nop(((w >> 8) & 31) as u8, hexv(t.last()?) as u16).b(13, has(&t, "trig")),
        ),
        _ => return None,
    };
    Some((name, out.guard(pr(inst.guard)).0))
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(a.get(1).expect("usage: backend_asmcheck <isa dir>"));
    let mut stat: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
    let mut bad: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let file = std::fs::File::open(dir.join("words_env.tsv")).expect("words_env.tsv");
    for line in std::io::BufReader::new(file).lines() {
        let line = line.unwrap();
        let f: Vec<&str> = line.splitn(4, '\t').collect();
        let w = u64::from_str_radix(f[1], 16).unwrap();
        let occ: u64 = f[2].split(',').map(|x| x.parse::<u64>().unwrap()).sum();
        let body = f[3].trim_start_matches("not ");
        let body = if body.starts_with("$p") {
            body.split_once(' ').unwrap().1
        } else {
            body
        };
        let Some((name, enc)) = reencode(w, body) else {
            continue;
        };
        let e = stat.entry(name).or_default();
        if enc == w {
            e[0] += 1;
            e[2] += occ;
        } else {
            e[1] += 1;
            e[3] += occ;
            let v = bad.entry(name).or_default();
            if v.len() < 4 {
                v.push(format!("{w:016x} -> {enc:016x} ({})", f[3]));
            }
        }
    }
    println!("form     distinct-equal diff | occurrences-equal diff");
    let mut total = [0u64; 4];
    for (k, v) in &stat {
        println!("{k:8} {:7} {:3} | {:9} {:3}", v[0], v[1], v[2], v[3]);
        for i in 0..4 {
            total[i] += v[i];
        }
    }
    println!(
        "total    {:7} {:3} | {:9} {:3}",
        total[0], total[1], total[2], total[3]
    );
    for (k, v) in &bad {
        println!("  bad {k}: {v:#?}");
    }
}
