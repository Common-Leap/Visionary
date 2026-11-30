//! `[SHARD=k/n] own_translate [FILTER]`: translate every corpus graphics program as the game
//! ships it with eff_wgpu (the editor's preview) and validate the WGSL with naga.
use eff_shadergen::harness;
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

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let shard: Option<(usize, usize)> = std::env::var("SHARD").ok().and_then(|s| {
        let (k, n) = s.split_once('/')?;
        Some((k.parse().ok()?, n.parse().ok()?))
    });
    let root = harness::corpus_root();
    let (mut ok, mut all) = (0, 0);
    let mut fails = Vec::new();
    for (at, path) in harness::corpus_files(&root).into_iter().enumerate() {
        if !path.to_string_lossy().contains(&filter) || shard.is_some_and(|(k, n)| at % n != k) {
            continue;
        }
        let Ok(file) = harness::CorpusFile::load(&root, &path) else {
            continue;
        };
        for (i, p) in file.shaders.programs.iter().enumerate() {
            let (Some(vs), Some(fs)) = (
                p.stages[bnsh::STAGE_VERTEX].as_ref(),
                p.stages[bnsh::STAGE_FRAGMENT].as_ref(),
            ) else {
                continue;
            };
            all += 1;
            let body = |code: &[u8]| decode_program(code.get(0x50..).unwrap_or_default());
            let r = (|| -> Result<(), String> {
                let v = wgsl::translate(wgsl::StageKind::Vertex, &body(&vs.code))?;
                let f = wgsl::translate(wgsl::StageKind::Fragment, &body(&fs.code))?;
                valid(&v.source).map_err(|e| format!("vertex WGSL: {e}"))?;
                valid(&f.source).map_err(|e| format!("pixel WGSL: {e}"))?;
                Ok(())
            })();
            match r {
                Ok(()) => ok += 1,
                Err(e) => fails.push(format!("{} program {i}: {e}", file.rel)),
            }
        }
    }
    println!("game programs translated and valid: {ok}/{all}");
    for f in fails.iter().take(40) {
        println!("  {f}");
    }
}
