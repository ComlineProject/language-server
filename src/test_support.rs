//! What the crate's unit tests share: a file to stand in for the one being
//! edited, the hover and completion at a position in it, a hover's text,
//! and files written to disk.

use std::path::Path;

use lsp_types::{
    CompletionItem, Diagnostic, Hover, HoverContents, MarkedString, Position, TextEdit, Url,
};

use crate::util::{offset_to_position, position_to_offset};

/// The URI of the schema a test edits.
pub fn test_uri() -> Url {
    Url::parse("file:///test.ids").unwrap()
}

/// The hover at `line`:`character` of `source`, a file on its own.
pub fn hover_at(source: &str, line: u32, character: u32) -> Option<Hover> {
    crate::handlers::hovers::ids::get_hover_info_with_project::<(Url, String)>(
        source,
        &test_uri(),
        Position::new(line, character),
        &[],
    )
}

/// The completions at `line`:`character` of `source`, a file on its own.
pub fn completions_at(source: &str, line: u32, character: u32) -> Vec<CompletionItem> {
    crate::handlers::completion::get_completions_with_project::<(Url, String)>(
        source,
        &test_uri(),
        Position::new(line, character),
        &[],
    )
}

/// The diagnostics of `source`, a schema on its own, which has to parse.
pub fn diagnostics_in(source: &str) -> Vec<Diagnostic> {
    let files = [(test_uri(), source.to_string())];
    let project = crate::analysis::project::Project::new(&files);
    assert_eq!(project.docs.len(), 1, "doesn't parse: {source}");
    project_diagnostics(&project, 0)
}

/// The diagnostics of `project.docs[doc]`.
pub fn project_diagnostics(
    project: &crate::analysis::project::Project,
    doc: usize,
) -> Vec<Diagnostic> {
    let names = crate::analysis::names::Names::of(project);
    crate::analysis::diagnostics::project_diagnostics_with(project, &names, doc)
}

/// Each block of a hover's text, in order; it must be an array of them.
pub fn blocks(hover: Hover) -> Vec<String> {
    match hover.contents {
        HoverContents::Array(parts) => parts.into_iter().map(marked_text).collect(),
        _ => panic!("expected an array of blocks"),
    }
}

/// All of a hover's text, its blocks a line apart.
pub fn hover_text(hover: Hover) -> String {
    match hover.contents {
        HoverContents::Array(parts) => parts
            .into_iter()
            .map(marked_text)
            .collect::<Vec<_>>()
            .join("\n"),
        HoverContents::Scalar(marked) => marked_text(marked),
        HoverContents::Markup(m) => m.value,
    }
}

fn marked_text(marked: MarkedString) -> String {
    match marked {
        MarkedString::String(s) => s,
        MarkedString::LanguageString(ls) => ls.value,
    }
}

/// `text` without its `|`, and where that was.
pub fn at_cursor(text: &str) -> (String, Position) {
    let offset = text.find('|').unwrap();
    let text = text.replacen('|', "", 1);
    let position = offset_to_position(&text, offset);
    (text, position)
}

/// `text` with `edit` applied.
pub fn apply_edit(text: &str, edit: &TextEdit) -> String {
    let offset = |p| position_to_offset(text, p).expect("a line of the text");
    format!(
        "{}{}{}",
        &text[..offset(edit.range.start)],
        edit.new_text,
        &text[offset(edit.range.end)..]
    )
}

/// Writes each `(path, text)` under `root` (an absolute path stands on its
/// own), creating the directories it needs.
pub fn write_tree<P: AsRef<Path>, T: AsRef<[u8]>>(
    root: &Path,
    files: impl IntoIterator<Item = (P, T)>,
) {
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

/// A package whose protocols name two sets of connections.
pub mod connections {
    use lsp_types::Url;

    use crate::analysis::source::SourceFile;

    pub const MANIFEST: &str =
        "congregation app\nspecification_version = 1\nwire = { handshake = \"comline.handshake@2\" }\n";

    fn file(path: &str, text: &str) -> SourceFile {
        SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    const OPS: &str = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
    const HEALTH: &str =
        "@connection = [admin, public]\nprotocol Health {\n    function ping();\n}\n";

    /// `admin` with both protocols and `public` with one, under `manifest`.
    pub fn package(manifest: &str) -> Vec<SourceFile> {
        vec![
            file("config.idp", manifest),
            file("src/ops.ids", OPS),
            file("src/health.ids", HEALTH),
        ]
    }
}
