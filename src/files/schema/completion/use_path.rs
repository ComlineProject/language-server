//! Completion inside a `use` path. `use ` offers what a path can start with
//! (its dependencies, `self` / `parent` / `package`, `std`: the package's own
//! schemas are reached through the prefixes), `use package::` what's under the
//! package, `use shared::` what's under `shared`, and
//! `use shared::models::{Thing, ` the rest of what `shared::models` declares.
//!
//! A path is resolved the way the build resolves it, relative prefixes
//! through core's own `ImportResolver`, so what's offered is what
//! `comline package check` accepts. Each module and declaration offered carries its
//! docs (`//!` and `///`), read through `project::modules`, the same view
//! hover uses.

use comline_core::schema::idl::vocabulary::{self, KeywordKind};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, InsertTextFormat, Range,
    TextEdit, Url,
};

use crate::markup::{markdown, trigger_suggest};
use crate::project::manifest::DependencyKind;
use crate::project::modules::{self, ChildModule, DeclKind, Declared};
use crate::project::source::ProjectSource;
use crate::project::stdlib;
use crate::project::Project;
use crate::text::{byte_range_to_lsp_range, code_only, is_identifier, is_partial_identifier};

/// How many lines up a `{ ... }` list is followed, looking for its `use`.
const MAX_LIST_LINES: usize = 64;

/// Where the cursor is in a `use` statement.
#[derive(Debug, PartialEq)]
pub(super) enum UseContext {
    /// Typing a path segment, or an item inside `{ ... }`.
    Path(UsePrefix),
    /// Somewhere in a `use` statement with nothing to offer: naming an `as`
    /// alias, past the end of the path, between the two `:` of `::`.
    Nothing,
}

/// What's written of a `use` path before the cursor.
#[derive(Debug, PartialEq)]
pub(super) struct UsePrefix {
    /// The segments before the one being typed, as written.
    pub segments: Vec<String>,
    /// Inside `{ ... }`: the items listed so far.
    pub listed: Option<Vec<String>>,
    /// Byte offset where the segment or item being typed starts.
    pub partial_start: usize,
}

/// The `use` statement the cursor at `offset` is in, read from the raw text
/// (a file being edited rarely parses). `None` outside any `use`.
pub(super) fn context_at(source: &str, offset: usize) -> Option<UseContext> {
    let statement = statement_before(&code_only(source), offset)?;
    Some(parse_statement(&statement, offset))
}

/// The `use` statement's text up to `offset`, from its keyword. A statement is
/// the cursor's own line, or a `{ ... }` list still open over several lines.
/// `code` has no comments.
fn statement_before(code: &str, offset: usize) -> Option<String> {
    let mut start = code[..offset].rfind('\n').map_or(0, |i| i + 1);
    // The cursor's line first, then each line above it.
    let mut lines = vec![&code[start..offset]];

    for _ in 0..MAX_LIST_LINES {
        let line = lines[lines.len() - 1].trim_start();
        if modules::starts_with_use(line) {
            let statement = lines.iter().rev().copied().collect::<Vec<_>>().join("\n");
            let open_list = statement.contains('{') && !statement.contains('}');
            return (lines.len() == 1 || open_list).then(|| statement.trim_start().to_string());
        }
        if start == 0 || !is_list_line(line) {
            return None;
        }
        let end = start - 1;
        start = code[..end].rfind('\n').map_or(0, |i| i + 1);
        lines.push(&code[start..end]);
    }
    None
}

fn parse_statement(statement: &str, offset: usize) -> UseContext {
    let body = statement["use".len()..].trim_start();

    if let Some(brace) = body.find('{') {
        let inside = &body[brace + 1..];
        let base = body[..brace]
            .trim_end()
            .strip_suffix("::")
            .and_then(segments_of);
        // A closed list is a finished path.
        let Some(segments) = base.filter(|_| !inside.contains('}')) else {
            return UseContext::Nothing;
        };
        let mut items: Vec<&str> = inside.split(',').collect();
        let partial = items.pop().unwrap_or_default().trim_start();
        if !is_partial_identifier(partial) {
            return UseContext::Nothing;
        }
        let listed = items
            .into_iter()
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map(String::from)
            .collect();
        let partial_start = offset - partial.len();
        return UseContext::Path(UsePrefix {
            segments,
            listed: Some(listed),
            partial_start,
        });
    }

    // Whitespace ends the path: what follows is `as`, or nothing.
    if body.contains(char::is_whitespace) {
        return UseContext::Nothing;
    }
    let (finished, partial) = body.rsplit_once("::").unwrap_or(("", body));
    let segments = if finished.is_empty() {
        Some(vec![])
    } else {
        segments_of(finished)
    };
    match segments {
        Some(segments) if is_partial_identifier(partial) => UseContext::Path(UsePrefix {
            segments,
            listed: None,
            partial_start: offset - partial.len(),
        }),
        _ => UseContext::Nothing,
    }
}

/// A line that can sit inside a `{ ... }` list: names, commas, blanks.
fn is_list_line(line: &str) -> bool {
    line.chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == ',' || c.is_whitespace())
}

fn segments_of(path: &str) -> Option<Vec<String>> {
    path.split("::")
        .map(|s| is_identifier(s).then(|| s.to_string()))
        .collect()
}

/// What can come next in the path `prefix` describes, written in the file at
/// `uri`, with `other_files` the rest of its package.
pub(super) fn completions<S: ProjectSource>(
    prefix: &UsePrefix,
    source: &str,
    uri: &Url,
    offset: usize,
    other_files: &[S],
) -> Vec<CompletionItem> {
    let project = Project::new(other_files.iter());
    let range = byte_range_to_lsp_range(source, prefix.partial_start, offset);

    if prefix.segments.is_empty() {
        return path_starts(&project, range);
    }

    let relative = modules::is_relative_prefix(&prefix.segments[0]);
    // A bare path to the package's own schemas is an error
    // (`import::bare-own-schema-path`), so nothing is offered along it: they
    // are reached through `package::`, `parent::` or `self::`.
    if !relative && !leaves_the_package(&project, &prefix.segments[0]) {
        return vec![];
    }
    let base = modules::resolve_path(&prefix.segments, uri);
    // A relative path stays inside the package.
    let schema = project
        .docs
        .iter()
        .find(|d| d.namespace == base && (!relative || d.dependency.is_none()));
    let declared = || schema.map(modules::declarations).unwrap_or_default();

    if let Some(listed) = &prefix.listed {
        if schema.is_none() {
            return vec![];
        }
        return declared()
            .iter()
            .filter(|d| !listed.contains(&d.name))
            .map(|d| declared_item(d, range))
            .collect();
    }

    let mut items: Vec<CompletionItem> = modules::children(&project, &base, relative)
        .iter()
        .map(|child| child_item(child, range))
        .collect();
    if schema.is_some() {
        items.extend(declared().iter().map(|d| declared_item(d, range)));
        items.extend(glob_and_list(&base, range));
    }
    items
}

/// Whether an absolute path starting with `first` goes into `std` or a
/// dependency, rather than naming one of the package's own schemas.
pub(super) fn leaves_the_package(project: &Project, first: &str) -> bool {
    first == stdlib::NAME
        || project.dependencies.iter().any(|d| d.name == first)
        || project.docs.iter().any(|d| d.dependency == Some(first))
}

/// `use ` itself: the package's declared dependencies, then `self` / `parent` /
/// `package` and `std`. The package's own schemas are not offered here: they
/// are reached through `package::`, `parent::` or `self::`, so a bare one would
/// be an error (`import::bare-own-schema-path`).
pub(super) fn path_starts(project: &Project, range: Range) -> Vec<CompletionItem> {
    let mut items: Vec<CompletionItem> = vec![];

    for dependency in &project.dependencies {
        let indexed = project
            .docs
            .iter()
            .any(|d| d.dependency == Some(dependency.name.as_str()));
        let detail = match (&dependency.kind, indexed) {
            (DependencyKind::Path(path), true) => format!("dependency, path `{path}`"),
            (DependencyKind::Path(path), false) => {
                format!("dependency, path `{path}` — no schemas there")
            }
            (DependencyKind::Git, true) => "dependency, git".to_string(),
            (DependencyKind::Git, false) => "dependency, git — not fetched yet".to_string(),
            (DependencyKind::Registry, _) => "dependency, registry — not supported yet".to_string(),
        };
        let mut item = segment_item(
            &dependency.name,
            detail,
            CompletionItemKind::MODULE,
            true,
            range,
        );
        item.documentation = project
            .package_docs
            .get(&dependency.name)
            .map(markdown);
        items.push(sorted(item, '1'));
    }

    for prefix in vocabulary::keywords_of_kind(KeywordKind::PathPrefix) {
        let item = segment_item(
            prefix.text,
            prefix.description.to_string(),
            CompletionItemKind::KEYWORD,
            true,
            range,
        );
        items.push(sorted(item, '2'));
    }
    let mut std = segment_item(
        stdlib::NAME,
        "the standard library".to_string(),
        CompletionItemKind::MODULE,
        true,
        range,
    );
    std.documentation = project.package_docs.get(stdlib::NAME).map(markdown);
    items.push(sorted(std, '3'));
    items
}

/// A module one level down, with its docs. A path can end at a schema; a
/// directory always goes on.
pub(super) fn child_item(child: &ChildModule, range: Range) -> CompletionItem {
    let name = &child.name;
    let mut detail = match child.schema {
        true => format!("`{name}.ids`"),
        false => format!("`{name}/`"),
    };
    if let Some(dependency) = &child.dependency {
        detail.push_str(&format!(" ({})", stdlib::owner(dependency)));
    }
    let mut item = segment_item(
        name,
        detail,
        CompletionItemKind::MODULE,
        !child.schema,
        range,
    );
    item.documentation = child.docs.as_deref().map(markdown);
    item
}

/// A declaration a `use` can import, with its docstring.
pub(super) fn declared_item(declared: &Declared, range: Range) -> CompletionItem {
    let kind = match declared.kind {
        DeclKind::Struct => CompletionItemKind::STRUCT,
        DeclKind::Enum => CompletionItemKind::ENUM,
        DeclKind::Protocol => CompletionItemKind::INTERFACE,
        DeclKind::Const => CompletionItemKind::CONSTANT,
        DeclKind::Type => CompletionItemKind::CLASS,
        DeclKind::Error => CompletionItemKind::EVENT,
        DeclKind::Validator => CompletionItemKind::FUNCTION,
        DeclKind::Settings => CompletionItemKind::PROPERTY,
    };
    let mut item = segment_item(
        &declared.name,
        declared.kind.keyword().to_string(),
        kind,
        false,
        range,
    );
    item.documentation = declared.docs.as_deref().map(markdown);
    item
}


/// `*` and `{…}` after a schema's path.
fn glob_and_list(base: &[String], range: Range) -> [CompletionItem; 2] {
    let namespace = base.join("::");
    [
        CompletionItem {
            label: "*".to_string(),
            kind: Some(CompletionItemKind::OPERATOR),
            detail: Some(format!("everything `{namespace}` declares")),
            sort_text: Some("~*".to_string()),
            text_edit: Some(edit(range, "*")),
            ..Default::default()
        },
        CompletionItem {
            label: "{…}".to_string(),
            kind: Some(CompletionItemKind::SNIPPET),
            detail: Some(format!("several items from `{namespace}`")),
            sort_text: Some("~{".to_string()),
            filter_text: Some("{".to_string()),
            text_edit: Some(edit(range, "{$0}")),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            command: Some(trigger_suggest()),
            ..Default::default()
        },
    ]
}

/// A path segment or a declaration's name. `continues`: the path must go on,
/// so `::` is inserted too and the next suggestions shown right away.
fn segment_item(
    label: &str,
    detail: String,
    kind: CompletionItemKind,
    continues: bool,
    range: Range,
) -> CompletionItem {
    let new_text = match continues {
        true => format!("{label}::"),
        false => label.to_string(),
    };
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail: Some(detail),
        text_edit: Some(edit(range, &new_text)),
        command: continues.then(trigger_suggest),
        ..Default::default()
    }
}

fn sorted(mut item: CompletionItem, group: char) -> CompletionItem {
    item.sort_text = Some(format!("{group}{}", item.label));
    item
}

/// Replaces the segment being typed, whatever the client counts as a word.
fn edit(range: Range, new_text: &str) -> CompletionTextEdit {
    CompletionTextEdit::Edit(TextEdit {
        range,
        new_text: new_text.to_string(),
    })
}

#[cfg(test)]
mod tests;
