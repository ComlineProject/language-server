//! A dependency's `@unverified` protocols, as `config.idp` sees them.
//!
//! `comline package check` refuses a dependency whose `@unverified` protocols the
//! consumer hasn't accepted, for exactly the guarantees they give up. The
//! editor says so on the dependency's entry, and `code_actions` has the fix.
//!
//! What a protocol gives up is worked out by core, so the dependency is
//! compiled as its own package (its own settings and default handshake),
//! with its own dependencies resolved from disk only: nothing is fetched,
//! and nothing in a cache is changed. A dependency that doesn't compile that
//! way (one of its own git dependencies isn't fetched yet, say) gets no
//! diagnostic here, and `comline package check` still has the final say.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use crate::core_diagnostics::comline_diagnostic;
use crate::text::byte_range_to_lsp_range;

use comline_core::package::config::dependency::DependencyConfig;
use comline_core::schema::ir::frozen::unit::Guarantee;
use comline_core::schema::ir::unverified;
use comline_core::schema::ir::unverified::pin::Acceptance;
use lsp_types::{Diagnostic, DiagnosticSeverity};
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
