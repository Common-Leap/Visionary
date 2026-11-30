//! Lowers an [`ir::Program`] to a complete Maxwell stage the game can run.
//!
//! Public API (stable):
//! - [`lower`]`(program, kind) -> Result<`[`Lowered`]`, `[`Error`]`>`: instruction selection to the
//!   corpus's own forms, register allocation (no spilling, at most [`MAX_GPRS`] GPRs and P0..P6),
//!   control words per isa.md 6.3, and the closing `EXIT`, self-`BRA` and NOP padding.
//! - [`assemble`]`(lowered, kind, template) -> eff_wgpu::bnsh::Stage`: SPH + code + literal block,
//!   the template's NVN control section with the code's words set, and the reflection.
//!   The stage follows `eff_wgpu`'s reader: `code` starts at the SPH and `prefix` is 0x30;
//!   [`code_section`] gives the bytes an archive stores (NVN prefix included).
//! - [`Kind`], [`Lowered`], [`Attribute`], [`Error`], [`MAX_GPRS`].
//! - [`encode`]: the instruction encoders (also used by the `backend_*` bins), [`check`]: the
//!   scheduling checker, [`gen`]: random IR programs for tests.
//!
//! Notes:
//! - Pixel colour target 0 is taken from R0..R3 at `EXIT` (SPH OmapTarget0 = 0xf); unwritten
//!   colour components are 0. Every vertex half writes all of position (OmapSystemValuesB 0xf0);
//!   unwritten position components are 0.
//! - Vertex attribute slots: runtime order (sysPosAttr 0, sysTexCoordAttr 1, then the other
//!   primitive attributes, then the particle streams), only names the code reads.
//! - Instructions are padded with NOPs to a whole number of 64-byte pairs of bundles, as every
//!   corpus stage is.
//! - The control section's hashes (0x7d0..0x7e8) are left as the template has them.

/// The ISA probe's scheduling checker.
pub mod check;
mod container;
/// Instruction and control-word encoders.
pub mod encode;
/// Random IR programs and inputs for tests.
pub mod gen;
mod isel;
mod mir;
mod regalloc;
mod sched;

use std::collections::HashSet;
use std::fmt;

use eff_wgpu::bnsh::Stage;

pub use container::{bank_name, nvn_prefix, sampler_name, set_words, sph, Summary};

use crate::ir;

/// Which half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Vertex,
    Pixel,
}

/// Most GPRs a lowered program may use (R0..R62).
pub const MAX_GPRS: u32 = 63;

/// Why a program could not be lowered.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A node or operand form the backend does not emit.
    Unsupported(String),
    /// A node that belongs to the other half (an attribute read in a pixel half, ...).
    WrongStage(String),
    /// More GPRs live at once than [`MAX_GPRS`]; the count needed.
    TooManyRegisters(u32),
    /// More predicates live than P0..P6 even with booleans held as words.
    TooManyPredicates,
    /// A bug in the backend.
    Internal(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::WrongStage(s) => write!(f, "wrong stage: {s}"),
            Error::TooManyRegisters(n) => write!(f, "needs {n} registers, at most {MAX_GPRS}"),
            Error::TooManyPredicates => write!(f, "more than 7 predicates live"),
            Error::Internal(s) => write!(f, "internal: {s}"),
        }
    }
}

impl std::error::Error for Error {}

/// A vertex attribute the code reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// Reflection name (`sysLocalPosAttr`, ...).
    pub name: String,
    /// Generic attribute location: the code reads `a[0x80 + 16 * slot + 4 * c]`.
    pub slot: u8,
    /// Components read (bit c = component c).
    pub components: u8,
}

/// A lowered program: code and what it reads and writes.
#[derive(Debug, Clone)]
pub struct Lowered {
    pub kind: Kind,
    /// Instruction bundles (one control word, three instructions), ending in `EXIT`, a
    /// self-branch and NOPs to a multiple of 64 bytes.
    pub code: Vec<u8>,
    /// Constant bank 1 (literals), little-endian words.
    pub literals: Vec<u8>,
    /// Highest GPR used + 1 (control 0x70c).
    pub registers: u32,
    /// Vertex attributes read, with the slots given to them.
    pub attributes: Vec<Attribute>,
    /// Vertex id read (`a[0x2fc]`, reflection `gl_VertexID @-1`).
    pub vertex_id: bool,
    /// Hardware constant banks read (>= 3; bank = reflection slot + 3), ascending.
    pub constant_banks: Vec<u8>,
    /// Sampler slots fetched, ascending.
    pub samplers: Vec<u8>,
    /// Outputs written (including the zero-filled ones the notes above describe).
    pub outputs: Vec<ir::Output>,
    /// Pixel: varying (location, component) read.
    pub varyings_read: Vec<(u8, u8)>,
    /// A `KIL` is present.
    pub kills: bool,
    /// Instructions before the closing `EXIT` (for reports).
    pub instructions: usize,
}

/// Lower `program` as a `kind` half.
pub fn lower(program: &ir::Program, kind: Kind) -> Result<Lowered, Error> {
    for n in &program.nodes {
        if let ir::Node::Cbuf { bank, .. } | ir::Node::CbufAt { bank, .. } = n {
            if bank_name(*bank).is_none() {
                return Err(Error::Unsupported(format!(
                    "constant bank {bank} (no reflection name)"
                )));
            }
        }
    }
    // node order first; when that needs too many registers, demand order, then also inputs
    // read again at each use
    let mut need = u32::MAX;
    for mode in 0..3 {
        match lower_with(program, kind, mode) {
            Err(Error::TooManyRegisters(n)) => need = need.min(n),
            r => return r,
        }
    }
    Err(Error::TooManyRegisters(need))
}

fn lower_with(program: &ir::Program, kind: Kind, mode: u8) -> Result<Lowered, Error> {
    let mut held: HashSet<u32> = HashSet::new();
    let (sel, pmap) = loop {
        let sel = isel::select(program, kind, &held, mode)?;
        match regalloc::preds(&sel) {
            Ok(p) => break (sel, p),
            Err(spill) => {
                let owner = std::iter::once(spill.at)
                    .chain(spill.live)
                    .filter_map(|p| sel.pred_owner[p as usize])
                    .find(|o| !held.contains(o));
                match owner {
                    Some(o) => {
                        held.insert(o);
                    }
                    None => return Err(Error::TooManyPredicates),
                }
            }
        }
    };
    let (gmap, count) =
        regalloc::gprs(&sel, 255).map_err(|_| Error::Internal("register scan failed".into()))?;
    if count as u32 > MAX_GPRS {
        return Err(Error::TooManyRegisters(count as u32));
    }
    let phys: Vec<mir::Phys> = sel
        .code
        .iter()
        .map(|mi| {
            mi.map(
                |r| {
                    if r.is_z() {
                        encode::RZ
                    } else {
                        gmap[r.v as usize] + r.sub
                    }
                },
                |p| {
                    if p == mir::PT_V {
                        encode::PT
                    } else {
                        pmap[p as usize]
                    }
                },
            )
        })
        .collect();
    let mut ctl = sched::schedule(&phys);
    let n = phys.len();
    let mut words: Vec<(u64, u32)> = phys
        .iter()
        .zip(&ctl)
        .map(|(mi, &c)| (mi.encode(), c))
        .collect();
    ctl.clear();
    // EXIT, then a branch to itself, then NOPs (stall 15 yield; NOPs stall 0), as every corpus stage
    words[n - 1].1 = encode::END_CTL;
    words.push((encode::bra(0, 0, 0xf).0, encode::END_CTL));
    while !words.len().is_multiple_of(6) {
        words.push((encode::NOP, encode::NOP_CTL));
    }
    let mut code = Vec::with_capacity(words.len() / 3 * 32);
    for b in words.chunks(3) {
        code.extend_from_slice(&encode::bundle([b[0].1, b[1].1, b[2].1]).to_le_bytes());
        for (w, _) in b {
            code.extend_from_slice(&w.to_le_bytes());
        }
    }
    let mut attributes: Vec<Attribute> = sel
        .attributes
        .iter()
        .map(|(name, slot)| Attribute {
            name: name.clone(),
            slot: *slot,
            components: 0,
        })
        .collect();
    for mi in &phys {
        if let mir::MOp::Ald(off) = mi.op {
            if (0x80..0x280).contains(&off) {
                let slot = ((off - 0x80) / 16) as u8;
                if let Some(a) = attributes.iter_mut().find(|a| a.slot == slot) {
                    a.components |= 1 << ((off / 4) & 3);
                }
            }
        }
    }
    Ok(Lowered {
        kind,
        code,
        literals: sel.literals.iter().flat_map(|w| w.to_le_bytes()).collect(),
        registers: (count as u32).max(1),
        attributes,
        vertex_id: sel.vertex_id,
        constant_banks: sel.banks.iter().copied().filter(|&b| b >= 3).collect(),
        samplers: sel.samplers.iter().copied().collect(),
        outputs: sel.outputs,
        varyings_read: sel.varyings_read.iter().copied().collect(),
        kills: sel.kills,
        instructions: n - 1,
    })
}

/// The complete stage for `lowered`: SPH built from what the code does, the code, the literal
/// block, `template`'s control section with the code's words set (hashes kept), reflection.
pub fn assemble(lowered: &Lowered, kind: Kind, template: &Stage) -> Stage {
    assert_eq!(
        kind, lowered.kind,
        "assemble: kind differs from the lowering's"
    );
    container::assemble(lowered, template)
}

/// The bytes an archive stores for a graphics stage: the 0x30-byte NVN prefix, then `code`.
pub fn code_section(stage: &Stage) -> Vec<u8> {
    let mut v = nvn_prefix().to_vec();
    v.extend_from_slice(&stage.code);
    v
}

#[cfg(test)]
mod tests;
