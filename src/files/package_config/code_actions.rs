//! Quick fixes in a `config.idp`: those core's diagnostics carry, and accepting
//! what a dependency's `@unverified` protocols give up, which writes the
//! `accept_unverified` line `comline deps accept` would.
//!
//! Accepting is never marked preferred: it's a choice the consumer writes
//! down, so it shouldn't be applied by a "fix all".

use std::path::Path;

use comline_core::package::config::dependency::DependencyConfig;
use comline_core::package::config::edit::with_acceptance;
use comline_core::schema::ir::unverified;
use comline_core::schema::ir::unverified::pin::Acceptance;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, Diagnostic, NumberOrString,
    TextEdit, Url,
};

use super::acceptance::{unaccepted, unverified_in, Unverified, UNACCEPTED};
use crate::core_diagnostics::fix_actions;
use crate::edits::file_edit;
use crate::text::byte_range_to_lsp_range;

/// Quick fixes for the diagnostics in `params`, of `text`, the `config.idp` at
/// `uri` in `package_dir`.
pub fn code_actions(
    text: &str,
    uri: &Url,
    params: &CodeActionParams,
    package_dir: &Path,
) -> Vec<CodeActionOrCommand> {
    let mut actions = acceptances(package_dir, uri, text, params);
    actions.extend(fix_actions(uri, params));
    actions
}

/// Quick fixes for the [`UNACCEPTED`] diagnostics in `params`: accept the
/// one protocol, and, when the dependency has more than one unaccepted,
/// accept them all.
fn acceptances(
    package_dir: &Path,
    uri: &Url,
    manifest: &str,
    params: &CodeActionParams,
) -> Vec<CodeActionOrCommand> {
    let Some(dependencies) = crate::parser::parse_congregation(manifest)
        .and_then(|congregation| {
            DependencyConfig::parse_dependencies(&congregation.assignments).ok()
        })
    else {
        return vec![];
    };

    let mut actions = Vec::new();
    let mut offered_all = Vec::new();
    for diagnostic in &params.context.diagnostics {
        if diagnostic.code != Some(NumberOrString::String(UNACCEPTED.to_string())) {
            continue;
        }
        let Some(data) = &diagnostic.data else {
            continue;
        };
        let (Some(name), Some(protocol)) = (data["dependency"].as_str(), data["protocol"].as_str())
        else {
            continue;
        };
        let Some(dependency) = dependencies.get(name) else {
            continue;
        };
        let Some(dir) = dependency.package_dir(package_dir) else {
            continue;
        };
        let unaccepted = unaccepted(dependency, unverified_in(&dir));

        if let Some(one) = unaccepted.iter().find(|u| u.protocol == protocol) {
            let title = format!(
                "Accept that `{protocol}` gives up {}",
                unverified::describe(&one.set)
            );
            actions.extend(action(title, uri, manifest, dependency, &[one], diagnostic));
        }
        if unaccepted.len() > 1 && !offered_all.contains(&name) {
            offered_all.push(name);
            let all: Vec<&Unverified> = unaccepted.iter().collect();
            let title = format!("Accept every unverified protocol in `{name}`");
            actions.extend(action(title, uri, manifest, dependency, &all, diagnostic));
        }
    }
    actions
}

fn action(
    title: String,
    uri: &Url,
    manifest: &str,
    dependency: &DependencyConfig,
    accepting: &[&Unverified],
    diagnostic: &Diagnostic,
) -> Option<CodeActionOrCommand> {
    let mut accepted = dependency.accept_unverified.clone();
    for u in accepting {
        accepted.insert(u.protocol.clone(), Acceptance::Set(u.set.clone()));
    }
    let updated = with_acceptance(manifest, &dependency.name, &accepted).ok()?;
    Some(CodeActionOrCommand::CodeAction(CodeAction {
        title,
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![diagnostic.clone()]),
        edit: Some(file_edit(uri, vec![edit_between(manifest, &updated)])),
        is_preferred: Some(false),
        ..Default::default()
    }))
}

/// One edit turning `before` into `after`: the span between their common
/// prefix and suffix.
fn edit_between(before: &str, after: &str) -> TextEdit {
    let prefix = before
        .char_indices()
        .zip(after.chars())
        .find(|((_, a), b)| a != b)
        .map_or(before.len().min(after.len()), |((i, _), _)| i);
    let suffix = before[prefix..]
        .chars()
        .rev()
        .zip(after[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let range = byte_range_to_lsp_range(before, prefix, before.len() - suffix);
    TextEdit {
        range,
        new_text: after[prefix..after.len() - suffix].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use comline_core::schema::ir::frozen::unit::Guarantee;
    use lsp_types::Position;

    use super::super::diagnostics::edition_config_diagnostics;
    use super::*;
    use crate::test_support::apply_edit;
    use crate::test_support::core_fixes::{apply, fixes};

    const HEAD: &str = "congregation app\nspecification_version = 1\n";

    fn both() -> BTreeMap<String, Acceptance> {
        BTreeMap::from([(
            "Billing".to_string(),
            Acceptance::Set(vec![
                Guarantee::SchemaAgreement,
                Guarantee::WireAgreement,
            ]),
        )])
    }

    /// The quick fix's edit is core's acceptance, as one text edit.
    #[test]
    fn the_fix_writes_cores_acceptance_as_one_edit() {
        let manifest = format!("{HEAD}dependencies = {{\n    billing = {{\n        path = \"../billing\"\n    }}\n}}\n");
        let updated = with_acceptance(&manifest, "billing", &both()).unwrap();
        assert!(
            updated.contains("accept_unverified = { Billing = [\"schema_agreement\", \"wire_agreement\"] }"),
            "{updated}"
        );
        assert_eq!(
            apply_edit(&manifest, &edit_between(&manifest, &updated)),
            updated
        );
    }

    #[test]
    fn edit_between_spans_only_what_changed() {
        let edit = edit_between("a = { x }\n", "a = { x y }\n");
        assert_eq!(edit.new_text, "y ");
        assert_eq!(edit.range.start, edit.range.end);
        assert_eq!(
            edit.range.start,
            Position {
                line: 0,
                character: 8
            }
        );
    }

    #[test]
    fn a_manifest_without_an_edition_is_fixed_by_its_quick_fix() {
        let uri = Url::parse("file:///pkg/config.idp").unwrap();
        let source = "//! An app.\ncongregation app\nid = \"x\"\n";
        let actions = fixes(&uri, edition_config_diagnostics(source));
        assert_eq!(actions.len(), 1);
        let action = &actions[0];
        assert_eq!(action.title, "Add `specification_version = 1`");
        assert_eq!(action.kind, Some(CodeActionKind::QUICKFIX));
        assert_eq!(action.is_preferred, Some(true));
        assert_eq!(action.diagnostics.as_ref().unwrap().len(), 1);
        let fixed = apply(source, &uri, action);
        assert_eq!(
            fixed,
            "//! An app.\ncongregation app\nspecification_version = 1\nid = \"x\"\n"
        );
        assert!(edition_config_diagnostics(&fixed).is_empty());
    }

    #[test]
    fn an_unknown_edition_is_fixed_to_the_newest() {
        let uri = Url::parse("file:///pkg/config.idp").unwrap();
        let source = "congregation app\nspecification_version = 300\n";
        let actions = fixes(&uri, edition_config_diagnostics(source));
        assert_eq!(actions[0].title, "Use edition 1");
        assert_eq!(
            apply(source, &uri, &actions[0]),
            "congregation app\nspecification_version = 1\n"
        );
    }
}
