//! The area loop (EP04): a particle program whose particles are wrapped into a box (around the
//! camera, by the plugin), faded toward the box's faces and cut above or below a height. The
//! particle half ([`crate::vertex::generate`]) calls [`wrap`] on the particle's world centre
//! when [`crate::vertex::Config::area_loop`] is set.
//!
//! Plugin block (bank 12, 0xc0 bytes): +0x00 an offset added to the centre; +0x10 / 0x14 /
//! 0x18 the fade width per box axis (0: none); +0x20 the box-to-world matrix and +0x60 the
//! world-to-box matrix (column-major 4x4); +0xa0 the cut (1 above, 2 below) at height +0xa4;
//! +0xb0 the box's half size per axis. A cut particle's vertices go to (0, 0, far * 5) in world
//! space with fade 0.

use super::gen::PLUGIN;
use crate::ir::{Cmp, Value};
use crate::vertex::build::Builder;

/// What the area loop does to one particle.
#[derive(Debug, Clone, Copy)]
pub struct Area {
    /// The move from the particle's centre to its wrapped place (added to every vertex).
    pub delta: [Value; 3],
    /// The wrapped centre, which the rest of the half places the particle about.
    pub center: [Value; 3],
    /// The face fade (multiplies the fade alpha), 0 for a cut particle.
    pub fade: Value,
    /// The particle is cut by the height.
    pub cull: Value,
    /// Where a cut particle's vertices go (world space): (0, 0, far * 5).
    pub cut: [Value; 3],
}

/// Wrap the particle centre `e` (world space) into the loop box.
pub fn wrap(b: &mut Builder, e: [Value; 3]) -> Area {
    let pl = |b: &mut Builder, o: u32| b.cb(PLUGIN, o);
    let q = [0u32, 1, 2].map(|k| {
        let o = pl(b, 4 * k);
        b.add(e[k as usize], o)
    });
    let half = b.f(0.5);
    let mh = b.f(-0.5);
    let two = b.f(2.0);
    // Into the box: each axis over its half size, its place in [0, 1) by fract.
    let size = [0u32, 1, 2].map(|k| pl(b, 0xb0 + 4 * k));
    let frac = [0u32, 1, 2].map(|k| {
        let c = [0u32, 1, 2, 3].map(|j| pl(b, 0x60 + 16 * j + 4 * k));
        let t = b.mul(q[1], c[1]);
        let t = b.fma(q[0], c[0], t);
        let t = b.fma(q[2], c[2], t);
        let t = b.add(t, c[3]);
        let r = b.rcp(size[k as usize]);
        let x = b.mul(t, r);
        let x = b.fma(x, half, half);
        let fl = b.floor(x);
        b.sub(x, fl)
    });
    let w = [0, 1, 2].map(|k| {
        let x = b.add(frac[k], mh);
        let x = b.mul(x, two);
        b.mul(x, size[k])
    });
    // Back into the world.
    let p = [0u32, 1, 2].map(|k| {
        let c = [0u32, 1, 2, 3].map(|j| pl(b, 0x20 + 16 * j + 4 * k));
        let t = b.mul(w[1], c[1]);
        let t = b.fma(w[0], c[0], t);
        let t = b.fma(w[2], c[2], t);
        b.add(t, c[3])
    });
    let delta = [0, 1, 2].map(|k| {
        let ne = b.neg(e[k]);
        b.add(ne, p[k])
    });
    // The height cut.
    let mode = pl(b, 0xa0);
    let h = pl(b, 0xa4);
    let one = b.f(1.0);
    let m1 = b.fcmp(Cmp::Eq, mode, one);
    let m2 = b.fcmp(Cmp::Eq, mode, two);
    let above = b.fcmp(Cmp::Gt, p[1], h);
    let below = b.fcmp(Cmp::Lt, p[1], h);
    let c1 = b.and(m1, above);
    let c2 = b.and(m2, below);
    let cull = b.or(c1, c2);
    // The face fade: 1 - |2f - 1| over the fade width, per axis with a width.
    let zero = b.f(0.0);
    let m1f = b.f(-1.0);
    let a = [0u32, 1, 2].map(|k| {
        let width = pl(b, 0x10 + 4 * k);
        let on = b.fcmp(Cmp::Lt, zero, width);
        let d = b.fma(frac[k as usize], two, m1f);
        let d = b.abs(d);
        let nd = b.neg(d);
        let d = b.add(nd, one);
        let r = b.rcp(width);
        let x = b.mul(d, r);
        let x = b.sat(x);
        b.sel(on, x, one)
    });
    let f = b.mul(a[0], a[1]);
    let f = b.mul(f, a[2]);
    let fade = b.sel(cull, zero, f);
    // A cut particle is moved to (0, 0, far * 5), where the rest of the half places it.
    let far = b.cb(crate::vertex::gen::VIEW, 0x124);
    let five = b.f(5.0);
    let fz = b.mul(far, five);
    Area {
        delta,
        center: p,
        fade,
        cull,
        cut: [zero, zero, fz],
    }
}
