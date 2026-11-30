//! The vertex half of a stripe-plugin part (EP01-EP03), built from its settings.
//!
//! API: [`StripeConfig::from_sections`] reads the EP section; with the part's
//! [`crate::vertex::Config`] (textures, combiners, shader type, custom shader, the pixel half's
//! reads), [`generate`] builds the stripe vertex half as an [`crate::ir::Program`]. An area-loop
//! part (EP04) is a particle program: [`generate`] gives [`crate::vertex::generate`]'s half
//! with the area loop applied.
//!
//! - [`area`]: the area loop (EP04), which the particle half applies.
//! - [`config`]: the stripe settings.
//! - [`gen`]: the stripe half.
//! - [`check`]: a generated half against the part's game half.

pub mod area;
pub mod check;
pub mod config;
pub mod gen;

pub use config::{Plugin, StripeConfig};
pub use gen::generate;
