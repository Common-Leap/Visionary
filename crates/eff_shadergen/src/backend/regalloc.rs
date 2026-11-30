//! Register allocation for straight-line code: live intervals are exact, so a scan in start
//! order colours them with as many registers as are live at once (pairs aside). Among free
//! registers the one freed longest ago is taken, which keeps a register's rewrite far from its
//! last read (fewer barrier waits); a new register is opened only when none is free.

use super::isel::{Selected, Vmi};
use super::mir::{MOp, PT_V};

/// Interval of a value: first write, last read (or the write itself when never read).
#[derive(Clone, Copy, Debug)]
struct Iv {
    start: usize,
    end: usize,
}

/// Whether two intervals may share a register. A value whose last read is at instruction `i`
/// frees its register for a value written by `i`.
fn disjoint(a: Iv, b: Iv) -> bool {
    a.end < b.start
        || b.end < a.start
        || (a.end == b.start && a.start < b.start)
        || (b.end == a.start && b.start < a.start)
}

fn intervals(n: usize, code: &[Vmi], gpr: bool, pins: &[Option<u8>]) -> Vec<Option<Iv>> {
    let mut iv: Vec<Option<Iv>> = vec![None; n];
    let mut touch = |v: u32, i: usize, def: bool| {
        if v == u32::MAX || v == PT_V {
            return;
        }
        let e = &mut iv[v as usize];
        match e {
            None => *e = Some(Iv { start: i, end: i }),
            Some(x) => {
                x.end = x.end.max(i);
                if def {
                    x.start = x.start.min(i);
                }
            }
        }
    };
    for (i, mi) in code.iter().enumerate() {
        if gpr {
            for d in mi.d {
                touch(d.v, i, true);
            }
            let uses: &[usize] = match mi.op {
                MOp::Mov(_) => &[1],
                MOp::Mov32i(_) | MOp::Ald(_) | MOp::Psetp | MOp::Kil | MOp::Exit => &[],
                MOp::Ipa { .. } => &[1],
                _ => &[0, 1, 2],
            };
            for &k in uses {
                touch(mi.s[k].v, i, false);
            }
        } else {
            for p in mi.pd {
                touch(p, i, true);
            }
            for p in mi.ps {
                touch(p.p, i, false);
            }
            touch(mi.guard.p, i, false);
        }
    }
    if gpr {
        // pinned outputs are read by EXIT
        for (v, p) in pins.iter().enumerate() {
            if p.is_some() {
                if let Some(x) = &mut iv[v] {
                    x.end = code.len() - 1;
                }
            }
        }
    }
    iv
}

/// Failure: the value that found no register, and the values live then.
pub struct Spill {
    pub at: u32,
    pub live: Vec<u32>,
}

/// Allocate `n` values of `widths` over `limit` registers. Returns base register per value.
fn scan(
    ivs: &[Option<Iv>],
    widths: &[u8],
    pins: &[Option<u8>],
    limit: usize,
) -> Result<(Vec<u8>, usize), Spill> {
    let mut order: Vec<usize> = (0..ivs.len()).filter(|&v| ivs[v].is_some()).collect();
    order.sort_by_key(|&v| (ivs[v].unwrap().start, ivs[v].unwrap().end));
    let mut base = vec![u8::MAX; ivs.len()];
    // holder[r]: value occupying register r
    let mut holder: Vec<Option<usize>> = vec![None; limit];
    let mut freed_at: Vec<usize> = vec![0; limit];
    let mut opened = 0usize;
    let pinned: Vec<(usize, Iv)> = (0..ivs.len())
        .filter_map(|v| Some((pins[v]? as usize, ivs[v]?)))
        .collect();
    for &p in &pinned {
        opened = opened.max(p.0 + 1);
    }
    for &v in &order {
        let me = ivs[v].unwrap();
        // release registers whose value is over
        for r in 0..limit {
            if let Some(h) = holder[r] {
                if disjoint(ivs[h].unwrap(), me) && ivs[h].unwrap().end <= me.start {
                    holder[r] = None;
                    freed_at[r] = ivs[h].unwrap().end;
                }
            }
        }
        let free = |r: usize, holder: &Vec<Option<usize>>| {
            r < limit
                && holder[r].is_none()
                && pinned
                    .iter()
                    .all(|&(pr, piv)| pr != r || pins[v] == Some(pr as u8) || disjoint(piv, me))
        };
        let w = widths[v] as usize;
        let pick = if let Some(p) = pins[v] {
            let r = p as usize;
            if holder[r].is_some() {
                None
            } else {
                Some(r)
            }
        } else {
            let mut best: Option<usize> = None;
            let step = if w == 2 { 2 } else { 1 };
            let mut r = 0;
            while r + w <= opened {
                if (0..w).all(|k| free(r + k, &holder)) {
                    let age = freed_at[r];
                    if best.is_none_or(|b| age < freed_at[b]) {
                        best = Some(r);
                    }
                }
                r += step;
            }
            if best.is_none() {
                // open new registers (pairs start even)
                let mut r = opened;
                if w == 2 && r % 2 == 1 {
                    r += 1;
                }
                while r + w <= limit && !(0..w).all(|k| free(r + k, &holder)) {
                    r += step;
                }
                if r + w <= limit {
                    best = Some(r);
                }
            }
            best
        };
        let Some(r) = pick else {
            let live = order
                .iter()
                .copied()
                .filter(|&u| base[u] != u8::MAX && !disjoint(ivs[u].unwrap(), me))
                .map(|u| u as u32)
                .collect();
            return Err(Spill { at: v as u32, live });
        };
        for k in 0..w {
            holder[r + k] = Some(v);
        }
        opened = opened.max(r + w);
        base[v] = r as u8;
    }
    Ok((base, opened))
}

/// Physical GPR base per vreg and the register count, or the vregs live where it ran out.
pub fn gprs(sel: &Selected, limit: usize) -> Result<(Vec<u8>, usize), Spill> {
    let ivs = intervals(sel.widths.len(), &sel.code, true, &sel.pins);
    scan(&ivs, &sel.widths, &sel.pins, limit)
}

/// Physical predicate per vpred (P0..P6).
pub fn preds(sel: &Selected) -> Result<Vec<u8>, Spill> {
    let n = sel.preds as usize;
    let ivs = intervals(n, &sel.code, false, &vec![None; n]);
    scan(&ivs, &vec![1; n], &vec![None; n], 7).map(|x| x.0)
}
