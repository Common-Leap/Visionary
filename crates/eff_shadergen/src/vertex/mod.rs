//! The vertex half of a part's program, built from its compiled emitter settings.
//!
//! API: [`Config::from_part`] (emitter data, sub-section magics, the pixel half's varying
//! reads) or [`Config::from_corpus`] (the same from a part's game halves) gives the compiled
//! switch tuple; [`generate`] builds the vertex half for it as an [`crate::ir::Program`]: clip
//! position and exactly the varying components the pixel half reads, packed in the game's order.
//!
//! - [`config`]: the switch tuple and the pixel half's reads.
//! - [`gen`]: the uber-shader, block by block, and the varying layout.
//! - [`check`]: a generated half against the part's game half (and the corpus tests).
//! - [`lift`]: game vertex code lifted to IR, for reading it (bin `vertex_lift`).
//! - [`build`]: the folding IR builder both use; [`print`]: readable IR.

pub mod build;
pub mod check;
pub mod config;
pub mod gen;
pub mod lift;
pub mod print;

pub use config::Config;
pub use gen::generate;
