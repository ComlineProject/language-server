//! Hover and completion for named connection sets (core#300): the set names
//! of `@connection = admin` / `[admin, public]` in a schema, and what the
//! entries of `config.idp`'s `connections` table (`files::package_config`) show
//! of them too.
//!
//! A set is declared by being named, so there is no declaration to go to: what
//! a hover shows is what the package says of it - the protocols that name it,
//! and the wire it runs on - read from source (the frozen IR holds set
//! membership only from IR format 4, core#319).

use lsp_types::{CompletionItem, CompletionItemKind, Hover};

use crate::analysis::connections::{self, protocol_list, set_hover, Set};
use crate::analysis::project::Project;
use crate::analysis::source::ProjectSource;
use crate::markup::markdown;

/// The package's set `name`, with what `files` (the package's, its manifest
/// among them) say of it; `source` is the file being edited, which `files`
/// leave out.
pub fn set_hover_in<S: ProjectSource>(
    name: &str,
    active: Option<(&lsp_types::Url, &str)>,
    files: &[S],
) -> Option<Hover> {
    let sets = connections::sets_of(active.map(|(_, source)| (source, None)), files);
    let set = sets.into_iter().find(|set| set.name == name)?;
    let wire = match active {
        Some((uri, source)) => connections::wire_of(&Project::with_active(uri, source, files)),
        None => connections::wire_of(&Project::new(files.iter())),
    };
    Some(set_hover(&set, wire.as_ref()))
}

/// The names `@connection` can take at the cursor: the package's sets, less
/// the ones the list already names (`written`). Where no set exists yet there
/// is nothing to offer: a set is named by whoever writes the first.
pub fn set_names(sets: &[Set], written: &[String]) -> Vec<CompletionItem> {
    sets.iter()
        .filter(|set| !written.contains(&set.name))
        .map(|set| {
            let detail = match set.members.as_slice() {
                [] => "set declared in `connections`, no protocol yet".to_string(),
                [one] => format!("set of {}", protocol_list(&[one.clone()])),
                many => format!("set of {} protocols", many.len()),
            };
            let mut documentation = vec![format!(
                "A set of protocols on a connection of its own, generated as `{}_connection`.",
                set.name
            )];
            if !set.members.is_empty() {
                documentation.push(format!("Members: {}.", protocol_list(&set.members)));
            }
            if let Some(entry) = &set.entry {
                let mut own = vec![];
                if let Some(envelope) = &entry.wire.envelope {
                    own.push(format!("envelope `{envelope}`"));
                }
                if let Some((handshake, _)) = &entry.wire.handshake {
                    own.push(format!("handshake `{handshake}`"));
                }
                if own.is_empty() {
                    documentation.push("Declared in `config.idp`'s `connections`.".to_string());
                } else {
                    documentation.push(format!(
                        "Its own, in `config.idp`'s `connections`: {}.",
                        own.join(", ")
                    ));
                }
            }
            CompletionItem {
                label: set.name.clone(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some(detail),
                documentation: Some(markdown(documentation.join("\n\n"))),
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::connections::{package, MANIFEST};
    use crate::test_support::hover_text;

    #[test]
    fn a_sets_hover_names_its_members_and_what_it_runs_on() {
        let files = package(MANIFEST);
        let hover = set_hover_in("admin", None, &files).expect("admin is a set");
        let text = hover_text(hover);
        assert!(text.contains("@connection = admin"), "{text}");
        assert!(
            text.contains("`admin_connection` (`AdminConnection`)"),
            "{text}"
        );
        assert!(text.contains("`Ops`, `Health` (2 protocols)"), "{text}");
        assert!(
            text.contains("**envelope:** `comline.call@3` (the package's)"),
            "{text}"
        );
        assert!(
            text.contains("**handshake:** `comline.handshake@2` (the package's)"),
            "{text}"
        );
    }

    #[test]
    fn a_set_with_its_own_wire_says_so() {
        let manifest = format!(
            "{MANIFEST}connections = {{\n    public = {{ wire = {{ envelope = \"comline.call@3\" \
             handshake = {{ name = \"comline.handshake@2\" }} }} }}\n}}\n"
        );
        let files = package(&manifest);
        let text = hover_text(set_hover_in("public", None, &files).unwrap());
        assert!(text.contains("**members:** `Health`"), "{text}");
        assert!(
            text.contains("**envelope:** `comline.call@3` (the set's own, in `connections`)"),
            "{text}"
        );
        assert!(
            text.contains("**handshake:** `comline.handshake@2` (the set's own, in `connections`)"),
            "{text}"
        );
    }

    #[test]
    fn a_name_nobody_wrote_has_no_hover() {
        assert!(set_hover_in("ghost", None, &package(MANIFEST)).is_none());
    }

    #[test]
    fn the_names_offered_are_the_packages_sets_less_what_the_list_has() {
        let files = package(MANIFEST);
        let sets = connections::sets_of(None, &files);
        let labels = |written: &[String]| -> Vec<String> {
            set_names(&sets, written)
                .into_iter()
                .map(|i| i.label)
                .collect()
        };
        assert_eq!(labels(&[]), ["admin", "public"]);
        assert_eq!(labels(&["admin".to_string()]), ["public"]);
    }

    #[test]
    fn a_completion_says_who_is_in_the_set() {
        let files = package(MANIFEST);
        let sets = connections::sets_of(None, &files);
        let item = set_names(&sets, &[]).remove(0);
        assert_eq!(item.detail.as_deref(), Some("set of 2 protocols"));
    }
}
