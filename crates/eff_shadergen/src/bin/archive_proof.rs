//! `archive_proof <corpus dir> [out dir]`: the proof runs for `archive`.
//!
//! 1. Unedited: `write(read(x)) == x` and `audit(x)` for every archive.
//! 2. Edited: in every graphics and compute archive, programs get another file's stages, whole
//!    programs are replaced, and programs are added. The output must read back the expected
//!    programs in this reader, eff_wgpu's and effect_library's, pass `audit`, be a fixed point of
//!    read/write, and sit in the PTCL so effect_library's and eff_wgpu's PTCL readers find it.
//! 3. effect_library's writer: its output gets `rewrite`, which must pass `audit` with the same
//!    programs; also counts how often effect_library alone leaves too little pool slack.
//!
//! With an out dir, the first edited .eff is written there for inspection.

use eff_shadergen::archive::{self, Archive, ProgramData, Reflection, Stage, FRAGMENT, VERTEX};
use std::collections::BTreeMap;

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

#[derive(Default)]
struct Tally(BTreeMap<String, [u64; 2]>);
impl Tally {
    fn add(&mut self, k: &str, ok: bool) -> bool {
        let e = self.0.entry(k.to_string()).or_default();
        e[0] += 1;
        e[1] += ok as u64;
        ok
    }
}

// Where an expected stage came from: (archive is the donor, program index).
type Src = (bool, usize);

struct Expect {
    data: ProgramData,
    src: [Option<Src>; 6],
}

fn wgpu_bindings(r: &Option<Vec<archive::Binding>>) -> Vec<(String, i32)> {
    r.iter()
        .flatten()
        .map(|b| (b.name.clone(), b.slot))
        .collect()
}

fn check_wgpu(out: &[u8], exp: &[Expect]) -> Result<(), String> {
    let f = eff_wgpu::bnsh::ShaderFile::read(out).map_err(|e| e.0)?;
    if f.programs.len() != exp.len() {
        return Err("program count".into());
    }
    for (p, e) in exp.iter().enumerate() {
        for s in 0..6 {
            match (&f.programs[p].stages[s], &e.data.stages[s]) {
                (None, None) => {}
                (Some(g), Some(w)) => {
                    let code = [&w.code[..g.prefix], &g.code[..]].concat();
                    let r = w.reflection.clone().unwrap_or_default();
                    let gb = |v: &Vec<eff_wgpu::bnsh::Binding>| {
                        v.iter()
                            .map(|b| (b.name.clone(), b.slot))
                            .collect::<Vec<_>>()
                    };
                    let want_prefix = if s == archive::COMPUTE { 0 } else { 0x30 };
                    if g.prefix != want_prefix || code != w.code || g.control != w.control {
                        return Err(format!("program {p} stage {s} code/control"));
                    }
                    let Reflection {
                        inputs,
                        outputs,
                        samplers,
                        constant_buffers,
                        ..
                    } = &r;
                    if gb(&g.reflection.inputs) != wgpu_bindings(inputs)
                        || gb(&g.reflection.outputs) != wgpu_bindings(outputs)
                        || gb(&g.reflection.samplers) != wgpu_bindings(samplers)
                        || gb(&g.reflection.constant_buffers) != wgpu_bindings(constant_buffers)
                    {
                        return Err(format!("program {p} stage {s} reflection"));
                    }
                }
                _ => return Err(format!("program {p} stage {s} presence")),
            }
        }
    }
    Ok(())
}

fn check_el(
    out: &[u8],
    exp: &[Expect],
    own: &effect_library::bnsh::BnshFile,
    donor: &effect_library::bnsh::BnshFile,
) -> Result<(), String> {
    let f = effect_library::bnsh::BnshFile::read(out).map_err(|e| e.to_string())?;
    if f.variations.len() != exp.len() {
        return Err("program count".into());
    }
    for (p, e) in exp.iter().enumerate() {
        let g = &f.variations[p].binary_program;
        for s in 0..6 {
            match (&g.stages[s], &e.data.stages[s]) {
                (None, None) => {}
                (Some(gs), Some(w)) => {
                    if gs.byte_code != w.code || gs.control_code != w.control {
                        return Err(format!("program {p} stage {s} code/control"));
                    }
                    let (is_donor, sp) = e.src[s].unwrap();
                    let src = if is_donor { donor } else { own };
                    let want = &src.variations[sp].binary_program.reflections[s];
                    if format!("{:?}", g.reflections[s]) != format!("{want:?}") {
                        return Err(format!("program {p} stage {s} reflection"));
                    }
                }
                _ => return Err(format!("program {p} stage {s} presence")),
            }
        }
    }
    Ok(())
}

/// Edits `own` with stages and programs from `donor`; returns the archive bytes and what each
/// program must read back as.
fn edit(own: &Archive, donor: &Archive) -> (Vec<u8>, Vec<Expect>, usize, usize) {
    let mut a = own.clone();
    let n = own.program_count();
    let dn = donor.program_count();
    let compute = own.stage(0, archive::COMPUTE).is_some();
    let mut exp: Vec<Expect> = (0..n)
        .map(|p| {
            let data = own.program_data(p).unwrap();
            let src = std::array::from_fn(|s| data.stages[s].as_ref().map(|_| (false, p)));
            Expect { data, src }
        })
        .collect();
    let (mut replaced, mut added) = (0, 0);
    #[allow(clippy::needless_range_loop)]
    for p in 0..n {
        let q = (p * 7 + 3) % dn;
        if compute {
            if p % 2 == 0 {
                let d = donor.program_data(q).unwrap();
                a.replace_program(p, &d).unwrap();
                exp[p] = Expect {
                    src: std::array::from_fn(|s| d.stages[s].as_ref().map(|_| (true, q))),
                    data: d,
                };
                replaced += 1;
            }
            continue;
        }
        match p % 3 {
            0 => {
                // Donor vertex stage, fragment stage of the next program of this archive.
                let vs = donor.stage(q, VERTEX).unwrap();
                let o = (p + 1) % n;
                let fs = own.stage(o, FRAGMENT).unwrap();
                a.replace_stage(p, VERTEX, &vs).unwrap();
                a.replace_stage(p, FRAGMENT, &fs).unwrap();
                exp[p].data.stages[VERTEX] = Some(vs);
                exp[p].data.stages[FRAGMENT] = Some(fs);
                exp[p].src[VERTEX] = Some((true, q));
                exp[p].src[FRAGMENT] = Some((false, o));
                replaced += 1;
            }
            1 => {
                let d = donor.program_data(q).unwrap();
                a.replace_program(p, &d).unwrap();
                exp[p] = Expect {
                    src: std::array::from_fn(|s| d.stages[s].as_ref().map(|_| (true, q))),
                    data: d,
                };
                replaced += 1;
            }
            _ => {}
        }
    }
    // Added programs: a donor program, a copy of an unedited own program, and a mix.
    let mut adds: Vec<Expect> = vec![];
    let d0 = donor.program_data(dn / 2).unwrap();
    adds.push(Expect {
        src: std::array::from_fn(|s| d0.stages[s].as_ref().map(|_| (true, dn / 2))),
        data: d0,
    });
    let o0 = own.program_data(n - 1).unwrap();
    adds.push(Expect {
        src: std::array::from_fn(|s| o0.stages[s].as_ref().map(|_| (false, n - 1))),
        data: o0,
    });
    if !compute {
        let vs: Stage = own.stage(0, VERTEX).unwrap();
        let fs: Stage = donor.stage(dn - 1, FRAGMENT).unwrap();
        let mut src: [Option<Src>; 6] = Default::default();
        src[VERTEX] = Some((false, 0));
        src[FRAGMENT] = Some((true, dn - 1));
        adds.push(Expect {
            data: ProgramData::graphics(vs, fs),
            src,
        });
    }
    for e in adds {
        let i = a.add_program(&e.data).unwrap();
        assert_eq!(i, exp.len());
        exp.push(e);
        added += 1;
    }
    (a.write(), exp, replaced, added)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut files = vec![];
    walk(std::path::Path::new(&args[1]), &mut files);
    files.sort();
    let out_dir = args.get(2).map(std::path::PathBuf::from);
    let mut t = Tally::default();
    let mut shown = 0;
    let mut note = |m: String| {
        if shown < 30 {
            println!("  {m}");
            shown += 1;
        }
    };
    // Load every archive once: (file, eff, gfx, compute).
    let mut all = vec![];
    for f in &files {
        let eff = std::fs::read(f).unwrap();
        let Ok(pr) = archive::eff_ptcl_range(&eff) else {
            continue;
        };
        let at = archive::ptcl_archives(&eff[pr.clone()]).unwrap();
        let ptcl = &eff[pr];
        let g = ptcl[at.graphics].to_vec();
        let c = ptcl[at.compute.unwrap()].to_vec();
        all.push((
            f.file_name().unwrap().to_string_lossy().to_string(),
            eff,
            g,
            c,
        ));
    }
    let (mut bytes, mut gprogs, mut cprogs) = (0u64, 0usize, 0usize);
    let (mut replaced, mut added, mut stages_checked) = (0usize, 0usize, 0usize);
    let mut min_slack = usize::MAX;
    let mut el_short = 0usize;
    for (i, (name, eff, g, c)) in all.iter().enumerate() {
        let (_, _, dg, dc) = &all[(i + 1) % all.len()];
        let pr = archive::eff_ptcl_range(eff).unwrap();
        let ptcl = &eff[pr.clone()];
        let mut outs: Vec<Vec<u8>> = vec![];
        for (kind, x, donor) in [("gfx", g, dg), ("compute", c, dc)] {
            bytes += x.len() as u64;
            // 1. unedited
            let a = match Archive::read(x) {
                Ok(a) => a,
                Err(e) => {
                    t.add("1 read", false);
                    note(format!("{name} {kind} read: {e}"));
                    continue;
                }
            };
            t.add("1 read", true);
            if kind == "gfx" {
                gprogs += a.program_count()
            } else {
                cprogs += a.program_count()
            }
            let y = a.write();
            if !t.add("1 write(read(x)) == x", y == *x) {
                let first = y
                    .iter()
                    .zip(x.iter())
                    .position(|(p, q)| p != q)
                    .unwrap_or(y.len().min(x.len()));
                note(format!(
                    "{name} {kind} differs at {first:#x} (len {:#x} vs {:#x})",
                    y.len(),
                    x.len()
                ));
            }
            let au = archive::audit(x);
            if !t.add("1 audit(game archive) ok", au.ok()) {
                note(format!("{name} {kind} game audit {au:?}"));
            }
            // 2. edited
            let da = Archive::read(donor).unwrap();
            let (out, exp, r, ad) = edit(&a, &da);
            replaced += r;
            added += ad;
            stages_checked += exp
                .iter()
                .map(|e| e.data.stages.iter().flatten().count())
                .sum::<usize>();
            let back = Archive::read(&out).unwrap();
            let ours = back.program_count() == exp.len()
                && exp
                    .iter()
                    .enumerate()
                    .all(|(p, e)| back.program_data(p).as_ref() == Some(&e.data));
            t.add("2a our reader reads the programs put in", ours);
            if let Err(e) = check_wgpu(&out, &exp) {
                t.add("2b eff_wgpu reads the programs put in", false);
                note(format!("{name} {kind} eff_wgpu: {e}"));
            } else {
                t.add("2b eff_wgpu reads the programs put in", true);
            }
            let elo = effect_library::bnsh::BnshFile::read(x).unwrap();
            let eld = effect_library::bnsh::BnshFile::read(donor).unwrap();
            if let Err(e) = check_el(&out, &exp, &elo, &eld) {
                t.add("2c effect_library reads the programs put in", false);
                note(format!("{name} {kind} effect_library: {e}"));
            } else {
                t.add("2c effect_library reads the programs put in", true);
            }
            let au = archive::audit(&out);
            if !t.add("2d audit(edited) ok", au.ok()) {
                note(format!("{name} {kind} edited audit {au:?}"));
            }
            min_slack = min_slack.min(archive::pool_slack(&out).unwrap());
            t.add("2e write(read(edited)) == edited", back.write() == out);
            // `back` was read from the file, one block per stored offset.
            t.add(
                "2f identical code and control blocks stored once in the file",
                {
                    let codes: std::collections::HashSet<&[u8]> = exp
                        .iter()
                        .flat_map(|e| e.data.stages.iter().flatten().map(|s| &s.code[..]))
                        .collect();
                    let ctrls: std::collections::HashSet<&[u8]> = exp
                        .iter()
                        .flat_map(|e| e.data.stages.iter().flatten().map(|s| &s.control[..]))
                        .collect();
                    back.code_block_count() == codes.len()
                        && back.control_block_count() == ctrls.len()
                },
            );
            outs.push(out);
            // 3. effect_library's writer, then rewrite
            let el = effect_library::bnsh::canonicalize(x).unwrap();
            if !archive::pool_slack_ok(&el) {
                el_short += 1;
            }
            t.add(
                "3 audit(effect_library output alone) ok",
                archive::audit(&el).ok(),
            );
            let fixed = archive::rewrite(&el).unwrap();
            let fa = Archive::read(&fixed).unwrap();
            let same = fa.program_count() == a.program_count()
                && (0..a.program_count()).all(|p| fa.program_data(p) == a.program_data(p));
            t.add(
                "3a rewrite(effect_library output) has the same programs",
                same,
            );
            let au = archive::audit(&fixed);
            if !t.add("3b audit(rewrite(effect_library output)) ok", au.ok()) {
                note(format!("{name} {kind} rewrite audit {au:?}"));
            }
            t.add(
                "3c rewrite(effect_library output) == game archive",
                fixed == *x,
            );
        }
        if outs.len() != 2 {
            continue;
        }
        // 2g PTCL placement of the edited archives.
        t.add(
            "2g replace_in_ptcl(original archive) == ptcl",
            archive::replace_in_ptcl(ptcl, g).unwrap() == ptcl,
        );
        t.add(
            "2g rewrite_eff(game file) == file",
            archive::rewrite_eff(eff).unwrap() == *eff,
        );
        let p2 = archive::replace_archives_in_ptcl(ptcl, Some(&outs[0]), Some(&outs[1])).unwrap();
        let at = archive::ptcl_archives(&p2).unwrap();
        let layout = at.graphics.start.is_multiple_of(4096)
            && at.compute.as_ref().is_some_and(|c| {
                c.start.is_multiple_of(4096) && c.start >= at.graphics.end && c.end == p2.len()
            })
            && u32::from_le_bytes(p2[0x1c..0x20].try_into().unwrap()) as usize == p2.len();
        t.add("2g PTCL layout (4096 aligned, compute last, size)", layout);
        let lib_ok = match effect_library::ptcl_file::PtclFile::load(&p2) {
            Ok(l) => {
                let s = l.shader_info.as_ref().unwrap();
                s.binary_data.as_deref() == Some(&outs[0][..])
                    && s.compute_binary.as_deref() == Some(&outs[1][..])
            }
            Err(e) => {
                note(format!("{name} effect_library PTCL: {e}"));
                false
            }
        };
        t.add(
            "2g effect_library PtclFile finds both edited archives",
            lib_ok,
        );
        let eff2 = archive::replace_in_eff(eff, Some(&outs[0]), Some(&outs[1])).unwrap();
        let namco_ok = effect_library::namco_file::NamcoEffectFile::load(&eff2)
            .is_ok_and(|n| n.ptcl_file.is_some());
        t.add(
            "2g effect_library NamcoEffectFile loads the edited .eff",
            namco_ok,
        );
        let grsn = eff_wgpu::ptcl::top_level(&p2)
            .into_iter()
            .find(|h| &h.magic == b"GRSN")
            .unwrap();
        let gsc = eff_wgpu::ptcl::header(&p2, grsn.first_child().unwrap()).unwrap();
        let wg_ok = p2[grsn.data_at()..grsn.data_at() + grsn.size as usize] == outs[0][..]
            && p2[gsc.data_at()..gsc.data_at() + gsc.size as usize] == outs[1][..]
            && eff_wgpu::ptcl::emitter_sets(&p2).len() == eff_wgpu::ptcl::emitter_sets(ptcl).len()
            && eff_wgpu::bnsh::ShaderFile::read(
                &p2[grsn.data_at()..grsn.data_at() + grsn.size as usize],
            )
            .is_ok();
        t.add(
            "2g eff_wgpu PTCL reader finds both edited archives and all emitter sets",
            wg_ok,
        );
        if i == 0 {
            if let Some(d) = &out_dir {
                std::fs::create_dir_all(d).unwrap();
                std::fs::write(d.join(format!("edited_{name}")), &eff2).unwrap();
            }
        }
    }
    println!(
        "archives {} bytes {bytes} graphics programs {gprogs} compute programs {cprogs}",
        all.len() * 2
    );
    println!("edited: {replaced} programs replaced or given new stages, {added} programs added, {stages_checked} stages checked per reader, min pool slack {min_slack:#x}");
    println!("effect_library 1.1.4 writer alone leaves <= 0x400 pool slack in {el_short} archives");
    for (k, [n, ok]) in &t.0 {
        println!("{ok:6}/{n:<6} {k}");
    }
}
