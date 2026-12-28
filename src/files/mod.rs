//! What the editor does with each kind of file ([`FileKind`]), a folder each:
//! what's wrong in one, and what it completes, shows and fixes.
//!
//! None uses another's. What two of them need is about the package, in
//! `analysis`, about what core says of a file, in `core_diagnostics`, about
//! what the editor is shown, in `markup`, or about any text, in `util`.
//!
//! [`FileKind`]: crate::file_kind::FileKind

pub mod comline_toml;
pub mod format_config;
pub mod package_config;
pub mod schema;
