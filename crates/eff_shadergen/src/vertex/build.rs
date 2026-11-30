//! A small [`ir::Program`] builder: shares equal nodes, folds literal-only arithmetic with the
//! IR's own semantics, and folds selects and boolean operations on known conditions.

use crate::ir::{self, Cmp, Node, Output, Program, Value};
use std::collections::HashMap;

/// Builds a [`Program`] node by node.
#[derive(Default)]
pub struct Builder {
    /// The program built so far.
    pub prog: Program,
    memo: HashMap<String, Value>,
}

struct NoInputs;
impl ir::Inputs for NoInputs {
    fn cbuf(&self, _: u8, _: u32) -> u32 {
        0
    }
    fn attr(&self, _: &str, _: u8) -> u32 {
        0
    }
    fn vertex_id(&self) -> u32 {
        0
    }
    fn varying(&self, _: u8, _: u8) -> u32 {
        0
    }
    fn tex(&self, _: u8, _: f32, _: f32, _: Option<f32>) -> [f32; 4] {
        [0.0; 4]
    }
}

fn operands(n: &Node) -> Vec<Value> {
    use Node::*;
    match n {
        F(_) | I(_) | Cbuf { .. } | Attr { .. } | VertexId | Varying { .. } => vec![],
        CbufAt { base, .. } => vec![*base],
        Fadd(a, b)
        | Fmul(a, b)
        | Fmin(a, b)
        | Fmax(a, b)
        | Iadd(a, b)
        | Imul(a, b)
        | And(a, b)
        | Or(a, b)
        | Xor(a, b)
        | Fcmp(_, a, b)
        | BoolAnd(a, b)
        | BoolOr(a, b) => vec![*a, *b],
        Icmp { a, b, .. } => vec![*a, *b],
        Ffma(a, b, c) => vec![*a, *b, *c],
        Select { cond, a, b } => vec![*cond, *a, *b],
        Fneg(a)
        | Fabs(a)
        | Sat(a)
        | Rcp(a)
        | Rsq(a)
        | Sqrt(a)
        | Sin(a)
        | Cos(a)
        | Ex2(a)
        | Lg2(a)
        | Floor(a)
        | Trunc(a)
        | Not(a)
        | Lane(a, _)
        | Kill(a) => vec![*a],
        F2I { value, .. } | I2F { value, .. } | Shr { value, .. } => vec![*value],
        Shl(a, _) => vec![*a],
        Tex {
            u, v, lod, layer, ..
        } => {
            let mut o = vec![*u, *v];
            o.extend(lod);
            o.extend(layer);
            o
        }
        TexLod { u, v, .. } => vec![*u, *v],
    }
}

/// The operands of a node, in order.
pub fn node_operands(n: &Node) -> Vec<Value> {
    operands(n)
}

/// Rebuild `n` with each operand mapped through `f`.
pub fn map_operands(n: &Node, f: &dyn Fn(Value) -> Value) -> Node {
    use Node::*;
    match n.clone() {
        CbufAt { bank, base, offset } => CbufAt {
            bank,
            base: f(base),
            offset,
        },
        Fadd(a, b) => Fadd(f(a), f(b)),
        Fmul(a, b) => Fmul(f(a), f(b)),
        Fmin(a, b) => Fmin(f(a), f(b)),
        Fmax(a, b) => Fmax(f(a), f(b)),
        Iadd(a, b) => Iadd(f(a), f(b)),
        Imul(a, b) => Imul(f(a), f(b)),
        And(a, b) => And(f(a), f(b)),
        Or(a, b) => Or(f(a), f(b)),
        Xor(a, b) => Xor(f(a), f(b)),
        Fcmp(c, a, b) => Fcmp(c, f(a), f(b)),
        BoolAnd(a, b) => BoolAnd(f(a), f(b)),
        BoolOr(a, b) => BoolOr(f(a), f(b)),
        Icmp { cmp, signed, a, b } => Icmp {
            cmp,
            signed,
            a: f(a),
            b: f(b),
        },
        Ffma(a, b, c) => Ffma(f(a), f(b), f(c)),
        Select { cond, a, b } => Select {
            cond: f(cond),
            a: f(a),
            b: f(b),
        },
        Fneg(a) => Fneg(f(a)),
        Fabs(a) => Fabs(f(a)),
        Sat(a) => Sat(f(a)),
        Rcp(a) => Rcp(f(a)),
        Rsq(a) => Rsq(f(a)),
        Sqrt(a) => Sqrt(f(a)),
        Sin(a) => Sin(f(a)),
        Cos(a) => Cos(f(a)),
        Ex2(a) => Ex2(f(a)),
        Lg2(a) => Lg2(f(a)),
        Floor(a) => Floor(f(a)),
        Trunc(a) => Trunc(f(a)),
        Not(a) => Not(f(a)),
        Lane(a, l) => Lane(f(a), l),
        Kill(a) => Kill(f(a)),
        F2I { value, signed } => F2I {
            value: f(value),
            signed,
        },
        I2F { value, signed } => I2F {
            value: f(value),
            signed,
        },
        Shr { value, by, signed } => Shr {
            value: f(value),
            by,
            signed,
        },
        Shl(a, n) => Shl(f(a), n),
        Tex {
            slot,
            u,
            v,
            lod,
            layer,
        } => Tex {
            slot,
            u: f(u),
            v: f(v),
            lod: lod.map(f),
            layer: layer.map(f),
        },
        TexLod { slot, u, v } => TexLod {
            slot,
            u: f(u),
            v: f(v),
        },
        other => other,
    }
}

impl Builder {
    /// A new, empty builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// The node behind `v`.
    pub fn get(&self, v: Value) -> &Node {
        &self.prog.nodes[v.0 as usize]
    }

    /// The literal word of `v`, when it is a literal.
    pub fn lit(&self, v: Value) -> Option<u32> {
        match self.get(v) {
            Node::F(x) => Some(x.to_bits()),
            Node::I(x) => Some(*x),
            _ => None,
        }
    }

    fn lit_bool(&self, v: Value) -> Option<bool> {
        self.lit(v).map(|w| w != 0)
    }

    fn raw(&mut self, n: Node) -> Value {
        let key = format!("{n:?}");
        if let Some(v) = self.memo.get(&key) {
            return *v;
        }
        let v = self.prog.push(n);
        if !matches!(self.get(v), Node::Tex { .. } | Node::Kill(_)) {
            self.memo.insert(key, v);
        }
        v
    }

    /// Add `n`, folding it when its result is already known.
    pub fn node(&mut self, n: Node) -> Value {
        match &n {
            Node::F(x) => return self.raw(Node::F(*x)),
            Node::Select { cond, a, b } => {
                if let Some(c) = self.lit_bool(*cond) {
                    return if c { *a } else { *b };
                }
                if a == b {
                    return *a;
                }
                // A select under the same (or the opposite) condition picks its arm here.
                let (c, a, b) = (*cond, *a, *b);
                let not_c =
                    |s: &Self, x: Value| s.get(x) == &Node::Not(c) || s.get(c) == &Node::Not(x);
                if let Node::Select {
                    cond: c2,
                    a: x,
                    b: y,
                } = self.get(b).clone()
                {
                    if c2 == c {
                        return self.node(Node::Select { cond: c, a, b: y });
                    }
                    if not_c(self, c2) {
                        return self.node(Node::Select { cond: c, a, b: x });
                    }
                }
                if let Node::Select {
                    cond: c2,
                    a: x,
                    b: y,
                } = self.get(a).clone()
                {
                    if c2 == c {
                        return self.node(Node::Select { cond: c, a: x, b });
                    }
                    if not_c(self, c2) {
                        return self.node(Node::Select { cond: c, a: y, b });
                    }
                }
                if let Node::Not(n) = self.get(c).clone() {
                    return self.node(Node::Select {
                        cond: n,
                        a: b,
                        b: a,
                    });
                }
            }
            Node::BoolAnd(a, b) => {
                for (x, y) in [(*a, *b), (*b, *a)] {
                    match self.lit_bool(x) {
                        Some(true) => return y,
                        Some(false) => return self.i(0),
                        None => {}
                    }
                }
                if a == b {
                    return *a;
                }
                if self.get(*a) == &Node::Not(*b) || self.get(*b) == &Node::Not(*a) {
                    return self.i(0);
                }
            }
            Node::BoolOr(a, b) => {
                for (x, y) in [(*a, *b), (*b, *a)] {
                    match self.lit_bool(x) {
                        Some(false) => return y,
                        Some(true) => return self.i(1),
                        None => {}
                    }
                }
                if a == b {
                    return *a;
                }
                if self.get(*a) == &Node::Not(*b) || self.get(*b) == &Node::Not(*a) {
                    return self.i(1);
                }
            }
            Node::Not(a) => {
                if let Node::Not(x) = self.get(*a) {
                    return *x;
                }
            }
            _ => {}
        }
        if matches!(n, Node::BoolAnd(..) | Node::BoolOr(..)) {
            if let Some(v) = self.simplify_bool(&n) {
                return v;
            }
        }
        let ops = operands(&n);
        let pure = !matches!(
            n,
            Node::Cbuf { .. }
                | Node::CbufAt { .. }
                | Node::Attr { .. }
                | Node::VertexId
                | Node::Varying { .. }
                | Node::Tex { .. }
                | Node::TexLod { .. }
                | Node::Lane(..)
                | Node::Kill(_)
        );
        if pure && !ops.is_empty() && ops.iter().all(|v| self.lit(*v).is_some()) {
            // Evaluate with the IR's own semantics.
            let mut p = Program::default();
            let mut map = HashMap::new();
            for v in &ops {
                let w = self.lit(*v).unwrap();
                map.insert(*v, p.push(Node::I(w)));
            }
            let m = map_operands(&n, &|v| map[&v]);
            let r = p.push(m);
            p.write(Output::Position(0), r);
            let w = ir::eval(&p, &NoInputs).outputs[&Output::Position(0)];
            return self.i(w);
        }
        self.raw(n)
    }

    /// Collect the non-boolean-operator leaves under `v` (at most 5).
    fn atoms(&self, v: Value, out: &mut Vec<Value>) -> bool {
        match self.get(v) {
            Node::BoolAnd(a, b) | Node::BoolOr(a, b) => {
                let (a, b) = (*a, *b);
                self.atoms(a, out) && self.atoms(b, out)
            }
            Node::Not(a) => {
                let a = *a;
                self.atoms(a, out)
            }
            _ if self.lit(v).is_some() => true,
            _ => {
                if !out.contains(&v) {
                    out.push(v);
                }
                out.len() <= 5
            }
        }
    }

    fn eval_bool(&self, v: Value, atoms: &[Value], bits: u32) -> bool {
        match self.get(v) {
            Node::BoolAnd(a, b) => {
                self.eval_bool(*a, atoms, bits) && self.eval_bool(*b, atoms, bits)
            }
            Node::BoolOr(a, b) => {
                self.eval_bool(*a, atoms, bits) || self.eval_bool(*b, atoms, bits)
            }
            Node::Not(a) => !self.eval_bool(*a, atoms, bits),
            _ => match self.lit(v) {
                Some(w) => w != 0,
                None => (bits >> atoms.iter().position(|x| *x == v).unwrap()) & 1 != 0,
            },
        }
    }

    /// A boolean And/Or over few atoms that equals a constant, an atom or an atom's negation.
    fn simplify_bool(&mut self, n: &Node) -> Option<Value> {
        let (a, b) = match n {
            Node::BoolAnd(a, b) | Node::BoolOr(a, b) => (*a, *b),
            _ => return None,
        };
        let mut atoms = Vec::new();
        if !(self.atoms(a, &mut atoms) && self.atoms(b, &mut atoms)) {
            return None;
        }
        let and = matches!(n, Node::BoolAnd(..));
        let table: Vec<bool> = (0..1u32 << atoms.len())
            .map(|bits| {
                let (x, y) = (
                    self.eval_bool(a, &atoms, bits),
                    self.eval_bool(b, &atoms, bits),
                );
                if and {
                    x && y
                } else {
                    x || y
                }
            })
            .collect();
        if table.iter().all(|x| *x) {
            return Some(self.i(1));
        }
        if table.iter().all(|x| !*x) {
            return Some(self.i(0));
        }
        for (k, at) in atoms.iter().enumerate() {
            if table
                .iter()
                .enumerate()
                .all(|(bits, t)| *t == ((bits >> k) & 1 != 0))
            {
                return Some(*at);
            }
            if table
                .iter()
                .enumerate()
                .all(|(bits, t)| *t != ((bits >> k) & 1 != 0))
            {
                let at = *at;
                return Some(self.node(Node::Not(at)));
            }
        }
        None
    }

    /// A float literal.
    pub fn f(&mut self, x: f32) -> Value {
        self.raw(Node::F(x))
    }
    /// An integer (or raw bit pattern) literal.
    pub fn i(&mut self, x: u32) -> Value {
        self.raw(Node::I(x))
    }
    /// `c[bank][offset]`.
    pub fn cb(&mut self, bank: u8, offset: u32) -> Value {
        self.node(Node::Cbuf { bank, offset })
    }
    /// A vertex attribute component.
    pub fn attr(&mut self, name: &str, comp: u8) -> Value {
        self.node(Node::Attr {
            name: name.to_string(),
            comp,
        })
    }
    pub fn add(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::Fadd(a, b))
    }
    pub fn sub(&mut self, a: Value, b: Value) -> Value {
        let nb = self.neg(b);
        self.node(Node::Fadd(a, nb))
    }
    pub fn mul(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::Fmul(a, b))
    }
    pub fn fma(&mut self, a: Value, b: Value, c: Value) -> Value {
        self.node(Node::Ffma(a, b, c))
    }
    pub fn neg(&mut self, a: Value) -> Value {
        if let Node::Fneg(x) = self.get(a) {
            return *x;
        }
        self.node(Node::Fneg(a))
    }
    pub fn abs(&mut self, a: Value) -> Value {
        self.node(Node::Fabs(a))
    }
    pub fn min(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::Fmin(a, b))
    }
    pub fn max(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::Fmax(a, b))
    }
    pub fn sat(&mut self, a: Value) -> Value {
        self.node(Node::Sat(a))
    }
    pub fn rcp(&mut self, a: Value) -> Value {
        self.node(Node::Rcp(a))
    }
    pub fn rsq(&mut self, a: Value) -> Value {
        self.node(Node::Rsq(a))
    }
    pub fn floor(&mut self, a: Value) -> Value {
        self.node(Node::Floor(a))
    }
    pub fn trunc(&mut self, a: Value) -> Value {
        self.node(Node::Trunc(a))
    }
    pub fn fcmp(&mut self, c: Cmp, a: Value, b: Value) -> Value {
        self.node(Node::Fcmp(c, a, b))
    }
    pub fn and(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::BoolAnd(a, b))
    }
    pub fn or(&mut self, a: Value, b: Value) -> Value {
        self.node(Node::BoolOr(a, b))
    }
    pub fn not(&mut self, a: Value) -> Value {
        self.node(Node::Not(a))
    }
    /// `cond ? a : b`.
    pub fn sel(&mut self, cond: Value, a: Value, b: Value) -> Value {
        self.node(Node::Select { cond, a, b })
    }
    /// Write `v` to `o`.
    pub fn out(&mut self, o: Output, v: Value) {
        self.prog.write(o, v);
    }

    /// The finished program, with nodes no output depends on removed.
    pub fn finish(self) -> Program {
        prune(&self.prog)
    }
}

/// `p` without the nodes no output or kill depends on, renumbered.
pub fn prune(p: &Program) -> Program {
    let n = p.nodes.len();
    let mut live = vec![false; n];
    let mut stack: Vec<u32> = p
        .outputs
        .values()
        .map(|v| v.0)
        .chain(p.kills.iter().map(|v| v.0))
        .collect();
    while let Some(i) = stack.pop() {
        if live[i as usize] {
            continue;
        }
        live[i as usize] = true;
        for o in operands(&p.nodes[i as usize]) {
            stack.push(o.0);
        }
    }
    let mut remap = vec![u32::MAX; n];
    let mut out = Program::default();
    for i in 0..n {
        if live[i] {
            let node = map_operands(&p.nodes[i], &|v| Value(remap[v.0 as usize]));
            remap[i] = out.push(node).0;
        }
    }
    for (o, v) in &p.outputs {
        out.outputs.insert(*o, Value(remap[v.0 as usize]));
    }
    out
}
