use crate::eff_attrs::AttrValue;
use crate::mod_project::{AuthoredEdit, EffMod, EmitterFieldEdits};
use eff_wgpu::bnsh;

const MARIO: &str = "effect/fighter/mario/ef_mario.eff";

fn mario() -> Option<Vec<u8>> {
    let Some(root) = std::env::var_os("VISIONARY_EFF_ROOT") else {
        eprintln!("skipped: set VISIONARY_EFF_ROOT to the extracted effect/ tree");
        return None;
    };
    Some(std::fs::read(std::path::Path::new(&root).join(MARIO)).unwrap())
}

fn load(bytes: &[u8]) -> effect_library::PtclFile {
    effect_library::NamcoEffectFile::load(bytes)
        .unwrap()
        .ptcl_file
        .unwrap()
}

fn shaders(ptcl: &effect_library::PtclFile) -> (Vec<u8>, bnsh::ShaderFile) {
    let binary = ptcl
        .shader_info
        .as_ref()
        .unwrap()
        .binary_data
        .clone()
        .unwrap();
    let file = bnsh::ShaderFile::read(&binary).unwrap();
    (binary, file)
}

/// The file with one top-level part's attributes changed, through the export the editor uses.
fn edited(bytes: &[u8], set: usize, part: usize, attrs: &[(&str, AttrValue)]) -> Vec<u8> {
    let ptcl = load(bytes);
    let set_name = ptcl.emitter_list.emitter_sets[set].name.clone();
    let eff = EffMod {
        source_rel: MARIO.into(),
        authored: vec![AuthoredEdit {
            emitter_name: ptcl.emitter_list.emitter_sets[set].emitters[part]
                .data
                .display_name(),
            entry_name: String::new(),
            set_name,
            set_idx: set,
            emitter_idx: part,
            fields: EmitterFieldEdits {
                attrs: attrs.iter().map(|(id, v)| (id.to_string(), *v)).collect(),
                ..Default::default()
            },
        }],
        ..Default::default()
    };
    crate::eff_export::rebuild_eff_bytes(bytes, &eff, None).unwrap()
}

/// Mario's top-level parts drawn as camera-facing quads, in file order.
fn facing_quads(ptcl: &effect_library::PtclFile) -> Vec<(usize, usize)> {
    let sets = &ptcl.emitter_list.emitter_sets;
    (0..sets.len())
        .flat_map(|s| (0..sets[s].emitters.len()).map(move |e| (s, e)))
        .filter(|&(s, e)| {
            let data = &sets[s].emitters[e].data;
            data.particle_data.billboard_type == 0 && data.emitter_info.calc_type == 0
        })
        .collect()
}

/// Turning a part to "along its motion" gives it a program of its own built for that: a new
/// vertex half that reads the particles' movement, beside the part's own pixel half, in an
/// archive that keeps the game's room after its code. A brightness edit asks for no shader.
#[test]
fn a_billboard_edit_gets_a_shader_built_for_it() {
    let Some(bytes) = mario() else { return };
    let ptcl = load(&bytes);
    let (_, before) = shaders(&ptcl);
    let mut rebuilt = 0;
    for (set, part) in facing_quads(&ptcl).into_iter().take(12) {
        let own = ptcl.emitter_list.emitter_sets[set].emitters[part]
            .data
            .shader_references
            .shader_index;
        let out = load(&edited(
            &bytes,
            set,
            part,
            &[("particle_data.billboard_type", AttrValue::Int(5))],
        ));
        let now = out.emitter_list.emitter_sets[set].emitters[part]
            .data
            .shader_references
            .shader_index;
        if now == own {
            continue;
        }
        let (binary, after) = shaders(&out);
        assert!(eff_shadergen::archive::pool_slack_ok(&binary));
        let old = &before.programs[own as usize];
        let new = &after.programs[now as usize];
        let (old_vs, new_vs) = (
            old.stages[bnsh::STAGE_VERTEX].as_ref().unwrap(),
            new.stages[bnsh::STAGE_VERTEX].as_ref().unwrap(),
        );
        assert_ne!(old_vs.code, new_vs.code);
        assert_eq!(
            old.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap().code,
            new.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap().code,
            "the part keeps its own pixel half"
        );
        assert!(
            new_vs
                .reflection
                .inputs
                .iter()
                .any(|b| b.name == "sysLocalDiffAttr"),
            "a shader along the motion reads how far each particle moved"
        );
        eff_shadergen::interp::Machine::new(new_vs, eff_shadergen::interp::Kind::Vertex).unwrap();
        rebuilt += 1;
    }
    assert!(rebuilt >= 6, "only {rebuilt} of 12 parts got a shader");

    // Paired: an edit the shader does not compile in leaves every part on its own program.
    let (set, part) = facing_quads(&ptcl)[0];
    let out = load(&edited(
        &bytes,
        set,
        part,
        &[("emitter_static.color_scale", AttrValue::Float(3.0))],
    ));
    let (_, after) = shaders(&out);
    assert_eq!(after.programs.len(), before.programs.len());
}

/// A colour that ran through keys, made constant, gets a shader that reads key 0 alone, where
/// the constant is written. The part's own shader would still run through the old keys.
#[test]
fn a_colour_made_constant_gets_a_shader_for_one_key() {
    use eff_wgpu::maxwell::keys::{self, Table};
    let Some(bytes) = mario() else { return };
    let ptcl = load(&bytes);
    let (_, before) = shaders(&ptcl);
    let sets = &ptcl.emitter_list.emitter_sets;
    let found = (0..sets.len())
        .flat_map(|s| (0..sets[s].emitters.len()).map(move |e| (s, e)))
        .find_map(|(s, e)| {
            let data = &sets[s].emitters[e].data;
            let vs = before.programs[data.shader_references.shader_index as usize].stages
                [bnsh::STAGE_VERTEX]
                .as_ref()?;
            let read = keys::keys_read(&vs.code)[Table::Colour0 as usize];
            let out = load(&edited(
                &bytes,
                s,
                e,
                &[("particle_color.color0_type", AttrValue::Int(0))],
            ));
            let (_, after) = shaders(&out);
            let now = out.emitter_list.emitter_sets[s].emitters[e]
                .data
                .shader_references
                .shader_index as usize;
            let new = after.programs[now].stages[bnsh::STAGE_VERTEX].as_ref()?;
            (read.keys >= 2 && new.code != vs.code)
                .then(|| keys::keys_read(&new.code)[Table::Colour0 as usize].keys)
        });
    assert_eq!(
        found,
        Some(1),
        "no part with colour keys was rebuilt for a constant"
    );
}

/// A colour process edit gives a part a pixel half built for it: the textures then only tint the
/// colour instead of blending between the two colours. Paired: a part already on that process
/// keeps its program.
#[test]
fn a_colour_process_edit_gets_a_pixel_half_built_for_it() {
    let Some(bytes) = mario() else { return };
    let ptcl = load(&bytes);
    let (_, before) = shaders(&ptcl);
    let sets = &ptcl.emitter_list.emitter_sets;
    let process = |data: &effect_library::emitter::EmitterData| {
        let at = crate::eff_attrs::index_of("combiner.color_combiner_process").unwrap();
        (crate::eff_attrs::table()[at].get)(data).map(|v| v.as_i64())
    };
    let parts: Vec<(usize, usize)> = (0..sets.len())
        .flat_map(|s| (0..sets[s].emitters.len()).map(move |e| (s, e)))
        .collect();
    let mut rebuilt = 0;
    for &(set, part) in parts
        .iter()
        .filter(|&&(s, e)| process(&sets[s].emitters[e].data) == Some(2))
        .take(8)
    {
        let own = sets[set].emitters[part].data.shader_references.shader_index;
        let out = load(&edited(
            &bytes,
            set,
            part,
            &[("combiner.color_combiner_process", AttrValue::Int(1))],
        ));
        let now = out.emitter_list.emitter_sets[set].emitters[part]
            .data
            .shader_references
            .shader_index;
        if now == own {
            continue;
        }
        let (binary, after) = shaders(&out);
        assert!(eff_shadergen::archive::pool_slack_ok(&binary));
        let (old, new) = (
            &before.programs[own as usize],
            &after.programs[now as usize],
        );
        let new_fs = new.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap();
        assert_ne!(
            old.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap().code,
            new_fs.code
        );
        eff_shadergen::interp::Machine::new(new_fs, eff_shadergen::interp::Kind::Pixel).unwrap();
        rebuilt += 1;
    }
    assert!(rebuilt >= 6, "only {rebuilt} of 8 parts got a pixel half");

    let (set, part) = *parts
        .iter()
        .find(|&&(s, e)| process(&sets[s].emitters[e].data) == Some(1))
        .unwrap();
    let out = load(&edited(
        &bytes,
        set,
        part,
        &[("combiner.color_combiner_process", AttrValue::Int(1))],
    ));
    assert_eq!(
        out.emitter_list.emitter_sets[set].emitters[part]
            .data
            .shader_references
            .shader_index,
        sets[set].emitters[part].data.shader_references.shader_index
    );
}

/// What a tester asked for at once, on one part: turned along its motion, stretched with its
/// speed, an opacity that runs through three keys, and a glow (bright, added). The part gets
/// one program built for all of it: a vertex half that reads the particles' movement and
/// three opacity keys beside its own pixel half; the glow is the part's own data.
#[test]
fn billboard_stretch_opacity_keys_and_glow_work_together() {
    use eff_wgpu::maxwell::keys::{self, Table};
    let Some(bytes) = mario() else { return };
    let ptcl = load(&bytes);
    let (_, before) = shaders(&ptcl);
    let mut built = 0;
    for (set, part) in facing_quads(&ptcl).into_iter().take(12) {
        let data = &ptcl.emitter_list.emitter_sets[set].emitters[part].data;
        if data.emitter_static.num_alpha0_keys >= 3 || data.particle_scale.enable_add_scale_y != 0 {
            continue;
        }
        let own = data.shader_references.shader_index;
        let out = load(&edited(
            &bytes,
            set,
            part,
            &[
                ("particle_data.billboard_type", AttrValue::Int(5)),
                ("particle_scale.enable_add_scale_y", AttrValue::Int(1)),
                ("emitter_static.add_vel_to_scale", AttrValue::Float(4.0)),
                // The editor's Add key: the opacity runs over the particle's life.
                ("particle_color.alpha0_type", AttrValue::Int(2)),
                ("emitter_static.num_alpha0_keys", AttrValue::Int(3)),
                ("emitter_static.alpha0.keys[0].x", AttrValue::Float(0.0)),
                ("emitter_static.alpha0.keys[0].time", AttrValue::Float(0.0)),
                ("emitter_static.alpha0.keys[1].x", AttrValue::Float(1.0)),
                ("emitter_static.alpha0.keys[1].time", AttrValue::Float(0.3)),
                ("emitter_static.alpha0.keys[2].x", AttrValue::Float(0.0)),
                ("emitter_static.alpha0.keys[2].time", AttrValue::Float(1.0)),
                ("emitter_static.color_scale", AttrValue::Float(3.0)),
                ("render_state.blend_type", AttrValue::Int(1)),
            ],
        ));
        let now_data = &out.emitter_list.emitter_sets[set].emitters[part].data;
        let now = now_data.shader_references.shader_index;
        assert_ne!(now, own, "part {set}/{part} kept its own shader");
        assert_eq!(now_data.emitter_static.color_scale, 3.0);
        assert_eq!(now_data.render_state.blend_type, 1);
        let (binary, after) = shaders(&out);
        assert!(eff_shadergen::archive::pool_slack_ok(&binary));
        let (old, new) = (
            &before.programs[own as usize],
            &after.programs[now as usize],
        );
        let vs = new.stages[bnsh::STAGE_VERTEX].as_ref().unwrap();
        assert_eq!(
            old.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap().code,
            new.stages[bnsh::STAGE_FRAGMENT].as_ref().unwrap().code
        );
        assert!(vs
            .reflection
            .inputs
            .iter()
            .any(|b| b.name == "sysLocalDiffAttr"));
        assert_eq!(keys::keys_read(&vs.code)[Table::Alpha0 as usize].keys, 3);
        eff_shadergen::interp::Machine::new(vs, eff_shadergen::interp::Kind::Vertex).unwrap();
        built += 1;
    }
    assert!(built >= 4, "only {built} parts got a program for all four");
}
