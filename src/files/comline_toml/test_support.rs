//! What the tests of this folder share.

use std::collections::{BTreeMap, BTreeSet};

use comline_core::wire::{WireKind, WireMapping as Suggested};
use lsp_types::{HoverContents, Position};

use super::{hover, Context, KnownWireEntry};
use crate::analysis::manifest::DeclaredLanguage;

/// A package declaring rust, with an envelope of `acme`'s in view.
pub fn rust_package() -> Context {
    Context {
        has_manifest: true,
        dependencies: vec![],
        declared: vec![],
        languages: vec![DeclaredLanguage {
            language: "rust".into(),
            version: "1.85.0".into(),
        }],
        wire_entries: vec![KnownWireEntry {
            name: "com.acme.lines@1".into(),
            kind: WireKind::Envelope,
            package: "acme".into(),
            map: BTreeMap::from([(
                "rust".to_string(),
                Suggested {
                    ty: "acme::Lines".into(),
                    package: Some("acme".into()),
                    version: Some("^1".into()),
                },
            )]),
        }],
        used: Some(BTreeSet::new()),
        schemas: None,
        wire_format: String::new(),
        base_dir: None,
    }
}

/// The text of the hover at `position`, in that package.
pub fn hover_text(text: &str, position: Position) -> String {
    match hover(text, position, &rust_package()).unwrap().contents {
        HoverContents::Markup(m) => m.value,
        _ => panic!(),
    }
}
