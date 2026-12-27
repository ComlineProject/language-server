//! Completion and hover for `format.idf`, over
//! [`analysis::format_config`](crate::analysis::format_config).

use comline_formatter::rules::{selector_kinds, selector_slots};
use lsp_types::{
    CompletionItem, CompletionItemKind, Hover, HoverContents, InsertTextFormat, MarkupContent,
    MarkupKind, Position,
};

use crate::analysis::format_config::{is_word_char, outline, Key, Next, KEYS, RULES, RULE_KEYS};
use crate::handlers::completion::trigger_suggest;
use crate::handlers::markdown;
use crate::util::{byte_range_to_lsp_range, in_comment_or_string, position_to_offset};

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

/// The keys a block takes: the file itself, or a rule. Selectors, in `rules`,
/// aren't a list of keys.
fn keys_in(block: &[&str]) -> Option<&'static [Key]> {
    match block {
        [] => Some(KEYS),
        [RULES, _] => Some(RULE_KEYS),
        _ => None,
    }
}

fn describe(key: &Key) -> String {
    let mut text = format!("**`{}`**\n\n{}", key.name, key.description);
    if !key.values.is_empty() {
        text.push('\n');
    }
    for (value, meaning) in key.values {
        text.push_str(&format!("\n- `{value}` - {meaning}"));
    }
    if let Some((first, last)) = key.range {
        text.push_str(&format!("\n\nFrom {first} to {last}."));
    }
    if let Some(default) = key.default {
        text.push_str(&format!("\n\nDefault: `{default}`"));
    }
    text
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

/// Completion at `position`: keys that aren't set yet, the names a key takes,
/// and in `rules` the constructs and their parts.
pub fn completion(text: &str, position: Position) -> Vec<CompletionItem> {
    let Some(offset) = position_to_offset(text, position) else {
        return vec![];
    };
    if in_comment_or_string(text, offset) {
        return vec![];
    }
    let before = &text[..offset];
    let word = before.trim_end_matches(is_word_char).len();
    let typed = outline(&text[..word]);
    let block: Vec<&str> = typed.block.iter().map(String::as_str).collect();

    let key = match &typed.next {
        Next::Equals => return vec![],
        Next::Value(key) => key,
        Next::Key => {
            // One to a line, but in the braces of a rule.
            let line = text[before.rfind('\n').map_or(0, |i| i + 1)..word].trim_end();
            let starts_an_item = line.is_empty() || line.ends_with('{');
            // The key under the cursor may be there with its value already.
            let rest = text[offset..].trim_start_matches(is_word_char);
            let assigned = rest.trim_start_matches([' ', '\t']).starts_with('=');
            return match block[..] {
                [RULES] if starts_an_item => selectors(&text[word..offset], assigned),
                [] if !starts_an_item => vec![],
                _ => {
                    let all = outline(text).assignments;
                    let set: Vec<&str> = all
                        .iter()
                        .filter(|other| other.block == typed.block && other.key.0 != word)
                        .map(|other| &text[other.key.0..other.key.1])
                        .collect();
                    let keys = keys_in(&block).unwrap_or_default();
                    keys.iter()
                        .filter(|key| !set.contains(&key.name))
                        .map(|key| key_item(key, assigned))
                        .collect()
                }
            };
        }
    };
    let keys = keys_in(&block).unwrap_or_default();
    let values = keys.iter().find(|known| known.name == key).map_or(&[][..], |key| key.values);
    values
        .iter()
        .map(|(value, meaning)| CompletionItem {
            label: value.to_string(),
            kind: Some(CompletionItemKind::ENUM_MEMBER),
            documentation: Some(markdown(*meaning)),
            ..Default::default()
        })
        .collect()
}

/// `key`, with its ` = ` unless it's `assigned` already.
fn key_item(key: &Key, assigned: bool) -> CompletionItem {
    let item = CompletionItem {
        label: key.name.to_string(),
        kind: Some(CompletionItemKind::PROPERTY),
        documentation: Some(markdown(describe(key))),
        ..Default::default()
    };
    if assigned {
        return item;
    }
    let value = match key.name {
        RULES => "{\n\t$0\n}",
        "extends" => "\"$0\"",
        _ => "$0",
    };
    CompletionItem {
        insert_text: Some(format!("{} = {value}", key.name)),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        // Its names, at once.
        command: (!key.values.is_empty()).then(trigger_suggest),
        ..item
    }
}

/// What the rule being `typed` can be for: after `struct::` a part of it, else
/// a construct, or a part whatever it belongs to.
fn selectors(typed: &str, assigned: bool) -> Vec<CompletionItem> {
    let slots = selector_slots().map(|slot| CompletionItem {
        label: slot.to_string(),
        kind: Some(CompletionItemKind::FIELD),
        insert_text: (!assigned).then(|| format!("{slot} = {{ $0 }}")),
        insert_text_format: (!assigned).then_some(InsertTextFormat::SNIPPET),
        command: (!assigned).then(trigger_suggest),
        ..Default::default()
    });
    if typed.contains(':') {
        // One `:` is half a separator.
        let whole = typed.matches("::").count() == 1 && typed.matches(':').count() == 2;
        return if whole { slots.collect() } else { vec![] };
    }
    selector_kinds()
        .map(|kind| CompletionItem {
            label: kind.to_string(),
            kind: Some(CompletionItemKind::STRUCT),
            insert_text: Some(format!("{kind}::")),
            command: Some(trigger_suggest()),
            // A name can be both, `struct` for one.
            sort_text: Some(format!("0{kind}")),
            ..Default::default()
        })
        .chain(slots.map(|slot| CompletionItem {
            detail: Some("of any construct".to_string()),
            sort_text: Some(format!("1{}", slot.label)),
            ..slot
        }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::offset_to_position;

    /// `text` without its `|`, and where that was.
    fn at_cursor(text: &str) -> (String, Position) {
        let offset = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let position = offset_to_position(&text, offset);
        (text, position)
    }

    fn labels(text: &str) -> Vec<String> {
        let (text, position) = at_cursor(text);
        completion(&text, position).into_iter().map(|item| item.label).collect()
    }

    fn inserted(text: &str, label: &str) -> Option<String> {
        let (text, position) = at_cursor(text);
        let items = completion(&text, position);
        items.into_iter().find(|item| item.label == label).unwrap().insert_text
    }

    fn hovered(text: &str) -> Option<String> {
        let (text, position) = at_cursor(text);
        hover(&text, position).map(|hover| match hover.contents {
            HoverContents::Markup(markup) => markup.value,
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn a_line_starts_with_a_key_that_isnt_set() {
        assert_eq!(labels("|").len(), KEYS.len());
        let left = labels("indent = tabs\n|\nmax_width = 80\n");
        assert_eq!(left.len(), KEYS.len() - 2);
        assert!(!left.contains(&"indent".to_string()) && !left.contains(&"max_width".to_string()));
        // The one being changed is still offered.
        assert!(labels("ind|ent = tabs\n").contains(&"indent".to_string()));
        assert!(labels("indent = tabs |").is_empty());
        assert!(labels("indent |").is_empty());
        assert!(labels("// in|").is_empty());
    }

    #[test]
    fn a_key_brings_its_equals_unless_its_there() {
        assert_eq!(inserted("ind|", "indent").as_deref(), Some("indent = $0"));
        assert_eq!(inserted("|", "rules").as_deref(), Some("rules = {\n\t$0\n}"));
        assert_eq!(inserted("|", "extends").as_deref(), Some("extends = \"$0\""));
        assert_eq!(inserted("ind| = tabs", "indent"), None);
    }

    #[test]
    fn a_value_is_one_of_its_keys_names() {
        assert_eq!(labels("indent = |"), ["spaces", "tabs"]);
        assert_eq!(labels("indent = ta|"), ["spaces", "tabs"]);
        assert_eq!(labels("newline =|"), ["lf", "crlf"]);
        assert!(labels("max_width = |").is_empty());
        assert!(labels("nope = |").is_empty());
        assert!(labels("extends = \"|\"").is_empty());
    }

    #[test]
    fn a_rule_is_for_a_construct_or_a_part() {
        let rule = labels("rules = {\n    |\n}\n");
        assert!(rule.contains(&"struct".to_string()) && rule.contains(&"colon".to_string()));
        let parts = labels("rules = {\n    struct::na|\n}\n");
        assert!(parts.contains(&"name".to_string()) && !parts.contains(&"enum_variant".to_string()));
        assert!(labels("rules = {\n    struct:|\n}\n").is_empty());
        assert_eq!(inserted("rules = {\n    str|\n}", "struct").as_deref(), Some("struct::"));
        assert_eq!(inserted("rules = {\n    struct::|\n}", "name").as_deref(), Some("name = { $0 }"));
        assert_eq!(inserted("rules = {\n    struct::| = {}\n}", "name"), None);
    }

    #[test]
    fn a_rule_sets_the_spaces_it_doesnt_yet() {
        assert_eq!(labels("rules = { colon = { | } }"), ["space_before", "space_after"]);
        assert_eq!(labels("rules = { colon = { space_before = 1 | } }"), ["space_after"]);
        assert!(labels("rules = { colon = { space_before = | } }").is_empty());
        assert!(labels("other = { nested = { | } }").is_empty());
    }

    #[test]
    fn every_completed_selector_is_one_the_formatter_takes() {
        use crate::analysis::format_config::diagnostics;
        let selectors = selector_slots()
            .map(str::to_string)
            .chain(selector_kinds().map(|kind| format!("{kind}::name")));
        for selector in selectors {
            let text = format!("rules = {{ {selector} = {{ space_before = 1 }} }}");
            assert_eq!(diagnostics(&text, None), vec![], "{selector}");
        }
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
