//! What's wrong with a package's `config.idp`: every check of one, together.
//! What it declares is read in `analysis::manifest`.

use std::path::Path;
use std::sync::Arc;

use lsp_types::{Diagnostic, DiagnosticSeverity};

use crate::analysis::diagnostics::{
    edition_config_diagnostics, generate_diagnostics, package_unverified_diagnostics,
};
use crate::analysis::manifest::{self, DeclaredLanguage};
use crate::analysis::names::Names;
use crate::analysis::{connections, generation};
use crate::parser;
use crate::util::{byte_range_to_lsp_range, comline_diagnostic};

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
    if let Some(message) = manifest::manifest_error(text, path) {
        // An unknown edition is the build's error too; the one above says
        // it with a span and a fix.
        let about_edition = edition_said && message.contains("specification_version");
        if !about_edition && !found.iter().any(|d| d.message == message) {
            found.push(error(manifest::manifest_error_span(text, &message), message));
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

#[cfg(test)]
mod tests {
    use lsp_types::Url;

    use super::*;
    use crate::analysis::project::Project;
    use crate::analysis::source::SourceFile;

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
        let refused = manifest::manifest_error(text, None).expect("no such edition");
        assert!(refused.contains("specification_version"), "{refused}");

        let found = messages(text, DependencyCheck::default);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert!(found[0].contains("isn't an edition"), "{found:#?}");
    }

    #[test]
    fn what_the_dependencies_check_said_isnt_said_again() {
        let text = "congregation app\nspecification_version = 1\n\
            dependencies = {\n    std = {}\n}\n";
        let said = manifest::manifest_error(text, None).expect("`std` is reserved");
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
}
