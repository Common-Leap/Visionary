//! Runs the interpreter over the corpus.
//!
//! - `vcheck [robust] [samples]`: every distinct vertex and pixel half on harness inputs; prints
//!   errors by kind, step-limit hits and non-finite outputs of alive particles.
//! - `vcheck self [samples]`: self-consistency (identical halves with identical emitter data
//!   agree; keys.rs-animated halves agree with the original).
//! - `vcheck trace <file> <program> <vs|fs> [sample]`: an instruction trace of one stage, on
//!   the inputs of the first part drawing with that program.
//!
//! The corpus root is `EFF_CORPUS` or the default in `harness::corpus_root`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use eff_shadergen::harness::{self, CorpusFile, Life, PartInputs, Tolerance};
use eff_shadergen::interp::{self, Error, Kind, Machine};
use eff_shadergen::ir::{self, Output};
use eff_wgpu::bnsh::Stage;
use eff_wgpu::maxwell::keys;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("robust");
    let num = |i: usize, d: usize| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    match mode {
        "robust" => robust(num(1, 8)),
        "self" => self_consistency(num(1, 8)),
        "trace" => trace(&args[1..]),
        other => eprintln!("unknown mode {other}"),
    }
}

fn kind_of(e: &Error) -> String {
    match e {
        Error::Layout(s) => format!("layout: {s}"),
        Error::UnknownOp { word, .. } => format!("unknown op {:04x}", word >> 48),
        Error::Unsupported { what, .. } => format!("unsupported {what}"),
        Error::StepLimit { .. } => "step limit".into(),
        Error::Fault { what, .. } => format!("fault: {what}"),
    }
}

#[derive(Default)]
struct Tally {
    stages: usize,
    ok: usize,
    failed: usize,
    step_limit: usize,
    non_finite: usize,
    errors: BTreeMap<String, (usize, String)>,
    runs: usize,
    alive_runs: usize,
}

impl Tally {
    fn add(&mut self, o: Tally) {
        self.stages += o.stages;
        self.ok += o.ok;
        self.failed += o.failed;
        self.step_limit += o.step_limit;
        self.non_finite += o.non_finite;
        self.runs += o.runs;
        self.alive_runs += o.alive_runs;
        for (k, (n, ex)) in o.errors {
            let e = self.errors.entry(k).or_insert((0, String::new()));
            e.0 += n;
            if e.1.matches(" | ").count() < 4 {
                if !e.1.is_empty() {
                    e.1.push_str(" | ");
                }
                e.1.push_str(&ex);
            }
        }
    }

    fn print(&self, name: &str) {
        println!(
            "{name}: {} distinct, {} ran every sample, {} failed ({} step limit), {} with a \
             non-finite output on an alive sample; {} runs ({} alive)",
            self.stages,
            self.ok,
            self.failed,
            self.step_limit,
            self.non_finite,
            self.runs,
            self.alive_runs
        );
        for (k, (n, ex)) in &self.errors {
            println!("  {n:6} {k}   e.g. {ex}");
        }
    }
}

fn finite_outputs(r: &ir::Result) -> bool {
    r.outputs.values().all(|&w| f32::from_bits(w).is_finite())
}

/// Run one stage on `samples` samples and tally the outcome.
fn check_stage(
    stage: &Stage,
    kind: Kind,
    inputs: &PartInputs,
    samples: usize,
    where_: &str,
) -> Tally {
    let mut t = Tally {
        stages: 1,
        ..Default::default()
    };
    let m = match Machine::new(stage, kind) {
        Ok(m) => m,
        Err(e) => {
            t.failed = 1;
            t.errors.insert(kind_of(&e), (1, where_.into()));
            return t;
        }
    };
    let mut failed = None;
    let mut non_finite = None;
    for i in 0..samples {
        let s = inputs.sample(i);
        t.runs += 1;
        match m.run(&s) {
            Ok(r) => {
                if s.life == Life::Alive || kind == Kind::Pixel {
                    t.alive_runs += 1;
                    let age = s.time() - s.attrs["sysLocalVecAttr"][3];
                    if !finite_outputs(&r) && non_finite.is_none_or(|(_, a)| a <= 1.0) {
                        non_finite = Some((i, age));
                    }
                }
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    match failed {
        None => t.ok = 1,
        Some(e) => {
            t.failed = 1;
            if matches!(e, Error::StepLimit { .. }) {
                t.step_limit = 1;
            }
            t.errors.insert(kind_of(&e), (1, format!("{where_} {e}")));
        }
    }
    if let Some((i, age)) = non_finite {
        t.non_finite = 1;
        let what = if age <= 1.0 && kind == Kind::Vertex {
            "non-finite output (alive, only at age 0 or 1)"
        } else {
            "non-finite output (alive)"
        };
        t.errors
            .insert(what.into(), (1, format!("{where_} sample {i}")));
    }
    t
}

/// Call `f` with every corpus file and its index in sorted order, on several threads.
fn for_files(f: &(dyn Fn(usize, &CorpusFile) + Sync)) {
    let root = harness::corpus_root();
    let files = harness::corpus_files(&root);
    let next = Mutex::new(0usize);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(6);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let i = {
                    let mut n = next.lock().unwrap();
                    let i = *n;
                    *n += 1;
                    i
                };
                let Some(path) = files.get(i) else { break };
                match CorpusFile::load(&root, path) {
                    Ok(file) => f(i, &file),
                    Err(e) => eprintln!("{e}"),
                }
            });
        }
    });
}

fn robust(samples: usize) {
    // Each distinct half runs on the inputs of the first part (in file order) that draws it.
    type Results = HashMap<u64, ((usize, usize), Tally)>;
    let results: Mutex<[Results; 2]> = Mutex::new([HashMap::new(), HashMap::new()]);
    let parts = Mutex::new(0usize);
    for_files(&|fi, file| {
        let mut local: [Results; 2] = [HashMap::new(), HashMap::new()];
        for (pi, part) in file.parts.iter().enumerate() {
            for (k, kind) in [(0, Kind::Vertex), (1, Kind::Pixel)] {
                let stage = if k == 0 {
                    file.vertex(part)
                } else {
                    file.pixel(part)
                };
                let Some(stage) = stage else { continue };
                let key = harness::instruction_key(stage);
                if local[k].contains_key(&key) {
                    continue;
                }
                let where_ = format!("{} prog {}", file.rel, part.shader_index);
                let t = check_stage(stage, kind, &part.inputs(1), samples, &where_);
                local[k].insert(key, ((fi, pi), t));
            }
        }
        *parts.lock().unwrap() += file.parts.len();
        let mut all = results.lock().unwrap();
        for (a, l) in all.iter_mut().zip(local) {
            for (key, v) in l {
                match a.get(&key) {
                    Some(old) if old.0 <= v.0 => {}
                    _ => {
                        a.insert(key, v);
                    }
                }
            }
        }
    });
    println!("parts {}", parts.lock().unwrap());
    let results = results.into_inner().unwrap();
    for (name, r) in ["vertex halves", "pixel halves"].into_iter().zip(results) {
        let mut sorted: Vec<_> = r.into_values().collect();
        sorted.sort_by_key(|(at, _)| *at);
        let mut t = Tally::default();
        for (_, x) in sorted {
            t.add(x);
        }
        t.print(name);
    }
}

fn self_consistency(samples: usize) {
    // (a) parts with an instruction-identical vertex half, the same literals and the same
    // emitter data bytes: their outputs must be identical.
    type Key = (u64, Vec<u8>, Vec<u8>);
    let groups: Mutex<HashMap<Key, (Stage, PartInputs, usize)>> = Mutex::new(HashMap::new());
    let stats = Mutex::new([0usize; 7]);
    for_files(&|_, file| {
        for part in &file.parts {
            let Some(vs) = file.vertex(part) else {
                continue;
            };
            let key = (
                harness::instruction_key(vs),
                vs.literals().to_vec(),
                part.raw.data.clone(),
            );
            let inputs = PartInputs::from_fixed(
                &part.fixed,
                eff_wgpu::static_block::custom_block(&part.raw),
                7,
            );
            let mut g = groups.lock().unwrap();
            match g.get_mut(&key) {
                None => {
                    g.insert(key, (vs.clone(), inputs, 1));
                }
                Some((first, first_inputs, count)) => {
                    *count += 1;
                    if *count > 2 {
                        continue;
                    }
                    let (first, first_inputs) = (first.clone(), first_inputs.clone());
                    drop(g);
                    let (ma, mb) = (
                        Machine::new(&first, Kind::Vertex),
                        Machine::new(vs, Kind::Vertex),
                    );
                    let (Ok(ma), Ok(mb)) = (ma, mb) else { continue };
                    let mut same = true;
                    for i in 0..samples {
                        let (sa, sb) = (first_inputs.sample(i), inputs.sample(i));
                        if ma.run(&sa).ok() != mb.run(&sb).ok() {
                            same = false;
                        }
                    }
                    let mut s = stats.lock().unwrap();
                    s[0] += 1;
                    s[1] += usize::from(same);
                }
            }
        }
        // (b) keys.rs-animated halves against the original, on the part's own inputs.
        for part in &file.parts {
            let Some(vs) = file.vertex(part) else {
                continue;
            };
            if part.index % 7 != 0 {
                continue;
            }
            let Some(result) = animated(vs) else { continue };
            let Ok((animated, tables)) = result else {
                stats.lock().unwrap()[4] += 1;
                continue;
            };
            let inputs = PartInputs::from_fixed(
                &padded_keys(&part.fixed, vs),
                eff_wgpu::static_block::custom_block(&part.raw),
                3 + part.index as u64,
            );
            let run = |s: &Stage| {
                let m = Machine::new(s, Kind::Vertex).map_err(|e| e.to_string());
                move |i: &dyn ir::Inputs| match &m {
                    Ok(m) => m.run(i).map_err(|e| e.to_string()),
                    Err(e) => Err(e.clone()),
                }
            };
            let (a, b) = (run(vs), run(&animated));
            let c = harness::compare_fallible(&inputs, &a, &b, samples, &Tolerance::default());
            let exact = Tolerance {
                rel: 0.0,
                abs: 0.0,
                ..Tolerance::default()
            };
            let bitwise = harness::compare_fallible(&inputs, &a, &b, samples, &exact).ok();
            let mut s = stats.lock().unwrap();
            s[2] += 1;
            s[6] += usize::from(bitwise);
            if c.ok() {
                s[3] += 1;
            } else {
                s[5] += 1;
                if s[5] <= 10 {
                    println!(
                        "keys mismatch {} prog {} tables {:?}: {:?} only_a {:?} only_b {:?} err {:?}",
                        file.rel,
                        part.shader_index,
                        tables,
                        c.worst(),
                        c.only_a,
                        c.only_b,
                        c.first_error
                    );
                }
            }
        }
    });
    let s = stats.lock().unwrap();
    println!(
        "identical halves + identical data: {} pairs, {} with identical outputs",
        s[0], s[1]
    );
    println!(
        "keys.rs animate: {} halves, {} agree with the original ({} bit for bit), {} differ, {} \
         not animatable",
        s[2], s[3], s[6], s[5], s[4]
    );
}

/// Emitter data in which every key table holds copies of the last key `vs` reads past it, each
/// one frame later than the one before (the spacing the runtime gives its own copies). Then the
/// extra keys keys.rs reads add nothing, so the animated half must agree with the original.
/// (A part's data can hold stale keys past what its half reads: the shader was compiled for a
/// constant while the count field still names an old animation.)
fn padded_keys(fixed: &[u8], vs: &Stage) -> Vec<u8> {
    let read = keys::keys_read(&vs.code);
    let mut data = fixed.to_vec();
    for (table, keys) in keys::Table::ALL
        .into_iter()
        .zip([0x3c0usize, 0x440, 0x4c0, 0x540, 0x600])
    {
        let last = (read[table as usize].keys.max(1) - 1) as usize;
        let from = keys + 16 * last;
        for k in last + 1..8 {
            let dst = keys + 16 * k;
            data.copy_within(from..from + 16, dst);
            let t = f32::from_le_bytes(data[dst + 12..dst + 16].try_into().unwrap())
                + (k - last) as f32;
            data[dst + 12..dst + 16].copy_from_slice(&t.to_le_bytes());
        }
    }
    data
}

/// The stage with every table it reads key by key run over all eight keys by keys.rs, and
/// those tables; `None` when it reads no such table.
fn animated(vs: &Stage) -> Option<Result<(Stage, Vec<keys::Table>), String>> {
    let read = keys::keys_read(&vs.code);
    let tables: Vec<keys::Table> = keys::Table::ALL
        .into_iter()
        .filter(|t| {
            let r = read[*t as usize];
            r.keys >= 1 && !r.picks
        })
        .collect();
    if tables.is_empty() {
        return None;
    }
    // keys.rs takes the code section as the BNSH holds it, prefix included; it copies the
    // prefix bytes through without reading them.
    let mut code = vec![0u8; vs.prefix];
    code.extend_from_slice(&vs.code);
    let stage_code = keys::StageCode {
        control: vs.control.clone(),
        code,
    };
    Some(
        keys::animate(&stage_code, &vs.reflection.inputs, &tables).map(|a| {
            (
                Stage {
                    code: a.code[vs.prefix..].to_vec(),
                    control: a.control,
                    reflection: vs.reflection.clone(),
                    prefix: vs.prefix,
                },
                tables,
            )
        }),
    )
}

fn trace(args: &[String]) {
    let root = harness::corpus_root();
    let path = root.join(&args[0]);
    let program: i32 = args[1].parse().unwrap();
    let kind = if args[2] == "fs" {
        Kind::Pixel
    } else {
        Kind::Vertex
    };
    let sample: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let file = CorpusFile::load(&root, &path).unwrap();
    let part = file
        .parts
        .iter()
        .find(|p| p.shader_index == program)
        .expect("no part draws with that program");
    let stage = match kind {
        Kind::Vertex => file.vertex(part),
        Kind::Pixel => file.pixel(part),
    }
    .unwrap();
    let keyed;
    let stage = if args.get(4).is_some_and(|a| a == "keys") {
        keyed = animated(stage).expect("no table to animate").unwrap().0;
        &keyed
    } else {
        stage
    };
    let inputs = part.inputs(1);
    let s = inputs.sample(sample);
    println!(
        "part set {} index {} life {:?} time {} vertex_id {}",
        part.set,
        part.index,
        s.life,
        s.time(),
        s.vertex_id
    );
    for b in &stage.reflection.inputs {
        if let Some(v) = s.attrs.get(b.name.as_str()) {
            println!("  in {}@{} = {:?}", b.name, b.slot, v);
        }
    }
    let m = Machine::new(stage, kind).unwrap();
    let r = m.run_traced(&s, &mut |step| {
        let w: Vec<String> = step
            .writes
            .iter()
            .map(|(k, v)| format!("{k}={v:#x}({})", f32::from_bits(*v)))
            .collect();
        println!(
            "{:5x} {}{} {}",
            step.addr,
            if step.executed { "" } else { "[skip] " },
            step.text,
            w.join(" ")
        );
    });
    match r {
        Ok(r) => {
            for (o, v) in &r.outputs {
                let name = match o {
                    Output::Position(c) => format!("pos.{c}"),
                    Output::Varying { location, comp } => format!("v{location}.{comp}"),
                    Output::Color(c) => format!("color.{c}"),
                };
                println!("out {name} = {}", f32::from_bits(*v));
            }
            println!("killed {}", r.killed);
        }
        Err(e) => println!("error {e}"),
    }
    let _ = interp::DEFAULT_STEP_LIMIT;
}
