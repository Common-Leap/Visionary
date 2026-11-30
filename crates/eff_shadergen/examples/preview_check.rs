//! `[SHARD=k/n] preview_check [FILTER]`: rebuild corpus parts' programs for edited settings, write them
//! into the part's archive the way the export does, read them back, and translate each new
//! program with eff_wgpu (the editor's preview) and validate the WGSL with naga. Also checks that
//! the pixel half's varyings are all written and every attribute read is named in the reflection.
use eff_shadergen::{archive, harness, rebuild};
use eff_wgpu::bnsh;
use eff_wgpu::maxwell::{decode::decode_program, wgsl};

fn valid(source: &str) -> Result<(), String> {
    let module = naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .map(|_| ())
    .map_err(|e| format!("{e:?}"))
}

/// A named edit of a part's emitter data.
type Edit = (&'static str, fn(&mut Vec<u8>));

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let root = harness::corpus_root();
    let edits: [Edit; 7] = [
        ("billboard 5", |d| d[0x8aa] = 5),
        ("billboard 3", |d| d[0x8aa] = 3),
        ("stretch", |d| d[0x9da] ^= 1),
        ("offset 0", |d| d[0x8ac] = 0),
        ("colour process 1", |d| d[0x8f8] = 1),
        ("colour process 3", |d| d[0x8f8] = 3),
        ("opacity process 4", |d| d[0x8f9] = 4),
    ];
    let (mut tried, mut ok, mut skipped) = (0, 0, 0);
    let mut fails: Vec<String> = Vec::new();
    // SHARD=k/n: only every n-th file, from the k-th (to split a run across processes).
    let shard: Option<(usize, usize)> = std::env::var("SHARD").ok().and_then(|s| {
        let (k, n) = s.split_once('/')?;
        Some((k.parse().ok()?, n.parse().ok()?))
    });
    for (at, path) in harness::corpus_files(&root).into_iter().enumerate() {
        if !path.to_string_lossy().contains(&filter) {
            continue;
        }
        if shard.is_some_and(|(k, n)| at % n != k) {
            continue;
        }
        let Ok(file) = harness::CorpusFile::load(&root, &path) else {
            continue;
        };
        let bytes = std::fs::read(&path).unwrap();
        let eff = effect_library::namco_file::NamcoEffectFile::load(&bytes).unwrap();
        let binary = eff
            .ptcl_file
            .unwrap()
            .shader_info
            .unwrap()
            .binary_data
            .unwrap();
        let mut container = archive::Archive::read(&binary).unwrap();
        let mut added = Vec::new();
        for part in &file.parts {
            let Some(program) = file.program(part) else {
                continue;
            };
            let original = part.raw.data.clone();
            for (name, edit) in &edits {
                let mut edited = original.clone();
                edit(&mut edited);
                let r = rebuild::program(
                    &rebuild::Part {
                        original: &original,
                        edited: &edited,
                        subsections: &part.raw.attributes,
                    },
                    program,
                );
                let kind = match &r {
                    Ok(rebuild::Whole::Vertex(_)) => "vertex",
                    Ok(rebuild::Whole::Pixel(_)) => "pixel",
                    Ok(rebuild::Whole::Both { .. }) => "both",
                    _ => "",
                };
                let (vertex, pixel) = match r {
                    Ok(rebuild::Whole::Vertex(stage)) => (Some(stage), None),
                    Ok(rebuild::Whole::Pixel(stage)) => (None, Some(stage)),
                    Ok(rebuild::Whole::Both { vertex, pixel }) => (Some(vertex), Some(pixel)),
                    Ok(rebuild::Whole::Same) => continue,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                let mut data = container.program_data(part.shader_index as usize).unwrap();
                if vertex.is_some() {
                    data.stages[bnsh::STAGE_VERTEX] = vertex;
                }
                if pixel.is_some() {
                    data.stages[bnsh::STAGE_FRAGMENT] = pixel;
                }
                let at = container.add_program(&data).unwrap();
                added.push((
                    at,
                    format!(
                        "{} part {}/{} {name} ({kind})",
                        file.rel, part.set, part.index
                    ),
                ));
            }
        }
        if added.is_empty() {
            continue;
        }
        let written = container.write();
        let back = match bnsh::ShaderFile::read(&written) {
            Ok(b) => b,
            Err(e) => {
                fails.push(format!("{}: archive does not read back: {e}", file.rel));
                continue;
            }
        };
        for (at, what) in added {
            tried += 1;
            let p = &back.programs[at];
            let (vs, fs) = (
                p.stages[bnsh::STAGE_VERTEX].as_ref().unwrap(),
                p.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap(),
            );
            let body = |code: &[u8]| decode_program(code.get(0x50..).unwrap_or_default());
            let result = (|| -> Result<(), String> {
                let v = wgsl::translate(wgsl::StageKind::Vertex, &body(&vs.code))?;
                let f = wgsl::translate(wgsl::StageKind::Fragment, &body(&fs.code))?;
                valid(&v.source).map_err(|e| format!("vertex WGSL: {e}"))?;
                valid(&f.source).map_err(|e| format!("pixel WGSL: {e}"))?;
                let missing: Vec<_> = f
                    .interface
                    .inputs
                    .difference(&v.interface.outputs)
                    .collect();
                if !missing.is_empty() {
                    return Err(format!("varyings read but not written: {missing:?}"));
                }
                let named: std::collections::BTreeSet<u32> = vs
                    .reflection
                    .inputs
                    .iter()
                    .filter(|b| b.slot >= 0)
                    .map(|b| b.slot as u32)
                    .collect();
                let unnamed: Vec<_> = v.interface.inputs.difference(&named).collect();
                if !unnamed.is_empty() {
                    return Err(format!(
                        "attributes read but not in the reflection: {unnamed:?}"
                    ));
                }
                if vs.literals().is_empty() && v.interface.banks.contains(&1) {
                    return Err("reads literals but has none".into());
                }
                Ok(())
            })();
            match result {
                Ok(()) => ok += 1,
                Err(e) => fails.push(format!("{what}: {e}")),
            }
        }
    }
    println!("rebuilt programs translated and valid: {ok}/{tried} (not rebuilt: {skipped})");
    for f in fails.iter().take(40) {
        println!("  {f}");
    }
}
