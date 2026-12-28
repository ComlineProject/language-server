//! `format.idf`, how a package's files are formatted.
//!
//! The formatter reads it here too ([`comline_formatter::config`]), so what's
//! an error is what `comline fmt` refuses, in its words.

mod completion;
mod diagnostics;
mod hover;
mod keys;
mod outline;

pub use completion::completion;
pub use diagnostics::{diagnostics, EXTENDS, INVALID, TWO_FILES};
pub use hover::hover;
