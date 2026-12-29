//! `config.idp`: what a package is, its settings, what it depends on and the
//! languages it generates.
//!
//! What it declares is read in `project::manifest`, since the package's
//! schemas depend on it too. Its keys are otherwise the client's
//! (`idpSchema.ts`, generated from core's): a hover or a completion here
//! answers only where the client can't.
//!
//! What `@unverified` dependencies give up ([`acceptance`]) takes compiling
//! them, so that and the fixes are only in the server.

#[cfg(feature = "server")]
pub mod acceptance;
#[cfg(feature = "server")]
mod code_actions;
mod completion;
mod diagnostics;
mod hover;
mod registries;

#[cfg(feature = "server")]
pub use code_actions::code_actions;
pub use completion::completion;
pub use diagnostics::{diagnostics, DependencyCheck};
pub use hover::hover;
