//! Control words for in-order code, per isa.md 6.3:
//!
//! - fixed-latency results are read 6 cycles after issue (MUFU/conversion/TEXS readers 2,
//!   AST/LDC/ALD readers 4), predicates 13;
//! - variable-latency ops set a write barrier, and the first reader or rewriter of a result waits
//!   on it; a source of an op in flight is rewritten only after that op's barrier (AST: its read
//!   barrier) is waited;
//! - a barrier is never waited by the instruction right after its setter unless that setter
//!   stalls 2 or more;
//! - stall 1 by default, bit 4 (yield) set for stalls below 12 and clear for 12..15 so long
//!   stalls take full effect; no dual issue; reuse flags 0.

use super::encode::ctl;
use super::mir::{Class, MOp, Phys};

/// The 21 control bits for each instruction.
pub fn schedule(code: &[Phys]) -> Vec<u32> {
    let n = code.len();
    let mut stall = vec![1u8; n];
    let mut wr = vec![7u8; n];
    let mut rd = vec![7u8; n];
    let mut wait = vec![0u8; n];
    // GPR ready cycle from fixed producers, pending write barrier, barriers to wait before rewrite
    let mut ready_r = [i64::MIN; 256];
    let mut pend_r: [Option<u8>; 256] = [None; 256];
    let mut war_r = [0u8; 256];
    let mut ready_p = [i64::MIN; 8];
    let mut busy = [false; 6];
    let mut set_at = [0usize; 6];
    let mut t: i64 = 0;
    for i in 0..n {
        let mi = &code[i];
        let class = mi.op.class();
        let (defs, uses, pdefs, puses) = (mi.defs(), mi.uses(), mi.pdefs(), mi.puses());
        // 1. barriers to wait on
        let mut w = 0u8;
        for &r in uses.iter().chain(&defs) {
            if let Some(b) = pend_r[r as usize] {
                w |= 1 << b;
            }
        }
        for &r in &defs {
            w |= war_r[r as usize];
        }
        if mi.op == MOp::Exit {
            // results still in flight complete before the end
            for b in pend_r.iter().flatten() {
                w |= 1 << b;
            }
        }
        // 2. a barrier for this instruction
        let mine = match class {
            Class::Variable | Class::Store => {
                let free: Vec<usize> = (0..6).filter(|&b| !busy[b] || w >> b & 1 != 0).collect();
                let b = if let Some(&b) = free
                    .iter()
                    .min_by_key(|&&b| (busy[b] as u8 == 0 && w >> b & 1 == 0, set_at[b]))
                {
                    // prefer a barrier this instruction waits on anyway, then the oldest
                    b
                } else {
                    let b = (0..6).min_by_key(|&b| set_at[b]).unwrap();
                    w |= 1 << b;
                    b
                };
                Some(b as u8)
            }
            _ => None,
        };
        // apply the waits
        for b in 0..6u8 {
            if w >> b & 1 != 0 {
                busy[b as usize] = false;
                for r in 0..256 {
                    if pend_r[r] == Some(b) {
                        pend_r[r] = None;
                    }
                    war_r[r] &= !(1 << b);
                }
            }
        }
        // 3. issue time
        let mut need = i64::MIN;
        let delay = mi.op.read_delay();
        for &r in &uses {
            need = need.max(ready_r[r as usize].saturating_sub(delay));
        }
        for &p in &puses {
            need = need.max(ready_p[p as usize]);
        }
        if i > 0 {
            let mut s = i64::from(stall[i - 1]);
            if need != i64::MIN {
                s = s.max(need - t);
            }
            let setter = [wr[i - 1], rd[i - 1]];
            if setter.iter().any(|&b| b != 7 && w >> b & 1 != 0) {
                s = s.max(2);
            }
            if code[i - 1].op.class() == Class::Flow {
                s = s.max(5);
            }
            stall[i - 1] = s.clamp(1, 15) as u8;
            t += i64::from(stall[i - 1]);
        }
        wait[i] = w;
        // 4. record what this instruction leaves in flight
        match (class, mine) {
            (Class::Variable, Some(b)) => {
                wr[i] = b;
                busy[b as usize] = true;
                set_at[b as usize] = i + 1;
                for &r in &defs {
                    pend_r[r as usize] = Some(b);
                    ready_r[r as usize] = i64::MIN;
                }
                for &r in &uses {
                    if !defs.contains(&r) {
                        war_r[r as usize] |= 1 << b;
                    }
                }
            }
            (Class::Store, Some(b)) => {
                rd[i] = b;
                busy[b as usize] = true;
                set_at[b as usize] = i + 1;
                for &r in &uses {
                    war_r[r as usize] |= 1 << b;
                }
            }
            _ => {
                for &r in &defs {
                    ready_r[r as usize] = t + 6;
                }
            }
        }
        for &p in &pdefs {
            ready_p[p as usize] = t + 13;
        }
    }
    (0..n)
        .map(|i| {
            let s = stall[i];
            ctl(s, s < 12, wr[i], rd[i], wait[i], 0)
        })
        .collect()
}
