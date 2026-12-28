//! Quick fixes for a name declared twice. There were none at all before:
//! the only thing the editor said about a collision was the error itself.

use super::*;
use crate::core_diagnostics::generate_diagnostics;
use crate::project::source::SourceFile;
use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

const THREE_TESTS: &str = "struct Test {\n    a: string\n}\n\n\
                           error Test {\n    message = \"\"\n}\n\n\
                           /// Restricting some stuff\n\
                           settings Test {\n    validators.allowed = true\n}\n";

fn at(line: u32, character: u32) -> CodeActionParams {
    CodeActionParams {
        text_document: TextDocumentIdentifier { uri: uri() },
        range: Range::new(
            Position::new(line, character),
            Position::new(line, character),
        ),
        context: CodeActionContext {
            diagnostics: vec![],
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    }
}

fn uri() -> Url {
    Url::parse("file:///pkg/src/chat.ids").unwrap()
}

fn titles(source: &str, params: &CodeActionParams) -> Vec<String> {
    actions(source, params, &[])
        .into_iter()
        .map(|a| match a {
            CodeActionOrCommand::CodeAction(a) => a.title,
            other => panic!("expected a code action, got {other:?}"),
        })
        .collect()
}

fn actions(
    source: &str,
    params: &CodeActionParams,
    others: &[SourceFile],
) -> Vec<CodeActionOrCommand> {
    get_code_actions_with_project(source, &uri(), params, others)
}

fn only(source: &str, params: &CodeActionParams, title_contains: &str) -> CodeAction {
    actions(source, params, &[])
        .into_iter()
        .find_map(|a| match a {
            CodeActionOrCommand::CodeAction(a) if a.title.contains(title_contains) => Some(a),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no action matching {title_contains:?}"))
}

#[test]
fn each_colliding_declaration_gets_its_own_three() {
    // On the struct's name...
    assert_eq!(
        titles(THREE_TESTS, &at(0, 8)),
        vec![
            "Rename struct `Test` to `TestStruct`",
            "Rename struct `Test`\u{2026}",
            "Delete struct `Test`",
        ]
    );
    // ...and on the error's, naming that one instead.
    assert_eq!(
        titles(THREE_TESTS, &at(4, 7)),
        vec![
            "Rename error `Test` to `TestError`",
            "Rename error `Test`\u{2026}",
            "Delete error `Test`",
        ]
    );
}

/// The `settings Test` is in its own namespace and collides with
/// nothing, so it is not offered a way out of a problem it doesn't have.
#[test]
fn the_settings_preset_gets_nothing() {
    assert!(titles(THREE_TESTS, &at(9, 10)).is_empty());
}

#[test]
fn nothing_away_from_either_name() {
    assert!(
        titles(THREE_TESTS, &at(1, 6)).is_empty(),
        "inside the struct body"
    );
}

/// The applied rename is the real project-wide one, not a local edit:
/// a sibling file's use of the name moves with it.
#[test]
fn the_applied_rename_follows_references_across_files() {
    let others = [
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n".to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/other.ids").unwrap(),
            "use package::chat::Test\n\nstruct Holder {\n    t: Test\n}\n".to_string(),
        ),
    ];
    let action = actions(THREE_TESTS, &at(0, 8), &others)
        .into_iter()
        .find_map(|a| match a {
            CodeActionOrCommand::CodeAction(a) if a.title.contains("to `") => Some(a),
            _ => None,
        })
        .expect("an applied rename");

    let changes = action.edit.unwrap().changes.unwrap();
    let other = Url::parse("file:///pkg/src/other.ids").unwrap();
    assert_eq!(
        changes[&other].len(),
        2,
        "the `use` line and the field type"
    );
    assert!(changes[&other].iter().all(|e| e.new_text == "TestStruct"));
}

/// A suggested name that immediately collides with something else
/// would be a poor fix, so the obvious one is skipped when taken.
#[test]
fn the_suggested_name_steps_around_what_is_taken() {
    let source = "struct Test {\n    a: string\n}\n\n\
                  error Test {\n    message = \"\"\n}\n\n\
                  struct TestError {\n    b: string\n}\n";
    assert!(
        titles(source, &at(4, 7)).contains(&"Rename error `Test` to `TestError2`".to_string())
    );
}

/// The interactive one carries no edit - just the client's rename box,
/// opened on this name.
#[test]
fn the_interactive_rename_is_a_command_at_the_name() {
    let action = only(THREE_TESTS, &at(4, 7), "\u{2026}");
    assert!(action.edit.is_none());
    let command = action.command.expect("a client command");
    assert_eq!(command.command, "editor.action.rename");
    let arguments = command.arguments.unwrap();
    assert_eq!(arguments[0][1]["line"], 4);
    assert_eq!(arguments[0][1]["character"], 6, "the start of `Test`");
}

/// Delete takes the whole declaration - docstring, body, its own line
/// ending and one blank line after it - not just the name.
#[test]
fn delete_removes_the_declaration_and_tidies_up() {
    let action = only(THREE_TESTS, &at(4, 7), "Delete");
    let edit = action
        .edit
        .unwrap()
        .changes
        .unwrap()
        .into_values()
        .next()
        .unwrap()
        .remove(0);
    assert_eq!(edit.new_text, "");

    let start = crate::text::position_to_offset(THREE_TESTS, edit.range.start).unwrap();
    let end = crate::text::position_to_offset(THREE_TESTS, edit.range.end).unwrap();
    let mut after = THREE_TESTS.to_string();
    after.replace_range(start..end, "");
    assert_eq!(
        after,
        "struct Test {\n    a: string\n}\n\n\
         /// Restricting some stuff\n\
         settings Test {\n    validators.allowed = true\n}\n",
        "one blank line left between the survivors",
    );
}

/// A docstring belongs to the declaration it documents, so it goes with
/// it rather than being orphaned above the next one.
#[test]
fn delete_takes_the_docstring_with_it() {
    let source = "/// The first one.\nerror Test {\n    message = \"a\"\n}\n\n\
                  error Test {\n    message = \"b\"\n}\n";
    let action = only(source, &at(1, 7), "Delete");
    let edit = action
        .edit
        .unwrap()
        .changes
        .unwrap()
        .into_values()
        .next()
        .unwrap()
        .remove(0);

    let start = crate::text::position_to_offset(source, edit.range.start).unwrap();
    let end = crate::text::position_to_offset(source, edit.range.end).unwrap();
    let mut after = source.to_string();
    after.replace_range(start..end, "");
    assert_eq!(after, "error Test {\n    message = \"b\"\n}\n");
}

/// Two `settings` blocks of the same name *are* a collision - core
/// reports it as `settings::duplicate-block` - so they get the fixes too.
#[test]
fn duplicate_settings_presets_get_fixes() {
    let source = "settings Strict {\n    validators.allowed = true\n}\n\n\
                  settings Strict {\n    validators.allowed = false\n}\n";
    assert_eq!(
        titles(source, &at(4, 10)),
        vec![
            "Rename settings `Strict` to `StrictSettings`",
            "Rename settings `Strict`\u{2026}",
            "Delete settings `Strict`",
        ]
    );
}

#[test]
fn a_plain_message_with_placeholders_gets_an_f_string_fix() {
    let source = "validator NonEmpty for string {\n    validate {\n        assert(value.length > 0, \"{value.name} is empty\")\n    }\n}\n";
    let mut at = at(2, 40);
    at.context.diagnostics = crate::test_support::diagnostics_in(source);
    let fix = only(source, &at, "f-string");
    assert_eq!(fix.is_preferred, Some(true));
    let edit = &fix.edit.unwrap().changes.unwrap()[&uri()][0];
    assert_eq!(
        (edit.new_text.as_str(), edit.range.start, edit.range.end),
        ("f", Position::new(2, 33), Position::new(2, 33))
    );

    at.range = Range::new(Position::new(0, 0), Position::new(0, 0));
    assert!(titles(source, &at).iter().all(|t| !t.contains("f-string")));
}

#[test]
fn a_file_that_doesnt_parse_gets_the_fix_its_error_carries() {
    let source = "import package::types::User\n";
    let errors = crate::parser::parse(source).unwrap().errors;
    let mut at = at(0, 3);
    at.context.diagnostics = generate_diagnostics(source, &errors);
    let fix = only(source, &at, "Replace `import` with `use`");
    let edit = &fix.edit.unwrap().changes.unwrap()[&uri()][0];
    assert_eq!(
        (edit.new_text.as_str(), edit.range),
        ("use", Range::new(Position::new(0, 0), Position::new(0, 6)))
    );
}

/// Core's fixes, carried through the diagnostics' `data`, come back as
/// quick fixes that leave the source fixed (core#102).
mod core_fixes {
    use super::*;
    use crate::files::schema::diagnostics::edition_diagnostics;
    use crate::test_support::core_fixes::{apply, fixes};
    use comline_core::diagnostics::DiagnosticCode;
    use comline_core::edition::Edition;
    use comline_core::schema::idl::vocabulary::Deprecation;

    #[test]
    fn a_deprecated_word_is_replaced_by_its_quick_fix() {
        const TABLE: &[Deprecation] = &[Deprecation {
            word: "u8",
            since: Edition::E1,
            removed: None,
            replacement: Some("byte"),
            code: DiagnosticCode::warning("deprecation::u8"),
            note: "`byte` says what it is",
        }];
        let uri = Url::parse("file:///pkg/src/a.ids").unwrap();
        // Multi-byte text before it: the edit's range is in UTF-16.
        let source = "/// Größe\nstruct S {\n    a: u8\n    b: u8\n}\n";
        let actions = fixes(&uri, edition_diagnostics(source, Edition::E1, TABLE));
        assert_eq!(actions.len(), 2);
        assert_eq!(
            apply(source, &uri, &actions[1]),
            "/// Größe\nstruct S {\n    a: u8\n    b: byte\n}\n"
        );
    }
}
