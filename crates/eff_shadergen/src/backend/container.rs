//! The stage around the code: Maxwell SPH (container.md 6), NVN control words (5.2), code
//! section layout (4) and reflection names and slots (3.6, runtime.md 2 and 4).

use std::collections::BTreeMap;

use eff_wgpu::bnsh::{Binding, Reflection, Stage};
use eff_wgpu::maxwell::decode::{decode, Op};

use super::{Kind, Lowered};
use crate::ir::Output;

/// What the SPH describes: inputs read and outputs written, per generic location.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Vertex: components read per attribute slot (bit c = component c).
    pub attributes: [u8; 32],
    pub vertex_id: bool,
    /// Vertex: components written per varying location.
    pub varyings_written: [u8; 32],
    /// Pixel: components read per varying location.
    pub varyings_read: [u8; 32],
    pub kills: bool,
}

impl Summary {
    /// From a lowering.
    pub fn of(l: &Lowered) -> Summary {
        let mut s = Summary {
            vertex_id: l.vertex_id,
            kills: l.kills,
            ..Default::default()
        };
        for a in &l.attributes {
            s.attributes[a.slot as usize] |= a.components;
        }
        for o in &l.outputs {
            if let Output::Varying { location, comp } = o {
                s.varyings_written[*location as usize] |= 1 << comp;
            }
        }
        for &(loc, comp) in &l.varyings_read {
            s.varyings_read[loc as usize] |= 1 << comp;
        }
        s
    }

    /// From existing code (the instructions after the SPH), by what its ALD/AST/IPA/KIL touch.
    pub fn of_code(instructions: &[u8]) -> Summary {
        let mut s = Summary::default();
        for (i, w) in instructions.chunks_exact(8).enumerate() {
            if i % 4 == 0 {
                continue;
            }
            let w = u64::from_le_bytes(w.try_into().unwrap());
            match decode(w, 0).op {
                Op::Ald { offset, count, .. } => {
                    for k in 0..u32::from(count) {
                        let a = offset + 4 * k;
                        if a == 0x2fc {
                            s.vertex_id = true;
                        } else if (0x80..0x280).contains(&a) {
                            s.attributes[((a - 0x80) / 16) as usize] |= 1 << ((a / 4) & 3);
                        }
                    }
                }
                Op::Ast { offset, count, .. } => {
                    for k in 0..u32::from(count) {
                        let a = offset + 4 * k;
                        if (0x80..0x280).contains(&a) {
                            s.varyings_written[((a - 0x80) / 16) as usize] |= 1 << ((a / 4) & 3);
                        }
                    }
                }
                Op::Ipa { attr, .. } if (0x80..0x280).contains(&attr) => {
                    s.varyings_read[((attr - 0x80) / 16) as usize] |= 1 << ((attr / 4) & 3);
                }
                Op::Kil(_) => s.kills = true,
                _ => {}
            }
        }
        s
    }
}

/// The 0x50-byte shader program header.
pub fn sph(kind: Kind, s: &Summary) -> [u8; 0x50] {
    let mut h = [0u8; 0x50];
    let put32 =
        |h: &mut [u8; 0x50], at: usize, v: u32| h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    match kind {
        Kind::Vertex => {
            // VTG, version 3, vertex, SASS version 3
            put32(&mut h, 0, 0x0006_0461);
            for slot in 0..32 {
                h[0x18 + slot / 2] |= (s.attributes[slot] & 15) << (4 * (slot % 2));
                h[0x36 + slot / 2] |= (s.varyings_written[slot] & 15) << (4 * (slot % 2));
            }
            if s.vertex_id {
                h[0x2a..0x2c].copy_from_slice(&0x8000u16.to_le_bytes());
            }
            // OmapSystemValuesB: position xyzw
            h[0x35] = 0xf0;
        }
        Kind::Pixel => {
            // PS, version 3, pixel, MRT enable, KillsPixels, SASS version 3
            put32(&mut h, 0, 0x0006_5462 | u32::from(s.kills) << 15);
            // ImapSystemValuesB: position W
            h[0x17] = 0x80;
            for loc in 0..32 {
                for c in 0..4 {
                    if s.varyings_read[loc] >> c & 1 != 0 {
                        // perspective
                        h[0x18 + loc] |= 2 << (2 * c);
                    }
                }
            }
            // render target 0, RGBA
            put32(&mut h, 0x48, 0xf);
        }
    }
    h
}

fn align256(x: usize) -> usize {
    (x + 255) & !255
}

/// Constant buffer name per hardware bank (bank = slot + 3).
pub fn bank_name(bank: u8) -> Option<&'static str> {
    Some(match bank {
        8 => "sysViewUniformBlock",
        9 => "sysEmitterStaticUniformBlock",
        10 => "sysEmitterDynamicUniformBlock",
        11 => "sysEmitterFieldUniformBlock",
        12 => "sysEmitterPluginUniformBlock",
        13 => "sysCustomShaderReservedUniformBlockParam",
        14 => "sysCustomShaderUniformBlock0",
        15 => "sysCustomShaderUniformBlock1",
        16 => "sysCustomShaderUniformBlock2",
        17 => "sysCustomShaderUniformBlock3",
        _ => return None,
    })
}

/// Sampler name per slot.
pub fn sampler_name(slot: u8) -> Option<&'static str> {
    Some(match slot {
        0 => "sysTextureSampler0",
        1 => "sysTextureSampler1",
        2 => "sysTextureSampler2",
        3 => "sysFrameBufferTexture",
        4 => "sysDepthBufferTexture",
        _ => return None,
    })
}

fn sorted(mut v: Vec<Binding>) -> Vec<Binding> {
    v.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    v
}

/// Reflection consistent with what the code reads: dictionary entries in name order, as the
/// game's (`gl_VertexID` after the attributes).
pub fn reflection(l: &Lowered) -> Reflection {
    // attributes by name, then the system value (corpus order)
    let mut inputs = sorted(
        l.attributes
            .iter()
            .map(|a| Binding {
                name: a.name.clone(),
                slot: i32::from(a.slot),
            })
            .collect(),
    );
    if l.vertex_id {
        inputs.push(Binding {
            name: "gl_VertexID".into(),
            slot: -1,
        });
    }
    let outputs = match l.kind {
        Kind::Pixel => vec![Binding {
            name: "sysOutputColor0".into(),
            slot: 0,
        }],
        Kind::Vertex => vec![],
    };
    let samplers = l
        .samplers
        .iter()
        .map(|&s| Binding {
            name: sampler_name(s).unwrap().into(),
            slot: i32::from(s),
        })
        .collect();
    let constant_buffers = l
        .constant_banks
        .iter()
        .map(|&b| Binding {
            name: bank_name(b).unwrap().into(),
            slot: i32::from(b) - 3,
        })
        .collect();
    Reflection {
        inputs,
        outputs,
        samplers: sorted(samplers),
        constant_buffers: sorted(constant_buffers),
    }
}

/// The code section (after the 0x30-byte NVN prefix) and the control words that describe it.
pub fn layout(
    kind: Kind,
    summary: &Summary,
    instructions: &[u8],
    literals: &[u8],
    registers: u32,
    samplers_in_dict_order: &[u8],
    template: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    let program = 0x50 + instructions.len();
    let lit_at = align256(0x30 + program);
    let section = align256(lit_at + literals.len());
    let mut code = Vec::with_capacity(section - 0x30);
    code.extend_from_slice(&sph(kind, summary));
    code.extend_from_slice(instructions);
    code.resize(lit_at - 0x30, 0);
    code.extend_from_slice(literals);
    code.resize(section - 0x30, 0);

    let mut control = template.to_vec();
    control.resize(0x850, 0);
    let mut put = |at: usize, v: u32| control[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(0x6f8, program as u32);
    put(0x6fc, literals.len() as u32);
    put(0x700, lit_at as u32);
    put(0x704, section as u32);
    put(0x708, 0x30);
    put(0x70c, registers);
    put(
        0x714,
        match kind {
            Kind::Vertex => 0,
            Kind::Pixel => 1,
        },
    );
    put(0x734, u32::from(kind == Kind::Pixel));
    put(0x7f8, (samplers_in_dict_order.len() as u32) << 8);
    let mut slots = [0u8; 4];
    for (k, &s) in samplers_in_dict_order.iter().take(4).enumerate() {
        slots[k] = s;
    }
    put(0x804, u32::from_le_bytes(slots));
    (code, control)
}

/// The NVN prefix written ahead of a graphics stage's code in an archive.
pub fn nvn_prefix() -> [u8; 0x30] {
    let mut p = [0u8; 0x30];
    p[0..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    p
}

/// Build the stage.
pub fn assemble(l: &Lowered, template: &Stage) -> Stage {
    let refl = reflection(l);
    let dict_slots: Vec<u8> = refl.samplers.iter().map(|b| b.slot as u8).collect();
    let (code, control) = layout(
        l.kind,
        &Summary::of(l),
        &l.code,
        &l.literals,
        l.registers,
        &dict_slots,
        &template.control,
    );
    Stage {
        code,
        control,
        reflection: refl,
        prefix: 0x30,
    }
}

/// Words of `control` at the offsets `assemble` sets, for comparisons.
pub fn set_words(control: &[u8]) -> BTreeMap<usize, u32> {
    [
        0x6f8, 0x6fc, 0x700, 0x704, 0x708, 0x70c, 0x714, 0x734, 0x7f8, 0x804,
    ]
    .iter()
    .map(|&at| {
        (
            at,
            u32::from_le_bytes(control[at..at + 4].try_into().unwrap()),
        )
    })
    .collect()
}
