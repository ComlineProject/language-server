//! Completion in a `config.idp`: its keys and values ([`keys`]), and in
//! `connections` the sets the package's protocols name.

use comline_core::package::config::manifest::cursor::{self, Expects};
use lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat, Position};

use crate::files::package_config::keys;
use crate::markup::markdown;
use crate::project::connections::{self, declared_table, protocol_list};
use crate::project::source::ProjectSource;
use crate::text::position_to_offset;

/// Completion of a key or a value, or of a new entry of `config.idp`'s
/// `connections`: the sets protocols name that the table has no entry for.
pub fn completion<S: ProjectSource>(
    manifest: &str,
    position: Position,
    files: &[S],
) -> Vec<CompletionItem> {
    let Some(offset) = position_to_offset(manifest, position) else {
        return vec![];
    };

    let in_connections = cursor::at(manifest, offset).is_some_and(|place| {
        place.path == ["connections"] && matches!(place.expects, Expects::Key(_))
    });
    if !in_connections {
        return keys::completion(manifest, offset);
    }

    let stated = declared_table(manifest);
    connections::sets_of(None, files)
        .into_iter()
        .filter(|set| !set.members.is_empty() && !stated.iter().any(|e| e.name == set.name))
        .map(|set| CompletionItem {
            label: set.name.clone(),
            kind: Some(CompletionItemKind::MODULE),
            detail: Some(format!(
                "set of {}, no entry yet",
                protocol_list(&set.members)
            )),
            documentation: Some(markdown(
                "States this set's own `wire`; what it leaves out is the \
                 package's.",
            )),
            insert_text: Some(format!("{} = {{\n\t$0\n}}", set.name)),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            ..Default::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::connections::{package, MANIFEST};

    #[test]
    fn a_table_offers_the_sets_it_has_no_entry_for() {
        let manifest = format!(
            "{MANIFEST}connections = {{\n    admin = {{ wire = {{ envelope = \"comline.call@3\" }} }}\n    \n}}\n"
        );
        let files = package(&manifest);
        // On the empty line inside the table.
        let line = manifest.lines().count() as u32 - 2;
        let items = completion(&manifest, Position::new(line, 4), &files);
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["public"]);
        assert_eq!(items[0].insert_text.as_deref(), Some("public = {\n\t$0\n}"));
    }

    #[test]
    fn a_set_is_only_offered_directly_in_the_table() {
        let manifest = format!("{MANIFEST}connections = {{\n    admin = {{ \n    }}\n}}\n");
        let files = package(&manifest);
        let offered = |line, column| -> Vec<String> {
            let items = completion(&manifest, Position::new(line, column), &files);
            items.into_iter().map(|item| item.label).collect()
        };
        // Top level, before the table: the keys that go there.
        let top = offered(2, 0);
        assert!(top.contains(&"publish_registries".to_string()), "{top:?}");
        assert!(!top.contains(&"public".to_string()), "{top:?}");
        // Inside `admin`'s braces.
        let line = manifest.lines().position(|l| l.contains("admin")).unwrap() as u32;
        assert_eq!(offered(line, 14), ["wire", "unverified"]);
    }
}
