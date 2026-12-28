//! Schemas, `.ids`: the types, protocols and validators a package declares.
//!
//! Other schemas use the names in one, so besides what's wrong in it and what
//! it completes, shows and fixes, there's finding and renaming a name, its
//! outline and its colours. What a name means is worked out in `analysis`, for
//! the whole package.

pub mod annotation_hover;
pub mod code_actions;
pub mod completion;
pub mod connections;
pub mod definition;
pub mod diagnostics;
pub mod hover;
pub mod protocol_summary;
pub mod references;
pub mod rename;
pub mod semantic_tokens;
pub mod symbols;
