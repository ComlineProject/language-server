//! Editions (core#102): the words a package's edition deprecates or removes.

use super::*;
use crate::test_support::{covered, fix_of, project_diagnostics};
use lsp_types::{DiagnosticTag, NumberOrString};

// Editions (core#102). Edition 1 deprecates nothing yet, so the schema
// half runs on a table of its own, as core's tests do: `u8` renamed to
// `byte`, `optional` removed.
const RENAMED: comline_core::diagnostics::DiagnosticCode =
    comline_core::diagnostics::DiagnosticCode::warning("deprecation::u8");
const DROPPED: comline_core::diagnostics::DiagnosticCode =
    comline_core::diagnostics::DiagnosticCode::warning("deprecation::optional");
const TABLE: &[vocabulary::Deprecation] = &[
    vocabulary::Deprecation {
        word: "u8",
        since: Edition::E1,
        removed: None,
        replacement: Some("byte"),
        code: RENAMED,
        note: "`byte` says what it is",
    },
    vocabulary::Deprecation {
        word: "optional",
        since: Edition::E1,
        removed: Some(Edition::E1),
        replacement: None,
        code: DROPPED,
        note: "write `T?`",
    },
];

#[test]
fn a_deprecated_word_is_a_struck_through_warning_with_its_fix() {
    let source = "struct S {\n    a: u8\n    u8_count: u16\n}\n";
    let found = edition_diagnostics(source, Edition::E1, &TABLE[..1]);
    assert_eq!(found.len(), 1, "{found:#?}");
    let d = &found[0];
    assert_eq!(d.severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(d.tags, Some(vec![DiagnosticTag::DEPRECATED]));
    assert_eq!(
        d.code,
        Some(NumberOrString::String("deprecation::u8".into()))
    );
    assert_eq!(covered(source, d), "u8");
    assert!(
        d.message.contains("`byte` says what it is"),
        "{}",
        d.message
    );
    assert_eq!(fix_of(d)["title"], "Replace `u8` with `byte`");
    assert_eq!(fix_of(d)["edits"][0]["newText"], "byte");
}

#[test]
fn a_removed_word_is_an_error_without_a_fix() {
    let source = "struct S {\n    optional a: u16\n}\n";
    let found = edition_diagnostics(source, Edition::E1, &TABLE[1..]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        found[0].code,
        Some(NumberOrString::String("edition::removed".into()))
    );
    assert_eq!(found[0].tags, None);
    assert_eq!(found[0].data, None);
}

#[test]
fn the_language_deprecates_nothing_in_a_project_yet() {
    let files: Vec<(Url, String)> = [
        (
            "file:///pkg/src/a.ids",
            "struct S {\n    optional a: u8\n}\n",
        ),
        (
            "file:///pkg/config.idp",
            "congregation app\nspecification_version = 1\n",
        ),
    ]
    .iter()
    .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
    .collect();
    let project = Project::new(files.iter());
    let messages: Vec<String> = project_diagnostics(&project, 0)
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert!(messages.is_empty(), "{messages:?}");
}

#[test]
fn a_projects_edition_comes_from_its_manifest() {
    let files: Vec<(Url, String)> = vec![
        (
            Url::parse("file:///pkg/src/a.ids").unwrap(),
            "struct S {}\n".into(),
        ),
        (
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n".into(),
        ),
    ];
    assert_eq!(Project::new(files.iter()).edition, Edition::E1);
    // None named, or none known: the newest, as core reads it.
    assert_eq!(
        crate::project::manifest::declared_edition("congregation app\n"),
        Edition::LATEST
    );
}
