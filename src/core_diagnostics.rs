//! Diagnostics as the editor shows them, whatever file they're about: core's, with
//! the fixes they carry, and this server's own.

use comline_core::diagnostics::{Fix, Severity};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, Diagnostic,
    DiagnosticSeverity, DiagnosticTag, NumberOrString, Range, TextEdit, Url,
};

use crate::edits::{file_edit, overlaps};
use crate::text::byte_range_to_lsp_range;

/// A diagnostic from this server: `range`, `severity`, `code` and `message`,
/// sourced `comline`. Anything more is set on top with `..`.
pub fn comline_diagnostic(
    range: Range,
    severity: DiagnosticSeverity,
    code: Option<&str>,
    message: String,
) -> Diagnostic {
    Diagnostic {
        range,
        severity: Some(severity),
        code: code.map(|code| NumberOrString::String(code.to_string())),
        source: Some("comline".to_string()),
        message,
        ..Default::default()
    }
}

/// The errors of a schema or `config.idp` that doesn't parse
/// ([`parser::parse`], [`parser::parse_idp`]), as the editor shows them.
///
/// [`parser::parse`]: crate::parser::parse
/// [`parser::parse_idp`]: crate::parser::parse_idp
pub fn generate_diagnostics(
    source: &str,
    errors: &[comline_core::diagnostics::Diagnostic],
) -> Vec<Diagnostic> {
    errors
        .iter()
        .map(|error| from_core(source, error))
        .collect()
}

/// The LSP tags a diagnostic's own code implies, if any - `DEPRECATED`
/// makes VS Code strike through the affected range, the standard editor
/// presentation for "this still works, but don't use it" (same as
/// rust-analyzer on a deprecated-item reference). Every other code keeps
/// `tags: None`.
pub(crate) fn lsp_tags(code_id: &str) -> Option<Vec<DiagnosticTag>> {
    match code_id {
        "validation::deprecated-type-usage" => Some(vec![DiagnosticTag::DEPRECATED]),
        // A keyword or primitive type an edition deprecates (core#102).
        id if id.starts_with("deprecation::") => Some(vec![DiagnosticTag::DEPRECATED]),
        _ => None,
    }
}

/// The key under an LSP diagnostic's `data` that a core [`Fix`] travels
/// in, already turned into LSP edits of the diagnostic's own document.
/// [`fix_actions`] offers it back as a quick fix, so any core diagnostic that
/// carries a fix gets one in the editor without either side knowing which
/// diagnostic it is.
pub const FIX_DATA: &str = "fix";

/// `diagnostic` with `fix` carried in its `data` (see [`FIX_DATA`]), the
/// fix's byte spans in `source` turned into LSP ranges. Whatever `data`
/// already holds is kept.
pub fn with_fix(mut diagnostic: Diagnostic, source: &str, fix: Option<&Fix>) -> Diagnostic {
    let Some(fix) = fix else {
        return diagnostic;
    };
    let edits: Vec<TextEdit> = fix
        .edits
        .iter()
        .map(|((start, end), text)| TextEdit {
            range: byte_range_to_lsp_range(source, *start, *end),
            new_text: text.clone(),
        })
        .collect();
    let value = serde_json::json!({ "title": fix.title, "edits": edits });
    match &mut diagnostic.data {
        Some(serde_json::Value::Object(map)) => {
            map.insert(FIX_DATA.to_string(), value);
        }
        _ => diagnostic.data = Some(serde_json::json!({ FIX_DATA: value })),
    }
    diagnostic
}

/// A core diagnostic as the editor shows it: its own severity (with any
/// project override), code, message and help, its span, the tags its code
/// implies, and its fix.
pub fn from_core(source: &str, diagnostic: &comline_core::diagnostics::Diagnostic) -> Diagnostic {
    let range = diagnostic
        .span
        .map(|(start, end)| byte_range_to_lsp_range(source, start, end))
        .unwrap_or_default();
    let message = match &diagnostic.help {
        // Some messages of core's already say it.
        Some(help) if !diagnostic.message.contains(help) => {
            format!("{} — {help}", diagnostic.message)
        }
        _ => diagnostic.message.clone(),
    };
    let message = with_notes(message, &diagnostic.notes);
    let lsp = Diagnostic {
        tags: lsp_tags(diagnostic.code.id),
        ..comline_diagnostic(
            range,
            lsp_severity(diagnostic.effective_severity()),
            Some(diagnostic.code.id),
            message,
        )
    };
    with_fix(lsp, source, diagnostic.fix.as_ref())
}

/// `message`, then core's `notes` (the chains behind a given-up guarantee,
/// core#314) one to a line: a note has no place of its own to point at, so it
/// is not related information, which needs a location, but text appended to
/// the message, as `comline package build` prints it after the help.
pub(crate) fn with_notes(message: String, notes: &[String]) -> String {
    if notes.is_empty() {
        return message;
    }
    format!("{message}\n{}", notes.join("\n"))
}

/// `comline_core::diagnostics::Severity` -> the matching LSP tier - direct
/// 1:1, no surprises (the two enums were designed to line up exactly).
pub(crate) fn lsp_severity(severity: Severity) -> DiagnosticSeverity {
    match severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Info => DiagnosticSeverity::INFORMATION,
        Severity::Hint => DiagnosticSeverity::HINT,
    }
}

/// The quick fix each diagnostic in range carries from core (a [`Fix`],
/// in its `data` under [`FIX_DATA`]): whatever the diagnostic, in a schema
/// or a `config.idp`. Core only attaches a fix that's safe to make without
/// asking, so each is the preferred one.
///
/// [`Fix`]: comline_core::diagnostics::Fix
pub fn fix_actions(uri: &Url, params: &CodeActionParams) -> Vec<CodeActionOrCommand> {
    params
        .context
        .diagnostics
        .iter()
        .filter(|d| overlaps(d.range, params.range))
        .filter_map(|d| {
            let fix = d.data.as_ref()?.get(FIX_DATA)?;
            let title = fix.get("title")?.as_str()?.to_string();
            let edits: Vec<TextEdit> = serde_json::from_value(fix.get("edits")?.clone()).ok()?;
            Some(CodeActionOrCommand::CodeAction(CodeAction {
                title,
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![d.clone()]),
                edit: Some(file_edit(uri, edits)),
                is_preferred: Some(true),
                ..Default::default()
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use comline_core::diagnostics::DiagnosticCode;

    use super::*;
    use crate::parser;
    use crate::test_support::core_fixes::fixes;

    #[test]
    fn test_generate_diagnostics_for_errors() {
        let source = r#"
struct User {
    name string
}
"#;
        let result = parser::parse(source).unwrap();
        assert!(!result.errors.is_empty());

        let diagnostics = generate_diagnostics(source, &result.errors);
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
    }

    #[test]
    fn test_no_diagnostics_for_valid_code() {
        let source = r#"
struct User {
    name: string
}
"#;
        let result = parser::parse(source).unwrap();
        assert!(result.errors.is_empty());

        let diagnostics = generate_diagnostics(source, &result.errors);
        assert!(diagnostics.is_empty());
    }

    // Message-wording cases below, from least to most nested. The actual
    // leaf-search logic (nested `FailedNode`s, empty-`FailedNode` fallback,
    // first-in-document-order tie-break) is `comline_core::diagnostics`'s
    // own responsibility now and has its own test suite there - these just
    // confirm `generate_diagnostics` wires its wording and range through
    // correctly, not re-derive that recursion's correctness here too.

    #[test]
    fn missing_required_token_names_it() {
        let source = "struct User {\n    name string\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics[0].message, "missing required token `:`");
    }

    #[test]
    fn nested_unexpected_token_names_it() {
        // `???` isn't a valid type, so this becomes a `FailedNode` wrapping
        // a single nested `UnexpectedToken("???")`.
        let source = "struct User {\n    name: ???\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics[0].message, "unexpected token `???`");
    }

    #[test]
    fn nested_unexpected_token_picks_the_first_in_document_order() {
        // Two sibling problems in one malformed block: a bad field type
        // (`int` with no leading `:`) followed by stray garbage (`$$$`).
        // Pins down that first-in-document-order (not "most severe" or
        // "last") is the intended, and actual, behavior. `int` is also one
        // of `comline-core`'s known mistakes, so its suggestion rides
        // along too - a real, not synthetic, case of it firing.
        let source = "struct User {\n    name int\n    $$$\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(
            diagnostics[0].message,
            "unexpected token `int` — use sized integer types like `u32`, `s32`, `u64`, etc."
        );
    }

    #[test]
    fn an_unclosed_struct_body_names_the_brace_not_a_generic_message() {
        // Input that cuts off mid-construct with an unclosed `{` used to
        // fall all the way back to a bare "unrecognized or incomplete
        // syntax", spanning the entry's own (often whole-file) range -
        // `find_unclosed_bracket` now catches this directly and names the
        // actual problem instead.
        let source = "struct User {\n    name: string\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(
            diagnostics[0].message,
            "unclosed `{` — add a matching `}` to close this block"
        );
    }

    #[test]
    fn an_arrow_with_no_type_names_the_missing_return_type() {
        // `-> ! E;` gives the parser nothing to name - just an empty error
        // node over the `->`. The editor gets one diagnostic, on the `->`,
        // saying what is missing instead of "unrecognized or incomplete".
        let source = "protocol P {\n    function greet(a: u8) -> ! E;\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0]
                .message
                .starts_with("missing return type after `->`"),
            "{}",
            diagnostics[0].message
        );
        assert_eq!(diagnostics[0].range.start, lsp_types::Position::new(1, 26));
        assert_eq!(diagnostics[0].range.end, lsp_types::Position::new(1, 28));
    }

    #[test]
    fn an_arrow_ending_a_block_replaces_the_whole_file_error() {
        // With the `->` right before the `}`, the parser's error spans the
        // whole file - that one is the same mistake, so it goes too.
        let source = "protocol P {\n    function greet(a: u8) ->\n}\n";
        let result = parser::parse(source).unwrap();
        let diagnostics = generate_diagnostics(source, &result.errors);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0]
            .message
            .starts_with("missing return type after `->`"));
    }

    #[test]
    fn a_known_mistake_surfaces_its_suggestion_in_the_message() {
        // `int` parses fine as an ordinary (if unknown) `Type::Named`
        // identifier - it's never actually the text of a real
        // `UnexpectedToken`, so this constructs one directly, same as
        // `comline-core`'s own equivalent test. What this confirms is that
        // `comline_core::diagnostics`'s suggestion for it reaches the
        // editor, appended to the message - before this convergence the LSP
        // had no suggestion logic at all.
        use rust_sitter::errors::{ParseError, ParseErrorReason};

        let error = ParseError {
            reason: ParseErrorReason::UnexpectedToken("int".to_string()),
            start: 0,
            end: 3,
        };
        let error = comline_core::diagnostics::from_parse_errors(&[error]);
        let diagnostics = generate_diagnostics("int", &[error]);
        assert_eq!(
            diagnostics[0].message,
            "unexpected token `int` — use sized integer types like `u32`, `s32`, `u64`, etc."
        );
    }

    #[test]
    fn idp_parse_errors_flow_through_generate_diagnostics() {
        let source = "congregation test\nspecification_version =\n";
        let errors = parser::parse_idp(source).unwrap_err();

        let diagnostics = generate_diagnostics(source, &errors);
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diagnostics[0].source, Some("comline".to_string()));
    }

    #[test]
    fn a_core_diagnostics_notes_follow_its_message() {
        let diagnostic = comline_core::diagnostics::Diagnostic::new(
            DiagnosticCode::error("bounds::unbounded"),
            "a value without a maximum",
        )
        .with_help("write `char[max N]`")
        .with_notes(vec![
            "`Orders` gives up `bounded_size` through 1 chain:".to_string(),
            "    app::api::Order.blob    `app`: NOT acknowledged".to_string(),
        ]);
        let lsp = from_core("", &diagnostic);
        assert_eq!(
            lsp.message,
            "a value without a maximum — write `char[max N]`\n\
             `Orders` gives up `bounded_size` through 1 chain:\n    \
             app::api::Order.blob    `app`: NOT acknowledged"
        );
        // With none, the message is what it was.
        let plain = comline_core::diagnostics::Diagnostic::new(
            DiagnosticCode::error("bounds::unbounded"),
            "a value without a maximum",
        );
        assert_eq!(from_core("", &plain).message, "a value without a maximum");
    }

    #[test]
    fn a_fix_keeps_what_data_already_holds() {
        let fix = Fix::replace("Do it", (0, 1), "x");
        let d = Diagnostic {
            data: Some(serde_json::json!({ "dependency": "dep" })),
            ..Default::default()
        };
        let d = with_fix(d, "ab", Some(&fix));
        let data = d.data.unwrap();
        assert_eq!(data["dependency"], "dep");
        assert_eq!(data[FIX_DATA]["title"], "Do it");
    }

    #[test]
    fn a_diagnostic_without_a_fix_offers_none() {
        let uri = Url::parse("file:///pkg/src/a.ids").unwrap();
        let plain = Diagnostic {
            data: Some(serde_json::json!({ "dependency": "dep" })),
            ..Default::default()
        };
        assert!(fixes(&uri, vec![plain, Diagnostic::default()]).is_empty());
    }
}
