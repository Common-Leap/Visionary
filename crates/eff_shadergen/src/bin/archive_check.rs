//! `archive_check <file or dir>...`: runs `archive::audit` (the container probe's checks) on every
//! shader archive in the given .eff, PTCL or BNSH files and prints the failures and the totals.

use eff_shadergen::archive::{self, Audit};

fn walk(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    if p.is_dir() {
        let mut v: Vec<_> = std::fs::read_dir(p)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        v.sort();
        for e in v {
            walk(&e, out);
        }
    } else if !p.file_name().unwrap().to_string_lossy().starts_with('_') {
        out.push(p.to_path_buf());
    }
}

/// The archives in a file: (label, bytes).
fn archives(d: &[u8]) -> Vec<(&'static str, &[u8])> {
    let ptcl = match &d[..4.min(d.len())] {
        b"BNSH" => return vec![("bnsh", d)],
        b"EFFN" => match archive::eff_ptcl_range(d) {
            Ok(r) => &d[r],
            Err(_) => return vec![],
        },
        b"VFXB" => d,
        _ => return vec![],
    };
    let Ok(at) = archive::ptcl_archives(ptcl) else {
        return vec![];
    };
    let mut v = vec![("gfx", &ptcl[at.graphics])];
    if let Some(c) = at.compute {
        v.push(("compute", &ptcl[c]));
    }
    v
}

fn main() {
    let mut files = vec![];
    for a in std::env::args().skip(1) {
        walk(std::path::Path::new(&a), &mut files);
    }
    let mut t = Audit::default();
    let (mut n, mut ok, mut min_slack) = (0, 0, i64::MAX);
    for f in &files {
        let Ok(d) = std::fs::read(f) else { continue };
        for (kind, x) in archives(&d) {
            let a = archive::audit(x);
            n += 1;
            if a.ok() {
                ok += 1;
            } else {
                println!("FAIL {} {kind}: {a:?}", f.display());
            }
            min_slack = min_slack.min(a.pool_slack);
            t.bytes += a.bytes;
            t.unattributed += a.unattributed;
            t.overlapping += a.overlapping;
            t.bad_gaps += a.bad_gaps;
            t.nonzero_reserved += a.nonzero_reserved;
            t.rlt_only += a.rlt_only;
            t.parse_only += a.parse_only;
            t.rlt_zero += a.rlt_zero;
            t.rlt_outside += a.rlt_outside;
            t.misaligned_code += a.misaligned_code;
            t.bad_dicts += a.bad_dicts;
            t.dicts += a.dicts;
            t.errors.extend(a.errors);
        }
    }
    println!(
        "archives {n} passing {ok} bytes {} unattributed {} overlapping {} bad_gaps {} nonzero_reserved {} rlt_only {} parse_only {} rlt_zero {} rlt_outside {} misaligned_code {} dicts {} bad_dicts {} min_pool_slack {min_slack:#x} errors {}",
        t.bytes, t.unattributed, t.overlapping, t.bad_gaps, t.nonzero_reserved, t.rlt_only, t.parse_only, t.rlt_zero, t.rlt_outside, t.misaligned_code, t.dicts, t.bad_dicts, t.errors.len()
    );
}
