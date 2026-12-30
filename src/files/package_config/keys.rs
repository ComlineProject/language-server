//! The keys and values of a `config.idp`, as core says them
//! ([`cursor`]): completed, explained, and followed to where `std` declares
//! them. A key core reads needs nothing here.

use comline_core::config_value::{describe, dict_keys, ValueType};
use comline_core::package::config::manifest::cursor::{self, Subject, Suggestion, SuggestionKind};
use comline_core::schema::idl::grammar;
use lsp_types::{
    Command, CompletionItem, CompletionItemKind, CompletionTextEdit, Hover, InsertTextFormat,
    Location, MarkedString, TextEdit,
};

use crate::markup::{self, code, markdown, trigger_suggest};
use crate::project::stdlib;
use crate::project::symbols::build_symbol_table;
use crate::text::byte_range_to_lsp_range;

/// Everything that can be written at `offset`. Each replaces the whole word or
/// string that's there, however much of it there is.
pub fn completion(manifest: &str, offset: usize) -> Vec<CompletionItem> {
    let Some(((start, end), suggestions)) = cursor::suggestions(manifest, offset) else {
        return vec![];
    };
    let range = byte_range_to_lsp_range(manifest, start, end);
    let has_value = manifest[end..].trim_start().starts_with('=');

    let items = suggestions.into_iter().enumerate().map(|(at, suggestion)| {
        let (kind, snippet, command) = written(&suggestion, has_value);
        let detail = match suggestion.is_default {
            true => "default".to_string(),
            false => suggestion.summary,
        };
        CompletionItem {
            label: suggestion.text.clone(),
            kind: Some(kind),
            detail: Some(detail).filter(|detail| !detail.is_empty()),
            documentation: Some(suggestion.docs)
                .filter(|docs| !docs.is_empty())
                .map(markdown),
            filter_text: Some(suggestion.text),
            // Core's order: the keys as documented, the oldest names first.
            sort_text: Some(format!("{at:03}")),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, snippet))),
            command,
            ..Default::default()
        }
    });
    items.collect()
}

/// What picking `suggestion` writes, as a snippet, and what follows it. A key
/// comes with its `=`, and with its value's braces where it has to have them.
fn written(
    suggestion: &Suggestion,
    has_value: bool,
) -> (CompletionItemKind, String, Option<Command>) {
    let text = &suggestion.text;
    match suggestion.kind {
        SuggestionKind::Key(_) if has_value => (CompletionItemKind::FIELD, text.clone(), None),
        SuggestionKind::Key(ValueType::Dict(_) | ValueType::Map(_)) => (
            CompletionItemKind::FIELD,
            format!("{text} = {{\n\t$0\n}}"),
            None,
        ),
        SuggestionKind::Key(ValueType::Str) => {
            (CompletionItemKind::FIELD, format!("{text} = \"$0\""), None)
        }
        SuggestionKind::Key(_) => (
            CompletionItemKind::FIELD,
            format!("{text} = $0"),
            Some(trigger_suggest()),
        ),
        SuggestionKind::Scheme => (
            CompletionItemKind::VALUE,
            format!("{}$0\"", text.trim_end_matches('"')),
            None,
        ),
        SuggestionKind::Item(_) => (CompletionItemKind::CONSTANT, text.clone(), None),
        SuggestionKind::Value => match text.as_str() {
            "{}" => (CompletionItemKind::STRUCT, "{\n\t$0\n}".into(), None),
            "[]" => (CompletionItemKind::VALUE, "[$0]".into(), None),
            _ => (CompletionItemKind::VALUE, text.clone(), None),
        },
    }
}

/// What `subject` is, and for a key what goes inside its value.
pub fn hover(subject: &Subject) -> Hover {
    let contents = match subject {
        Subject::Key(path, key) => {
            let mut text = vec![key.description()];
            text.push(
                inside(&key.value).unwrap_or_else(|| format!("Takes {}.", describe(&key.value))),
            );
            if key.required {
                text.push("Required.".to_string());
            }
            vec![
                code(path.join(".")),
                MarkedString::from_markdown(text.join("\n\n")),
            ]
        }
        Subject::Item(item) => vec![
            code(item.path.clone()),
            MarkedString::from_markdown(item.docs.clone()),
        ],
    };
    markup::hover(contents)
}

/// The keys of a dictionary, or of each entry of one whose names are the user's,
/// a line each.
fn inside(value: &ValueType) -> Option<String> {
    let (title, keys) = match (dict_keys(value), value) {
        (Some(keys), _) => ("**Keys**".to_string(), keys),
        (None, ValueType::Map(entry)) => (
            format!("**Each `{}`**", entry.key),
            dict_keys(&entry.value)?,
        ),
        _ => return None,
    };
    let lines: Vec<String> = keys
        .iter()
        .map(|key| format!("- `{}`: {}", key.key, key.summary()))
        .collect();
    Some(format!("{title}\n{}", lines.join("\n")))
}

/// Where the item named at `offset` is declared: its name there, as for what a
/// schema names.
pub fn definition(manifest: &str, offset: usize) -> Option<Location> {
    let (_, Subject::Item(item)) = cursor::subject(manifest, offset)? else {
        return None;
    };
    let uri = stdlib::uri(&stdlib::root(), &item.namespace)?;
    let source = stdlib::source(&uri)?;
    let document = grammar::parse(&source).ok()?;
    let table = build_symbol_table(&document, &uri, &source);
    let mut symbols = table.all_symbols().iter();
    let declared = symbols.find(|symbol| symbol.decl_span == item.span)?;
    Some(declared.location.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::hover_text;

    /// `marked` with its `|` taken out, and where that was.
    fn at_bar(marked: &str) -> (String, usize) {
        let offset = marked.find('|').expect("a `|` where the cursor is");
        (marked.replacen('|', "", 1), offset)
    }

    /// The manifest after picking `label` at the `|`, as a snippet.
    fn picked(marked: &str, label: &str) -> String {
        let (manifest, offset) = at_bar(marked);
        let items = completion(&manifest, offset);
        let item = items.into_iter().find(|i| i.label == label);
        let Some(CompletionTextEdit::Edit(edit)) = item.and_then(|i| i.text_edit) else {
            panic!("`{label}` isn't offered at {marked}");
        };
        let at = |position| crate::text::position_to_offset(&manifest, position).unwrap();
        let mut picked = manifest.clone();
        picked.replace_range(at(edit.range.start)..at(edit.range.end), &edit.new_text);
        picked
    }

    const MAINSTREAM: &str = "std::publish::MAINSTREAM_REGISTRY";

    #[test]
    fn a_key_comes_with_what_its_value_starts_with() {
        for (marked, label, expected) in [
            ("wi|", "wire", "wire = {\n\t$0\n}"),
            ("i|", "id", "id = \"$0\""),
            (
                "spec|",
                "specification_version",
                "specification_version = $0",
            ),
            // One that already has its value.
            ("wi| = {}", "wire", "wire = {}"),
            ("wire = { form| }", "format", "wire = { format = $0 }"),
        ] {
            assert_eq!(picked(marked, label), expected, "{marked}");
        }
    }

    #[test]
    fn a_value_replaces_what_is_typed_of_it() {
        for (marked, label, expected) in [
            (
                "a = 1\npublish_registries = { main = std:| }",
                MAINSTREAM,
                format!("a = 1\npublish_registries = {{ main = {MAINSTREAM} }}"),
            ),
            (
                "publish_registries = { main = | }",
                "\"https://\"",
                "publish_registries = { main = \"https://$0\" }".into(),
            ),
            (
                "wire = { format = \"js|\" }",
                "\"json@1\"",
                "wire = { format = \"json@1\" }".into(),
            ),
        ] {
            assert_eq!(picked(marked, label), expected, "{marked}");
        }
    }

    #[test]
    fn a_default_says_so() {
        let (manifest, offset) = at_bar("wire = { format = | }");
        let items = completion(&manifest, offset);
        let default = items
            .iter()
            .find(|i| i.detail.as_deref() == Some("default"));
        assert_eq!(
            default.map(|i| i.label.as_str()),
            Some("\"comline.packed@1\"")
        );
    }

    #[test]
    fn a_tables_hover_lists_its_keys() {
        for (marked, line) in [
            ("wi|re = {}", "- `format`: How values are encoded"),
            (
                "depen|dencies = {}",
                "- `commit`: Pinned commit, which makes this a git dependency",
            ),
        ] {
            let (manifest, offset) = at_bar(marked);
            let (_, subject) = cursor::subject(&manifest, offset).unwrap();
            let text = hover_text(hover(&subject));
            assert!(text.contains(line), "{text}");
        }
    }

    #[test]
    fn an_item_is_explained_and_followed_to_its_declaration() {
        let marked = format!("publish_registries = {{ main = {MAINSTREAM}| }}");
        let (manifest, offset) = at_bar(&marked);

        let (_, subject) = cursor::subject(&manifest, offset).unwrap();
        let text = hover_text(hover(&subject));
        assert!(text.contains("official package registry"), "{text}");

        let location = definition(&manifest, offset).expect("a declaration");
        assert_eq!(location.uri.as_str(), "comline-std:/publish.ids");
        let source = stdlib::source(&location.uri).expect("std serves it");
        let (start, end) = (location.range.start, location.range.end);
        assert_eq!(start.line, end.line);
        let line = source.lines().nth(start.line as usize).unwrap();
        let named = &line[start.character as usize..end.character as usize];
        assert_eq!(named, "MAINSTREAM_REGISTRY", "{line}");
    }
}
