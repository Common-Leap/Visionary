//! Readable text for an [`ir::Program`]: values used more than once get a name, the rest are
//! written inline; constant-bank words are named by block and field.

use super::build::node_operands;
use crate::ir::{Cmp, Node, Output, Program};
use std::collections::BTreeMap;

/// Names constant-bank words: `c9` from a field map file (`0xAAAA..0xBBBB .Field(..)` lines).
pub struct Names {
    statics: BTreeMap<u32, (u32, String)>,
}

/// The static block's field map (`EFF_FIELDMAP`): one `0xA..0xB name` line per field.
fn fieldmap() -> Option<String> {
    std::fs::read_to_string(std::env::var_os("EFF_FIELDMAP")?).ok()
}

impl Names {
    /// Load the field map, or name nothing if it is missing.
    pub fn load() -> Self {
        let mut statics = BTreeMap::new();
        if let Some(t) = fieldmap() {
            for l in t.lines() {
                let mut it = l.split_whitespace();
                let (Some(r), Some(n)) = (it.next(), it.next()) else {
                    continue;
                };
                let Some((a, b)) = r.split_once("..") else {
                    continue;
                };
                let p = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok();
                let (Some(a), Some(b)) = (p(a), p(b)) else {
                    continue;
                };
                let n = n
                    .split('(')
                    .next()
                    .unwrap_or(n)
                    .trim_start_matches(".EmitterStatic.")
                    .trim_start_matches('.');
                statics.insert(a, (b, n.to_string()));
            }
        }
        Names { statics }
    }

    /// The name of `c[bank][offset]`.
    pub fn cbuf(&self, bank: u8, offset: u32) -> String {
        match bank {
            9 => {
                if let Some((a, (b, n))) = self.statics.range(..=offset).next_back() {
                    if offset <= *b {
                        return if offset == *a && *b - *a == 3 {
                            n.clone()
                        } else {
                            format!("{n}+{:#x}", offset - a)
                        };
                    }
                }
                format!("s{offset:#x}")
            }
            8 => {
                let row = offset / 16;
                let c = ["x", "y", "z", "w"][(offset % 16 / 4) as usize];
                let n = match row {
                    0..=3 => format!("view{}", row),
                    4..=7 => format!("proj{}", row - 4),
                    8..=11 => format!("vp{}", row - 8),
                    12..=14 => format!("bb{}", row - 12),
                    16 => "camfwd".into(),
                    17 => "eye".into(),
                    18 => return ["near", "far", "nf", "fmn"][(offset % 16 / 4) as usize].into(),
                    19 => "misc".into(),
                    _ => format!("v{offset:#x}"),
                };
                format!("{n}.{c}")
            }
            10 => {
                let c = ["x", "y", "z", "w"][(offset % 16 / 4) as usize];
                match offset {
                    0x00..=0x0c => format!("dcol0.{c}"),
                    0x10..=0x1c => format!("dcol1.{c}"),
                    0x20 => "time".into(),
                    0x24 => "count".into(),
                    0x28 => "d28".into(),
                    0x2c => "step".into(),
                    0x30 => "dfade".into(),
                    0x34..=0x3c => format!("dscale.{c}"),
                    0x40..=0x7f => format!("emtx{}.{c}", (offset - 0x40) / 16),
                    0x80..=0xbf => format!("ertx{}.{c}", (offset - 0x80) / 16),
                    _ => format!("d{offset:#x}"),
                }
            }
            _ => format!("c{bank}[{offset:#x}]"),
        }
    }
}

fn lit(w: u32) -> String {
    let f = f32::from_bits(w);
    if w == 0 {
        "0".into()
    } else if f.is_finite() && f.abs() > 1e-6 && f.abs() < 1e7 && w & 0xff != 1 {
        let s = format!("{f}");
        if s.len() < 12 {
            return s;
        }
        format!("{f:.6e}")
    } else {
        format!("{w:#x}")
    }
}

fn cmp(c: Cmp) -> &'static str {
    match c {
        Cmp::Lt => "<",
        Cmp::Le => "<=",
        Cmp::Gt => ">",
        Cmp::Ge => ">=",
        Cmp::Eq => "==",
        Cmp::Ne => "!=",
    }
}

fn short_attr(name: &str) -> String {
    name.trim_start_matches("sys")
        .trim_end_matches("Attr")
        .to_string()
}

/// The program as text: named shared values, then one line per output.
pub fn print(p: &Program, names: &Names) -> String {
    print_with(p, names, None)
}

/// Every node's word on `inputs` (node `i` at index `i`).
pub fn node_values(p: &Program, inputs: &dyn crate::ir::Inputs) -> Vec<u32> {
    let mut q = p.clone();
    q.outputs.clear();
    for i in 0..p.nodes.len() {
        q.outputs.insert(
            Output::Varying {
                location: (i >> 8) as u8,
                comp: (i & 0xff) as u8,
            },
            crate::ir::Value(i as u32),
        );
    }
    let r = crate::ir::eval(&q, inputs);
    (0..p.nodes.len())
        .map(|i| {
            r.outputs[&Output::Varying {
                location: (i >> 8) as u8,
                comp: (i & 0xff) as u8,
            }]
        })
        .collect()
}

/// [`print`], with each named value's word on `inputs` appended.
pub fn print_with(p: &Program, names: &Names, inputs: Option<&dyn crate::ir::Inputs>) -> String {
    let vals = inputs.map(|i| node_values(p, i));
    let show = |i: usize| match &vals {
        Some(v) => format!("    # {}", f32::from_bits(v[i])),
        None => String::new(),
    };
    let n = p.nodes.len();
    let mut uses = vec![0usize; n];
    for node in &p.nodes {
        for o in node_operands(node) {
            uses[o.0 as usize] += 1;
        }
    }
    for v in p.outputs.values() {
        uses[v.0 as usize] += 1;
    }
    // Literals used by integer operations print as hex.
    let mut int_use = vec![false; n];
    for node in &p.nodes {
        if matches!(
            node,
            Node::Iadd(..)
                | Node::Imul(..)
                | Node::And(..)
                | Node::Or(..)
                | Node::Xor(..)
                | Node::Icmp { .. }
                | Node::Shl(..)
                | Node::Shr { .. }
                | Node::I2F { .. }
                | Node::CbufAt { .. }
        ) {
            for o in node_operands(node) {
                int_use[o.0 as usize] = true;
            }
        }
    }
    let mut text: Vec<String> = Vec::with_capacity(n);
    let mut out = String::new();
    for (i, node) in p.nodes.iter().enumerate() {
        let t = |v: &crate::ir::Value| text[v.0 as usize].clone();
        let s = match node {
            Node::F(x) => lit(x.to_bits()),
            Node::I(x) if int_use[i] => format!("{x:#x}"),
            Node::I(x) => lit(*x),
            Node::Cbuf { bank, offset } => names.cbuf(*bank, *offset),
            Node::CbufAt { bank, base, offset } => format!(
                "c{bank}[{} + {}]",
                t(base),
                names.cbuf(*bank, (*offset).max(0) as u32)
            ),
            Node::Attr { name, comp } => format!(
                "{}.{}",
                short_attr(name),
                ["x", "y", "z", "w"][*comp as usize & 3]
            ),
            Node::VertexId => "vid".into(),
            Node::Varying { location, comp } => format!("in{location}.{comp}"),
            Node::Fadd(a, b) => {
                if let Node::Fneg(x) = &p.nodes[b.0 as usize] {
                    format!("({} - {})", t(a), text[x.0 as usize])
                } else {
                    format!("({} + {})", t(a), t(b))
                }
            }
            Node::Fmul(a, b) => {
                let w = |v: &crate::ir::Value| {
                    if matches!(p.nodes[v.0 as usize], Node::Fmul(..)) && uses[v.0 as usize] <= 1 {
                        format!("({})", text[v.0 as usize])
                    } else {
                        text[v.0 as usize].clone()
                    }
                };
                format!("{} * {}", w(a), w(b))
            }
            Node::Ffma(a, b, c) => format!("fma({}, {}, {})", t(a), t(b), t(c)),
            Node::Fneg(a) => format!("-{}", t(a)),
            Node::Fabs(a) => format!("|{}|", t(a)),
            Node::Fmin(a, b) => format!("min({}, {})", t(a), t(b)),
            Node::Fmax(a, b) => format!("max({}, {})", t(a), t(b)),
            Node::Sat(a) => format!("sat({})", t(a)),
            Node::Rcp(a) => format!("rcp({})", t(a)),
            Node::Rsq(a) => format!("rsq({})", t(a)),
            Node::Sqrt(a) => format!("sqrt({})", t(a)),
            Node::Sin(a) => format!("sin({})", t(a)),
            Node::Cos(a) => format!("cos({})", t(a)),
            Node::Ex2(a) => format!("ex2({})", t(a)),
            Node::Lg2(a) => format!("lg2({})", t(a)),
            Node::Floor(a) => format!("floor({})", t(a)),
            Node::Trunc(a) => format!("trunc({})", t(a)),
            Node::F2I { value, signed } => {
                format!("f2{}({})", if *signed { "i" } else { "u" }, t(value))
            }
            Node::I2F { value, signed } => {
                format!("{}2f({})", if *signed { "i" } else { "u" }, t(value))
            }
            Node::Iadd(a, b) => format!("({} +i {})", t(a), t(b)),
            Node::Imul(a, b) => format!("({} *i {})", t(a), t(b)),
            Node::Shl(a, k) => format!("({} << {k})", t(a)),
            Node::Shr { value, by, signed } => {
                format!("({} >>{} {by})", t(value), if *signed { "s" } else { "" })
            }
            Node::And(a, b) => format!("({} & {})", t(a), t(b)),
            Node::Or(a, b) => format!("({} | {})", t(a), t(b)),
            Node::Xor(a, b) => format!("({} ^ {})", t(a), t(b)),
            Node::Fcmp(c, a, b) => format!("({} {} {})", t(a), cmp(*c), t(b)),
            Node::Icmp {
                cmp: c,
                signed,
                a,
                b,
            } => format!(
                "({} {}{} {})",
                t(a),
                cmp(*c),
                if *signed { "s" } else { "u" },
                t(b)
            ),
            Node::Not(a) => format!("!{}", t(a)),
            Node::BoolAnd(a, b) => format!("({} && {})", t(a), t(b)),
            Node::BoolOr(a, b) => format!("({} || {})", t(a), t(b)),
            Node::Select { cond, a, b } => format!("({} ? {} : {})", t(cond), t(a), t(b)),
            Node::Tex {
                slot,
                u,
                v,
                lod,
                layer,
            } => format!(
                "tex{slot}({}, {}, {:?}{})",
                t(u),
                t(v),
                lod.map(|l| text[l.0 as usize].clone()),
                layer
                    .map(|l| format!(", layer {}", text[l.0 as usize]))
                    .unwrap_or_default()
            ),
            Node::TexLod { slot, u, v } => format!("lod{slot}({}, {})", t(u), t(v)),
            Node::Lane(a, l) => format!("{}.{l}", t(a)),
            Node::Kill(a) => format!("kill({})", t(a)),
        };
        let leaf = matches!(
            node,
            Node::F(_) | Node::I(_) | Node::Cbuf { .. } | Node::Attr { .. } | Node::VertexId
        );
        if uses[i] > 1 && !leaf || s.len() > 160 {
            out.push_str(&format!("v{i} = {s}{}\n", show(i)));
            text.push(format!("v{i}"));
        } else {
            text.push(s);
        }
    }
    for (o, v) in &p.outputs {
        let name = match o {
            Output::Position(c) => format!("pos.{}", ["x", "y", "z", "w"][*c as usize & 3]),
            Output::Varying { location, comp } => {
                format!("o{location}.{}", ["x", "y", "z", "w"][*comp as usize & 3])
            }
            Output::Color(c) => format!("col.{c}"),
        };
        out.push_str(&format!(
            "{name} = {}{}\n",
            text[v.0 as usize],
            show(v.0 as usize)
        ));
    }
    out
}
