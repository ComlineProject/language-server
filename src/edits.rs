//! What quick fixes and renames share: the edits of one file, and whether a
//! range is one they were asked about.

use std::collections::HashMap;

use lsp_types::{Range, TextEdit, Url, WorkspaceEdit};

/// `edits`, all to the one file at `uri`.
pub fn file_edit(uri: &Url, edits: Vec<TextEdit>) -> WorkspaceEdit {
    WorkspaceEdit::new(HashMap::from([(uri.clone(), edits)]))
}

/// Whether two ranges touch (an empty cursor range at either edge counts).
pub fn overlaps(a: Range, b: Range) -> bool {
    a.start <= b.end && b.start <= a.end
}
