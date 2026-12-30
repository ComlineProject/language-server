//! What's wrong with a package's `config.idp`: every check of one, together.
//! What it declares is read in `project::manifest`.

use std::path::Path;
use std::sync::Arc;

use comline_core::edition;
use comline_core::package::config::ir::frozen as config;
use comline_core::schema::ir::compiler::settings::enforcement::check_package_annotation;
use comline_core::schema::ir::compiler::settings::severity::resolve_diagnostic_overrides;
use comline_core::schema::ir::unverified;
use comline_core::schema::ir::validation;
use comline_core::settings::SettingsSpans;
use lsp_types::{Diagnostic, DiagnosticSeverity};

use crate::core_diagnostics::{comline_diagnostic, from_core, generate_diagnostics};
use crate::parser;
use crate::project::manifest::{self, DeclaredLanguage};
use crate::project::names::Names;
use crate::project::wire::{freeze_given_up, package_wire};
use crate::project::{connections, generation};
use crate::text::byte_range_to_lsp_range;

/// What checking a `config.idp` takes from its dependencies, on disk.
#[derive(Debug, Default)]
pub struct DependencyCheck {
    /// What's wrong with the entries that declare them.
    pub diagnostics: Vec<Diagnostic>,
    /// The languages each declares, under its declared name.
    pub languages: Vec<(String, DeclaredLanguage)>,
}

/// Everything wrong with `text`, the `config.idp` of `names`' package, which is
/// at `path` if it's on disk. `dependencies` is only asked for when the text
/// parses: finding out can mean compiling each of them.
pub fn diagnostics(
    text: &str,
    path: Option<&Path>,
    names: &Names,
    dependencies: impl FnOnce() -> Arc<DependencyCheck>,
) -> Vec<Diagnostic> {
    let project = names.project();
    if let Err(errors) = parser::parse_idp(text) {
        return generate_diagnostics(text, &errors);
    }
    let error = |(start, end): (usize, usize), message: String| {
        let range = byte_range_to_lsp_range(text, start, end);
        comline_diagnostic(range, DiagnosticSeverity::ERROR, None, message)
    };

    let dependencies = dependencies();
    let mut found = dependencies.diagnostics.clone();

    // The edition first (core#102): a missing or unknown
    // `specification_version`, at its span and with its fix.
    let edition = edition_config_diagnostics(text);
    let edition_said = !edition.is_empty();
    found.extend(edition);

    // Anything else a build would reject: a non-numeric
    // `specification_version`, a non-dictionary `code_generation`, an
    // unrecognised top-level key, a malformed settings value.
    //
    // Skipped when something above already said it: the dependencies'
    // check covers their block in more detail, and anchors its range at
    // the entry rather than at the top of the file.
    if let Some(refused) = manifest::manifest_error(text, path) {
        // An unknown edition is the build's error too; the one above says
        // it with a span and a fix.
        let about_edition = edition_said && refused.message.contains("specification_version");
        if !about_edition && !found.iter().any(|d| d.message == refused.message) {
            found.push(from_core(text, &refused));
        }
    }

    // A cross-package `settings = dep::settings::Name` that didn't resolve
    // (undeclared dependency, missing block, ambiguous block, malformed
    // shape) - `project_diagnostics_with` never says this itself, since it
    // only runs per `.ids` document, not on the manifest.
    if let Some(message) = &project.settings_error {
        found.push(error(manifest::key_span(text, "settings"), message.clone()));
    }

    found.extend(package_unverified_diagnostics(names, text));

    // An entry of `connections` for a set no protocol is in.
    found.extend(connections::manifest_diagnostics(project, text));

    // The declared languages themselves, as `comline package build` proves them: a
    // generator for each version, none below a dependency's, and past the
    // verified range a warning.
    found.extend(generation::declaration_diagnostics(
        text,
        &project.languages,
        &project.settings,
        &dependencies.languages,
    ));
    found
}

/// What `config.idp` says about its edition (core#102): nothing when it
/// names one this core knows, else the error - no `specification_version`,
/// or an unknown one - with its fix. Empty while the manifest doesn't
/// parse; its parse errors say that.
pub(super) fn edition_config_diagnostics(manifest: &str) -> Vec<Diagnostic> {
    let Some(congregation) = parser::parse_congregation(manifest) else {
        return vec![];
    };
    match edition::check_config(manifest, &congregation) {
        Ok(_) => vec![],
        Err(diagnostic) => vec![from_core(manifest, &diagnostic)],
    }
}

/// What a build says of the `unverified` of the package's `config.idp`
/// (`manifest`), its reasons for what its own settings give up. Each at the
/// entry.
fn package_unverified_diagnostics(names: &Names, manifest: &str) -> Vec<Diagnostic> {
    use comline_core::schema::ir::compiler::strict;
    use validation::validator;

    let project = names.project();
    let (Some(own), None) = (project.config.as_deref(), &project.settings_error) else {
        return vec![];
    };
    let Some(reasons) = config::unverified(own) else {
        return vec![];
    };
    let spans = SettingsSpans::default();

    let mut found = check_package_annotation(
        unverified::KEY,
        &project.settings,
        &spans,
        "config.idp's `unverified` is held to the same gate as `@unverified`",
    )
    .err()
    .unwrap_or_default();
    found.extend(validator::check_package_unverified(reasons));
    if found.is_empty() {
        // What the protocols give up only because the package's settings do.
        let wire = package_wire(project, own);
        let mut covered = vec![];
        for doc in (0..project.docs.len()).filter(|&d| project.docs[d].dependency.is_none()) {
            let mut units = names.units(doc);
            freeze_given_up(&mut units, &wire, &project.wire_entries_for(doc), own);
            covered.extend(unverified::package_covered_by(&units));
        }
        if strict::package_strict(&project.settings) {
            covered.sort();
            covered.dedup();
            found.extend(strict::check_package_keyed(reasons, &covered));
        }
        // That no protocol does is a claim about all of them.
        if project.wire_entries_complete {
            let unused = validator::check_package_unverified_used(reasons, &covered);
            let (unused, raised) =
                resolve_diagnostic_overrides(&[], unused, &project.settings, &spans);
            found.extend(unused);
            found.extend(raised);
        }
    }
    let at = manifest::key_span(manifest, "unverified");
    found
        .into_iter()
        .map(|error| from_core(manifest, &error.with_span(at)))
        .collect()
}

#[cfg(test)]
mod tests {
    use lsp_types::{NumberOrString, Url};

    use super::*;
    use crate::project::source::SourceFile;
    use crate::project::Project;
    use crate::test_support::unverified::{code_of, files, ALLOWS, NO_HANDSHAKE, STRICT};
    use crate::test_support::{covered, fix_of};

    /// What's said of `text`, the manifest of a package without schemas, in
    /// order.
    fn messages(text: &str, dependencies: impl FnOnce() -> DependencyCheck) -> Vec<String> {
        let uri = Url::parse("file:///p/config.idp").unwrap();
        let files = [SourceFile::local(uri, text.to_string())];
        let project = Project::new(&files);
        let names = Names::of(&project);
        diagnostics(text, None, &names, || Arc::new(dependencies()))
            .into_iter()
            .map(|d| d.message)
            .collect()
    }

    #[test]
    fn nothing_is_wrong_with_a_valid_manifest() {
        let text = "congregation app\nspecification_version = 1\n";
        assert!(messages(text, DependencyCheck::default).is_empty());
    }

    #[test]
    fn dependencies_are_only_asked_of_a_manifest_that_parses() {
        let asked = || panic!("they were compiled for a manifest that doesn't parse");
        assert!(!messages("congregation app\nsettings = {", asked).is_empty());
    }

    #[test]
    fn an_unknown_edition_is_said_once() {
        let text = "congregation app\nspecification_version = 99\n";
        // The build's own error is about it too.
        let refused = manifest::manifest_error(text, None)
            .expect("no such edition")
            .message;
        assert!(refused.contains("specification_version"), "{refused}");

        let found = messages(text, DependencyCheck::default);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert!(found[0].contains("isn't an edition"), "{found:#?}");
    }

    #[test]
    fn what_the_dependencies_check_said_isnt_said_again() {
        let text = "congregation app\nspecification_version = 1\n\
            dependencies = {\n    std = {}\n}\n";
        let said = manifest::manifest_error(text, None)
            .expect("`std` is reserved")
            .message;
        assert_eq!(messages(text, DependencyCheck::default), vec![said.clone()]);

        let already = Diagnostic {
            message: said.clone(),
            ..Default::default()
        };
        let check = || DependencyCheck {
            diagnostics: vec![already],
            ..Default::default()
        };
        assert_eq!(messages(text, check), vec![said]);
    }

    #[test]
    fn a_manifest_without_an_edition_is_an_error_with_a_fix() {
        let source = "congregation app\nid = \"x\"\n";
        let found = edition_config_diagnostics(source);
        assert_eq!(found.len(), 1, "{found:#?}");
        let d = &found[0];
        assert_eq!(
            d.code,
            Some(NumberOrString::String("edition::missing".into()))
        );
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(covered(source, d), "congregation app");
        assert_eq!(fix_of(d)["title"], "Add `specification_version = 1`");
        assert_eq!(
            fix_of(d)["edits"][0]["newText"],
            "\nspecification_version = 1"
        );
        assert_eq!(fix_of(d)["edits"][0]["range"]["start"]["character"], 16);
    }

    #[test]
    fn an_unknown_edition_is_an_error_at_the_number() {
        let source = "congregation app\nspecification_version = 7\n";
        let found = edition_config_diagnostics(source);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String("edition::unknown".into()))
        );
        assert_eq!(covered(source, &found[0]), "7");
        assert_eq!(fix_of(&found[0])["edits"][0]["newText"], "1");
    }

    #[test]
    fn a_known_or_unparsed_edition_says_nothing() {
        assert!(
            edition_config_diagnostics("congregation app\nspecification_version = 1\n").is_empty()
        );
        assert!(edition_config_diagnostics("congregation app\nsettings = {").is_empty());
    }

    /// The package's own `unverified`, in `config.idp`: what is wrong with it is
    /// said at its entry, not at the first place that word is written.
    #[test]
    fn the_packages_own_unverified_is_judged_at_its_entry() {
        let of = |manifest: &str, schemas: &[(&str, &str)]| {
            let files = files(&format!("// unverified\n{manifest}"), schemas);
            let text = files[0].text.to_string();
            let project = Project::new(&files);
            let found = package_unverified_diagnostics(&Names::of(&project), &text);
            for diagnostic in &found {
                let at = text.lines().nth(diagnostic.range.start.line as usize);
                assert!(
                    at.is_some_and(|line| line.starts_with("unverified = ")),
                    "{found:?}"
                );
            }
            Vec::from_iter(found.iter().map(|d| code_of(d).to_string()))
        };
        let chat = ("chat", "protocol Chat {\n    function ping(n: u32);\n}\n");
        for (settings, wire, reasons, code) in [
            (ALLOWS, NO_HANDSHAKE, "\"x\"", None),
            (
                STRICT,
                NO_HANDSHAKE,
                "{ schema_agreement = \"x\" wire_agreement = \"x\" }",
                None,
            ),
            (
                STRICT,
                NO_HANDSHAKE,
                "\"x\"",
                Some("unverified::strict-keyed"),
            ),
            ("", NO_HANDSHAKE, "\"x\"", Some("settings::forbidden")),
            (
                ALLOWS,
                NO_HANDSHAKE,
                "{ bounded_size = \"x\" }",
                Some("unverified::wrong-scope"),
            ),
            (
                ALLOWS,
                "",
                "{ wire_agreement = \"x\" }",
                Some("unverified::not-given-up"),
            ),
        ] {
            let manifest = format!("{settings}{wire}unverified = {reasons}\n");
            assert_eq!(of(&manifest, &[chat]), Vec::from_iter(code), "{manifest}");
        }
        // A file that doesn't parse may hold the protocol that does.
        let manifest = format!("{ALLOWS}unverified = {{ wire_agreement = \"x\" }}\n");
        let found = of(&manifest, &[chat, ("other", "protocol {")]);
        assert!(found.is_empty(), "{found:?}");
    }
}
