//! Comline language server.
//!
//! The **analysis** library — `files`, `project`, `text` and the files beside
//! them that aren't the server's — is always built and depends only on
//! `lsp-types` + `comline-core`, so it compiles for `wasm32-unknown-unknown`.
//! The Comline playground links the crate with `default-features = false` and
//! calls the same functions the LSP does.
//!
//! The `server` feature (on by default) adds `document` (the doc store),
//! `workspace` (the index of every package schema on disk) and `backend`
//! (the `tower-lsp` `LanguageServer` impl behind the `comline-lsp` binary), and
//! in `files::package_config` the parts that compile a dependency.

pub mod core_diagnostics;
pub mod edits;
pub mod file_kind;
pub mod files;
pub mod formatting;
pub mod markup;
pub mod parser;
pub mod project;
pub mod text;
pub mod version;

#[cfg(test)]
mod test_support;

#[cfg(feature = "server")]
pub mod backend;
#[cfg(feature = "server")]
pub mod dependencies;
#[cfg(feature = "server")]
pub mod document;
#[cfg(feature = "server")]
pub mod workspace;
