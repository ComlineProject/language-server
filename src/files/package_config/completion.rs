//! Completion in a `config.idp`: the sets the package's protocols name, in
//! `connections`, and the registries std names, in `publish_registries`.
//! Everywhere else it's the client's (`idpSchema.ts`).

use lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat, Position};

use crate::files::package_config::registries;
use crate::markup::markdown;
use crate::project::connections::{self, declared_table, in_table_key_position, protocol_list};
use crate::project::source::ProjectSource;
use crate::text::{in_comment_or_string, position_to_offset};

/// Completion of a registry std names, or of a new entry of `config.idp`'s
/// `connections`: the sets protocols name that the table has no entry for.
pub fn completion<S: ProjectSource>(
    manifest: &str,
    position: Position,
    files: &[S],
) -> Vec<CompletionItem> {
    let Some(offset) = position_to_offset(manifest, position) else {
        return vec![];
    };
    if in_comment_or_string(manifest, offset) {
        return vec![];
    }

    let registries = registries::completion(manifest, offset);
    if !registries.is_empty() {
        return registries;
    }

    if !in_table_key_position(manifest, offset) {
        return vec![];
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
    fn nothing_is_offered_outside_the_table_or_inside_a_set() {
        let manifest = format!("{MANIFEST}connections = {{\n    admin = {{ \n    }}\n}}\n");
        let files = package(&manifest);
        // Top level, before the table.
        assert!(completion(&manifest, Position::new(2, 0), &files).is_empty());
        // Inside `admin`'s braces.
        let line = manifest.lines().position(|l| l.contains("admin")).unwrap() as u32;
        assert!(completion(&manifest, Position::new(line, 14), &files).is_empty());
    }
}
