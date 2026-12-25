//! A dependency's `@unverified` protocols, as `config.idp` sees them.
//!
//! `comline package check` refuses a dependency whose `@unverified` protocols the
//! consumer hasn't accepted, for exactly the guarantees they give up. The
//! editor says so on the dependency's entry, and offers a quick fix that
//! writes the `accept_unverified` line `comline deps accept` would.
//!
//! What a protocol gives up is worked out by core, so the dependency is
//! compiled as its own package (its own settings and default handshake),
//! with its own dependencies resolved from disk only: nothing is fetched,
//! and nothing in a cache is changed. A dependency that doesn't compile that
//! way (one of its own git dependencies isn't fetched yet, say) gets no
//! diagnostic here, and `comline package check` still has the final say.
//!
//! The fix is never marked preferred: accepting is a choice the consumer
//! writes down, so it shouldn't be applied by a "fix all".

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use crate::util::{byte_range_to_lsp_range, comline_diagnostic, file_edit};

use comline_core::package::config::dependency::DependencyConfig;
use comline_core::package::config::edit::with_acceptance;
use comline_core::schema::ir::frozen::unit::Guarantee;
use comline_core::schema::ir::unverified;
use comline_core::schema::ir::unverified::pin::Acceptance;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, Diagnostic,
    DiagnosticSeverity, NumberOrString, TextEdit, Url,
};
use serde_json::json;


/// The diagnostic code on a dependency entry with an unaccepted protocol.
pub const UNACCEPTED: &str = "dependency::unaccepted_unverified";

/// One `@unverified` protocol in a dependency, as its own compile froze it.
#[derive(Debug, Clone, PartialEq)]
pub struct Unverified {
    pub protocol: String,
    pub set: Vec<Guarantee>,
    pub reason: Option<String>,
}

/// Every `@unverified` protocol in the package at `dir`. Empty when it
/// doesn't compile on its own.
pub fn unverified_in(dir: &Path) -> Vec<Unverified> {
    let compiled = panic::catch_unwind(AssertUnwindSafe(|| {
        comline_core::package::build::compile_package_without_fetching(dir)
    }));
    let Ok(Ok(context)) = compiled else {
        return vec![];
    };
    let mut found = Vec::new();
    for schema in &context.schema_contexts {
        let schema = schema.borrow();
        let frozen = schema.frozen_schema.borrow();
        let Some(units) = frozen.as_ref() else {
            continue;
        };
        for (protocol, set, reason) in unverified::protocols(units) {
            found.push(Unverified {
                protocol: protocol.to_string(),
                set: set.to_vec(),
                reason,
            });
        }
    }
    found
}

/// The protocols in `found` that `dependency` hasn't accepted for exactly
/// what they give up - the ones `comline package check` refuses. An entry written as
/// pins to chains is judged against the chains of a build, which the editor
/// doesn't have: it says nothing of one.
pub fn unaccepted(dependency: &DependencyConfig, found: Vec<Unverified>) -> Vec<Unverified> {
    found
        .into_iter()
        .filter(|u| match dependency.accept_unverified.get(&u.protocol) {
            Some(Acceptance::Set(set)) => *set != u.set,
            Some(Acceptance::Pinned(_)) => false,
            None => true,
        })
        .collect()
}

/// One error per unaccepted protocol, on the dependency's entry (`range`, in
/// `manifest`'s bytes).
pub fn diagnostics(
    manifest: &str,
    range: (usize, usize),
    dependency: &DependencyConfig,
    unaccepted: &[Unverified],
) -> Vec<Diagnostic> {
    unaccepted
        .iter()
        .map(|u| {
            let given_up = unverified::describe(&u.set);
            let reason = u
                .reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default();
            let what = match dependency.accept_unverified.get(&u.protocol) {
                None => format!(
                    "protocol `{}` is unverified, giving up {given_up}{reason}",
                    u.protocol
                ),
                Some(Acceptance::Set(old)) => format!(
                    "protocol `{}` now gives up {given_up}{reason}; it was accepted for {}",
                    u.protocol,
                    if old.is_empty() {
                        "nothing".to_string()
                    } else {
                        unverified::describe(old)
                    }
                ),
                Some(Acceptance::Pinned(_)) => format!(
                    "protocol `{}` gives up {given_up}{reason}; it is accepted by pinned chains",
                    u.protocol
                ),
            };
            Diagnostic {
                data: Some(json!({ "dependency": dependency.name, "protocol": u.protocol })),
                ..comline_diagnostic(
                    byte_range_to_lsp_range(manifest, range.0, range.1),
                    DiagnosticSeverity::ERROR,
                    Some(UNACCEPTED),
                    format!("{what} — `comline package check` refuses it until it's accepted"),
                )
            }
        })
        .collect()
}

/// Quick fixes for the [`UNACCEPTED`] diagnostics in `params`: accept the
/// one protocol, and, when the dependency has more than one unaccepted,
/// accept them all.
pub fn code_actions(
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
    use super::*;
    use crate::test_support::apply_edit;
    use lsp_types::Position;
    use std::collections::BTreeMap;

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
}
