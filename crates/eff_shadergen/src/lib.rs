//! Smash Ultimate effect shaders built from emitter settings, instead of borrowed from other parts.
//!
//! - [`ir`]: the program form generators build.
//! - [`interp`]: runs the game's own Maxwell code, the oracle a generated program is checked against.
//! - [`harness`]: realistic inputs for a corpus part, the corpus walk, and program comparison.
//! - [`backend`]: lowers an [`ir::Program`] to Maxwell code with its scheduling, SPH and control words.
//! - [`vertex`]: the vertex half for a part's compiled settings.
//! - [`pixel`]: the pixel half for a part's compiled settings.
//! - [`stripe`]: the vertex half of stripe-plugin parts (EP01-EP03).
//! - [`rebuild`]: a part's vertex half, pixel half or both rebuilt for edited settings, once its own
//!   halves are reproduced.

pub mod archive;
pub mod backend;
pub mod harness;
pub mod interp;
pub mod ir;
pub mod pixel;
pub mod rebuild;
pub mod stripe;
pub mod vertex;
