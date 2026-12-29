//! The registries std names, in a `config.idp`'s `publish_registries`:
//! completed and explained where an entry's value is written.
//!
//! Read off the text and not a parsed manifest, since a path that's being
//! typed (`std:`) doesn't parse.

use comline_core::package::stdlib;
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Hover, MarkedString, TextEdit,
};

use crate::markup::{self, code, markdown};
use crate::text::{byte_range_to_lsp_range, code_only, is_ident_char, word_start};

/// Every registry std names, when `offset` is where an entry's value goes. Each
/// replaces the whole path that's written there, however much of it there is.
pub fn completion(manifest: &str, offset: usize) -> Vec<CompletionItem> {
    let Some((start, end)) = value_at(manifest, offset) else {
        return vec![];
    };
    let range = byte_range_to_lsp_range(manifest, start, end);

    stdlib::registries()
        .map(|(path, docs)| CompletionItem {
            label: path.clone(),
            kind: Some(CompletionItemKind::CONSTANT),
            detail: Some("publish registry".to_string()),
            documentation: Some(markdown(docs)),
            filter_text: Some(path.clone()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, path))),
            ..Default::default()
        })
        .collect()
}

/// What the registry named at `offset` is, if std names one there.
pub fn hover(manifest: &str, offset: usize) -> Option<Hover> {
    let (start, end) = value_at(manifest, offset)?;
    let (path, docs) = stdlib::registries().find(|(path, _)| *path == manifest[start..end])?;

    Some(markup::hover(vec![
        code(path),
        MarkedString::from_markdown(docs.to_string()),
    ]))
}

/// The path around `offset`, as its byte range, when it's the value of an entry
/// directly inside `publish_registries`. Empty right after the `=`.
fn value_at(manifest: &str, offset: usize) -> Option<(usize, usize)> {
    let text = code_only(manifest);
    let in_path = |c: char| is_ident_char(c) || c == ':';
    let start = text[..offset].trim_end_matches(in_path).len();
    let end = text.len() - text[offset..].trim_start_matches(in_path).len();

    let entry = text[..start].trim_end().strip_suffix('=')?;
    let table = text[..open_brace(entry)?]
        .trim_end()
        .strip_suffix('=')?
        .trim_end();
    let key = word_start(table, table.len());

    (&table[key..] == "publish_registries" && open_brace(&table[..key]).is_none())
        .then_some((start, end))
}

/// The last `{` of `code` that nothing in it closes.
fn open_brace(code: &str) -> Option<usize> {
    let mut closed = 0;
    for (at, brace) in code.rmatch_indices(['{', '}']) {
        match brace {
            "}" => closed += 1,
            _ if closed == 0 => return Some(at),
            _ => closed -= 1,
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::hover_text;

    const MAINSTREAM: &str = "std::publish::MAINSTREAM_REGISTRY";

    /// `marked` with its `|` taken out, and where that was.
    fn at_bar(marked: &str) -> (String, usize) {
        let offset = marked.find('|').expect("a `|` where the cursor is");
        (marked.replacen('|', "", 1), offset)
    }

    /// The manifest after picking the mainstream registry at the `|`, if it's
    /// offered.
    fn picked(marked: &str) -> Option<String> {
        let (manifest, offset) = at_bar(marked);
        let item = completion(&manifest, offset)
            .into_iter()
            .find(|i| i.label == MAINSTREAM)?;
        let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
            panic!("an edit: {:?}", item.text_edit);
        };
        let at = |position| crate::text::position_to_offset(&manifest, position).unwrap();
        let mut picked = manifest.clone();
        picked.replace_range(at(edit.range.start)..at(edit.range.end), &edit.new_text);
        Some(picked)
    }

    #[test]
    fn a_registry_is_offered_however_much_of_its_path_is_typed() {
        let whole =
            format!("congregation app\npublish_registries = {{\n    main = {MAINSTREAM}\n}}\n");
        for typed in [
            "|",
            "s|",
            "std|",
            "std:|",
            "std::|",
            "std::pub|",
            "std::publish::MAIN|",
            "std::pu|blish::X",
        ] {
            let marked = whole.replace(MAINSTREAM, typed);
            assert_eq!(picked(&marked).as_deref(), Some(whole.as_str()), "{typed}");
        }
    }

    #[test]
    fn a_registry_is_offered_after_other_entries_and_in_a_table_left_open() {
        for marked in [
            "publish_registries = {\n    dev = { uri = \"local://{x\" }\n    // }\n    main = std::|\n}\n",
            "settings = { a = { b = 1 } }\npublish_registries = {\n    main = std:|",
        ] {
            assert!(picked(marked).is_some(), "{marked}");
        }
    }

    #[test]
    fn nothing_is_offered_where_a_registry_cannot_be_named() {
        for marked in [
            "publish_registries = |",
            "publish_registries = {\n    ma|\n}\n",
            "publish_registries = {\n    main = { uri = std::| }\n}\n",
            "publish_registries = {\n    main = \"x\"\n}\nsettings = std::|\n",
            "dependencies = {\n    main = std::|\n}\n",
            "settings = {\n    publish_registries = {\n        main = std::|\n    }\n}\n",
            "my_publish_registries = {\n    main = std::|\n}\n",
        ] {
            assert_eq!(picked(marked), None, "{marked}");
        }
    }

    #[test]
    fn hovering_a_registry_says_what_it_is() {
        let marked = "publish_registries = {\n    main = std::pub|lish::MAINSTREAM_REGISTRY\n}\n";
        let (manifest, offset) = at_bar(marked);
        let text = hover_text(hover(&manifest, offset).expect("a hover on the registry"));
        assert!(text.contains("official package registry"), "{text}");

        // One std doesn't have.
        let other = manifest.replace("MAINSTREAM", "OTHER");
        assert!(hover(&other, offset).is_none());
    }
}
