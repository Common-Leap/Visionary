//! The scheduling checker of the ISA probe (`shader-probe-isa/src/bin/keysprobe.rs`), validated on
//! all 10.28 M corpus instructions (isa.md 6.2): reads instructions back with `eff_wgpu`'s decoder,
//! independently of how the backend scheduled them.
//!
//! Model: an instruction issues `stall` cycles after the previous one (a stall of 12..15 with
//! control bit 4 set counts as 6); fixed-latency GPR results are ready 6 cycles after issue and
//! read at issue, except by MUFU/F2F/F2I/I2F/I2I/TEXS/TMML (+4) and AST/LDC/ALD (+2); predicates
//! are ready after 13; variable-latency results (write barrier set) must be waited on before a read
//! or rewrite; a barrier waited by the next instruction needs a setter stall of 2 or more.

use std::collections::{BTreeMap, HashMap, HashSet};

use eff_wgpu::maxwell::decode::{decode, Inst, Op, Src, TexTarget, PT, RZ};

fn defs(op: &Op) -> (Vec<u8>, Vec<u8>) {
    use Op::*;
    let mut r = vec![];
    let mut p = vec![];
    match op {
        Mov { d, .. }
        | Sel { d, .. }
        | Ffma { d, .. }
        | Fmul { d, .. }
        | Fadd { d, .. }
        | Fmnmx { d, .. }
        | Mufu { d, .. }
        | Rro { d, .. }
        | Fset { d, .. }
        | Iset { d, .. }
        | Pset { d, .. }
        | I2f { d, .. }
        | F2i { d, .. }
        | F2f { d, .. }
        | Iscadd { d, .. }
        | Lop3 { d, .. }
        | Shl { d, .. }
        | Shr { d, .. }
        | Ipa { d, .. }
        | S2r { d, .. }
        | I2i { d, .. }
        | Iadd { d, .. }
        | Iadd3 { d, .. }
        | Xmad { d, .. }
        | Tmml { d, .. } => r.push(*d),
        Lop {
            d, p_out, p_mode, ..
        } => {
            r.push(*d);
            if *p_mode != 0 {
                p.push(*p_out)
            }
        }
        Fsetp { p0, p1, .. }
        | Isetp { p0, p1, .. }
        | Psetp { p0, p1, .. }
        | Csetp { p0, p1, .. } => {
            p.push(*p0);
            p.push(*p1)
        }
        R2p { mask, byte, .. } => {
            let m = match mask {
                Src::Imm(v) => (*v >> (8 * *byte as u32)) as u8,
                _ => 0x7f,
            };
            p.extend((0..7).filter(|i| m >> i & 1 != 0))
        }
        Ald { d, count, .. } => r.extend((0..*count).map(|k| d.wrapping_add(k))),
        Ldc { d, bytes, .. } => {
            r.push(*d);
            if *bytes == 8 {
                r.push(d.wrapping_add(1))
            }
        }
        Texs { d0, d1, mask, .. } => {
            let n = if *d1 == RZ {
                [1u8, 1, 1, 1, 2, 2, 2, 2][*mask as usize & 7]
            } else {
                [3u8, 3, 3, 3, 4, 4, 4, 4][*mask as usize & 7]
            };
            for k in 0..n {
                r.push(if k < 2 {
                    d0.wrapping_add(k)
                } else {
                    d1.wrapping_add(k - 2)
                })
            }
        }
        _ => {}
    }
    r.retain(|x| *x != RZ);
    p.retain(|x| *x != PT);
    (r, p)
}

fn sr(s: &Src, o: &mut Vec<u8>) {
    if let Src::Reg(n) = s {
        o.push(*n)
    }
}

fn uses(i: &Inst) -> (Vec<u8>, Vec<u8>) {
    use Op::*;
    let mut r = vec![];
    let mut p = vec![];
    if !i.guard.is_always() {
        p.push(i.guard.reg)
    }
    match &i.op {
        Mov { s, .. }
        | Rro { s, .. }
        | I2f { s, .. }
        | F2i { s, .. }
        | F2f { s, .. }
        | I2i { s, .. } => sr(s, &mut r),
        Sel { a, b, p: q, .. }
        | Fmnmx { a, b, p: q, .. }
        | Fset { a, b, p: q, .. }
        | Fsetp { a, b, p: q, .. }
        | Isetp { a, b, p: q, .. }
        | Iset { a, b, p: q, .. } => {
            r.push(*a);
            sr(b, &mut r);
            p.push(q.reg)
        }
        Ffma { a, b, c, .. } | Xmad { a, b, c, .. } => {
            r.push(*a);
            sr(b, &mut r);
            sr(c, &mut r)
        }
        Fmul { a, b, .. }
        | Fadd { a, b, .. }
        | Iscadd { a, b, .. }
        | Shl { a, b, .. }
        | Shr { a, b, .. }
        | Lop { a, b, .. }
        | Iadd { a, b, .. } => {
            r.push(*a);
            sr(b, &mut r)
        }
        Iadd3 { a, b, c, .. } | Lop3 { a, b, c, .. } => {
            r.push(*a);
            sr(b, &mut r);
            r.push(*c)
        }
        Mufu { a, .. } => r.push(*a),
        Psetp { a, b, c, .. } | Pset { a, b, c, .. } => {
            p.push(a.reg);
            p.push(b.reg);
            p.push(c.reg)
        }
        Csetp { p: q, .. } => p.push(q.reg),
        R2p { a, mask, .. } => {
            r.push(*a);
            sr(mask, &mut r)
        }
        Ald { base, .. } | Ldc { base, .. } => r.push(*base),
        Ast { s, base, count, .. } => {
            r.push(*base);
            r.extend((0..*count).map(|k| s.wrapping_add(k)))
        }
        Ipa { base, mul, .. } => {
            r.push(*base);
            r.push(*mul)
        }
        Texs { a, b, target, .. } => {
            use TexTarget::*;
            r.push(*a);
            r.push(*b);
            if !matches!(target, D1LodZero | D2 | D2LodZero) {
                r.push(a.wrapping_add(1))
            }
            if matches!(
                target,
                D2LodLevelDepthCompare | Array2DLodZeroDepthCompare | CubeLodLevel
            ) {
                r.push(b.wrapping_add(1))
            }
        }
        Tmml { a, b, .. } => {
            // 2D coordinates in a, a + 1 (isa.md 4.4)
            r.push(*a);
            r.push(a.wrapping_add(1));
            r.push(*b)
        }
        _ => {}
    }
    r.retain(|x| *x != RZ);
    p.retain(|x| *x != PT);
    (r, p)
}

fn read_delay(op: &Op) -> i64 {
    match op {
        Op::Mufu { .. }
        | Op::F2f { .. }
        | Op::F2i { .. }
        | Op::I2f { .. }
        | Op::I2i { .. }
        | Op::Texs { .. }
        | Op::Tmml { .. } => 4,
        Op::Ast { .. } | Op::Ldc { .. } | Op::Ald { .. } => 2,
        _ => 0,
    }
}

fn is_flow(op: &Op) -> bool {
    matches!(
        op,
        Op::Bra { .. } | Op::Ssy { .. } | Op::Sync(_) | Op::Exit(_) | Op::Kil(_)
    )
}

/// Checker result.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub instructions: u64,
    /// Rule violations by name (rules 1-7 of isa.md 6.2).
    pub violations: BTreeMap<String, u64>,
    /// Sources of variable-latency ops rewritten before their read barrier (NVIDIA relies on
    /// same-unit order here; a warning, not a violation).
    pub war_warnings: u64,
    /// Words the decoder does not know.
    pub unknown: u64,
    pub examples: Vec<String>,
}

impl Report {
    /// All violations.
    pub fn total(&self) -> u64 {
        self.violations.values().sum()
    }
    /// Merge another report into this one.
    pub fn add(&mut self, o: &Report) {
        self.instructions += o.instructions;
        for (k, v) in &o.violations {
            *self.violations.entry(k.clone()).or_default() += v;
        }
        self.war_warnings += o.war_warnings;
        self.unknown += o.unknown;
        for e in &o.examples {
            if self.examples.len() < 20 {
                self.examples.push(e.clone());
            }
        }
    }
}

/// Decode instruction bundles (control word + 3 instructions per 32 bytes).
pub fn bundles(code: &[u8]) -> Vec<(Inst, u32)> {
    let mut v = vec![];
    for (bi, b) in code.chunks_exact(32).enumerate() {
        let sw = u64::from_le_bytes(b[0..8].try_into().unwrap());
        for j in 0..3 {
            let w = u64::from_le_bytes(b[8 + 8 * j..16 + 8 * j].try_into().unwrap());
            let addr = (bi * 32 + 8 + 8 * j) as u32;
            v.push((decode(w, addr), ((sw >> (21 * j)) & 0x1f_ffff) as u32));
        }
    }
    v
}

/// Check instruction bundles.
pub fn check(code: &[u8]) -> Report {
    let run = bundles(code);
    let targets: HashSet<u32> = run
        .iter()
        .filter_map(|(i, _)| match i.op {
            Op::Bra { target, .. } | Op::Ssy { target } => Some(target),
            _ => None,
        })
        .collect();
    let leaders: HashSet<usize> = (0..run.len())
        .filter(|&k| targets.contains(&run[k].0.addr) || (k > 0 && is_flow(&run[k - 1].0.op)))
        .collect();
    let mut rep = Report::default();
    let bump = |rep: &mut Report, k: &str, ex: String| {
        *rep.violations.entry(k.to_string()).or_default() += 1;
        if rep.examples.len() < 20 {
            rep.examples.push(ex);
        }
    };
    let mut t: i64 = 0;
    let mut ready_r: HashMap<u8, (i64, usize)> = HashMap::new();
    let mut ready_p: HashMap<u8, (i64, usize)> = HashMap::new();
    let mut pend_r: HashMap<u8, (u8, usize)> = HashMap::new();
    let mut pend_war: HashMap<u8, (u8, usize)> = HashMap::new();
    let mut prev_eff: i64 = 0;
    for (i, (inst, ctl)) in run.iter().enumerate() {
        if matches!(inst.op, Op::Unknown(_)) {
            rep.unknown += 1;
        }
        if leaders.contains(&i) {
            ready_r.clear();
            ready_p.clear();
            pend_r.clear();
            pend_war.clear();
        }
        t += prev_eff;
        let stall = (ctl & 15) as i64;
        let y1 = ctl >> 4 & 1 != 0;
        let wt = (ctl >> 11 & 63) as u8;
        let wr = (ctl >> 5 & 7) as u8;
        let rd = (ctl >> 8 & 7) as u8;
        let waited = wt;
        pend_r.retain(|_, (b, _)| waited >> *b & 1 == 0);
        pend_war.retain(|_, (b, _)| waited >> *b & 1 == 0);
        if i > 0 {
            let pctl = run[i - 1].1;
            let pwr = (pctl >> 5 & 7) as u8;
            let prd = (pctl >> 8 & 7) as u8;
            if (pwr != 7 && wt >> pwr & 1 != 0 || prd != 7 && wt >> prd & 1 != 0) && prev_eff < 2 {
                bump(
                    &mut rep,
                    "barrier waited one cycle after it was set",
                    format!("{inst}"),
                );
            }
        }
        let (ur, up) = uses(inst);
        let rdel = read_delay(&inst.op);
        for r in &ur {
            if let Some((ready, at)) = ready_r.get(r) {
                if t + rdel < *ready {
                    bump(
                        &mut rep,
                        "GPR read before fixed latency elapsed",
                        format!("r{r} {} -> {}", run[*at].0, inst),
                    );
                }
            }
            if let Some((_, at)) = pend_r.get(r) {
                bump(
                    &mut rep,
                    "GPR read with its variable-latency write not waited",
                    format!("r{r} {} -> {}", run[*at].0, inst),
                );
            }
        }
        for p in &up {
            if let Some((ready, at)) = ready_p.get(p) {
                if t < *ready {
                    bump(
                        &mut rep,
                        "predicate read before 13 cycles",
                        format!("p{p} {} -> {}", run[*at].0, inst),
                    );
                }
            }
        }
        let (dr, dp) = defs(&inst.op);
        for r in &dr {
            if let Some((_, at)) = pend_r.get(r) {
                bump(
                    &mut rep,
                    "GPR rewritten with a variable-latency write pending",
                    format!("r{r} {} -> {}", run[*at].0, inst),
                );
            }
            if pend_war.contains_key(r) {
                rep.war_warnings += 1;
            }
        }
        if wr != 7 {
            for r in &dr {
                pend_r.insert(*r, (wr, i));
                ready_r.remove(r);
            }
            for p in &dp {
                ready_p.insert(*p, (t + 13, i));
            }
            let bar = if rd != 7 { rd } else { wr };
            for r in &ur {
                if !dr.contains(r) {
                    pend_war.insert(*r, (bar, i));
                }
            }
        } else {
            for r in &dr {
                ready_r.insert(*r, (t + 6, i));
                pend_r.remove(r);
            }
            for p in &dp {
                ready_p.insert(*p, (t + 13, i));
            }
            if rd != 7 {
                for r in &ur {
                    pend_war.insert(*r, (rd, i));
                }
            }
        }
        // rule 1: variable-latency instructions set a write barrier
        let variable = matches!(
            inst.op,
            Op::Ald { .. }
                | Op::Ldc { .. }
                | Op::Ipa { .. }
                | Op::Texs { .. }
                | Op::Tmml { .. }
                | Op::Mufu { .. }
                | Op::F2f { .. }
                | Op::F2i { .. }
                | Op::I2f { .. }
                | Op::I2i { .. }
                | Op::S2r { .. }
        );
        if variable && wr == 7 {
            bump(
                &mut rep,
                "variable-latency instruction without a write barrier",
                format!("{inst}"),
            );
        }
        if !variable && wr != 7 {
            bump(
                &mut rep,
                "write barrier on a fixed-latency instruction",
                format!("{inst}"),
            );
        }
        // rule 7: a long stall with bit 4 set before a reader of its predicate
        if stall >= 12 && y1 && !dp.is_empty() {
            if let Some((next, _)) = run.get(i + 1) {
                if uses(next).1.iter().any(|p| dp.contains(p)) {
                    bump(
                        &mut rep,
                        "stall >= 12 with bit 4 set before its predicate's reader",
                        format!("{inst}"),
                    );
                }
            }
        }
        prev_eff = if stall >= 12 && y1 { 6 } else { stall };
        rep.instructions += 1;
    }
    rep
}
