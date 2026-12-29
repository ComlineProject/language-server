//! What core's validation pass, the package's settings and its imports say of a
//! schema, as the editor shows it.

use super::*;
use crate::test_support::{diagnostics_in, project_diagnostics};
use lsp_types::{DiagnosticTag, NumberOrString};

#[test]
fn validation_flags_an_undefined_type_reference() {
    let d = diagnostics_in("struct Order {\n    buyer: Customer\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.to_lowercase().contains("customer")),
        "expected an undefined-type diagnostic mentioning `Customer`, got {d:?}"
    );
}

#[test]
fn validation_flags_a_duplicate_declaration() {
    let d =
        diagnostics_in("struct User {\n    a: string\n}\nstruct User {\n    b: string\n}\n");
    assert!(
        d.iter()
            .any(|x| x.message.to_lowercase().contains("duplicate")),
        "expected a duplicate-definition diagnostic, got {d:?}"
    );
}

/// The text a diagnostic's range covers.
fn covered<'s>(source: &'s str, d: &Diagnostic) -> &'s str {
    let offset = |p: lsp_types::Position| {
        source
            .lines()
            .take(p.line as usize)
            .map(|l| l.len() + 1)
            .sum::<usize>()
            + p.character as usize
    };
    &source[offset(d.range.start)..offset(d.range.end)]
}

#[test]
fn a_validator_that_checks_nothing_warns_at_its_name() {
    let source = "validator Positive for u8 {\n    floor: u8 = 0\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
    assert!(
        d[0].message
            .starts_with("validator 'Positive' checks nothing"),
        "{d:?}"
    );
    assert_eq!(covered(source, &d[0]), "Positive");
}

#[test]
fn an_empty_validate_block_warns_at_the_block() {
    let source = "validator Positive for u8 {\n    validate {\n    }\n}\n";
    let d = diagnostics_in(source);
    let warning = d
        .iter()
        .find(|x| x.severity == Some(DiagnosticSeverity::WARNING))
        .expect("the warning");
    assert!(warning.message.contains("no `assert`"), "{d:?}");
    assert!(covered(source, warning).starts_with("validate {"), "{d:?}");
    let hint = d
        .iter()
        .find(|x| x.severity == Some(DiagnosticSeverity::HINT))
        .expect("the hint");
    assert_eq!(covered(source, hint), "Positive");
    assert!(hint.message.contains("`validate` block"), "{d:?}");
}

#[test]
fn a_placeholder_in_a_plain_message_warns_at_the_message() {
    let source = "validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, \"{value.name} is empty\")\n    }\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String(MESSAGE_NOT_INTERPOLATED.into()))
    );
    assert_eq!(covered(source, &d[0]), "\"{value.name} is empty\"");
    assert!(diagnostics_in(&source.replace(", \"{", ", f\"{")).is_empty());
}

#[test]
fn an_unused_validator_property_warns_at_the_property() {
    let source = "validator Bounds for u32 {\n    min: u32 = 0\n    max: u32 = 9\n    validate {\n        assert(value >= params.min, \"low\")\n    }\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(covered(source, &d[0]), "max: u32 = 9");
}

#[test]
fn a_bad_reference_in_validate_is_shown_at_the_validators_name() {
    // It had no span, so the editor put it at the top of the file.
    let source = "struct S {\n    a: u8\n}\n\nvalidator Short for string {\n    validate {\n        assert(value.length <= params.mx, \"long\")\n    }\n}\n";
    let d = diagnostics_in(source);
    let e = d
        .iter()
        .find(|x| x.message.contains("params.mx"))
        .expect("the error");
    assert_eq!(covered(source, e), "Short");
}

#[test]
fn a_well_formed_schema_has_no_diagnostics() {
    let d = diagnostics_in("struct Item {\n    id: u64\n}\n\nstruct Cart {\n    items: Item[]\n}\n");
    assert!(d.is_empty(), "expected no diagnostics, got {d:?}");
}

fn messages(source: &str) -> Vec<String> {
    diagnostics_in(source).into_iter().map(|d| d.message).collect()
}

#[test]
fn an_unrecognised_settings_key_is_reported_in_the_editor() {
    // The editor ran none of the `settings` block's own checks, so a
    // typo here produced no diagnostic at all - the key just silently
    // did nothing.
    let found = messages(
        "struct Message {\n    body: string\n}\n\n\
         settings {\n    annotations.envelope.alowed = true\n}\n",
    );
    assert!(
        found
            .iter()
            .any(|m| m.contains("annotations.envelope.allowed")),
        "expected a suggestion: {found:?}"
    );
}

#[test]
fn a_conflicting_settings_key_is_reported_in_the_editor() {
    // `settings::conflict` had never surfaced in the editor either.
    let found = messages(
        "struct Message {\n    body: string\n}\n\n\
         settings {\n    validators.allowed = true\n    validators.allowed = false\n}\n",
    );
    assert!(!found.is_empty(), "a conflicting key should be reported");
}

#[test]
fn an_open_namespace_settings_key_is_still_not_reported() {
    // The flip side: `settings` stays open outside the groups core
    // owns, so an unrecognised *top-level* key must stay quiet.
    let found = messages(
        "struct Message {\n    body: string\n}\n\n\
         settings {\n    forbid_indexing = true\n}\n",
    );
    assert!(
        found.is_empty(),
        "an open-namespace key must not be flagged: {found:?}"
    );
}

#[test]
fn malformed_settings_value_produces_an_error_at_origin_and_a_hint_at_usage() {
    // Same reproduction as `comline-core`'s own end-to-end test for
    // this (`core::schema::ir::compiler::settings::enforcement::
    // malformed_settings_value_from_real_parsed_source_points_at_its_
    // true_origin`), but through the real LSP diagnostic-building path
    // - confirms `uri`/`related_information`/the `HINT` diagnostic
    // actually reach the editor, not just that `comline-core`'s
    // `Diagnostic.secondary` field is populated correctly.
    let source = "validator StringBounds for string {\n    min_chars: u32\n    max_chars: u32\n}\n\nstruct Message {\n    @validators = [StringBounds(min_chars=3, max_chars=10)]\n    message: string\n}\n\nsettings {\n    validators.allowed = Tru\n}\n";
    let d = diagnostics_in(source);

    let errors: Vec<_> = d
        .iter()
        .filter(|x| x.severity == Some(DiagnosticSeverity::ERROR))
        .collect();
    let hints: Vec<_> = d
        .iter()
        .filter(|x| x.severity == Some(DiagnosticSeverity::HINT))
        .collect();
    assert_eq!(errors.len(), 1, "{d:?}");
    assert_eq!(hints.len(), 1, "{d:?}");

    let error = errors[0];
    assert!(error.message.contains("must be a boolean"), "{error:?}");
    assert!(
        error.related_information.is_some(),
        "error should link to the usage site: {error:?}"
    );
    assert_eq!(
        error.code,
        Some(NumberOrString::String(
            "settings::malformed-value".to_string()
        )),
        "{error:?}"
    );

    let hint = hints[0];
    assert!(
        hint.related_information.is_some(),
        "hint should link back to the real error: {hint:?}"
    );
    assert_eq!(
        hint.code, error.code,
        "the hint should share the error's own code: {hint:?}"
    );

    // The settings block is textually after the struct, so its origin
    // span's line must be later than the usage site's - the mix-up
    // this whole change fixes would otherwise put the error where the
    // hint is and vice versa.
    assert!(
        error.range.start.line > hint.range.start.line,
        "the error should land on the settings entry, after the usage site in this source: {d:?}"
    );
}

#[test]
fn forbidden_by_false_is_still_exactly_one_error_diagnostic_with_no_hint() {
    // The sibling case: a correctly-written `= false` forbidding this
    // usage must stay exactly as it was before this change - one error,
    // at the usage site, no secondary `HINT` diagnostic.
    let source = "validator StringBounds for string {\n    min_chars: u32\n    max_chars: u32\n    validate {\n        assert(value.length >= params.min_chars and value.length <= params.max_chars, \"x\")\n    }\n}\n\nstruct Message {\n    @validators = [StringBounds(min_chars=3, max_chars=10)]\n    message: string\n}\n\nsettings {\n    validators.allowed = false\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String("settings::forbidden".to_string())),
        "{:?}",
        d[0]
    );
}

/// The three throws diagnostics core#93 added. This module forwards core's
/// diagnostics generically rather than naming each one, so nothing here
/// had to change for them to reach the editor — which is exactly why it is
/// worth pinning: a future change to that forwarding would silently drop
/// them, with no other test noticing.
#[test]
fn a_bad_throws_clause_reaches_the_editor() {
    for (source, code, needle) in [
        (
            "protocol P {\n    function get(u64) -> string ! Nope;\n}\n",
            "reference::not-in-scope",
            "'Nope' is not in scope",
        ),
        (
            "struct Thing {\n    id: u64\n}\nprotocol P {\n    function get(u64) -> string ! Thing;\n}\n",
            "validation::throw-not-an-error",
            "'Thing' is a struct",
        ),
        (
            "error Denied {\n    message = \"no\"\n}\nprotocol P {\n    function get(u64) -> string ! Denied, Denied;\n}\n",
            "validation::duplicate-throw",
            "more than once",
        ),
    ] {
        let d = diagnostics_in(source);
        let [found] = &d[..] else {
            panic!("expected {code}, once, got {d:?}");
        };
        assert_eq!(found.code, Some(NumberOrString::String(code.to_string())));
        assert_eq!(found.severity, Some(DiagnosticSeverity::ERROR), "{found:?}");
        assert!(found.message.contains(needle), "{found:?}");
        // The help core attaches is the actionable half; this module's
        // other conversion once dropped it, so check it survives.
        assert!(found.message.contains(" — "), "no context/help: {found:?}");
        // Spanned at the function, not the whole file.
        assert!(found.range.end.line > 0 || found.range.end.character > 0, "{found:?}");
    }
}

/// What a build refuses before it validates a schema, each once: a name
/// that isn't in scope is said of the name, not of what it is in as well,
/// and a duplicate with both its places.
#[test]
fn how_a_schema_is_written_is_checked_as_a_build_does() {
    for (source, code) in [
        (
            "struct S {\n    x: char[max 0]\n}\n",
            "bounds::size-not-positive",
        ),
        ("struct S {\n    x: u8[0]\n}\n", "bounds::size-not-positive"),
        (
            "struct S {\n    x: char[max 99999999999]\n}\n",
            "bounds::size-too-large",
        ),
        (
            "const N: s32 = 4\n\nstruct S {\n    x: char[max N]\n}\n",
            "bounds::size-not-a-constant",
        ),
        (
            "type T = char[max 9]\n\nstruct S {\n    x: T[max 4]\n}\n",
            "bounds::alias-suffix",
        ),
        ("type A = B\ntype B = A\n", "alias::cycle"),
        (
            "@deprecated\n@deprecated = \"why\"\nstruct S {\n    x: u32\n}\n",
            "annotations::written-twice",
        ),
        (
            "@max_depth = 3(n = 4)\nstruct S {\n    x: u32\n}\n",
            "annotations::both-forms",
        ),
        (
            "protocol P {\n    @timout_ms = 5\n    function f();\n}\n",
            "annotations::unknown",
        ),
        (
            "@timeout_ms = 5\nstruct S {\n    x: u32\n}\n",
            "annotations::misplaced",
        ),
        (
            "protocol P {\n    @timeout_ms = 0\n    function f();\n}\n",
            "validation::annotation-value-mismatch",
        ),
        (
            "struct S {\n    x: char[max Nope]\n}\n",
            "reference::not-in-scope",
        ),
        ("type A = Nope\n", "reference::not-in-scope"),
        (
            "type A = u32\ntype A = u64\n",
            "validation::duplicate-declaration",
        ),
    ] {
        let mut errors = diagnostics_in(source);
        errors.retain(|d| d.severity == Some(DiagnosticSeverity::ERROR));
        let codes: Vec<_> = errors.iter().map(|d| d.code.clone()).collect();
        let expected = NumberOrString::String(code.to_string());
        assert_eq!(codes, vec![Some(expected)], "{source}{errors:?}");
    }
}

/// Core spans an annotation's error over all it is written on; the editor
/// shows it at the name.
#[test]
fn an_unknown_or_misplaced_annotation_is_shown_at_the_name() {
    for (source, line, name) in [
        ("@whatever\nstruct Sample {\n    x: u32\n}\n", 1, 7..13),
        ("@timeout_ms = 5\nstruct Sample {\n    x: u32\n}\n", 1, 7..13),
    ] {
        let d = diagnostics_in(source);
        assert_eq!(d.len(), 1, "{d:?}");
        let range = d[0].range;
        assert_eq!((range.start.line, range.end.line), (line, line), "{d:?}");
        assert_eq!(range.start.character..range.end.character, name, "{d:?}");
    }
}

/// `! A, B` is valid now, so it must not be reported as anything.
#[test]
fn several_declared_throws_are_clean() {
    let source = "error NotFound {\n    message = \"gone\"\n}\n\
                  error Denied {\n    message = \"no\"\n}\n\
                  protocol P {\n    function get(u64) -> string ! Denied, NotFound;\n}\n";
    assert!(diagnostics_in(source).is_empty(), "{:?}", diagnostics_in(source));
}

#[test]
fn deprecated_struct_usage_is_a_warning_with_a_deprecated_tag() {
    // The first diagnostic in this codebase that isn't `Severity::Error`
    // - confirms `lsp_severity`'s non-Error branches and the
    // `DiagnosticTag::DEPRECATED` strikethrough actually reach the LSP
    // diagnostic, not just that `comline-core`'s own `Severity::Warning`
    // is correct in isolation.
    let source = "@deprecated = \"use NewAuthor instead\"\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].severity,
        Some(DiagnosticSeverity::WARNING),
        "{:?}",
        d[0]
    );
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String(
            "validation::deprecated-type-usage".to_string()
        )),
        "{:?}",
        d[0]
    );
    assert_eq!(
        d[0].tags,
        Some(vec![DiagnosticTag::DEPRECATED]),
        "{:?}",
        d[0]
    );
    assert!(d[0].message.contains("use NewAuthor instead"), "{:?}", d[0]);
}

#[test]
fn settings_allow_suppresses_the_deprecation_warning_entirely() {
    let source = "@deprecated\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n\nsettings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"allow\"\n}\n";
    let d = diagnostics_in(source);
    assert!(d.is_empty(), "{d:?}");
}

#[test]
fn settings_error_escalates_the_deprecation_warning_to_a_real_lsp_error() {
    let source = "@deprecated\nstruct Author {\n    name: string\n}\n\nstruct Post {\n    author: Author\n}\n\nsettings {\n    diagnostics.\"validation::deprecated-type-usage\".level = \"error\"\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR), "{:?}", d[0]);
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String(
            "validation::deprecated-type-usage".to_string()
        )),
        "{:?}",
        d[0]
    );
}

fn project_messages(files: &[(&str, &str)]) -> Vec<(String, Option<NumberOrString>, u32, u32)> {
    let files: Vec<(Url, String)> = files
        .iter()
        .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
        .collect();
    let project = Project::new(files.iter());
    project_diagnostics(&project, 0)
        .into_iter()
        .map(|d| {
            (
                d.message,
                d.code,
                d.range.start.line,
                d.range.start.character,
            )
        })
        .collect()
}

/// An unknown validator is underlined where it's named, not across the
/// whole alias it's on.
#[test]
fn an_unknown_validator_is_underlined_at_its_name() {
    let messages = project_messages(&[(
        "file:///pkg/src/api.ids",
        "@validators = [Pos]\ntype FixedNum = string\n",
    )]);
    assert_eq!(messages.len(), 1, "{messages:?}");
    let (message, _, line, character) = &messages[0];
    assert!(message.starts_with("'Pos' is not in scope"), "{message}");
    assert_eq!((*line, *character), (0, 15));
}

/// An imported validator's arguments are checked in the editor, against
/// the declaration its `use` brings in - as `comline package build` does.
#[test]
fn an_imported_validators_arguments_are_checked() {
    let rules = (
        "file:///pkg/src/rules.ids",
        "validator AtLeast for u32 {\n    min: u32\n    validate {\n        \
                  assert(value >= params.min, f\"{value.name}\")\n    }\n}\n",
    );
    let messages = |call: &str| -> Vec<String> {
        let api = format!(
            "use package::rules::AtLeast\n\nstruct S {{\n    @validators = [{call}]\n    n: u32\n}}\n"
        );
        project_messages(&[("file:///pkg/src/api.ids", &api), rules])
            .into_iter()
            .map(|m| m.0)
            .collect()
    };
    let only = |call: &str, expected: &str| {
        let got = messages(call);
        assert!(
            got.len() == 1 && got[0].starts_with(expected),
            "{call}: {got:?}"
        );
    };
    only("AtLeast", "validator 'AtLeast' is missing argument 'min'");
    only(
        "AtLeast(mni = 1)",
        "validator 'AtLeast' has no argument 'mni' - did you mean 'min'?",
    );
    assert!(messages("AtLeast(min = 1)").is_empty());
}

const TYPES: (&str, &str) = (
    "file:///pkg/src/types.ids",
    "struct Message {\n    text: string\n}\n",
);

/// A validator and an alias from another file: the editor checks the
/// field against the validator's `for` the way `comline package build` does,
/// resolving the alias first - core alone would skip both as imported.
#[test]
fn an_imported_validator_is_checked_against_the_field_type() {
    const RULES: (&str, &str) = (
        "file:///pkg/src/rules.ids",
        "type Count = u32\ntype Name = string\n\n\
         validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, f\"{value.name} is empty\")\n    }\n}\n",
    );
    let bad = project_messages(&[
        ("file:///pkg/src/api.ids", "use package::rules::{Count, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    n: Count\n}\n"),
        RULES,
    ]);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(
        bad[0].0,
        "validator 'NonEmpty' applies to `string`, not `Count` (`u32`) — Struct 'S', field 'n'"
    );
    assert_eq!(
        bad[0].1,
        Some(NumberOrString::String(
            "validation::validator-target-mismatch".to_string()
        ))
    );

    let ok = project_messages(&[
        ("file:///pkg/src/api.ids", "use package::rules::{Name, NonEmpty}\n\nstruct S {\n    @validators = [NonEmpty()]\n    n: Name\n}\n"),
        RULES,
    ]);
    assert!(ok.is_empty(), "{ok:?}");
}

const DATALESS: &str = "validation::array-of-dataless-type";

fn dataless(messages: &[(String, Option<NumberOrString>, u32, u32)]) -> Vec<&str> {
    messages
        .iter()
        .filter(|m| m.1 == Some(NumberOrString::String(DATALESS.to_string())))
        .map(|m| m.0.as_str())
        .collect()
}

/// An array of a type with no data is refused in the file declaring it.
#[test]
fn an_array_of_a_local_dataless_type_is_an_error() {
    let source = "struct Empty {}\n\nstruct Batch {\n    items: Empty[]\n}\n";
    let d = diagnostics_in(source);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0].severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String(DATALESS.to_string()))
    );
    assert!(
        d[0].message
            .starts_with("an array of `Empty` carries only its length"),
        "{d:?}"
    );
    assert!(diagnostics_in(&source.replace("{}", "{\n    n: u8\n}")).is_empty());
}

/// The same for a type another file declares: the editor asks that file,
/// following its own `use`s on, as `comline package build` does - core alone
/// would take the imported name to carry data.
#[test]
fn an_array_of_an_imported_dataless_type_is_an_error() {
    const API: (&str, &str) = (
        "file:///pkg/src/api.ids",
        "use package::shapes::Empty\n\nstruct Batch {\n    items: Empty[]\n}\n",
    );
    let messages = |shapes: &str, more: &str| {
        project_messages(&[
            API,
            ("file:///pkg/src/shapes.ids", shapes),
            ("file:///pkg/src/more.ids", more),
        ])
    };

    let bad = messages("struct Empty {}\n", "");
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(
        dataless(&bad),
        ["an array of `Empty` carries only its length: `Empty` has no data, so each element \
          would take no bytes — Struct 'Batch', field 'items' — give `Empty` a field, or use a \
          count (`u32`) instead"]
    );
    assert_eq!((bad[0].2, bad[0].3), (3, 4), "at the field");

    // Through an alias and on into a third file.
    let through = messages(
        "use package::more::Nothing\n\ntype Empty = Nothing[2]\n",
        "struct Nothing {\n    unit: ()\n}\n",
    );
    assert_eq!(dataless(&through).len(), 1, "{through:?}");

    // Data anywhere along the way: an optional field, a field of the
    // third file's type, a dynamic array.
    assert!(messages("struct Empty {\n    note?: ()\n}\n", "").is_empty());
    assert!(messages(
        "use package::more::Nothing\n\nstruct Empty {\n    n: Nothing\n}\n",
        "struct Nothing {\n    n: u8\n}\n"
    )
    .is_empty());
    assert!(messages("type Empty = ()[]\n", "").is_empty());
}

/// A data-less type the file never imports is a missing `use` and
/// nothing more: the editor doesn't look in a file the schema doesn't
/// import, even where that file would say "no data".
#[test]
fn an_unimported_dataless_type_is_only_a_missing_use() {
    let messages = project_messages(&[
        (
            "file:///pkg/src/api.ids",
            "struct Batch {\n    items: Empty[]\n}\n",
        ),
        ("file:///pkg/src/shapes.ids", "struct Empty {}\n"),
    ]);
    assert!(dataless(&messages).is_empty(), "{messages:?}");
    assert!(
        messages
            .iter()
            .any(|m| m.1 == Some(NumberOrString::String("reference::not-in-scope".to_string()))),
        "{messages:?}"
    );

    // Nor does an imported type's own unimported name reach further.
    let messages = project_messages(&[
        (
            "file:///pkg/src/api.ids",
            "use package::shapes::Empty\n\nstruct Batch {\n    items: Empty[]\n}\n",
        ),
        (
            "file:///pkg/src/shapes.ids",
            "struct Empty {\n    n: Nothing\n}\n",
        ),
        ("file:///pkg/src/more.ids", "struct Nothing {}\n"),
    ]);
    assert!(dataless(&messages).is_empty(), "{messages:?}");
}

const BOUNDS: (&str, &str) = (
    "file:///pkg/src/rules.ids",
    "validator Bounds for string {\n    validate {\n        assert(value.length > 0, f\"{value.name} is empty\")\n    }\n}\n\
     type Name = string\n",
);

/// A validator declared in another file but never imported is a missing
/// `use` - and only that. Finding it project-wide anyway once also checked
/// its `for` against the alias, an error about a declaration not in scope.
#[test]
fn a_validator_the_file_never_imports_is_unknown_and_nothing_more() {
    let messages: Vec<String> = project_messages(&[
        (
            "file:///pkg/src/api.ids",
            "@validators = [Bounds()]\ntype FixedNum = u8[2]\n",
        ),
        BOUNDS,
    ])
    .into_iter()
    .map(|m| m.0)
    .collect();
    assert_eq!(
        messages,
        [
            "'Bounds' is not in scope — 'Bounds' is declared in `package::rules`: \
             add `use package::rules::Bounds`, or write `package::rules::Bounds`"
        ]
    );

    // Imported, it's found - and then its target is what's wrong.
    let messages: Vec<String> = project_messages(&[
        (
            "file:///pkg/src/api.ids",
            "use package::rules::Bounds\n\n@validators = [Bounds()]\ntype FixedNum = u8[2]\n",
        ),
        BOUNDS,
    ])
    .into_iter()
    .map(|m| m.0)
    .collect();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with("validator 'Bounds' applies to `string`, not `u8[2]`"),
        "{messages:?}"
    );
}

/// The editor's own case: std's `StringBounds` is in the project (std's
/// files always are), but a file that doesn't `use` it doesn't have it.
#[test]
fn std_validators_are_only_in_scope_through_a_use() {
    let in_package = |text: &str| {
        let mut files = vec![crate::project::source::SourceFile::local(
            Url::parse("file:///pkg/src/none.ids").unwrap(),
            text.to_string(),
        )];
        files.extend(crate::project::stdlib::files(
            &crate::project::stdlib::root(),
        ));
        let project = Project::new(files.iter());
        project_diagnostics(&project, 0)
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
    };

    let unimported = in_package("@validators = [StringBounds()]\ntype FixedNum = u8[2]\n");
    assert_eq!(
        unimported,
        [
            "'StringBounds' is not in scope — 'StringBounds' is declared in `std::validators`: \
             add `use std::validators::StringBounds`, or write `std::validators::StringBounds`"
        ]
    );

    let imported = in_package(
        "use std::validators::StringBounds\n\n@validators = [StringBounds()]\ntype FixedNum = u8[2]\n",
    );
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert!(
        imported[0].starts_with("validator 'StringBounds' applies to `string`, not `u8[2]`"),
        "{imported:?}"
    );
}

/// An alias from another file, never imported, isn't resolved to judge a
/// validator on it - the unknown type is the one error.
#[test]
fn an_alias_the_file_never_imports_is_not_resolved() {
    let messages: Vec<String> = project_messages(&[
        (
            "file:///pkg/src/api.ids",
            "validator Positive for u32 {\n    validate {\n        assert(value > 0, f\"{value.name}\")\n    }\n}\n\
             struct S {\n    @validators = [Positive()]\n    n: Name\n}\n",
        ),
        BOUNDS,
    ])
    .into_iter()
    .map(|m| m.0)
    .collect();
    assert!(
        messages.iter().all(|m| !m.contains("applies to")),
        "{messages:?}"
    );
}

#[test]
fn use_forms_core_cannot_expand_alone_are_not_unknown_types() {
    // Each of these was reported as "Unknown type 'Message'" on its own.
    for source in [
        "use package::types::*\n\nstruct S {\n    m: Message\n}\n",
        "use package::types::{Message, Other}\n\nstruct S {\n    m: Message\n}\n",
        "use package::types\n\nstruct S {\n    m: types::Message\n}\n",
    ] {
        assert_eq!(messages(source), Vec::<String>::new(), "{source}");
    }
}

/// `use parent::*` used to be a raw parser error (core#65).
#[test]
fn a_bare_prefix_glob_or_list_is_not_a_syntax_error() {
    for header in [
        "use parent::*",
        "use self::*",
        "use package::{Message}",
        "use parent::{Message, Other}",
    ] {
        let source = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
        assert_eq!(messages(&source), Vec::<String>::new(), "{header}");
    }
}

#[test]
fn a_type_used_with_no_import_at_all_is_still_unknown_on_its_own() {
    assert_eq!(messages("struct S {\n    m: Message\n}\n").len(), 1);
}

#[test]
fn import_codes_use_the_namespaced_convention() {
    // Explicit value assertions (not just "the constant is referenced
    // correctly" via the tests below) so an accidental revert to the
    // old bare-string codes is actually caught.
    assert_eq!(UNRESOLVED_IMPORT, "import::unresolved");
    assert_eq!(UNVERIFIED_IMPORT, "import::unverified");
}

#[test]
fn a_type_another_file_declares_is_core_s_not_in_scope_not_an_unknown_type() {
    let found = project_messages(&[
        (
            "file:///pkg/src/chat.ids",
            "struct S {\n    m: Message\n}\n",
        ),
        TYPES,
    ]);
    assert_eq!(
        found,
        vec![(
            "'Message' is not in scope — 'Message' is declared in `package::types`: add `use package::types::Message`, or write `package::types::Message`".to_string(),
            Some(NumberOrString::String("reference::not-in-scope".to_string())),
            1,
            7
        )]
    );
}

#[test]
fn a_glob_of_a_project_file_is_expanded_with_what_it_declares() {
    let chat = "use package::types::*\n\nstruct S {\n    m: Message\n    n: Nope\n}\n";
    let found = project_messages(&[("file:///pkg/src/chat.ids", chat), TYPES]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].0.starts_with("'Nope' is not in scope"), "{found:?}");
}

#[test]
fn using_the_real_name_of_an_aliased_import_is_not_in_scope() {
    let chat = "use package::types::Message as Msg\n\nstruct S {\n    m: Message\n}\n";
    let found = project_messages(&[("file:///pkg/src/chat.ids", chat), TYPES]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].1,
        Some(NumberOrString::String("reference::not-in-scope".to_string()))
    );
    assert!(found[0].0.starts_with("'Message' is not in scope"), "{found:?}");
}

const MANIFEST_URI: &str = "file:///pkg/config.idp";

#[test]
fn a_package_forbidden_annotation_surfaces_as_a_live_diagnostic() {
    // `.idp` has no dotted-key sugar (that's `.ids`-only) - a nested
    // key needs real nested braces here.
    let manifest = "congregation pkg\nspecification_version = 1\n\
        settings = {\n    protocol = {\n        annotations = {\n            \
        envelope = {\n                allowed = false\n            }\n        }\n    }\n}\n";
    let chat = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping() -> string;\n}\n";

    let found =
        project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
    assert!(
        found.iter().any(|(msg, ..)| msg.contains("envelope")),
        "expected a forbidden-annotation diagnostic, got {found:?}"
    );
}

#[test]
fn editing_the_manifest_to_allow_it_clears_the_diagnostic() {
    let manifest = "congregation pkg\nspecification_version = 1\n\
        settings = {\n    protocol = {\n        annotations = {\n            \
        envelope = {\n                allowed = true\n            }\n        }\n    }\n}\n";
    let chat = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping() -> string;\n}\n";

    let found =
        project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
    assert!(
        !found.iter().any(|(msg, ..)| msg.contains("envelope")),
        "expected no forbidden-annotation diagnostic once the manifest allows it, got {found:?}"
    );
}

/// `@handshake`'s dictionary form: `comline.handshake@2`'s parameters are checked
/// as the build checks them, with core's sentence, where it's written.
#[test]
fn a_bad_handshake_parameter_is_reported_where_its_written() {
    let manifest = "congregation pkg\nspecification_version = 1\n";
    let good = "@handshake = { name = \"comline.handshake@2\", newer_consumer = refuse, exchange = \"symmetric\" }\n\
        protocol Chat {\n    function ping() -> char[max 16];\n}\n";
    let found =
        project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", good)]);
    assert!(found.is_empty(), "{found:?}");

    for (written, says) in [
        (
            "scope = bogus",
            "handshake `comline.handshake@2`'s `scope` can't be `bogus`",
        ),
        (
            "speed = fast",
            "`speed` isn't a parameter of handshake `comline.handshake@2`",
        ),
    ] {
        let chat = format!(
            "protocol Other {{\n    function a();\n}}\n\
             @handshake = {{ name = \"comline.handshake@2\", {written} }}\n\
             protocol Chat {{\n    function ping() -> string;\n}}\n"
        );
        let found = project_messages(&[
            (MANIFEST_URI, manifest),
            ("file:///pkg/src/chat.ids", &chat),
        ]);
        let hit = found.iter().find(|(msg, ..)| msg.contains(says));
        assert!(hit.is_some(), "{written}: {found:?}");
        assert_eq!(
            hit.unwrap().2,
            3,
            "{written}: on the `@handshake` line, {found:?}"
        );
    }

    let chat = "@handshake = { name = \"comline.handshake@1\", scope = package }\n\
        protocol Chat {\n    function ping() -> string;\n}\n";
    let found =
        project_messages(&[(MANIFEST_URI, manifest), ("file:///pkg/src/chat.ids", chat)]);
    assert!(
        found
            .iter()
            .any(|(msg, ..)| msg.contains("handshake `comline.handshake@1` takes no parameters")),
        "{found:?}"
    );
}

/// A manifest that allows `@envelope` and declares one namespaced
/// wire entry of each kind.
const ENCODINGS_MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\
    settings = {\n    protocol = {\n        annotations = {\n            \
    envelope = {\n                allowed = true\n            }\n        }\n    }\n}\n\
    wire = { declares = {\n    \"com.acme.frames@1\" = { kind = \"envelope\" profile = \"profiles/frames.json\" }\n    \
    \"com.acme.hello@1\" = { kind = \"handshake\" profile = \"profiles/hello.json\" }\n} }\n";

#[test]
fn a_declared_namespaced_envelope_and_handshake_are_accepted() {
    let chat = "@envelope = \"com.acme.frames@1\"\n@handshake = \"com.acme.hello@1\"\n\
        protocol Chat {\n    function ping() -> char[max 16];\n}\n";
    let found = project_messages(&[
        (MANIFEST_URI, ENCODINGS_MANIFEST),
        ("file:///pkg/src/chat.ids", chat),
    ]);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn an_undeclared_namespaced_envelope_is_still_an_error() {
    // Declared as a handshake, not an envelope; and one nothing declares.
    for written in ["com.acme.hello@1", "com.acme.nope@1"] {
        let chat = format!(
            "@envelope = \"{written}\"\nprotocol Chat {{\n    function ping() -> string;\n}}\n"
        );
        let found = project_messages(&[
            (MANIFEST_URI, ENCODINGS_MANIFEST),
            ("file:///pkg/src/chat.ids", &chat),
        ]);
        assert!(
            found
                .iter()
                .any(|(msg, ..)| msg.contains(&format!("envelope `{written}` isn't declared"))),
            "{found:?}"
        );
    }
}

#[test]
fn a_dependency_declares_wire_entries_too() {
    let dependency = crate::project::source::SourceFile::of_dependency(
        Url::parse("file:///deps/frames/config.idp").unwrap(),
        "congregation frames\nspecification_version = 1\n\
         wire = { declares = {\n    \"com.acme.frames@1\" = { kind = \"envelope\" profile = \"p.json\" }\n} }\n"
            .to_string(),
        "frames",
        vec!["frames".to_string()],
    );
    let files = [dependency];
    let project = Project::new(&files);
    assert_eq!(
        project.wire_entries,
        vec![(
            "com.acme.frames@1".to_string(),
            comline_core::wire::WireKind::Envelope
        )]
    );
}

#[test]
fn no_manifest_means_no_package_settings_to_enforce() {
    // No config.idp in view, so nothing can forbid anything.
    let found = project_messages(&[("file:///pkg/src/chat.ids", TYPES.1)]);
    assert!(found.is_empty(), "{found:?}");
}
