//! What a package means, whatever file asks: its files as the editor has them,
//! what a name in one refers to, and what its `config.idp` says.
//!
//! [`Project`] is the parsed view of it all, which the rest here work on.

pub mod components;
pub mod connections;
pub mod generation;
pub mod import_check;
pub mod imports;
pub mod manifest;
pub mod modules;
pub mod names;
pub mod parse_cache;
pub mod source;
pub mod stdlib;
pub mod symbols;
mod view;
pub mod wire;

pub use view::{Project, ProjectDoc, Reference, Target};
