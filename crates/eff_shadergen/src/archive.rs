//! BNSH shader archives as an effect file carries them (PTCL section GRSN for graphics, its child
//! GRSC for compute): read into a typed model, edit programs, and write the file back out laid out
//! by the rules measured over the game's 654 archives (shader-reference/container.md).
//!
//! - [`Archive::read`] / [`Archive::write`]: `write(read(x)) == x` for every corpus archive.
//! - Editing: [`Archive::replace_stage`], [`Archive::replace_program`], [`Archive::add_program`].
//!   Identical code and control blocks are stored once, as the game stores them.
//! - The writer derives every offset, size, pointer, `_DIC` trie, string pool and `_RLT` entry.
//!   Three placement choices cannot be derived (container.md 3.12): which user stores a shared
//!   control block, the pool order of code blocks, and the string order. Blocks and strings that
//!   came from the input keep the input's choice; new ones follow first use.
//! - Fix-up path: [`pool_slack_ok`], [`rewrite`], [`rewrite_ptcl`], [`rewrite_eff`] route any
//!   archive (for example one effect_library wrote) through this writer.
//! - PTCL placement: [`ptcl_archives`], [`replace_in_ptcl`], [`replace_archives_in_ptcl`],
//!   [`replace_in_eff`].
//! - [`audit`]: the container probe's checks (byte coverage, `_RLT` pointer audit, pool slack,
//!   code alignment, `_DIC` tries) on any archive.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::ops::Range;

/// Stage index of the vertex stage in a program.
pub const VERTEX: usize = 0;
/// Stage index of the fragment (pixel) stage.
pub const FRAGMENT: usize = 4;
/// Stage index of the compute stage.
pub const COMPUTE: usize = 5;
/// Size of an NVN control section.
pub const CONTROL_SIZE: usize = 0x850;
/// Bytes at the end of a code pool the hardware must not hold code in (deko3d
/// `DK_SHADER_CODE_UNUSABLE_SIZE`). The game always leaves strictly more than this.
pub const POOL_UNUSABLE: usize = 0x400;

const CONTROL_MAGIC: u32 = 0x9876_1234;
const CODE_PREFIX_MAGIC: u32 = 0x1234_5678;
const NONE: u32 = u32::MAX;

/// A malformed archive, PTCL or stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Result with this module's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(Error(m.into()))
}

fn al(x: usize, a: usize) -> usize {
    x.div_ceil(a) * a
}

// Bounds-checked little-endian reads.
struct R<'a>(&'a [u8]);

impl R<'_> {
    fn bytes(&self, at: usize, n: usize) -> Result<&[u8]> {
        at.checked_add(n)
            .and_then(|e| self.0.get(at..e))
            .ok_or_else(|| {
                Error(format!(
                    "{n:#x} bytes at {at:#x} past the end ({:#x})",
                    self.0.len()
                ))
            })
    }
    fn u8(&self, at: usize) -> Result<u8> {
        Ok(self.bytes(at, 1)?[0])
    }
    fn u16(&self, at: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }
    fn u32(&self, at: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }
    fn u64(&self, at: usize) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(at, 8)?.try_into().unwrap()))
    }
    fn ptr(&self, at: usize) -> Result<usize> {
        Ok(self.u64(at)? as usize)
    }
    /// A `_STR` entry: u16 length, then the characters.
    fn lstr(&self, at: usize) -> Result<String> {
        let n = self.u16(at)? as usize;
        String::from_utf8(self.bytes(at + 2, n)?.to_vec())
            .map_err(|_| Error(format!("string at {at:#x} is not UTF-8")))
    }
}

/// One named resource of a stage and the slot the code uses for it (-1 for a system value).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    /// Name, for example `sysPosAttr` or `sysEmitterStaticUniformBlock`.
    pub name: String,
    /// Vertex attribute location, output target, sampler slot, constant buffer slot (hardware
    /// bank = slot + 3) or storage buffer slot.
    pub slot: i32,
}

impl Binding {
    /// A binding from a name and slot.
    pub fn new(name: &str, slot: i32) -> Self {
        Self {
            name: name.to_string(),
            slot,
        }
    }
}

/// A stage's reflection record: five dictionaries (absent ones are `None`, as the file has a null
/// pointer for them) and the compute work group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Reflection {
    /// Vertex attributes / compute system inputs.
    pub inputs: Option<Vec<Binding>>,
    /// Fragment outputs.
    pub outputs: Option<Vec<Binding>>,
    /// Samplers.
    pub samplers: Option<Vec<Binding>>,
    /// Constant (uniform) buffers.
    pub constant_buffers: Option<Vec<Binding>>,
    /// Unordered access (storage) buffers, compute only in the corpus.
    pub storage_buffers: Option<Vec<Binding>>,
    /// Compute work group X, Y, Z (record +0x40); zero for graphics stages.
    pub work_group: [u32; 3],
}

impl Reflection {
    /// The five dictionaries in file order.
    pub fn dicts(&self) -> [&Option<Vec<Binding>>; 5] {
        [
            &self.inputs,
            &self.outputs,
            &self.samplers,
            &self.constant_buffers,
            &self.storage_buffers,
        ]
    }
    fn dicts_mut(&mut self) -> [&mut Option<Vec<Binding>>; 5] {
        [
            &mut self.inputs,
            &mut self.outputs,
            &mut self.samplers,
            &mut self.constant_buffers,
            &mut self.storage_buffers,
        ]
    }
    fn slot_count(&self) -> usize {
        self.dicts()
            .iter()
            .map(|d| d.as_ref().map_or(0, |v| v.len()))
            .sum()
    }
}

/// One stage of a program with its own bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    /// The whole code section: for graphics the 0x30-byte NVN prefix (magic 0x12345678), the
    /// 0x50-byte SPH, the instructions, padding and the bank-1 literals; for compute the
    /// instructions only. The writer pads it with zeros to a multiple of 0x100.
    pub code: Vec<u8>,
    /// The 0x850-byte NVN control section.
    pub control: Vec<u8>,
    /// Names and slots; `None` when the reflection table has no record for this stage.
    pub reflection: Option<Reflection>,
}

impl Stage {
    /// Checks the code and control agree the way every corpus stage does: control magic and size,
    /// code size (control 0x704), program offset (0x708, 0x30 with the prefix magic or 0), program
    /// and literal ranges inside the code.
    pub fn validate(&self) -> Result<()> {
        let c = &self.control;
        if c.len() != CONTROL_SIZE {
            return err(format!(
                "control section is {:#x} bytes, not {CONTROL_SIZE:#x}",
                c.len()
            ));
        }
        let w = |o: usize| u32::from_le_bytes(c[o..o + 4].try_into().unwrap()) as usize;
        if w(0) as u32 != CONTROL_MAGIC {
            return err("control section magic is not 0x98761234");
        }
        let size = al(self.code.len(), 0x100);
        if w(0x704) != size {
            return err(format!(
                "control 0x704 says {:#x} code bytes, code is {size:#x}",
                w(0x704)
            ));
        }
        let po = w(0x708);
        match po {
            0x30 => {
                if self.code.len() < 4
                    || u32::from_le_bytes(self.code[0..4].try_into().unwrap()) != CODE_PREFIX_MAGIC
                {
                    return err("control 0x708 is 0x30 but the code has no 0x12345678 prefix");
                }
            }
            0 => {}
            _ => return err(format!("control 0x708 (program offset) is {po:#x}")),
        }
        if po + w(0x6f8) > size {
            return err("control 0x6f8 program size runs past the code");
        }
        if w(0x6fc) != 0 && w(0x700) + w(0x6fc) > size {
            return err("control 0x700/0x6fc literal block runs past the code");
        }
        Ok(())
    }
}

/// Program header fields that are not pointers (container.md 3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramHeader {
    /// +0x00, 2 in every corpus program.
    pub flags: u8,
    /// +0x01, 0 (binary).
    pub code_type: u8,
    /// +0x02, 0.
    pub format: u8,
    /// +0x03, 0.
    pub reserved_03: u8,
    /// +0x04, 0.
    pub binary_format: u32,
    /// +0x64, 0.
    pub reserved_64: u32,
}

impl Default for ProgramHeader {
    /// The values every corpus program has.
    fn default() -> Self {
        Self {
            flags: 2,
            code_type: 0,
            format: 0,
            reserved_03: 0,
            binary_format: 0,
            reserved_64: 0,
        }
    }
}

/// A whole program with its own bytes: what [`Archive::program_data`] returns and
/// [`Archive::add_program`] takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramData {
    /// Header fields.
    pub header: ProgramHeader,
    /// Object data (0x100 zero bytes in every corpus program).
    pub object_data: Vec<u8>,
    /// Stages by index: [`VERTEX`] 0, hull 1, domain 2, geometry 3, [`FRAGMENT`] 4, [`COMPUTE`] 5.
    pub stages: [Option<Stage>; 6],
}

impl ProgramData {
    /// A program with the game's header values and object data and the given stages.
    pub fn new(stages: [Option<Stage>; 6]) -> Self {
        Self {
            header: ProgramHeader::default(),
            object_data: vec![0; 0x100],
            stages,
        }
    }
    /// A graphics program from a vertex and a fragment stage.
    pub fn graphics(vertex: Stage, fragment: Stage) -> Self {
        let mut s: [Option<Stage>; 6] = Default::default();
        s[VERTEX] = Some(vertex);
        s[FRAGMENT] = Some(fragment);
        Self::new(s)
    }
}

/// Archive fields that are neither pointers nor sizes (container.md 2.1, 2.2, 3.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveHeader {
    /// `BNSH\0\0\0\0`.
    pub magic: u64,
    /// Version 2.1.5 in the corpus: micro 5.
    pub version_micro: u8,
    /// Minor 1.
    pub version_minor: u8,
    /// Major 2.
    pub version_major: u16,
    /// 0xfeff.
    pub byte_order: u16,
    /// 0x0c.
    pub alignment_log2: u8,
    /// 0.
    pub address_size: u8,
    /// 0.
    pub flag: u16,
    /// grsc +0x0c, 0.
    pub reserved_0c: u32,
    /// grsc +0x10, 4.
    pub api_type: u16,
    /// grsc +0x12, 0.
    pub api_version: u16,
    /// grsc +0x14, 0.
    pub code_target: u32,
    /// grsc +0x18, 0x302.
    pub compiler_version: u32,
    /// grsc +0x30, 0x00110011_0001000f.
    pub unknown_30: u64,
    /// Memory pool property, 0x61.
    pub pool_property: u32,
}

impl Default for ArchiveHeader {
    /// The values all 654 corpus archives have.
    fn default() -> Self {
        Self {
            magic: u64::from_le_bytes(*b"BNSH\0\0\0\0"),
            version_micro: 5,
            version_minor: 1,
            version_major: 2,
            byte_order: 0xfeff,
            alignment_log2: 0x0c,
            address_size: 0,
            flag: 0,
            reserved_0c: 0,
            api_type: 4,
            api_version: 0,
            code_target: 0,
            compiler_version: 0x302,
            unknown_30: 0x0011_0011_0001_000f,
            pool_property: 0x61,
        }
    }
}

// A code or control block stored once and shared by every stage with the same bytes.
#[derive(Debug, Clone)]
struct Block {
    bytes: Vec<u8>,
    // Code: rank in the input's code pool. Control: the program whose region stored it.
    hint: Option<usize>,
}

#[derive(Debug, Clone)]
struct StageRef {
    gpu_address: u64,
    code: usize,
    control: usize,
    reflection: Option<Reflection>,
}

#[derive(Debug, Clone)]
struct Program {
    header: ProgramHeader,
    object_data: Vec<u8>,
    stages: [Option<StageRef>; 6],
}

/// A BNSH shader archive: programs (one per variation, in index order) whose stages point into
/// shared code and control blocks.
#[derive(Debug, Clone)]
pub struct Archive {
    /// Non-pointer header fields.
    pub header: ArchiveHeader,
    /// File name: `output` for graphics, `computeShaderOutput` for compute.
    pub name: String,
    programs: Vec<Program>,
    codes: Vec<Block>,
    controls: Vec<Block>,
    // String order of the input; strings not in it are added in order of first use.
    strings: Vec<String>,
}

impl Archive {
    /// An archive with no programs and the game's header values.
    pub fn new(name: &str) -> Self {
        Self {
            header: ArchiveHeader::default(),
            name: name.to_string(),
            programs: vec![],
            codes: vec![],
            controls: vec![],
            strings: vec![],
        }
    }

    /// Reads an archive. Accepts the game's layout and any other layout whose pointers are
    /// consistent (effect_library's writer, for example). Source and intermediate programs are
    /// not supported (none exist in the corpus).
    pub fn read(d: &[u8]) -> Result<Archive> {
        let r = R(d);
        if r.bytes(0, 4)? != b"BNSH" {
            return err("not a BNSH archive");
        }
        let gb = r.u16(0x16)? as usize;
        if r.bytes(gb, 4)? != b"grsc" {
            return err(format!("no grsc block at {gb:#x}"));
        }
        if gb != 0x60 {
            return err(format!("grsc block at {gb:#x}, expected 0x60"));
        }
        let pool_at = r.ptr(gb + 0x28)?;
        let header = ArchiveHeader {
            magic: r.u64(0)?,
            version_micro: r.u8(8)?,
            version_minor: r.u8(9)?,
            version_major: r.u16(0xa)?,
            byte_order: r.u16(0xc)?,
            alignment_log2: r.u8(0xe)?,
            address_size: r.u8(0xf)?,
            flag: r.u16(0x14)?,
            reserved_0c: r.u32(gb + 0xc)?,
            api_type: r.u16(gb + 0x10)?,
            api_version: r.u16(gb + 0x12)?,
            code_target: r.u32(gb + 0x14)?,
            compiler_version: r.u32(gb + 0x18)?,
            unknown_30: r.u64(gb + 0x30)?,
            pool_property: if pool_at != 0 { r.u32(pool_at)? } else { 0x61 },
        };
        // Strings by the offset they sit at, which gives the input's order.
        let mut strings_at: BTreeMap<usize, String> = BTreeMap::new();
        let name_off = r.u32(0x10)? as usize;
        let name = if name_off >= 2 {
            r.lstr(name_off - 2)?
        } else {
            String::new()
        };
        if name_off >= 2 {
            strings_at.insert(name_off - 2, name.clone());
        }
        let nvar = r.u32(gb + 0x1c)? as usize;
        let var_at = r.ptr(gb + 0x20)?;
        let mut code_at: BTreeMap<usize, usize> = BTreeMap::new();
        let mut ctrl_at: BTreeMap<usize, usize> = BTreeMap::new();
        let mut codes: Vec<Block> = vec![];
        let mut controls: Vec<Block> = vec![];
        let mut programs = Vec::with_capacity(nvar);
        let mut prog_at = Vec::with_capacity(nvar);
        for vi in 0..nvar {
            let v = var_at + vi * 0x40;
            if r.u64(v)? != 0 || r.u64(v + 8)? != 0 {
                return err(format!(
                    "variation {vi} has a source or intermediate program"
                ));
            }
            let p = r.ptr(v + 0x10)?;
            if p == 0 {
                return err(format!("variation {vi} has no binary program"));
            }
            prog_at.push(p);
            let ph = ProgramHeader {
                flags: r.u8(p)?,
                code_type: r.u8(p + 1)?,
                format: r.u8(p + 2)?,
                reserved_03: r.u8(p + 3)?,
                binary_format: r.u32(p + 4)?,
                reserved_64: r.u32(p + 0x64)?,
            };
            let osize = r.u32(p + 0x60)? as usize;
            let optr = r.ptr(p + 0x68)?;
            let object_data = if osize > 0 {
                r.bytes(optr, osize)?.to_vec()
            } else {
                vec![]
            };
            let refl_table = r.ptr(p + 0x78)?;
            let mut stages: [Option<StageRef>; 6] = Default::default();
            for (s, slot) in stages.iter_mut().enumerate() {
                let sp = r.ptr(p + 8 + s * 8)?;
                let rp = if refl_table != 0 {
                    r.ptr(refl_table + s * 8)?
                } else {
                    0
                };
                if sp == 0 {
                    if rp != 0 {
                        return err(format!("program {vi} stage {s} has reflection but no code"));
                    }
                    continue;
                }
                let ctrl = r.ptr(sp + 8)?;
                let code = r.ptr(sp + 0x10)?;
                let csize = r.u32(sp + 0x18)? as usize;
                let ksize = r.u32(sp + 0x1c)? as usize;
                let code = intern_at(&mut code_at, &mut codes, code, r.bytes(code, csize)?)?;
                let control = intern_at(&mut ctrl_at, &mut controls, ctrl, r.bytes(ctrl, ksize)?)?;
                let reflection = if rp != 0 {
                    Some(read_reflection(&r, rp, &mut strings_at)?)
                } else {
                    None
                };
                *slot = Some(StageRef {
                    gpu_address: r.u64(sp)?,
                    code,
                    control,
                    reflection,
                });
            }
            programs.push(Program {
                header: ph,
                object_data,
                stages,
            });
        }
        for (rank, &id) in code_at.values().enumerate() {
            codes[id].hint = Some(rank);
        }
        // A control block belongs to the program whose region (from its header to the next
        // program's header) holds it.
        let mut by_at: Vec<(usize, usize)> =
            prog_at.iter().enumerate().map(|(i, &a)| (a, i)).collect();
        by_at.sort();
        for (&at, &id) in &ctrl_at {
            let k = by_at.partition_point(|&(a, _)| a <= at);
            controls[id].hint = k.checked_sub(1).map(|k| by_at[k].1);
        }
        let mut seen = HashSet::new();
        let strings = strings_at
            .into_values()
            .filter(|s| seen.insert(s.clone()))
            .collect();
        Ok(Archive {
            header,
            name,
            programs,
            codes,
            controls,
            strings,
        })
    }

    /// Number of programs (variations).
    pub fn program_count(&self) -> usize {
        self.programs.len()
    }

    /// Header fields of program `p`.
    pub fn program_header(&self, p: usize) -> Option<ProgramHeader> {
        self.programs.get(p).map(|x| x.header)
    }

    /// Stage `s` of program `p` with its own bytes.
    pub fn stage(&self, p: usize, s: usize) -> Option<Stage> {
        let st = self.programs.get(p)?.stages.get(s)?.as_ref()?;
        Some(Stage {
            code: self.codes[st.code].bytes.clone(),
            control: self.controls[st.control].bytes.clone(),
            reflection: st.reflection.clone(),
        })
    }

    /// The code section of stage `s` of program `p`, without copying.
    pub fn stage_code(&self, p: usize, s: usize) -> Option<&[u8]> {
        let st = self.programs.get(p)?.stages.get(s)?.as_ref()?;
        Some(&self.codes[st.code].bytes)
    }

    /// The control section of stage `s` of program `p`, without copying.
    pub fn stage_control(&self, p: usize, s: usize) -> Option<&[u8]> {
        let st = self.programs.get(p)?.stages.get(s)?.as_ref()?;
        Some(&self.controls[st.control].bytes)
    }

    /// The reflection of stage `s` of program `p`.
    pub fn stage_reflection(&self, p: usize, s: usize) -> Option<&Reflection> {
        self.programs
            .get(p)?
            .stages
            .get(s)?
            .as_ref()?
            .reflection
            .as_ref()
    }

    /// Program `p` with its own bytes.
    pub fn program_data(&self, p: usize) -> Option<ProgramData> {
        let x = self.programs.get(p)?;
        let mut stages: [Option<Stage>; 6] = Default::default();
        for (s, slot) in stages.iter_mut().enumerate() {
            *slot = self.stage(p, s);
        }
        Some(ProgramData {
            header: x.header,
            object_data: x.object_data.clone(),
            stages,
        })
    }

    /// Number of distinct code blocks the programs use.
    pub fn code_block_count(&self) -> usize {
        self.used(|s| s.code, self.codes.len())
            .iter()
            .filter(|&&u| u)
            .count()
    }

    /// Number of distinct control blocks the programs use.
    pub fn control_block_count(&self) -> usize {
        self.used(|s| s.control, self.controls.len())
            .iter()
            .filter(|&&u| u)
            .count()
    }

    fn used(&self, f: impl Fn(&StageRef) -> usize, n: usize) -> Vec<bool> {
        let mut u = vec![false; n];
        for p in &self.programs {
            for s in p.stages.iter().flatten() {
                u[f(s)] = true;
            }
        }
        u
    }

    fn make_ref(&mut self, s: usize, st: &Stage) -> Result<StageRef> {
        if s >= 6 {
            return err(format!("stage index {s} out of range"));
        }
        st.validate()?;
        let mut code = st.code.clone();
        code.resize(al(code.len(), 0x100), 0);
        Ok(StageRef {
            gpu_address: 0,
            code: intern(&mut self.codes, code),
            control: intern(&mut self.controls, st.control.clone()),
            reflection: st.reflection.clone(),
        })
    }

    /// Replaces (or adds) stage `s` of program `p`: code, control and reflection. A block whose
    /// bytes already exist in the archive is shared, not stored again. Blocks no program uses
    /// any more are dropped on write.
    pub fn replace_stage(&mut self, p: usize, s: usize, stage: &Stage) -> Result<()> {
        if p >= self.programs.len() {
            return err(format!(
                "program {p} out of range ({})",
                self.programs.len()
            ));
        }
        let r = self.make_ref(s, stage)?;
        self.programs[p].stages[s] = Some(r);
        Ok(())
    }

    /// Removes stage `s` of program `p`.
    pub fn remove_stage(&mut self, p: usize, s: usize) -> Result<()> {
        match self.programs.get_mut(p).and_then(|x| x.stages.get_mut(s)) {
            Some(slot) => {
                *slot = None;
                Ok(())
            }
            None => err(format!("program {p} stage {s} out of range")),
        }
    }

    /// Replaces the whole of program `p`.
    pub fn replace_program(&mut self, p: usize, data: &ProgramData) -> Result<()> {
        if p >= self.programs.len() {
            return err(format!(
                "program {p} out of range ({})",
                self.programs.len()
            ));
        }
        let prog = self.make_program(data)?;
        self.programs[p] = prog;
        Ok(())
    }

    /// Appends a program and returns its index (the emitter's `shader_index` or
    /// `compute_shader_index`).
    pub fn add_program(&mut self, data: &ProgramData) -> Result<usize> {
        let prog = self.make_program(data)?;
        self.programs.push(prog);
        Ok(self.programs.len() - 1)
    }

    fn make_program(&mut self, data: &ProgramData) -> Result<Program> {
        let mut stages: [Option<StageRef>; 6] = Default::default();
        for (s, st) in data.stages.iter().enumerate() {
            if let Some(st) = st {
                stages[s] = Some(self.make_ref(s, st)?);
            }
        }
        Ok(Program {
            header: data.header,
            object_data: data.object_data.clone(),
            stages,
        })
    }

    /// Lays the archive out by the game's rules and returns its bytes.
    pub fn write(&self) -> Vec<u8> {
        write_archive(self)
    }
}

fn intern(blocks: &mut Vec<Block>, bytes: Vec<u8>) -> usize {
    if let Some(i) = blocks.iter().position(|b| b.bytes == bytes) {
        return i;
    }
    blocks.push(Block { bytes, hint: None });
    blocks.len() - 1
}

// A block read from offset `at`: one block per offset (that is how the file shares them).
fn intern_at(
    map: &mut BTreeMap<usize, usize>,
    blocks: &mut Vec<Block>,
    at: usize,
    bytes: &[u8],
) -> Result<usize> {
    if let Some(&id) = map.get(&at) {
        if blocks[id].bytes.len() != bytes.len() {
            return err(format!("block at {at:#x} is used with two sizes"));
        }
        return Ok(id);
    }
    blocks.push(Block {
        bytes: bytes.to_vec(),
        hint: None,
    });
    map.insert(at, blocks.len() - 1);
    Ok(blocks.len() - 1)
}

fn read_reflection(r: &R, at: usize, strings: &mut BTreeMap<usize, String>) -> Result<Reflection> {
    let mut refl = Reflection {
        work_group: [r.u32(at + 0x40)?, r.u32(at + 0x44)?, r.u32(at + 0x48)?],
        ..Default::default()
    };
    let first = [
        0,
        r.u32(at + 0x28)? as usize,
        r.u32(at + 0x2c)? as usize,
        r.u32(at + 0x30)? as usize,
        r.u32(at + 0x34)? as usize,
    ];
    let slots_at = r.ptr(at + 0x38)?;
    let nslot = r.u32(at + 0x4c)? as usize;
    let slots: Vec<i32> = (0..nslot)
        .map(|i| r.u32(slots_at + i * 4).map(|v| v as i32))
        .collect::<Result<_>>()?;
    for (i, d) in refl.dicts_mut().into_iter().enumerate() {
        let dp = r.ptr(at + i * 8)?;
        if dp == 0 {
            continue;
        }
        if r.bytes(dp, 4)? != b"_DIC" {
            return err(format!("no _DIC at {dp:#x}"));
        }
        let n = r.u32(dp + 4)? as usize;
        let mut v = Vec::with_capacity(n);
        for j in 1..=n {
            let kp = r.ptr(dp + 8 + j * 16 + 8)?;
            let name = r.lstr(kp)?;
            strings.entry(kp).or_insert_with(|| name.clone());
            let slot = *slots.get(first[i] + j - 1).ok_or_else(|| {
                Error(format!(
                    "reflection at {at:#x}: slot index past the slot array"
                ))
            })?;
            v.push(Binding { name, slot });
        }
        *d = Some(v);
    }
    if refl.slot_count() != nslot {
        return err(format!(
            "reflection at {at:#x}: slot count {nslot} is not the dictionary total {}",
            refl.slot_count()
        ));
    }
    Ok(refl)
}

// ---- nn::util::ResDic Patricia trie, built from the keys in entry order (container.md 3.7).
// Bit b is bit b % 8 of byte len - 1 - b / 8. Port of effect_library `generate_dict_nodes`; it
// reproduces all 189,895 corpus dictionaries.

fn bit(k: &[u8], b: i32) -> usize {
    if b < 0 {
        return 0;
    }
    let byte = (b / 8) as usize;
    if byte >= k.len() {
        return 0;
    }
    ((k[k.len() - 1 - byte] >> (b % 8)) & 1) as usize
}

// Bit length of the key read as a big-endian integer.
fn bitlen(k: &[u8]) -> i32 {
    let mut i = 0;
    while i < k.len() && k[i] == 0 {
        i += 1;
    }
    if i == k.len() {
        return 1;
    }
    ((k.len() - i - 1) * 8) as i32 + (8 - k[i].leading_zeros() as i32)
}

fn mismatch(a: &[u8], b: &[u8]) -> i32 {
    let m = bitlen(a).max(bitlen(b));
    (0..m).find(|&i| bit(a, i) != bit(b, i)).unwrap_or(-1)
}

fn first_one(k: &[u8]) -> i32 {
    (0..bitlen(k)).find(|&i| bit(k, i) == 1).unwrap_or(0)
}

struct TrieNode {
    bit: i32,
    key: Vec<u8>,
    child: [usize; 2],
    parent: usize,
}

/// The `_DIC` nodes (bit index, left, right) for `keys` in entry order, root first.
pub fn dict_nodes(keys: &[&str]) -> Vec<(u32, u16, u16)> {
    let mut t = vec![TrieNode {
        bit: -1,
        key: vec![],
        child: [0, 0],
        parent: 0,
    }];
    for key in keys {
        let data = key.as_bytes().to_vec();
        let mut node = if t[0].child[0] == 0 {
            0
        } else {
            let mut n = t[0].child[0];
            loop {
                let last = n;
                n = t[n].child[bit(&data, t[n].bit)];
                if t[n].bit <= t[last].bit {
                    break last;
                }
            }
        };
        let mm = mismatch(&t[node].key, &data);
        while mm < t[t[node].parent].bit {
            node = t[node].parent;
        }
        let ni = t.len();
        if mm < t[node].bit {
            let parent = t[node].parent;
            let mut nn = TrieNode {
                bit: mm,
                key: data.clone(),
                child: [ni, ni],
                parent,
            };
            nn.child[bit(&data, mm) ^ 1] = node;
            t.push(nn);
            let pb = bit(&data, t[parent].bit);
            t[parent].child[pb] = ni;
            t[node].parent = ni;
        } else if mm > t[node].bit {
            let mut nn = TrieNode {
                bit: mm,
                key: data.clone(),
                child: [ni, ni],
                parent: node,
            };
            nn.child[bit(&data, mm) ^ 1] = if bit(&t[node].key, mm) == (bit(&data, mm) ^ 1) {
                node
            } else {
                0
            };
            t.push(nn);
            let b = bit(&data, t[node].bit);
            t[node].child[b] = ni;
        } else {
            let br = bit(&data, mm);
            let ch = t[node].child[br];
            let nb = if ch != 0 {
                mismatch(&t[ch].key, &data)
            } else {
                first_one(&data)
            };
            let mut nn = TrieNode {
                bit: nb,
                key: data.clone(),
                child: [ni, ni],
                parent: node,
            };
            nn.child[bit(&data, nb) ^ 1] = ch;
            t.push(nn);
            t[node].child[br] = ni;
        }
    }
    t.iter()
        .map(|n| {
            (
                if n.bit < 0 { u32::MAX } else { n.bit as u32 },
                n.child[0] as u16,
                n.child[1] as u16,
            )
        })
        .collect()
}

// ---- relocation entries (container.md 2.4): runs of adjacent slots, folded with the stride to
// the next unused run of the same length.
fn fold_relocations(slots: &[usize]) -> Vec<(u32, u16, u8, u8)> {
    let mut runs: Vec<(usize, usize)> = vec![];
    for &s in slots {
        match runs.last_mut() {
            Some((st, n)) if *st + *n * 8 == s && *n < 255 => *n += 1,
            _ => runs.push((s, 1)),
        }
    }
    let mut out = vec![];
    let mut used = vec![false; runs.len()];
    for i in 0..runs.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let (pos, n) = runs[i];
        let (mut count, mut pad) = (1usize, 0usize);
        if let Some(j) = (i + 1..runs.len()).find(|&j| !used[j] && runs[j].1 == n) {
            let stride = runs[j].0 - pos;
            if stride / 8 - n <= 255 {
                pad = stride / 8 - n;
                let mut last = i;
                while count < 0xffff {
                    let want = runs[last].0 + stride;
                    match (last + 1..runs.len())
                        .find(|&k| !used[k] && runs[k].0 == want && runs[k].1 == n)
                    {
                        Some(k) => {
                            used[k] = true;
                            count += 1;
                            last = k;
                        }
                        None => break,
                    }
                }
                if count == 1 {
                    pad = 0;
                }
            }
        }
        out.push((pos as u32, count as u16, n as u8, pad as u8));
    }
    out
}

struct W {
    o: Vec<u8>,
    ptrs: BTreeMap<usize, usize>,
}

impl W {
    fn u8(&mut self, at: usize, v: u8) {
        self.o[at] = v;
    }
    fn u16(&mut self, at: usize, v: u16) {
        self.o[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, at: usize, v: u32) {
        self.o[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, at: usize, v: u64) {
        self.o[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    // A relocated pointer: nonzero ones go in the _RLT.
    fn ptr(&mut self, at: usize, target: usize) {
        self.u64(at, target as u64);
        if target != 0 {
            self.ptrs.insert(at, target);
        }
    }
    fn bytes(&mut self, at: usize, b: &[u8]) {
        self.o[at..at + b.len()].copy_from_slice(b);
    }
}

#[derive(Default, Clone)]
struct ProgLayout {
    at: usize,
    stage_hdr: [usize; 6],
    refl_table: usize,
    refl: [usize; 6],
    dicts: [[usize; 5]; 6],
    slots: [usize; 6],
    obj: usize,
}

fn write_archive(a: &Archive) -> Vec<u8> {
    let n = a.programs.len();
    // Which blocks are used, and their first use (program, stage).
    let mut code_first: Vec<Option<(usize, usize)>> = vec![None; a.codes.len()];
    let mut ctrl_users: Vec<Vec<usize>> = vec![vec![]; a.controls.len()];
    for (p, prog) in a.programs.iter().enumerate() {
        for (s, st) in prog.stages.iter().enumerate() {
            if let Some(st) = st {
                code_first[st.code].get_or_insert((p, s));
                if ctrl_users[st.control].last() != Some(&p) {
                    ctrl_users[st.control].push(p);
                }
            }
        }
    }
    // Code pool order: input blocks in input order, then new blocks by first use.
    let mut code_order: Vec<usize> = (0..a.codes.len())
        .filter(|&c| code_first[c].is_some())
        .collect();
    code_order.sort_by_key(|&c| match a.codes[c].hint {
        Some(r) => (0, r, (0, 0)),
        None => (1, 0, code_first[c].unwrap()),
    });
    // Control owner: the input's owner while it still uses the block, else the first user.
    let owner: Vec<Option<usize>> = (0..a.controls.len())
        .map(|c| {
            let users = &ctrl_users[c];
            match a.controls[c].hint {
                Some(h) if users.contains(&h) => Some(h),
                _ => users.first().copied(),
            }
        })
        .collect();
    let mut owned: Vec<Vec<usize>> = vec![vec![]; n];
    for (p, prog) in a.programs.iter().enumerate() {
        for st in prog.stages.iter().flatten() {
            if owner[st.control] == Some(p) && !owned[p].contains(&st.control) {
                owned[p].push(st.control);
            }
        }
    }

    // Strings: the input's order for the ones still used, then new ones by first use.
    let mut needed: Vec<&str> = vec![a.name.as_str()];
    for prog in &a.programs {
        for st in prog.stages.iter().flatten() {
            if let Some(r) = &st.reflection {
                for d in r.dicts().into_iter().flatten() {
                    needed.extend(d.iter().map(|b| b.name.as_str()));
                }
            }
        }
    }
    let needed_set: HashSet<&str> = needed.iter().copied().filter(|s| !s.is_empty()).collect();
    let mut strings: Vec<&str> = vec![];
    let mut placed: HashSet<&str> = HashSet::new();
    for s in a
        .strings
        .iter()
        .map(|s| s.as_str())
        .chain(needed.iter().copied())
    {
        if needed_set.contains(s) && placed.insert(s) {
            strings.push(s);
        }
    }

    // ---- placement (container.md 3.1)
    let gb = 0x60usize;
    let var_at = 0xc0usize;
    let mut o = var_at + n * 0x40;
    let mut lay = vec![ProgLayout::default(); n];
    let mut ctrl_pos = vec![0usize; a.controls.len()];
    for (p, prog) in a.programs.iter().enumerate() {
        let l = &mut lay[p];
        o = al(o, 8);
        l.at = o;
        o += 0xa0;
        for (s, st) in prog.stages.iter().enumerate() {
            if st.is_some() {
                l.stage_hdr[s] = o;
                o += 0x40;
            }
        }
        let has_refl = prog.stages.iter().flatten().any(|s| s.reflection.is_some());
        if has_refl {
            l.refl_table = o;
            o += 0x40;
        }
        for &c in &owned[p] {
            o = al(o, 8);
            ctrl_pos[c] = o;
            o += a.controls[c].bytes.len();
        }
        o = al(o, 8);
        for (s, st) in prog.stages.iter().enumerate() {
            if st.as_ref().is_some_and(|x| x.reflection.is_some()) {
                l.refl[s] = o;
                o += 0x60;
            }
        }
        for (s, st) in prog.stages.iter().enumerate() {
            let Some(r) = st.as_ref().and_then(|x| x.reflection.as_ref()) else {
                continue;
            };
            for (i, d) in r.dicts().into_iter().enumerate() {
                if let Some(d) = d {
                    o = al(o, 8);
                    l.dicts[s][i] = o;
                    o += 8 + 16 * (d.len() + 1);
                }
            }
            if r.slot_count() > 0 {
                l.slots[s] = o;
                o = al(o + 4 * r.slot_count(), 8);
            }
        }
    }
    o = al(o, 8);
    let pool_at = o;
    let pool_storage = pool_at + 0x50;
    o = pool_storage + 0x140;
    let obj_lo = o;
    for (p, prog) in a.programs.iter().enumerate() {
        lay[p].obj = o;
        o += prog.object_data.len();
    }
    let obj_hi = o;
    let pool_mem = al(o, 4096);
    let mut code_pos = vec![0usize; a.codes.len()];
    o = pool_mem;
    for &c in &code_order {
        code_pos[c] = o;
        o += al(a.codes[c].bytes.len(), 0x100);
    }
    // Pool size (container.md 3.9): the smallest page multiple leaving MORE than 0x400 bytes.
    let pool_size = al(o - pool_mem + POOL_UNUSABLE + 1, 4096);
    let s0 = pool_mem + pool_size;
    let mut soff: BTreeMap<&str, usize> = BTreeMap::new();
    let mut so = s0 + 0x18;
    let mut str_used_end = so;
    for s in &strings {
        soff.insert(s, so);
        str_used_end = so + 2 + s.len() + 1;
        so = al(str_used_end, 2);
    }
    let str_end = al(so, 8);
    let rlt = str_end;
    let empty_str = s0 + 0x14;
    let key_ptr = |s: &str| if s.is_empty() { empty_str } else { soff[s] };

    let mut w = W {
        o: vec![0; rlt + 0x10 + 6 * 24],
        ptrs: BTreeMap::new(),
    };
    // ---- file header and grsc
    let h = &a.header;
    w.u64(0, h.magic);
    w.u8(8, h.version_micro);
    w.u8(9, h.version_minor);
    w.u16(0xa, h.version_major);
    w.u16(0xc, h.byte_order);
    w.u8(0xe, h.alignment_log2);
    w.u8(0xf, h.address_size);
    w.u32(0x10, (key_ptr(&a.name) + 2) as u32);
    w.u16(0x14, h.flag);
    w.u16(0x16, gb as u16);
    w.u32(0x18, rlt as u32);
    w.bytes(gb, b"grsc");
    w.u32(gb + 4, (s0 - gb) as u32);
    w.u32(gb + 8, (s0 - gb) as u32);
    w.u32(gb + 0xc, h.reserved_0c);
    w.u16(gb + 0x10, h.api_type);
    w.u16(gb + 0x12, h.api_version);
    w.u32(gb + 0x14, h.code_target);
    w.u32(gb + 0x18, h.compiler_version);
    w.u32(gb + 0x1c, n as u32);
    w.ptr(gb + 0x20, var_at);
    w.ptr(gb + 0x28, pool_at);
    w.u64(gb + 0x30, h.unknown_30);
    // ---- programs
    for (p, prog) in a.programs.iter().enumerate() {
        let l = &lay[p];
        let vo = var_at + p * 0x40;
        w.ptr(vo + 0x10, l.at);
        w.ptr(vo + 0x18, gb);
        let pa = l.at;
        let ph = &prog.header;
        w.u8(pa, ph.flags);
        w.u8(pa + 1, ph.code_type);
        w.u8(pa + 2, ph.format);
        w.u8(pa + 3, ph.reserved_03);
        w.u32(pa + 4, ph.binary_format);
        w.u32(pa + 0x60, prog.object_data.len() as u32);
        w.u32(pa + 0x64, ph.reserved_64);
        w.ptr(pa + 0x68, l.obj);
        w.ptr(pa + 0x70, vo);
        w.ptr(pa + 0x78, l.refl_table);
        w.bytes(l.obj, &prog.object_data);
        for (s, st) in prog.stages.iter().enumerate() {
            let Some(st) = st else { continue };
            let sh = l.stage_hdr[s];
            w.ptr(pa + 8 + s * 8, sh);
            w.u64(sh, st.gpu_address);
            w.ptr(sh + 8, ctrl_pos[st.control]);
            w.ptr(sh + 0x10, code_pos[st.code]);
            w.u32(sh + 0x18, al(a.codes[st.code].bytes.len(), 0x100) as u32);
            w.u32(sh + 0x1c, a.controls[st.control].bytes.len() as u32);
            let Some(r) = &st.reflection else { continue };
            let ra = l.refl[s];
            w.ptr(l.refl_table + s * 8, ra);
            let mut first = 0usize;
            let mut slots = Vec::with_capacity(r.slot_count());
            for (i, d) in r.dicts().into_iter().enumerate() {
                if i > 0 {
                    w.u32(ra + 0x24 + i * 4, first as u32);
                }
                let Some(d) = d else { continue };
                first += d.len();
                let dp = l.dicts[s][i];
                w.ptr(ra + i * 8, dp);
                w.bytes(dp, b"_DIC");
                w.u32(dp + 4, d.len() as u32);
                let keys: Vec<&str> = d.iter().map(|b| b.name.as_str()).collect();
                for (j, (bi, left, right)) in dict_nodes(&keys).into_iter().enumerate() {
                    let e = dp + 8 + j * 16;
                    w.u32(e, bi);
                    w.u16(e + 4, left);
                    w.u16(e + 6, right);
                    w.ptr(e + 8, key_ptr(if j == 0 { "" } else { keys[j - 1] }));
                }
                slots.extend(d.iter().map(|b| b.slot));
            }
            w.ptr(ra + 0x38, l.slots[s]);
            for (k, v) in r.work_group.iter().enumerate() {
                w.u32(ra + 0x40 + k * 4, *v);
            }
            w.u32(ra + 0x4c, slots.len() as u32);
            for (k, v) in slots.iter().enumerate() {
                w.u32(l.slots[s] + k * 4, *v as u32);
            }
        }
    }
    for (c, b) in a.controls.iter().enumerate() {
        if owner[c].is_some() {
            w.bytes(ctrl_pos[c], &b.bytes);
        }
    }
    for &c in &code_order {
        w.bytes(code_pos[c], &a.codes[c].bytes);
    }
    // ---- memory pool
    w.u32(pool_at, h.pool_property);
    w.u32(pool_at + 4, pool_size as u32);
    w.ptr(pool_at + 8, pool_mem);
    w.ptr(pool_at + 0x20, pool_storage);
    // ---- _STR
    w.bytes(s0, b"_STR");
    w.u32(s0 + 8, (str_end - s0) as u32);
    w.u32(s0 + 0x10, strings.len() as u32);
    for s in &strings {
        let at = soff[s];
        w.u16(at, s.len() as u16);
        w.bytes(at + 2, s.as_bytes());
    }
    // ---- _RLT: sections, then entries folded from the pointer slots written above
    let secs = [
        (0, obj_lo),
        (obj_lo, obj_hi - obj_lo),
        (obj_hi, 0),
        (obj_hi, 0),
        (pool_mem, pool_size),
        (s0, str_used_end - s0),
    ];
    let sec_of = |t: usize| {
        secs.iter()
            .position(|&(p, s)| s != 0 && t >= p && t < p + s)
            .unwrap_or(0)
    };
    let mut by: Vec<Vec<usize>> = vec![vec![]; 6];
    for (&slot, &t) in &w.ptrs {
        by[sec_of(t)].push(slot);
    }
    let entries: Vec<_> = by.iter().map(|s| fold_relocations(s)).collect();
    let nent: usize = entries.iter().map(|e| e.len()).sum();
    w.o.resize(rlt + 0x10 + 6 * 24 + nent * 8, 0);
    w.bytes(rlt, b"_RLT");
    w.u32(rlt + 4, rlt as u32);
    w.u32(rlt + 8, 6);
    let mut first = 0u32;
    for (i, &(p, s)) in secs.iter().enumerate() {
        let so = rlt + 0x10 + i * 24;
        w.u32(so + 8, p as u32);
        w.u32(so + 12, s as u32);
        w.u32(so + 16, first);
        w.u32(so + 20, entries[i].len() as u32);
        first += entries[i].len() as u32;
    }
    let mut eo = rlt + 0x10 + 6 * 24;
    for e in entries.iter().flatten() {
        w.u32(eo, e.0);
        w.u16(eo + 4, e.1);
        w.u8(eo + 6, e.2);
        w.u8(eo + 7, e.3);
        eo += 8;
    }
    let len = w.o.len();
    w.u32(0x1c, len as u32);
    w.o
}

// ---- fix-up path

/// Free bytes between the end of the last code section and the end of the code pool.
pub fn pool_slack(d: &[u8]) -> Result<usize> {
    let r = R(d);
    let gb = r.u16(0x16)? as usize;
    let pool = r.ptr(gb + 0x28)?;
    let (size, mem) = (r.u32(pool + 4)? as usize, r.ptr(pool + 8)?);
    let nvar = r.u32(gb + 0x1c)? as usize;
    let var_at = r.ptr(gb + 0x20)?;
    let mut end = mem;
    for v in 0..nvar {
        let p = r.ptr(var_at + v * 0x40 + 0x10)?;
        for s in 0..6 {
            let sp = r.ptr(p + 8 + s * 8)?;
            if sp != 0 {
                end = end.max(r.ptr(sp + 0x10)? + r.u32(sp + 0x18)? as usize);
            }
        }
    }
    Ok((mem + size).saturating_sub(end))
}

/// True when the archive leaves more than [`POOL_UNUSABLE`] bytes after its last code byte, as
/// every game archive does. effect_library 1.1.4's writer can leave less (ef_alucard: 0x200).
pub fn pool_slack_ok(d: &[u8]) -> bool {
    pool_slack(d).is_ok_and(|s| s > POOL_UNUSABLE)
}

/// Any archive, rewritten through this module's writer: same programs, game layout.
pub fn rewrite(d: &[u8]) -> Result<Vec<u8>> {
    Ok(Archive::read(d)?.write())
}

// ---- PTCL placement (container.md 1.2)

/// Where the shader archives sit in a PTCL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtclArchives {
    /// GRSN section header offset.
    pub grsn: usize,
    /// GRSC section header offset, when there is one.
    pub grsc: Option<usize>,
    /// Graphics archive bytes.
    pub graphics: Range<usize>,
    /// Compute archive bytes.
    pub compute: Option<Range<usize>>,
}

fn rd32(d: &[u8], at: usize) -> Result<u32> {
    R(d).u32(at)
}

fn put32(d: &mut [u8], at: usize, v: u32) {
    d[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Finds the GRSN (graphics) and GRSC (compute) archives of a PTCL. GRSC is found through GRSN's
/// children offset, not its child count (which is 0 in the game's files).
pub fn ptcl_archives(ptcl: &[u8]) -> Result<PtclArchives> {
    let r = R(ptcl);
    if r.bytes(0, 4)? != b"VFXB" {
        return err("not a PTCL (VFXB)");
    }
    let mut o = r.u16(0x16)? as usize;
    let mut seen = 0;
    loop {
        if r.bytes(o, 4)? == b"GRSN" {
            let section = |at: usize| -> Result<Range<usize>> {
                let size = r.u32(at + 4)? as usize;
                let bin = r.u32(at + 0x14)?;
                if bin == NONE {
                    return err(format!("section at {at:#x} has no binary"));
                }
                let b = at + bin as usize;
                r.bytes(b, size)?;
                Ok(b..b + size)
            };
            let graphics = section(o)?;
            let child = r.u32(o + 8)?;
            let (grsc, compute) = if child != NONE {
                let c = o + child as usize;
                if r.bytes(c, 4)? != b"GRSC" {
                    return err("GRSN child is not GRSC");
                }
                (Some(c), Some(section(c)?))
            } else {
                (None, None)
            };
            return Ok(PtclArchives {
                grsn: o,
                grsc,
                graphics,
                compute,
            });
        }
        let next = r.u32(o + 12)?;
        seen += 1;
        if next == NONE || seen > 64 {
            return err("PTCL has no GRSN section");
        }
        o += next as usize;
    }
}

/// Puts new archives into a PTCL (either may be `None` to keep the current one). Rebuilds the tail
/// the way the game lays it out: GRSN and GRSC headers, graphics archive at the next 4096 boundary,
/// compute archive at the 4096 boundary after it, PTCL end after the compute archive. Updates GRSN
/// and GRSC size and binary offset and the PTCL file size (0x1c). GRSN must be the last section,
/// as it is in every game file and in effect_library's output.
pub fn replace_archives_in_ptcl(
    ptcl: &[u8],
    graphics: Option<&[u8]>,
    compute: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let at = ptcl_archives(ptcl)?;
    if rd32(ptcl, at.grsn + 12)? != NONE {
        return err("GRSN is not the last PTCL section");
    }
    let head_end = at.grsc.map_or(at.grsn + 0x20, |c| c + 0x20);
    if head_end > at.graphics.start
        || at
            .compute
            .as_ref()
            .is_some_and(|c| c.start < at.graphics.end)
    {
        return err("shader archives are not laid out after their section headers");
    }
    if compute.is_some() && at.grsc.is_none() {
        return err("PTCL has no GRSC section for a compute archive");
    }
    let gfx = graphics.unwrap_or(&ptcl[at.graphics.clone()]);
    let cmp = compute.or(at.compute.clone().map(|c| &ptcl[c]));
    let mut out = ptcl[..head_end].to_vec();
    out.resize(al(out.len(), 4096), 0);
    let gstart = out.len();
    out.extend_from_slice(gfx);
    put32(&mut out, at.grsn + 4, gfx.len() as u32);
    put32(&mut out, at.grsn + 0x14, (gstart - at.grsn) as u32);
    if let (Some(c), Some(bytes)) = (at.grsc, cmp) {
        out.resize(al(out.len(), 4096), 0);
        let cstart = out.len();
        out.extend_from_slice(bytes);
        put32(&mut out, c + 4, bytes.len() as u32);
        put32(&mut out, c + 0x14, (cstart - c) as u32);
    }
    let len = out.len() as u32;
    put32(&mut out, 0x1c, len);
    Ok(out)
}

/// Puts a new graphics archive into a PTCL, keeping the compute archive.
pub fn replace_in_ptcl(ptcl: &[u8], graphics: &[u8]) -> Result<Vec<u8>> {
    replace_archives_in_ptcl(ptcl, Some(graphics), None)
}

/// Rewrites both archives of a PTCL through this module's writer.
pub fn rewrite_ptcl(ptcl: &[u8]) -> Result<Vec<u8>> {
    let at = ptcl_archives(ptcl)?;
    let g = rewrite(&ptcl[at.graphics])?;
    let c = match at.compute {
        Some(c) => Some(rewrite(&ptcl[c])?),
        None => None,
    };
    replace_archives_in_ptcl(ptcl, Some(&g), c.as_deref())
}

/// The PTCL inside an `.eff` file: from `header_chunk_align * 0x1000` (EFFN +0x0e) to the end.
pub fn eff_ptcl_range(eff: &[u8]) -> Result<Range<usize>> {
    let r = R(eff);
    if r.bytes(0, 4)? != b"EFFN" {
        return err("not an EFFN file");
    }
    let start = r.u16(0xe)? as usize * 0x1000;
    if start >= eff.len() {
        return err("the .eff file has no PTCL");
    }
    Ok(start..eff.len())
}

/// Puts new archives into an `.eff` file's PTCL (see [`replace_archives_in_ptcl`]).
pub fn replace_in_eff(
    eff: &[u8],
    graphics: Option<&[u8]>,
    compute: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let p = eff_ptcl_range(eff)?;
    let mut out = eff[..p.start].to_vec();
    out.extend(replace_archives_in_ptcl(&eff[p], graphics, compute)?);
    Ok(out)
}

/// Rewrites both archives of an `.eff` file through this module's writer.
pub fn rewrite_eff(eff: &[u8]) -> Result<Vec<u8>> {
    let p = eff_ptcl_range(eff)?;
    let mut out = eff[..p.start].to_vec();
    out.extend(rewrite_ptcl(&eff[p])?);
    Ok(out)
}

// ---- audit: the container probe's checks, independent of the reader and writer above

/// What [`audit`] found. [`Audit::ok`] is true when every check passes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audit {
    /// Archive length.
    pub bytes: usize,
    /// Nonzero bytes no field or padding rule accounts for.
    pub unattributed: usize,
    /// Bytes claimed by two different structures.
    pub overlapping: usize,
    /// Zero runs that are not one of the two gap rules (pad to 8; pad to the 4096-aligned pool).
    pub bad_gaps: usize,
    /// Nonzero bytes in fields that are reserved (zero in every game archive).
    pub nonzero_reserved: usize,
    /// `_RLT` slots the parse does not know as pointers.
    pub rlt_only: usize,
    /// Nonzero pointer slots the `_RLT` does not list.
    pub parse_only: usize,
    /// `_RLT` slots holding zero.
    pub rlt_zero: usize,
    /// `_RLT` slots whose target is outside their section.
    pub rlt_outside: usize,
    /// Free bytes after the last code byte (negative if code runs past the pool).
    pub pool_slack: i64,
    /// Code sections not 256-aligned in offset or size, or outside the pool.
    pub misaligned_code: usize,
    /// `_DIC`s whose nodes differ from the trie rebuilt from their keys, or with a bad root.
    pub bad_dicts: usize,
    /// Dictionaries checked.
    pub dicts: usize,
    /// Header, size and offset rules broken, and parse errors.
    pub errors: Vec<String>,
}

impl Audit {
    /// Every check passed, including pool slack > 0x400.
    pub fn ok(&self) -> bool {
        self.unattributed == 0
            && self.overlapping == 0
            && self.bad_gaps == 0
            && self.nonzero_reserved == 0
            && self.rlt_only == 0
            && self.parse_only == 0
            && self.rlt_zero == 0
            && self.rlt_outside == 0
            && self.pool_slack > POOL_UNUSABLE as i64
            && self.misaligned_code == 0
            && self.bad_dicts == 0
            && self.errors.is_empty()
    }
}

struct Cov<'a> {
    d: &'a [u8],
    lab: Vec<u8>, // 0 none, 1 field, 2 padding
    marked: HashSet<(usize, usize)>,
    ptrs: BTreeSet<usize>,
    a: Audit,
}

impl Cov<'_> {
    fn mark(&mut self, at: usize, len: usize) -> Result<()> {
        R(self.d).bytes(at, len)?;
        if !self.marked.insert((at, len)) {
            return Ok(()); // a shared block, marked by its first user
        }
        for b in &mut self.lab[at..at + len] {
            if *b != 0 {
                self.a.overlapping += 1;
            }
            *b = 1;
        }
        Ok(())
    }
    fn zero(&mut self, at: usize, len: usize) -> Result<()> {
        self.a.nonzero_reserved += R(self.d)
            .bytes(at, len)?
            .iter()
            .filter(|&&b| b != 0)
            .count();
        Ok(())
    }
    fn ptr(&mut self, at: usize) -> Result<usize> {
        let v = R(self.d).ptr(at)?;
        if v != 0 {
            self.ptrs.insert(at);
        }
        Ok(v)
    }
}

/// Runs the container probe's checks on an archive: every byte attributed to a field or a padding
/// rule, the `_RLT` against the pointers the parse knows, pool slack, 256-aligned code inside the
/// pool, `_DIC` tries rebuilt from their keys, and the header/size rules of container.md 2-3.
pub fn audit(d: &[u8]) -> Audit {
    let mut c = Cov {
        d,
        lab: vec![0; d.len()],
        marked: HashSet::new(),
        ptrs: BTreeSet::new(),
        a: Audit {
            bytes: d.len(),
            ..Default::default()
        },
    };
    if let Err(e) = audit_inner(&mut c) {
        c.a.errors.push(e.0);
    }
    c.a
}

fn audit_inner(c: &mut Cov) -> Result<()> {
    let d = c.d;
    let r = R(d);
    let mut errs = vec![];
    if r.bytes(0, 8)? != b"BNSH\0\0\0\0" {
        errs.push("magic".to_string());
    }
    c.mark(0, 0x20)?;
    c.mark(0x20, 0x40)?;
    c.zero(0x20, 0x40)?;
    let name_off = r.u32(0x10)? as usize;
    let gb = r.u16(0x16)? as usize;
    let rlt = r.u32(0x18)? as usize;
    if r.u32(0x1c)? as usize != d.len() {
        errs.push("file size != length".into());
    }
    if gb != 0x60 || r.bytes(gb, 4)? != b"grsc" {
        errs.push("grsc block not at 0x60".into());
    }
    c.mark(gb, 0x60)?;
    c.zero(gb + 0xc, 4)?;
    c.zero(gb + 0x38, 0x28)?;
    let gnext = r.u32(gb + 4)? as usize;
    let gsize = r.u32(gb + 8)? as usize;
    if gnext != gsize {
        errs.push("grsc next != size".into());
    }
    let nvar = r.u32(gb + 0x1c)? as usize;
    let var0 = c.ptr(gb + 0x20)?;
    let pool = c.ptr(gb + 0x28)?;
    if var0 != gb + 0x60 {
        errs.push("variation array not at 0xc0".into());
    }
    let (pmem, psize) = (r.ptr(pool + 8)?, r.u32(pool + 4)? as usize);
    let mut code_end = pmem;
    let mut key_ptrs: Vec<usize> = vec![];
    let mut root_ptrs: Vec<usize> = vec![];
    for vi in 0..nvar {
        let v = var0 + vi * 0x40;
        c.mark(v, 0x40)?;
        c.zero(v, 0x10)?; // source and intermediate programs: none
        c.zero(v + 0x20, 0x20)?;
        let p = c.ptr(v + 0x10)?;
        if c.ptr(v + 0x18)? != gb {
            errs.push(format!("variation {vi} parent != grsc"));
        }
        c.mark(p, 0xa0)?;
        c.zero(p + 0x38, 0x28)?;
        c.zero(p + 0x80, 0x20)?;
        let osize = r.u32(p + 0x60)? as usize;
        let optr = c.ptr(p + 0x68)?;
        if c.ptr(p + 0x70)? != v {
            errs.push(format!("program {vi} parent != variation"));
        }
        let refl = c.ptr(p + 0x78)?;
        if optr != 0 && osize != 0 {
            c.mark(optr, osize)?;
            c.zero(optr, osize)?;
        }
        for s in 0..6 {
            let sp = c.ptr(p + 8 + s * 8)?;
            if sp == 0 {
                continue;
            }
            c.mark(sp, 0x40)?;
            c.zero(sp, 8)?;
            c.zero(sp + 0x20, 0x20)?;
            let ctrl = c.ptr(sp + 8)?;
            let code = c.ptr(sp + 0x10)?;
            let csize = r.u32(sp + 0x18)? as usize;
            let ksize = r.u32(sp + 0x1c)? as usize;
            c.mark(ctrl, ksize)?;
            c.mark(code, csize)?;
            if !code.is_multiple_of(256)
                || !csize.is_multiple_of(256)
                || code < pmem
                || code + csize > pmem + psize
            {
                c.a.misaligned_code += 1;
            }
            code_end = code_end.max(code + csize);
            if ksize < 0x710 {
                errs.push(format!("program {vi} stage {s} control size {ksize:#x}"));
                continue;
            }
            // Code section layout (container.md 4): padding must be zero.
            let w = |o: usize| r.u32(ctrl + o).map(|v| v as usize);
            let (prog_size, cb_size, cb_off, size, po) =
                (w(0x6f8)?, w(0x6fc)?, w(0x700)?, w(0x704)?, w(0x708)?);
            if size != csize {
                errs.push(format!("program {vi} stage {s} control 0x704 != code size"));
            }
            let ins_end = po + prog_size;
            if po == 0x30 {
                if r.u32(code)? != CODE_PREFIX_MAGIC {
                    errs.push(format!("program {vi} stage {s} prefix magic"));
                }
                c.zero(code + 4, 0x2c)?;
            }
            if cb_size != 0 {
                if cb_off != al(ins_end, 256) || ins_end > cb_off || cb_off + cb_size > csize {
                    errs.push(format!("program {vi} stage {s} bank-1 placement"));
                } else {
                    c.zero(code + ins_end, cb_off - ins_end)?;
                    c.zero(code + cb_off + cb_size, csize - cb_off - cb_size)?;
                }
            } else if ins_end <= csize {
                c.zero(code + ins_end, csize - ins_end)?;
            }
        }
        if refl != 0 {
            c.mark(refl, 0x40)?;
            c.zero(refl + 0x30, 0x10)?;
            for s in 0..6 {
                let rs = c.ptr(refl + s * 8)?;
                if rs == 0 {
                    continue;
                }
                c.mark(rs, 0x60)?;
                c.zero(rs + 0x50, 0x10)?;
                let first = [
                    0,
                    r.u32(rs + 0x28)?,
                    r.u32(rs + 0x2c)?,
                    r.u32(rs + 0x30)?,
                    r.u32(rs + 0x34)?,
                ];
                let slots = c.ptr(rs + 0x38)?;
                let nslot = r.u32(rs + 0x4c)? as usize;
                let mut total = 0usize;
                for (i, &first_i) in first.iter().enumerate() {
                    let dp = c.ptr(rs + i * 8)?;
                    if dp == 0 {
                        continue;
                    }
                    if first_i as usize != total {
                        errs.push(format!("program {vi} stage {s} dict {i} first slot index"));
                    }
                    let n = r.u32(dp + 4)? as usize;
                    total += n;
                    c.mark(dp, 8 + 16 * (n + 1))?;
                    c.a.dicts += 1;
                    let mut keys = vec![];
                    for j in 0..=n {
                        let kp = c.ptr(dp + 8 + j * 16 + 8)?;
                        if j == 0 {
                            root_ptrs.push(kp);
                        } else {
                            key_ptrs.push(kp);
                            keys.push(r.lstr(kp)?);
                        }
                    }
                    let k: Vec<&str> = keys.iter().map(|s| s.as_str()).collect();
                    let good = r.bytes(dp, 4)? == b"_DIC"
                        && dict_nodes(&k)
                            .iter()
                            .enumerate()
                            .all(|(j, &(b, lft, rgt))| {
                                let e = dp + 8 + j * 16;
                                r.u32(e).ok() == Some(b)
                                    && r.u16(e + 4).ok() == Some(lft)
                                    && r.u16(e + 6).ok() == Some(rgt)
                            });
                    if !good {
                        c.a.bad_dicts += 1;
                    }
                }
                if total != nslot {
                    errs.push(format!("program {vi} stage {s} slot count"));
                }
                if slots != 0 {
                    c.mark(slots, nslot * 4)?;
                }
            }
        }
    }
    // Memory pool info and storage, object data, code pool.
    c.mark(pool, 0x50)?;
    c.zero(pool + 0x10, 0x10)?;
    c.zero(pool + 0x28, 0x28)?;
    c.ptr(pool + 8)?;
    let cur = c.ptr(pool + 0x20)?;
    if cur != pool + 0x50 {
        errs.push("pool storage not at pool info + 0x50".into());
    }
    c.mark(cur, 0x140)?;
    c.zero(cur, 0x140)?;
    if !pmem.is_multiple_of(4096) || !psize.is_multiple_of(4096) {
        errs.push("code pool not 4096-aligned".into());
    }
    if pmem + psize != gb + gsize {
        errs.push("code pool does not end the grsc block".into());
    }
    c.a.pool_slack = (pmem + psize) as i64 - code_end as i64;
    R(d).bytes(pmem, psize)?;
    for (l, &b) in c.lab[pmem..pmem + psize]
        .iter_mut()
        .zip(&d[pmem..pmem + psize])
    {
        if *l == 0 {
            if b == 0 {
                *l = 2;
            } else {
                c.a.unattributed += 1;
            }
        }
    }
    // _STR
    let s0 = gb + gsize;
    if r.bytes(s0, 4)? != b"_STR" {
        errs.push("no _STR after the grsc block".into());
    }
    let ssize = r.u32(s0 + 8)? as usize;
    let scount = r.u32(s0 + 0x10)? as usize;
    c.mark(s0, 0x18)?;
    c.zero(s0 + 4, 4)?;
    c.zero(s0 + 0xc, 4)?;
    c.zero(s0 + 0x14, 4)?;
    if s0 + ssize != rlt || !ssize.is_multiple_of(8) {
        errs.push("_STR does not end 8-aligned at _RLT".into());
    }
    let mut so = s0 + 0x18;
    let mut entries = HashSet::new();
    for _ in 0..scount {
        let len = r.u16(so)? as usize;
        entries.insert(so);
        let next = al(so + 2 + len + 1, 2);
        c.mark(so, next - so)?;
        c.zero(so + 2 + len, next - so - 2 - len)?;
        so = next;
    }
    if so > s0 + ssize {
        errs.push("strings run past _STR".into());
    }
    if root_ptrs.iter().any(|&p| p != s0 + 0x14) {
        errs.push("a _DIC root key is not the empty string at _STR+0x14".into());
    }
    if let Some(p) = key_ptrs.iter().find(|p| !entries.contains(p)) {
        errs.push(format!("dictionary key {p:#x} is not a _STR entry"));
    }
    if !entries.contains(&(name_off.wrapping_sub(2))) {
        errs.push("file name is not a _STR entry".into());
    }
    // _RLT
    if r.bytes(rlt, 4)? != b"_RLT" || r.u32(rlt + 4)? as usize != rlt {
        errs.push("_RLT header".into());
    }
    let nsec = r.u32(rlt + 8)? as usize;
    c.mark(rlt, 0x10 + nsec * 24)?;
    c.zero(rlt + 0xc, 4)?;
    let mut slots_rlt = BTreeSet::new();
    let e0 = rlt + 0x10 + nsec * 24;
    let mut nent = 0;
    for si in 0..nsec {
        let so = rlt + 0x10 + si * 24;
        c.zero(so, 8)?;
        let (pos, size, first, cnt) = (
            r.u32(so + 8)? as usize,
            r.u32(so + 12)? as usize,
            r.u32(so + 16)? as usize,
            r.u32(so + 20)? as usize,
        );
        nent += cnt;
        for e in first..first + cnt {
            let eo = e0 + e * 8;
            let (p, sc, oc, pc) = (
                r.u32(eo)? as usize,
                r.u16(eo + 4)? as usize,
                r.u8(eo + 6)? as usize,
                r.u8(eo + 7)? as usize,
            );
            for s in 0..sc {
                for k in 0..oc {
                    let slot = p + (s * (oc + pc) + k) * 8;
                    slots_rlt.insert(slot);
                    let t = r.ptr(slot)?;
                    if t == 0 {
                        c.a.rlt_zero += 1;
                    } else if t < pos || t >= pos + size.max(1) {
                        c.a.rlt_outside += 1;
                    }
                }
            }
        }
    }
    c.mark(e0, nent * 8)?;
    if e0 + nent * 8 != d.len() {
        errs.push("file does not end after the last _RLT entry".into());
    }
    c.a.rlt_only = slots_rlt.difference(&c.ptrs).count();
    c.a.parse_only = c.ptrs.difference(&slots_rlt).count();
    // Gaps: zero runs are padding only where a rule puts them.
    let mut i = 0;
    while i < d.len() {
        if c.lab[i] != 0 {
            i += 1;
            continue;
        }
        let s = i;
        while i < d.len() && c.lab[i] == 0 {
            i += 1;
        }
        let zero = d[s..i].iter().all(|&b| b == 0);
        let rule = (i - s < 8 && i % 8 == 0) || (i == pmem && i - s < 4096);
        if !zero {
            c.a.unattributed += d[s..i].iter().filter(|&&b| b != 0).count();
        } else if !rule {
            c.a.bad_gaps += 1;
        }
    }
    c.a.errors.extend(errs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus_file(name: &str) -> Option<Vec<u8>> {
        fn find(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            for e in std::fs::read_dir(dir).ok()?.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if let Some(f) = find(&p, name) {
                        return Some(f);
                    }
                } else if p.file_name().is_some_and(|f| f == name) {
                    return Some(p);
                }
            }
            None
        }
        let root = crate::harness::corpus_root();
        let p = find(&root, name);
        if p.is_none() {
            eprintln!(
                "corpus file {name} not found under {}; skipping",
                root.display()
            );
        }
        std::fs::read(p?).ok()
    }

    fn archives(eff: &[u8]) -> (Vec<u8>, Vec<u8>, PtclArchives, Range<usize>) {
        let pr = eff_ptcl_range(eff).unwrap();
        let ptcl = &eff[pr.clone()];
        let at = ptcl_archives(ptcl).unwrap();
        (
            ptcl[at.graphics.clone()].to_vec(),
            ptcl[at.compute.clone().unwrap()].to_vec(),
            at,
            pr,
        )
    }

    #[test]
    fn corpus_archives_round_trip_byte_identical() {
        for name in ["ef_mario.eff", "ef_alucard.eff", "ef_samus.eff"] {
            let Some(eff) = corpus_file(name) else { return };
            let (g, c, _, _) = archives(&eff);
            for x in [g, c] {
                assert_eq!(Archive::read(&x).unwrap().write(), x, "{name}");
                assert!(audit(&x).ok(), "{name}: {:?}", audit(&x));
            }
        }
    }

    #[test]
    fn edited_archive_reads_back_in_all_three_readers() {
        let (Some(a), Some(b)) = (corpus_file("ef_mario.eff"), corpus_file("ef_samus.eff")) else {
            return;
        };
        let (ga, _, _, pr) = archives(&a);
        let (gb, _, _, _) = archives(&b);
        let mut arc = Archive::read(&ga).unwrap();
        let donor = Archive::read(&gb).unwrap();
        let n = arc.program_count();
        // Program 0 takes donor program 3's vertex stage and its own program 1's fragment stage.
        let vs = donor.stage(3, VERTEX).unwrap();
        let fs = arc.stage(1, FRAGMENT).unwrap();
        arc.replace_stage(0, VERTEX, &vs).unwrap();
        arc.replace_stage(0, FRAGMENT, &fs).unwrap();
        let added = arc.add_program(&donor.program_data(5).unwrap()).unwrap();
        assert_eq!(added, n);
        let blocks = arc.code_block_count();
        let again = arc.add_program(&donor.program_data(5).unwrap()).unwrap();
        assert_eq!(
            arc.code_block_count(),
            blocks,
            "a copy of a program stores no new code"
        );
        let out = arc.write();
        let au = audit(&out);
        assert!(au.ok(), "{au:?}");
        let back = Archive::read(&out).unwrap();
        assert_eq!(back.program_count(), n + 2);
        assert_eq!(back.stage(0, VERTEX).unwrap(), vs);
        assert_eq!(back.stage(0, FRAGMENT).unwrap(), fs);
        assert_eq!(back.program_data(again), donor.program_data(5));
        assert_eq!(back.write(), out, "write is a fixed point");
        // eff_wgpu
        let ew = eff_wgpu::bnsh::ShaderFile::read(&out).unwrap();
        let s = ew.programs[0].stages[VERTEX].as_ref().unwrap();
        assert_eq!(s.prefix, 0x30);
        assert_eq!([&vs.code[..0x30], &s.code[..]].concat(), vs.code);
        assert_eq!(s.control, vs.control);
        let names: Vec<_> = s
            .reflection
            .inputs
            .iter()
            .map(|b| (b.name.clone(), b.slot))
            .collect();
        let want: Vec<_> = vs
            .reflection
            .as_ref()
            .unwrap()
            .inputs
            .as_ref()
            .unwrap()
            .iter()
            .map(|b| (b.name.clone(), b.slot))
            .collect();
        assert_eq!(names, want);
        // effect_library
        let el = effect_library::bnsh::BnshFile::read(&out).unwrap();
        let eld = effect_library::bnsh::BnshFile::read(&gb).unwrap();
        let p = &el.variations[added].binary_program;
        let q = &eld.variations[5].binary_program;
        for st in [VERTEX, FRAGMENT] {
            assert_eq!(
                p.stages[st].as_ref().unwrap().byte_code,
                q.stages[st].as_ref().unwrap().byte_code
            );
            assert_eq!(
                format!("{:?}", p.reflections[st]),
                format!("{:?}", q.reflections[st])
            );
        }
        // PTCL placement, read by effect_library and eff_wgpu.
        let ptcl = replace_in_ptcl(&a[pr.clone()], &out).unwrap();
        let at = ptcl_archives(&ptcl).unwrap();
        assert_eq!(&ptcl[at.graphics.clone()], &out[..]);
        assert_eq!(at.graphics.start % 4096, 0);
        assert_eq!(at.compute.as_ref().unwrap().start % 4096, 0);
        assert_eq!(at.compute.unwrap().end, ptcl.len());
        let lib = effect_library::ptcl_file::PtclFile::load(&ptcl).unwrap();
        assert_eq!(
            lib.shader_info.as_ref().unwrap().binary_data.as_deref(),
            Some(&out[..])
        );
        let eff = replace_in_eff(&a, Some(&out), None).unwrap();
        assert!(effect_library::namco_file::NamcoEffectFile::load(&eff)
            .unwrap()
            .ptcl_file
            .is_some());
        let grsn = eff_wgpu::ptcl::top_level(&ptcl)
            .into_iter()
            .find(|h| &h.magic == b"GRSN")
            .unwrap();
        assert_eq!(
            &ptcl[grsn.data_at()..grsn.data_at() + grsn.size as usize],
            &out[..]
        );
        assert_eq!(
            eff_wgpu::ptcl::emitter_sets(&ptcl).len(),
            eff_wgpu::ptcl::emitter_sets(&a[pr]).len()
        );
    }

    #[test]
    fn effect_library_output_is_fixed_by_rewrite() {
        // ef_alucard: effect_library 1.1.4 leaves 0x200 bytes of pool slack; the game leaves more
        // than 0x400.
        let Some(eff) = corpus_file("ef_alucard.eff") else {
            return;
        };
        let (g, _, _, _) = archives(&eff);
        let el = effect_library::bnsh::canonicalize(&g).unwrap();
        assert!(pool_slack_ok(&g));
        assert!(!pool_slack_ok(&el), "slack {:#x}", pool_slack(&el).unwrap());
        let fixed = rewrite(&el).unwrap();
        assert!(pool_slack_ok(&fixed));
        assert!(audit(&fixed).ok(), "{:?}", audit(&fixed));
        let (x, y) = (Archive::read(&g).unwrap(), Archive::read(&fixed).unwrap());
        assert_eq!(x.program_count(), y.program_count());
        for p in 0..x.program_count() {
            assert_eq!(x.program_data(p), y.program_data(p));
        }
        let ptcl = rewrite_eff(&eff).unwrap();
        assert_eq!(ptcl, eff, "rewriting a game file changes nothing");
    }

    #[test]
    fn bad_stage_is_refused() {
        let Some(eff) = corpus_file("ef_mario.eff") else {
            return;
        };
        let (g, _, _, _) = archives(&eff);
        let mut arc = Archive::read(&g).unwrap();
        let mut st = arc.stage(0, VERTEX).unwrap();
        st.code.extend_from_slice(&[0; 0x100]);
        assert!(
            arc.replace_stage(0, VERTEX, &st).is_err(),
            "code size disagrees with control 0x704"
        );
        let good = arc.stage(0, VERTEX).unwrap();
        assert!(arc.replace_stage(0, VERTEX, &good).is_ok());
    }
}
