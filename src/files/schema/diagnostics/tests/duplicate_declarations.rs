//! The duplicate-declaration error used to land at 0:0 - `FrozenUnit::Error`
//! carried no span, so the editor had nothing to point at and fell back to
//! the top of the file. Core now spans both declarations; these cover the
//! narrowing from core's declaration-wide spans down to the two names.

use super::*;
use crate::test_support::{diagnostics_in, project_diagnostics};
use lsp_types::NumberOrString;

/// The screenshot's file: a struct, an error and a settings preset all
/// called `Test`.
const THREE_TESTS: &str = "struct Test {\n    a: string\n}\n\n\
                           error Test {\n    message = \"\"\n}\n\n\
                           /// Restricting some stuff\n\
                           settings Test {\n    validators.allowed = true\n}\n";

/// The range `source` quotes for an LSP range.
fn quoted<'a>(source: &'a str, range: &lsp_types::Range) -> &'a str {
    let start = crate::text::position_to_offset(source, range.start).unwrap();
    let end = crate::text::position_to_offset(source, range.end).unwrap();
    &source[start..end]
}

#[test]
fn both_colliding_names_are_underlined_and_nothing_else() {
    let found = diagnostics_in(THREE_TESTS);
    assert_eq!(found.len(), 2, "one error, one linked hint: {found:?}");

    let error = found
        .iter()
        .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        .unwrap();
    let hint = found
        .iter()
        .find(|d| d.severity == Some(DiagnosticSeverity::HINT))
        .unwrap();

    // Both land on the name, not on the whole declaration and not at 0:0.
    assert_eq!(quoted(THREE_TESTS, &error.range), "Test");
    assert_eq!(quoted(THREE_TESTS, &hint.range), "Test");
    assert_ne!(error.range, hint.range, "two different declarations");
    assert_eq!(error.range.start.line, 4, "the error, which collided");
    assert_eq!(hint.range.start.line, 0, "the struct, which held the name");

    // And they point at each other.
    assert_eq!(
        error.related_information.as_ref().unwrap()[0]
            .location
            .range,
        hint.range,
    );
    assert_eq!(
        hint.related_information.as_ref().unwrap()[0].location.range,
        error.range,
    );
    assert_eq!(
        error.code,
        Some(NumberOrString::String(DUPLICATE_DECLARATION.to_string()))
    );

    // The hint sends you to the duplicate, not to a settings entry -
    // that wording was true of the only two-site diagnostic there was
    // when it was written.
    assert!(
        hint.message.ends_with("see the error at the duplicate"),
        "{}",
        hint.message
    );
}

/// A `settings` preset shares no namespace with a declaration, so the
/// third `Test` in the file is not part of the collision.
#[test]
fn the_settings_preset_is_left_alone() {
    for d in diagnostics_in(THREE_TESTS) {
        assert!(
            d.range.start.line < 9,
            "the settings block was flagged: {d:?}"
        );
    }
}

#[test]
fn the_message_names_the_kinds() {
    let found = diagnostics_in(THREE_TESTS);
    let error = found
        .iter()
        .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        .unwrap();
    // Qualified by the schema's own namespace: it's a `test.ids`.
    assert!(
        error.message.contains("error 'test::Test'"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("rename this error"),
        "{}",
        error.message
    );
    assert_eq!(
        error.related_information.as_ref().unwrap()[0].message,
        "struct 'test::Test' declared here",
    );
}

/// A duplicate `settings` block gets the same two-site treatment, and
/// the same narrowing.
#[test]
fn a_duplicate_settings_block_underlines_both_names() {
    let source = "settings Strict {\n    validators.allowed = true\n}\n\n\
                  settings Strict {\n    validators.allowed = false\n}\n";
    let found = diagnostics_in(source);
    let error = found
        .iter()
        .find(|d| d.code == Some(NumberOrString::String(DUPLICATE_BLOCK.to_string())))
        .expect("a duplicate block is reported");
    assert_eq!(quoted(source, &error.range), "Strict");
    let hint = error.related_information.as_ref().unwrap();
    assert_eq!(quoted(source, &hint[0].location.range), "Strict");
    assert_ne!(error.range, hint[0].location.range);
}

/// A schema namespace is `src`-relative and package-name-free
/// throughout (see `imports::namespace_of`), so `src/chat.ids` in
/// package `app` is `chat` - the same string `comline package build` puts in
/// the schema's own `FrozenUnit::Namespace`, and the same one you'd
/// write in a `use`.
#[test]
fn a_known_namespace_qualifies_the_name() {
    use crate::project::source::SourceFile;
    let chat = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [SourceFile::local(
        Url::parse("file:///pkg/config.idp").unwrap(),
        "congregation app\nspecification_version = 1\n".to_string(),
    )];
    let project = Project::with_active(&chat, THREE_TESTS, &others);
    let doc = project.index_of(&chat).unwrap();

    let found = project_diagnostics(&project, doc);
    let error = found
        .iter()
        .find(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        .unwrap();
    assert!(error.message.contains("'chat::Test'"), "{}", error.message);
}
