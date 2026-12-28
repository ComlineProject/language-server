// Code actions handler - provides quick fixes and refactorings

use crate::core_diagnostics::fix_actions;
use crate::edits::{file_edit, overlaps};
use crate::files::schema::diagnostics::{
    DUPLICATE_BLOCK, DUPLICATE_DECLARATION, MESSAGE_NOT_INTERPOLATED, UNRESOLVED_IMPORT,
};
use crate::files::schema::rename;
use crate::project::import_check;
use crate::project::imports::add_use_edit;
use crate::project::source::ProjectSource;
use crate::project::symbols::{Namespace, Symbol};
use crate::project::Project;
use crate::text::{byte_range_to_lsp_range, position_to_offset};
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

/// Quick fixes for a name declared twice in one schema: on *each* of the
/// colliding declarations, a rename to a free name, a rename you type
/// yourself, and a delete.
///
/// Driven by the symbol table rather than by reading core's diagnostic
/// text - that gives the exact kind, name range and declaration range of
/// every member of the collision, none of which survives a round trip
/// through a message string. The ranges line up with the diagnostic anyway,
/// because `diagnostics` narrows core's declaration-wide spans to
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
/// Comline names differently (see `project::symbols`), so this maps back.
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

#[cfg(test)]
mod tests;
