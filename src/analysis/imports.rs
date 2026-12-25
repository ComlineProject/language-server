//! The `use`s of a schema: which there are, the path each has from the root of
//! the project (core's [`resolve_path`]), and the edit that adds one.
//!
//! wasm32-safety note: [`namespace_of`] reads [`Url::path`], never
//! [`Url::to_file_path`] - the latter is gated to unix/windows/redox/wasi by
//! the `url` crate and doesn't exist on `wasm32-unknown-unknown`, which the
//! playground links this crate as (see `lib.rs`'s module doc). `url.path()`
//! is percent-encoded, which is fine here: a real namespace segment is an
//! identifier, never containing a character that would be encoded.

use std::path::Path;

use comline_core::package::layout;
use comline_core::schema::idl::grammar::{Declaration, Document};
use comline_core::schema::ir::compiler::import_resolver::{resolve_path, ResolvedImport};
use lsp_types::{Range, TextEdit, Url};

use crate::analysis::modules::in_use_statement;
use crate::util::{code_only, in_comment_or_string, matching_brace, offset_to_position};

/// Derive a namespace from a file's URI: `layout::schemas_root_for` finds
/// the nearest `src/` ancestor, then `layout::namespace_for_schema_path`
/// turns the rest into namespace segments - identical to how core derives
/// one from a path on disk. Falls back to the file's own stem when there's
/// no `src/` ancestor at all (a loose, unsaved, or playground-virtual
/// file) - one segment, so it can still be matched by name, just never by
/// a multi-segment `use` path.
pub fn namespace_of(uri: &Url) -> Vec<String> {
    let path = Path::new(uri.path());

    if let Some(root) = layout::schemas_root_for(path) {
        if let Some(ns) = layout::namespace_for_schema_path(root, path) {
            return ns;
        }
    }

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    vec![stem]
}

/// One resolved `use` declaration: the namespace it points at, its `as` alias
/// if any, and the declaration's byte span in its own file (so rename can edit
/// the symbol name written in the `use` line).
pub struct ResolvedUse {
    pub resolved: ResolvedImport,
    pub alias: Option<String>,
    pub span: (usize, usize),
}

/// Every `use` in `document`, resolved against `current_namespace`.
/// `package_namespace: vec![]` and `dependencies: HashMap::new()` are correct
/// here, not a shortcut: the package's own schemas go by their path under
/// `src/`, without its name, and a dependency's by that path under the name
/// `config.idp` declares it by. Those are the namespaces the project's files
/// have.
///
/// Side effect: `use package::types::User` and `use types::User` become
/// indistinguishable here. The second is an error, which is `import_check`'s to
/// report.
pub fn resolved_imports(document: &Document, current_namespace: &[String]) -> Vec<ResolvedUse> {
    document
        .0
        .iter()
        .filter_map(|decl| match &decl.value {
            Declaration::Use(use_stmt) => Some(ResolvedUse {
                resolved: resolve_path(&use_stmt.path, current_namespace, None),
                alias: use_stmt.alias.as_ref().map(|a| a.name.text.clone()),
                span: decl.span,
            }),
            _ => None,
        })
        .collect()
}

/// Every `use` statement in `code` (a file's [`code_only`]), as a byte range:
/// its line, or as far as the `}` of a list over several. Read off the text,
/// so they're there mid-edit too, when the file doesn't parse.
pub fn use_statements(code: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let line_breaks = code.match_indices('\n').map(|(i, _)| i + 1);
    std::iter::once(0)
        .chain(line_breaks)
        .filter(|&start| in_use_statement(code, start))
        .map(|start| {
            let line = code[start..].lines().next().unwrap_or_default();
            let list_end = line
                .find('{')
                .and_then(|open| matching_brace(code, start + open));
            (start, list_end.map_or(start + line.len(), |i| i + 1))
        })
}

/// The edit adding `use <path>` to `source`: on the line after the last
/// `use`, or at the very top (plus a blank line) when there's none.
pub fn add_use_edit(source: &str, path: &str) -> TextEdit {
    let code = code_only(source);
    let (offset, new_text) = match use_statements(&code).last() {
        Some((_, end)) => {
            let next_line = code[end..]
                .match_indices('\n')
                .map(|(i, _)| end + i + 1)
                // A comment behind it can go over several lines too.
                .find(|&line| !in_comment_or_string(source, line));
            match next_line {
                Some(line) => (line, format!("use {path}\n")),
                // The last line, with no newline after it to insert behind.
                None => (source.len(), format!("\nuse {path}")),
            }
        }
        None => (0, format!("use {path}\n\n")),
    };

    let position = offset_to_position(source, offset);
    TextEdit {
        range: Range::new(position, position),
        new_text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::apply_edit;

    #[test]
    fn namespace_of_a_nested_schema_path() {
        let uri = Url::parse("file:///pkg/src/chat/admin.ids").unwrap();
        assert_eq!(
            namespace_of(&uri),
            vec!["chat".to_string(), "admin".to_string()]
        );
    }

    #[test]
    fn namespace_of_a_rootless_file_falls_back_to_its_stem() {
        let uri = Url::parse("file:///tmp/scratch.ids").unwrap();
        assert_eq!(namespace_of(&uri), vec!["scratch".to_string()]);
    }

    #[test]
    fn add_use_goes_after_the_last_existing_use() {
        let source = "use a::X\nuse b::Y\n\nstruct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use a::X\nuse b::Y\nuse types::Z\n\nstruct S {\n    m: Z\n}\n"
        );
    }

    #[test]
    fn add_use_goes_at_the_top_when_there_is_none() {
        let source = "struct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use types::Z\n\nstruct S {\n    m: Z\n}\n"
        );
    }

    #[test]
    fn add_use_after_a_final_use_line_with_no_newline() {
        let source = "use a::X";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use a::X\nuse types::Z"
        );
    }

    #[test]
    fn add_use_goes_after_a_list_over_several_lines() {
        // It went on the line after the `use a::{`, inside the list.
        let source = "use a::{\n    X, // }\n    Y,\n} // both\n\nstruct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use a::{\n    X, // }\n    Y,\n} // both\nuse types::Z\n\nstruct S {\n    m: Z\n}\n"
        );
        // A list without its `}` yet: only its first line is the statement.
        let source = "use a::{X\n\nstruct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use a::{X\nuse types::Z\n\nstruct S {\n    m: Z\n}\n"
        );
    }

    #[test]
    fn add_use_never_goes_into_a_comment() {
        let source = "/*\nuse old::X\nuse old::Y\n*/\nstruct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            format!("use types::Z\n\n{source}")
        );
        let source = "use a::X /* the\n   X */\nstruct S {\n    m: Z\n}\n";
        assert_eq!(
            apply_edit(source, &add_use_edit(source, "types::Z")),
            "use a::X /* the\n   X */\nuse types::Z\nstruct S {\n    m: Z\n}\n"
        );
    }
}
