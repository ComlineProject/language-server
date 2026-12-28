//! The language server itself, behind the `comline-lsp` binary: what's open, what's
//! on disk, and answering each request with what `files` has for that kind of file.
//!
//! Only built with the `server` feature. Nothing else in the crate uses it.

pub mod backend;
pub mod dependencies;
pub mod document;
pub mod workspace;
