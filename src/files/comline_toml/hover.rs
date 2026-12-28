//! Hover in a `comline.toml`.

use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use super::context::{describe_wire_entry, Context};
use super::schema::{self, is_wire_key};
use super::shape::analyse;
use crate::text::{byte_range_to_lsp_range, position_to_offset};

/// Hover: a key's description from the schema; for a `wire` key, the
/// wire entry's declaration.
pub fn hover(text: &str, position: Position, context: &Context) -> Option<Hover> {
    let offset = position_to_offset(text, position)?;
    let analysis = analyse(text);
    let entry = analysis.entry_at(offset)?;
    let on_key = entry.key.0 <= offset && offset <= entry.key.1;
    let value = if is_wire_key(&entry.path) {
        let name = entry.path.last()?;
        match context.wire_entry(name) {
            Some(entry) => describe_wire_entry(&entry),
            None => format!("**`{name}`** - no package in view declares this wire entry"),
        }
    } else {
        let key = entry.path.last()?;
        let description = schema::description(&entry.path)?;
        let mut value = format!("**`{key}`**\n\n{description}");
        if key == "language" && !context.languages.is_empty() {
            let declared: Vec<String> = context
                .languages
                .iter()
                .map(|d| format!("`{}#{}`", d.language, d.version))
                .collect();
            value.push_str(&format!("\n\nconfig.idp declares {}.", declared.join(", ")));
        }
        value
    };
    let span = if on_key {
        entry.key
    } else {
        entry.value.unwrap_or(entry.key)
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(byte_range_to_lsp_range(text, span.0, span.1)),
    })
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{hover_text, rust_package};
    use super::*;

    #[test]
    fn hover_shows_a_key_description() {
        let hover = hover(
            "[generate]\nmode = \"lib\"\n",
            Position::new(1, 1),
            &rust_package(),
        )
        .unwrap();
        let HoverContents::Markup(m) = hover.contents else {
            panic!()
        };
        assert!(
            m.value.starts_with("**`mode`**") && m.value.contains("Emit form"),
            "{}",
            m.value
        );
        let hover = hover_text(
            "[[generate.target]]\nlanguage = \"rust\"\n",
            Position::new(1, 2),
        );
        assert!(
            hover.contains("config.idp declares `rust#1.85.0`"),
            "{hover}"
        );
    }

    #[test]
    fn hover_on_a_wire_key_shows_its_declaration() {
        let text = "[generate]\nwire = { \"com.acme.lines@1\" = \"x\" }\n";
        let value = hover_text(text, Position::new(1, 18));
        assert!(value.contains("an envelope, declared by acme"), "{value}");
        assert!(
            value.contains("rust: `acme::Lines` from `acme` `^1`"),
            "{value}"
        );
    }
}
