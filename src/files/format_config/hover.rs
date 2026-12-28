//! Hover in a `format.idf`.

use comline_formatter::rules::{selector_kinds, selector_slots};
use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use super::keys::{describe, keys_in, RULES};
use super::outline::outline;
use crate::text::{byte_range_to_lsp_range, position_to_offset};

/// Hover: what a key means and takes, on the key or its value; what a
/// selector picks.
pub fn hover(text: &str, position: Position) -> Option<Hover> {
    let offset = position_to_offset(text, position)?;
    let outline = outline(text);
    let touches = |span: (usize, usize)| span.0 <= offset && offset <= span.1;
    let (assignment, span) = outline.assignments.iter().find_map(|assignment| {
        let value = assignment.value.filter(|value| touches(*value));
        let span = touches(assignment.key).then_some(assignment.key).or(value)?;
        Some((assignment, span))
    })?;
    let name = &text[assignment.key.0..assignment.key.1];
    let block: Vec<&str> = assignment.block.iter().map(String::as_str).collect();
    let value = match block[..] {
        [RULES] => selected(name)?,
        _ => describe(keys_in(&block)?.iter().find(|key| key.name == name)?),
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(byte_range_to_lsp_range(text, span.0, span.1)),
    })
}

/// What the rule for `selector` is about, when the formatter knows it.
fn selected(selector: &str) -> Option<String> {
    let known = |slot: &str| selector_slots().any(|known| known == slot);
    let picked = match selector.split_once("::") {
        Some((kind, slot)) if known(slot) && selector_kinds().any(|known| known == kind) => {
            format!("The `{slot}` of every `{kind}`.")
        }
        None if known(selector) => {
            format!("Every `{selector}`, whatever it's part of. A rule for `<construct>::{selector}` wins over this one.")
        }
        _ => return None,
    };
    Some(format!("**`{selector}`**\n\n{picked}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::at_cursor;

    fn hovered(text: &str) -> Option<String> {
        let (text, position) = at_cursor(text);
        hover(&text, position).map(|hover| match hover.contents {
            HoverContents::Markup(markup) => markup.value,
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn a_hover_says_what_a_key_means_and_takes() {
        let indent = hovered("ind|ent = tabs").unwrap();
        assert!(indent.contains("- `tabs` - One tab a level.") && indent.ends_with("Default: `spaces`"), "{indent}");
        assert_eq!(hovered("indent = ta|bs").as_ref(), Some(&indent));
        assert!(hovered("max_width = 1|00").unwrap().contains("From 20 to 1000."));
        assert!(hovered("rules = { colon = { space_|after = 1 } }").unwrap().contains("From 0 to 8."));
        assert_eq!(hovered("nope| = 1"), None);
        assert_eq!(hovered("// ind|ent = tabs"), None);
    }

    #[test]
    fn a_hover_says_what_a_selector_picks() {
        assert!(hovered("rules = { str|uct::name = {} }").unwrap().contains("The `name` of every `struct`."));
        assert!(hovered("rules = { col|on = {} }").unwrap().contains("Every `colon`"));
        assert_eq!(hovered("rules = { no|pe = {} }"), None);
    }
}
