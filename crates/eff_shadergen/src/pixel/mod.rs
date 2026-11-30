//! The pixel half of a part's program, built from its compiled emitter settings.
//!
//! API: [`Config::from_part`] (emitter data and sub-section magics) gives the compiled switch
//! tuple; [`layout`] the varyings the pair passes, in the game's packing order, and which
//! components the pixel half reads (the vertex half writes exactly those, see
//! [`vertex_reads`]); [`generate`] builds the pixel half as an [`crate::ir::Program`] for any
//! config [`unsupported`] does not refuse.
//!
//! - [`config`]: the switch tuple.
//! - [`gen`]: the uber-shader and the varying layout.
//! - [`check`]: a generated half against the part's game half, and the perturbed inputs.

pub mod check;
pub mod config;
pub mod gen;

pub use config::Config;
pub use gen::{generate, layout, reads, slot_reads, unsupported, vertex_reads, Varying};
