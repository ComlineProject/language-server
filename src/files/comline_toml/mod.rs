//! `comline.toml`: the consumer's code-generation config, checked the way
//! `comline generation` reads it.
//!
//! The file's shape comes from `comline_codegen::config` - its types, and the
//! JSON Schema derived from them - so every key, type and enum value here is
//! the CLI's own. The text is read with `toml_edit` for spans, walked against
//! that schema so that every problem is reported at once (serde stops at the
//! first), and then parsed with [`ComlineToml::parse`] as well: anything the
//! walk let through that the CLI would still refuse is reported too.
//!
//! On top of the shape, what only the package can say: the languages
//! `config.idp` declares, the versions this build's generators handle, the
//! wire entries a visible package declares and the ones the package uses, and
//! whether a `generator` is a file or an installed component. Nothing here ever
//! runs a generator.
//!
//! [`ComlineToml::parse`]: comline_codegen::config::ComlineToml::parse

mod code_actions;
pub mod codes;
mod completion;
mod context;
mod diagnostics;
mod hover;
mod schema;
mod shape;
mod suggest;
#[cfg(test)]
mod test_support;

pub use code_actions::code_actions;
pub use completion::completion;
pub use context::{Context, KnownWireEntry};
pub use diagnostics::diagnostics;
pub use hover::hover;
pub use shape::package_path;
