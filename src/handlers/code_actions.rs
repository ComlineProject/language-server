// Code actions handler - provides quick fixes and refactorings

use crate::analysis::diagnostics::{
    DUPLICATE_BLOCK, DUPLICATE_DECLARATION, FIX_DATA, MESSAGE_NOT_INTERPOLATED, UNRESOLVED_IMPORT,
};
use crate::analysis::import_check;
use crate::analysis::imports::add_use_edit;
use crate::analysis::project::Project;
use crate::analysis::source::ProjectSource;
use crate::analysis::symbols::{Namespace, Symbol};
use crate::handlers::rename;
use crate::util::{byte_range_to_lsp_range, file_edit, position_to_offset};
use comline_core::schema::ir::compiler::references::NOT_IN_SCOPE;
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, Command, Diagnostic,
    NumberOrString, Range, SymbolKind, TextEdit, Url,
};
use serde_json::json;

/// Get code actions for a given range, with `other_files` (every other
/// file in the package, plus its dependencies' and its `config.idp`) as the
/// project: one "Add `use ...`" quick fix per file that declares a type or a
/// validator used in range without being imported, and a "Change to ..." fix
/// for an unresolved import's "did you mean".
pub fn get_code_actions_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    params: &CodeActionParams,
    other_files: &[S],
) -> Vec<CodeActionOrCommand> {
    let project = Project::with_active(uri, source, other_files);
    let Some(doc) = project.index_of(uri) else {
        // It doesn't parse: all there is to offer is what its errors carry.
        return fix_actions(uri, params);
    };

    let mut actions = Vec::new();
    let check = import_check::check(&project, doc);

    for unresolved in &check.unresolved {
        let Some(suggestion) = &unresolved.suggestion else {
            continue;
        };
        let range = byte_range_to_lsp_range(source, unresolved.range.0, unresolved.range.1);
        if !overlaps(range, params.range) {
            continue;
        }
        let written = &source[unresolved.range.0..unresolved.range.1];
        actions.push(CodeActionOrCommand::CodeAction(CodeAction {
            title: format!("Change `{written}` to `{suggestion}`"),
            kind: Some(CodeActionKind::QUICKFIX),
            diagnostics: matching_diagnostics(params, range, UNRESOLVED_IMPORT),
            edit: Some(file_edit(uri, vec![TextEdit {
                range,
                new_text: suggestion.clone(),
            }])),
            is_preferred: Some(true),
            ..Default::default()
        }));
    }

    for missing in check.missing {
        let range = byte_range_to_lsp_range(source, missing.range.0, missing.range.1);
        if !overlaps(range, params.range) {
            continue;
        }

        // Core's error carries the fix for the one schema that declares the
        // name; these are the fixes for each of several, and the other way to
        // write it.
        let diagnostics = matching_diagnostics(params, range, NOT_IN_SCOPE.id);

        // Imported here under an alias: it is that name that is in scope.
        if let Some(alias) = &missing.imported_as {
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Write `{alias}`"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: diagnostics.clone(),
                edit: Some(file_edit(
                    uri,
                    vec![TextEdit {
                        range,
                        new_text: alias.clone(),
                    }],
                )),
                is_preferred: Some(false),
                ..Default::default()
            }));
        }

        let only_one = missing.candidates.len() == 1;
        for candidate in &missing.candidates {
            let path = candidate.use_path(&missing.name);
            let edit = add_use_edit(source, &path);
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Add `use {path}`"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: diagnostics.clone(),
                edit: Some(file_edit(uri, vec![edit])),
                is_preferred: Some(only_one),
                ..Default::default()
            }));

            // Or, where a `use` here brought the schema in as a namespace
            // (`use package::types`), the name written through it.
            if let Some(written) = candidate.qualified(&missing.name) {
                actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                    title: format!("Write `{written}`"),
                    kind: Some(CodeActionKind::QUICKFIX),
                    diagnostics: diagnostics.clone(),
                    edit: Some(file_edit(
                        uri,
                        vec![TextEdit {
                            range,
                            new_text: written,
                        }],
                    )),
                    is_preferred: Some(false),
                    ..Default::default()
                }));
            }
        }
    }

    actions.extend(duplicate_name_actions(
        source,
        uri,
        params,
        &project,
        doc,
        other_files,
    ));
    actions.extend(f_string_actions(source, uri, params));
    // Core's own fix of a diagnostic is the same one an action above already
    // makes (core's "Add `use ...`" for the one schema that declares the name).
    let made: Vec<String> = actions
        .iter()
        .filter_map(|a| match a {
            CodeActionOrCommand::CodeAction(a) => Some(a.title.clone()),
            _ => None,
        })
        .collect();
    actions.extend(fix_actions(uri, params).into_iter().filter(|a| match a {
        CodeActionOrCommand::CodeAction(a) => !made.contains(&a.title),
        _ => true,
    }));

    // Several uses of the same name in range: one fix per candidate is enough.
    actions.dedup_by(|a, b| match (a, b) {
        (CodeActionOrCommand::CodeAction(a), CodeActionOrCommand::CodeAction(b)) => {
            a.title == b.title
        }
        _ => false,
    });
    actions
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

/// Quick fixes for a name declared twice in one schema: on *each* of the
/// colliding declarations, a rename to a free name, a rename you type
/// yourself, and a delete.
///
/// Driven by the symbol table rather than by reading core's diagnostic
/// text - that gives the exact kind, name range and declaration range of
/// every member of the collision, none of which survives a round trip
/// through a message string. The ranges line up with the diagnostic anyway,
/// because `analysis::diagnostics` narrows core's declaration-wide spans to
/// these same name ranges.
///
/// Neither fix is marked preferred. There is no right answer to which of
/// two colliding declarations should be the one to yield.
fn duplicate_name_actions<S: ProjectSource>(
    source: &str,
    uri: &Url,
    params: &CodeActionParams,
    project: &Project,
    doc: usize,
    other_files: &[S],
) -> Vec<CodeActionOrCommand> {
    let symbols = &project.docs[doc].symbols;
    let mut actions = Vec::new();

    for group in symbols.duplicate_groups() {
        for index in group {
            let Some(symbol) = symbols.by_index(index) else {
                continue;
            };
            let range = byte_range_to_lsp_range(source, symbol.name_span.0, symbol.name_span.1);
            if !overlaps(range, params.range) {
                continue;
            }

            let code = match symbol.namespace {
                Namespace::Declaration => DUPLICATE_DECLARATION,
                Namespace::SettingsPreset => DUPLICATE_BLOCK,
            };
            let diagnostics = matching_diagnostics(params, range, code);
            let what = format!("{} `{}`", keyword_of(symbol.kind), symbol.name);

            // Rename, applied: the declaration and every reference to it,
            // across the project - the same edit `textDocument/rename`
            // would produce, so the two can't drift apart.
            let free = free_name(project, symbol);
            if let Some(edit) =
                rename::rename_symbol_with_project(source, uri, range.start, &free, other_files)
            {
                actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                    title: format!("Rename {what} to `{free}`"),
                    kind: Some(CodeActionKind::QUICKFIX),
                    diagnostics: diagnostics.clone(),
                    edit: Some(edit),
                    ..Default::default()
                }));
            }

            // Rename, interactive: no edit, just the client's own rename
            // box opened on this name. `editor.action.rename` is VS Code's;
            // a client that doesn't know it drops the action, and the other
            // two still work.
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Rename {what}\u{2026}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: diagnostics.clone(),
                command: Some(Command {
                    title: "Rename".to_string(),
                    command: "editor.action.rename".to_string(),
                    arguments: Some(vec![json!([uri, range.start])]),
                }),
                ..Default::default()
            }));

            // Delete. Offered even when the declaration is referenced -
            // removing a used type is a legitimate thing to want, and the
            // unknown-type errors that follow are the editor doing its job.
            let (start, end) = delete_range(source, symbol.decl_span);
            actions.push(CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Delete {what}"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics,
                edit: Some(file_edit(uri, vec![TextEdit {
                    range: byte_range_to_lsp_range(source, start, end),
                    new_text: String::new(),
                }])),
                ..Default::default()
            }));
        }
    }

    actions
}

/// The keyword a declaration of this kind is written with. `SymbolKind` is
/// what the outline needs; several of its values stand in for something
/// Comline names differently (see `analysis::symbols`), so this maps back.
fn keyword_of(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::STRUCT => "struct",
        SymbolKind::ENUM => "enum",
        SymbolKind::INTERFACE => "protocol",
        SymbolKind::CONSTANT => "const",
        SymbolKind::TYPE_PARAMETER => "type",
        SymbolKind::EVENT => "error",
        SymbolKind::FUNCTION => "validator",
        SymbolKind::OBJECT => "settings",
        _ => "declaration",
    }
}

/// A name nothing in the project has taken: the declaration's own name with
/// its kind appended (`Test` + `error` -> `TestError`), then `TestError2`,
/// `TestError3`, ... if even that is spoken for.
///
/// Checked against every namespace, not just the colliding one. A suggested
/// name that immediately collides with something else would be a poor fix,
/// even where the language would allow it.
fn free_name(project: &Project, symbol: &Symbol) -> String {
    let taken = |candidate: &str| {
        project
            .docs
            .iter()
            .any(|d| d.symbols.all_symbols().iter().any(|s| s.name == candidate))
    };

    let suffix = keyword_of(symbol.kind);
    let mut capitalized = suffix.chars();
    let base = match capitalized.next() {
        Some(first) => format!(
            "{}{}{}",
            symbol.name,
            first.to_uppercase(),
            capitalized.as_str()
        ),
        None => symbol.name.clone(),
    };

    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|c| !taken(c))
        .expect("the range is unbounded")
}

/// The text a "delete this declaration" fix removes: the declaration, the
/// indentation in front of it, its own line ending, and one blank line
/// after it - so deleting the middle of three declarations leaves one blank
/// line between the survivors, not three.
fn delete_range(source: &str, span: (usize, usize)) -> (usize, usize) {
    let line_start = source[..span.0].rfind('\n').map_or(0, |i| i + 1);
    let start = if source[line_start..span.0].trim().is_empty() {
        line_start
    } else {
        span.0
    };

    let mut end = span.1;
    end += source[end..]
        .find('\n')
        .map_or(source.len() - end, |i| i + 1);
    // One following blank line, if there is one.
    let after = &source[end..];
    if let Some(newline) = after.find('\n') {
        if after[..newline].trim().is_empty() {
            end += newline + 1;
        }
    }
    (start, end)
}

/// "Make it an f-string" for a message with `{...}` that won't interpolate,
/// since only `f"..."` does. The diagnostic's range is the message itself,
/// so the fix is an `f` at its opening quote.
fn f_string_actions(
    source: &str,
    uri: &Url,
    params: &CodeActionParams,
) -> Vec<CodeActionOrCommand> {
    let code = Some(NumberOrString::String(MESSAGE_NOT_INTERPOLATED.to_string()));
    params
        .context
        .diagnostics
        .iter()
        .filter(|d| d.code == code && overlaps(d.range, params.range))
        .filter(|d| {
            position_to_offset(source, d.range.start)
                .is_some_and(|at| source[at..].starts_with('"'))
        })
        .map(|d| {
            CodeActionOrCommand::CodeAction(CodeAction {
                title: "Make it an f-string".to_string(),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![d.clone()]),
                edit: Some(file_edit(uri, vec![TextEdit {
                    range: Range::new(d.range.start, d.range.start),
                    new_text: "f".into(),
                }])),
                is_preferred: Some(true),
                ..Default::default()
            })
        })
        .collect()
}

/// The client's own copies of the diagnostic (with `code`, at `range`) a fix
/// answers to, so it can show the fix alongside it.
fn matching_diagnostics(
    params: &CodeActionParams,
    range: Range,
    code: &str,
) -> Option<Vec<Diagnostic>> {
    let found: Vec<Diagnostic> = params
        .context
        .diagnostics
        .iter()
        .filter(|d| d.range == range && d.code == Some(NumberOrString::String(code.to_string())))
        .cloned()
        .collect();
    (!found.is_empty()).then_some(found)
}

/// Whether two ranges touch (an empty cursor range at either edge counts).
fn overlaps(a: Range, b: Range) -> bool {
    a.start <= b.end && b.start <= a.end
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

    fn params(uri: &Url, range: Range) -> CodeActionParams {
        CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range,
            context: CodeActionContext {
                diagnostics: vec![],
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }
    }

    fn titles_and_edits(actions: Vec<CodeActionOrCommand>) -> Vec<(String, String, u32)> {
        actions
            .into_iter()
            .map(|a| match a {
                CodeActionOrCommand::CodeAction(a) => {
                    let edit = a
                        .edit
                        .unwrap()
                        .changes
                        .unwrap()
                        .into_values()
                        .next()
                        .unwrap()
                        .remove(0);
                    (a.title, edit.new_text, edit.range.start.line)
                }
                other => panic!("expected a code action, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn nothing_to_fix_in_a_file_on_its_own() {
        let source = "struct User {}";
        let uri = Url::parse("file:///test.ids").unwrap();
        let params = params(&uri, Range::default());
        let actions = get_code_actions_with_project::<(Url, String)>(source, &uri, &params, &[]);
        assert!(actions.is_empty());
    }

    #[test]
    fn a_missing_import_gets_an_add_use_fix() {
        let chat = "use package::other::Thing\n\nstruct S {\n    m: Message\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [(
            Url::parse("file:///pkg/src/types.ids").unwrap(),
            "struct Message {\n    t: string\n}\n".to_string(),
        )];

        let cursor = Range::new(Position::new(3, 9), Position::new(3, 9));
        let actions =
            get_code_actions_with_project(chat, &chat_uri, &params(&chat_uri, cursor), &others);
        assert_eq!(
            titles_and_edits(actions),
            vec![(
                "Add `use package::types::Message`".to_string(),
                "use package::types::Message\n".to_string(),
                1
            )]
        );
    }

    #[test]
    fn a_missing_validator_import_gets_an_add_use_fix() {
        let api = "@validators = [StringBounds()]\ntype FixedNum = string\n";
        let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
        let mut files = vec![crate::analysis::source::SourceFile::local(
            api_uri.clone(),
            api.to_string(),
        )];
        files.extend(crate::analysis::stdlib::files(
            &crate::analysis::stdlib::root(),
        ));

        let cursor = Range::new(Position::new(0, 18), Position::new(0, 18));
        let actions =
            get_code_actions_with_project(api, &api_uri, &params(&api_uri, cursor), &files);
        assert_eq!(
            titles_and_edits(actions),
            vec![(
                "Add `use std::validators::StringBounds`".to_string(),
                "use std::validators::StringBounds\n\n".to_string(),
                0
            )]
        );
    }

    #[test]
    fn a_bare_validator_name_gets_the_same_fix() {
        let api = "@validators = [StringBounds]\ntype FixedNum = string\n";
        let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
        let mut files = vec![crate::analysis::source::SourceFile::local(
            api_uri.clone(),
            api.to_string(),
        )];
        files.extend(crate::analysis::stdlib::files(
            &crate::analysis::stdlib::root(),
        ));

        let cursor = Range::new(Position::new(0, 18), Position::new(0, 18));
        let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
            api,
            &api_uri,
            &params(&api_uri, cursor),
            &files,
        ))
        .into_iter()
        .map(|(t, _, _)| t)
        .collect();
        assert_eq!(titles, ["Add `use std::validators::StringBounds`"]);
    }

    /// Since core#298 a validator can be written by its path too, so a `use` of
    /// its schema leaves two ways to reach it, as for a type.
    #[test]
    fn a_validator_can_be_written_through_the_namespace_a_use_brought_in() {
        let api = "use package::rules\n\n@validators = [Short()]\ntype Name = string\n";
        let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
        let others = [(
            Url::parse("file:///pkg/src/rules.ids").unwrap(),
            "validator Short for string {\n    validate {\n        \
             assert(value.length < 9, f\"{value.name}\")\n    }\n}\n"
                .to_string(),
        )];

        let cursor = Range::new(Position::new(2, 17), Position::new(2, 17));
        let actions =
            get_code_actions_with_project(api, &api_uri, &params(&api_uri, cursor), &others);
        assert_eq!(
            titles_and_edits(actions),
            vec![
                (
                    "Add `use package::rules::Short`".to_string(),
                    "use package::rules::Short\n".to_string(),
                    1
                ),
                (
                    "Write `rules::Short`".to_string(),
                    "rules::Short".to_string(),
                    2
                ),
            ]
        );
    }

    /// Core's error carries a fix where one schema declares the name; with
    /// several, there is one for each.
    #[test]
    fn every_kind_of_name_gets_a_fix_for_each_schema_that_declares_it() {
        let declared = "struct User {\n    id: u64\n}\n\nconst LIMIT: u32 = 4\n\n\
                        error Failed {\n    message = \"no\"\n}\n\n\
                        validator Short for string {\n    validate {\n        \
                        assert(value.length < 9, \"x\")\n    }\n}\n\nconst First: u32 = 1\n";
        let others = ["a", "b"].map(|file| {
            let uri = Url::parse(&format!("file:///pkg/src/{file}.ids")).unwrap();
            (uri, declared.to_string())
        });
        let uri = Url::parse("file:///pkg/src/api.ids").unwrap();
        for (name, source) in [
            ("User", "struct S {\n    u: User\n}\n"),
            ("LIMIT", "const MINE: u32 = LIMIT\n"),
            ("LIMIT", "struct S {\n    name: char[max LIMIT]\n}\n"),
            (
                "Failed",
                "protocol P {\n    function get() -> u64 ! Failed;\n}\n",
            ),
            ("Short", "@validators = [Short()]\ntype Name = string\n"),
        ] {
            let at = crate::util::byte_range_to_lsp_range(
                source,
                source.find(name).unwrap(),
                source.find(name).unwrap(),
            );
            let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
                source,
                &uri,
                &params(&uri, at),
                &others,
            ))
            .into_iter()
            .map(|(title, _, _)| title)
            .collect();
            assert_eq!(
                titles,
                ["a", "b"].map(|file| format!("Add `use package::{file}::{name}`")),
                "{source}"
            );
        }

        // An enum's variant is no constant's name, whatever is called that.
        let source = "enum Kind {\n    First\n}\n\nstruct S {\n    kind: Kind = First\n}\n";
        let at = source.rfind("First").unwrap();
        let at = crate::util::byte_range_to_lsp_range(source, at, at);
        let actions = get_code_actions_with_project(source, &uri, &params(&uri, at), &others);
        assert!(actions.is_empty(), "{actions:?}");
    }

    #[test]
    fn no_fix_away_from_the_missing_name() {
        let chat = "struct S {\n    m: Message\n    n: bool\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [(
            Url::parse("file:///pkg/src/types.ids").unwrap(),
            "struct Message {\n    t: string\n}\n".to_string(),
        )];

        let elsewhere = Range::new(Position::new(2, 4), Position::new(2, 5));
        assert!(get_code_actions_with_project(
            chat,
            &chat_uri,
            &params(&chat_uri, elsewhere),
            &others
        )
        .is_empty());
    }

    #[test]
    fn one_fix_per_file_declaring_the_name() {
        let chat = "struct S {\n    m: Message\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [
            (
                Url::parse("file:///pkg/src/types.ids").unwrap(),
                "struct Message {\n    t: string\n}\n".to_string(),
            ),
            (
                Url::parse("file:///pkg/src/legacy.ids").unwrap(),
                "struct Message {\n    o: bool\n}\n".to_string(),
            ),
        ];

        let cursor = Range::new(Position::new(1, 8), Position::new(1, 8));
        let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
            chat,
            &chat_uri,
            &params(&chat_uri, cursor),
            &others,
        ))
        .into_iter()
        .map(|(t, _, _)| t)
        .collect();
        assert_eq!(
            titles,
            vec!["Add `use package::types::Message`", "Add `use package::legacy::Message`"]
        );
    }

    fn package_with_dependency(active_uri: &str) -> Vec<crate::analysis::source::SourceFile> {
        use crate::analysis::source::SourceFile;
        let _ = active_uri;
        vec![
            SourceFile::local(
                Url::parse("file:///pkg/config.idp").unwrap(),
                "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n".to_string(),
            ),
            SourceFile::local(Url::parse("file:///pkg/src/types.ids").unwrap(), "struct User {\n    id: u64\n}\n".to_string()),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/models.ids").unwrap(),
                "/// A shared thing\nstruct Thing {\n    id: u64\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "models".to_string()],
            ),
        ]
    }

    #[test]
    fn an_unresolved_import_with_a_suggestion_gets_a_change_fix() {
        let chat = "use typse::User\n\nstruct S {\n    u: User\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = package_with_dependency("file:///pkg/src/chat.ids");

        let cursor = Range::new(Position::new(0, 6), Position::new(0, 6));
        let actions =
            get_code_actions_with_project(chat, &chat_uri, &params(&chat_uri, cursor), &others);
        assert_eq!(
            titles_and_edits(actions),
            vec![(
                "Change `typse` to `package::types`".to_string(),
                "package::types".to_string(),
                0
            )]
        );
    }
}

/// Quick fixes for a name declared twice. There were none at all before:
/// the only thing the editor said about a collision was the error itself.
#[cfg(test)]
mod duplicate_name_tests {
    use super::*;
    use crate::analysis::diagnostics::generate_diagnostics;
    use crate::analysis::source::SourceFile;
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

        let start = crate::util::position_to_offset(THREE_TESTS, edit.range.start).unwrap();
        let end = crate::util::position_to_offset(THREE_TESTS, edit.range.end).unwrap();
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

        let start = crate::util::position_to_offset(source, edit.range.start).unwrap();
        let end = crate::util::position_to_offset(source, edit.range.end).unwrap();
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
        use crate::analysis::diagnostics::{edition_config_diagnostics, edition_diagnostics};
        use comline_core::diagnostics::DiagnosticCode;
        use comline_core::edition::Edition;
        use comline_core::schema::idl::vocabulary::Deprecation;
        use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

        fn fixes(uri: &Url, diagnostics: Vec<Diagnostic>) -> Vec<CodeAction> {
            let params = CodeActionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                range: Range::new(Position::new(0, 0), Position::new(u32::MAX, 0)),
                context: CodeActionContext {
                    diagnostics,
                    only: None,
                    trigger_kind: None,
                },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            };
            fix_actions(uri, &params)
                .into_iter()
                .map(|a| match a {
                    CodeActionOrCommand::CodeAction(a) => a,
                    other => panic!("expected a code action, got {other:?}"),
                })
                .collect()
        }

        /// `source` with `action`'s edits made, last first.
        fn apply(source: &str, uri: &Url, action: &CodeAction) -> String {
            let changes = action.edit.as_ref().unwrap().changes.as_ref().unwrap();
            let mut edits = changes[uri].clone();
            edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
            let mut out = source.to_string();
            for edit in edits {
                let start = position_to_offset(&out, edit.range.start).unwrap();
                let end = position_to_offset(&out, edit.range.end).unwrap();
                out.replace_range(start..end, &edit.new_text);
            }
            out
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
}

/// The two sides of the own-schema path rule (ComlineProject/language-server#122):
/// the quick fix for a bare path, and the "Add `use ...`" fix writing what the
/// rule asks for.
#[cfg(test)]
mod own_schema_path_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

    fn params(uri: &Url, range: Range, diagnostics: Vec<Diagnostic>) -> CodeActionParams {
        CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range,
            context: CodeActionContext {
                diagnostics,
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }
    }

    fn actions_of(actions: Vec<CodeActionOrCommand>) -> Vec<CodeAction> {
        actions
            .into_iter()
            .map(|a| match a {
                CodeActionOrCommand::CodeAction(a) => a,
                other => panic!("expected a code action, got {other:?}"),
            })
            .collect()
    }

    fn local(path: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    /// The edits `action` makes to `uri`, applied to `source`.
    fn apply(source: &str, uri: &Url, action: &CodeAction) -> String {
        let changes = action.edit.as_ref().unwrap().changes.as_ref().unwrap();
        let mut edits = changes[uri].clone();
        edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
        let mut out = source.to_string();
        for edit in edits {
            let start = crate::util::position_to_offset(&out, edit.range.start).unwrap();
            let end = crate::util::position_to_offset(&out, edit.range.end).unwrap();
            out.replace_range(start..end, &edit.new_text);
        }
        out
    }

    #[test]
    fn a_bare_path_to_an_own_schema_gets_a_write_package_fix() {
        let chat = "use types::Message\n\nstruct S {\n    m: Message\n}\n";
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [local(
            "src/types.ids",
            "struct Message {\n    text: string\n}\n",
        )];

        let diagnostics = {
            let mut all = vec![SourceFile::local(uri.clone(), chat.to_string())];
            all.extend(others.iter().cloned());
            let project = Project::new(&all);
            project_diagnostics(&project, 0)
        };
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");

        let cursor = Range::new(Position::new(0, 6), Position::new(0, 6));
        let fixes = actions_of(get_code_actions_with_project(
            chat,
            &uri,
            &params(&uri, cursor, diagnostics.clone()),
            &others,
        ));
        assert_eq!(fixes.len(), 1, "{fixes:#?}");
        let fix = &fixes[0];
        assert_eq!(fix.title, "Write `package::types::Message`");
        assert_eq!(fix.kind, Some(CodeActionKind::QUICKFIX));
        assert_eq!(fix.is_preferred, Some(true));
        assert_eq!(fix.diagnostics.as_deref(), Some(&diagnostics[..]));
        assert_eq!(
            apply(chat, &uri, fix),
            "use package::types::Message\n\nstruct S {\n    m: Message\n}\n"
        );
    }

    #[test]
    fn the_fix_is_not_offered_away_from_the_use() {
        let chat = "use types::Message\n\nstruct S {\n    m: Message\n}\n";
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [local(
            "src/types.ids",
            "struct Message {\n    text: string\n}\n",
        )];
        let mut all = vec![SourceFile::local(uri.clone(), chat.to_string())];
        all.extend(others.iter().cloned());
        let diagnostics = project_diagnostics(&Project::new(&all), 0);

        let away = Range::new(Position::new(3, 8), Position::new(3, 8));
        let fixes = actions_of(get_code_actions_with_project(
            chat,
            &uri,
            &params(&uri, away, diagnostics),
            &others,
        ));
        assert!(fixes.is_empty(), "{fixes:#?}");
    }

    #[test]
    fn add_use_writes_package_for_an_own_schema_and_the_dependencys_own_name_for_a_dependency() {
        let chat = "struct S {\n    m: Message\n    e: Error\n    t: Thing\n}\n";
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = [
            local(
                "config.idp",
                "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n",
            ),
            local("src/types.ids", "struct Message {\n    text: string\n}\n"),
            local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/models.ids").unwrap(),
                "struct Thing {\n    id: u64\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "models".to_string()],
            ),
        ];

        let whole = Range::new(Position::new(0, 0), Position::new(5, 0));
        let titles: Vec<String> = actions_of(get_code_actions_with_project(
            chat,
            &uri,
            &params(&uri, whole, vec![]),
            &others,
        ))
        .into_iter()
        .map(|a| a.title)
        .collect();
        assert_eq!(
            titles,
            [
                "Add `use package::types::Message`",
                "Add `use package::api::common::Error`",
                "Add `use shared::models::Thing`",
            ]
        );
    }
}

/// Quick fixes that write a `use` or a reference follow the Rust model too
/// (ComlineProject/language-server#124, core#290): core's own fixes for what the
/// reference rule refuses, and the fixes for a missing `use`.
#[cfg(test)]
mod reference_tests {
    use super::*;
    use crate::analysis::source::SourceFile;
    use crate::test_support::project_diagnostics;
    use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

    const MANIFEST: &str = "congregation app\nspecification_version = 1\n\n\
        dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

    fn local(path: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    /// Everything but `chat.ids`: the manifest, `types` and a dependency.
    fn others() -> Vec<SourceFile> {
        vec![
            local("config.idp", MANIFEST),
            local(
                "src/types.ids",
                "struct Message {\n    id: u64\n}\n\nenum Kind {\n    A\n}\n",
            ),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/models.ids").unwrap(),
                "struct Thing {\n    id: u64\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "models".to_string()],
            ),
        ]
    }

    fn chat_uri() -> Url {
        Url::parse("file:///pkg/src/chat.ids").unwrap()
    }

    fn diagnostics_of(chat: &str) -> Vec<Diagnostic> {
        let mut all = vec![SourceFile::local(chat_uri(), chat.to_string())];
        all.extend(others());
        project_diagnostics(&Project::new(&all), 0)
    }

    /// The quick fixes over the whole of `chat`, for the diagnostics it has.
    fn actions_for(chat: &str) -> Vec<CodeAction> {
        let uri = chat_uri();
        let params = CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range::new(Position::new(0, 0), Position::new(20, 0)),
            context: CodeActionContext {
                diagnostics: diagnostics_of(chat),
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        get_code_actions_with_project(chat, &uri, &params, &others())
            .into_iter()
            .map(|a| match a {
                CodeActionOrCommand::CodeAction(a) => a,
                other => panic!("expected a code action, got {other:?}"),
            })
            .collect()
    }

    /// The edits `action` makes to the file, applied to `source`.
    fn apply(source: &str, action: &CodeAction) -> String {
        let changes = action.edit.as_ref().unwrap().changes.as_ref().unwrap();
        let mut edits = changes[&chat_uri()].clone();
        edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
        let mut out = source.to_string();
        for edit in edits {
            let start = crate::util::position_to_offset(&out, edit.range.start).unwrap();
            let end = crate::util::position_to_offset(&out, edit.range.end).unwrap();
            out.replace_range(start..end, &edit.new_text);
        }
        out
    }

    fn titles(actions: &[CodeAction]) -> Vec<&str> {
        actions.iter().map(|a| a.title.as_str()).collect()
    }

    #[test]
    fn a_bare_name_after_a_whole_namespace_use_is_fixed_by_a_use_or_by_the_path() {
        let chat = "use package::types\n\nstruct S {\n    m: Message\n}\n";
        let actions = actions_for(chat);
        assert_eq!(
            titles(&actions),
            ["Add `use package::types::Message`", "Write `types::Message`"]
        );
        assert_eq!(actions[0].is_preferred, Some(true));
        assert_eq!(actions[1].is_preferred, Some(false));
        // Both are fixes of core's `reference::not-in-scope`.
        for action in &actions {
            let attached = action.diagnostics.as_ref().expect("attached to the error");
            assert_eq!(attached.len(), 1);
            assert_eq!(
                attached[0].code,
                Some(NumberOrString::String("reference::not-in-scope".to_string()))
            );
        }

        // An item `use`, not a namespace `use` followed by the bare name.
        let with_use = apply(chat, &actions[0]);
        assert_eq!(
            with_use,
            "use package::types\nuse package::types::Message\n\nstruct S {\n    m: Message\n}\n"
        );
        assert!(diagnostics_of(&with_use).is_empty(), "{with_use}");

        let written = apply(chat, &actions[1]);
        assert_eq!(
            written,
            "use package::types\n\nstruct S {\n    m: types::Message\n}\n"
        );
        assert!(diagnostics_of(&written).is_empty(), "{written}");
    }

    #[test]
    fn a_name_imported_under_an_alias_can_be_written_as_the_alias() {
        let chat = "use package::types::Message as Msg\n\nstruct S {\n    m: Message\n}\n";
        let actions = actions_for(chat);
        assert_eq!(
            titles(&actions),
            ["Write `Msg`", "Add `use package::types::Message`"]
        );
        let fixed = apply(chat, &actions[0]);
        assert!(diagnostics_of(&fixed).is_empty(), "{fixed}");
    }

    #[test]
    fn several_schemas_declaring_the_name_each_get_an_add_use() {
        let chat = "struct S {\n    m: Message\n}\n";
        let uri = chat_uri();
        let mut files = others();
        files.push(local("src/legacy/types.ids", "struct Message {\n    id: u64\n}\n"));
        let mut all = vec![SourceFile::local(uri.clone(), chat.to_string())];
        all.extend(files.iter().cloned());
        let diagnostics = project_diagnostics(&Project::new(&all), 0);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
        assert_eq!(
            diagnostics[0].code,
            Some(NumberOrString::String("reference::not-in-scope".to_string()))
        );
        let params = CodeActionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            range: Range::new(Position::new(0, 0), Position::new(20, 0)),
            context: CodeActionContext {
                diagnostics,
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let titles: Vec<String> = get_code_actions_with_project(chat, &uri, &params, &files)
            .into_iter()
            .filter_map(|a| match a {
                CodeActionOrCommand::CodeAction(a) => Some(a.title),
                _ => None,
            })
            .collect();
        assert_eq!(
            titles,
            [
                "Add `use package::types::Message`",
                "Add `use package::legacy::types::Message`"
            ]
        );
    }

    #[test]
    fn with_no_use_at_all_only_an_item_use_is_offered() {
        let chat = "struct S {\n    m: Message\n}\n";
        let actions = actions_for(chat);
        assert_eq!(titles(&actions), ["Add `use package::types::Message`"]);
        let fixed = apply(chat, &actions[0]);
        assert_eq!(
            fixed,
            "use package::types::Message\n\nstruct S {\n    m: Message\n}\n"
        );
        assert!(diagnostics_of(&fixed).is_empty(), "{fixed}");
    }

    #[test]
    fn core_s_fixes_for_a_refused_reference_are_quick_fixes() {
        // A qualified name after an item `use`: write the bare name.
        let chat = "use package::types::Message\n\nstruct S {\n    m: types::Message\n}\n";
        let actions = actions_for(chat);
        assert_eq!(titles(&actions), ["Write `Message`"]);
        assert_eq!(actions[0].kind, Some(CodeActionKind::QUICKFIX));
        assert_eq!(actions[0].is_preferred, Some(true));
        let fixed = apply(chat, &actions[0]);
        assert_eq!(
            fixed,
            "use package::types::Message\n\nstruct S {\n    m: Message\n}\n"
        );
        assert!(diagnostics_of(&fixed).is_empty(), "{fixed}");

        // A name defined twice: import it under an alias.
        let chat = "use package::types::Message\n\nstruct Message {\n    x: bool\n}\n";
        let actions = actions_for(chat);
        assert_eq!(titles(&actions), ["Import `Message` as `TypesMessage`"]);
        let fixed = apply(chat, &actions[0]);
        assert!(diagnostics_of(&fixed).is_empty(), "{fixed}");
    }

    #[test]
    fn a_did_you_mean_for_a_bare_own_path_writes_the_package_path() {
        let chat = "use typse::Message\n\nstruct S {\n    m: Message\n}\n";
        let actions = actions_for(chat);
        assert_eq!(titles(&actions), ["Change `typse` to `package::types`"]);
        assert_eq!(
            apply(chat, &actions[0]),
            "use package::types::Message\n\nstruct S {\n    m: Message\n}\n"
        );
    }
}
