// Definition handler - provides go-to-definition functionality

use crate::project::modules;
use crate::project::source::ProjectSource;
use crate::project::Project;
use crate::text::position_to_offset;
use lsp_types::{GotoDefinitionResponse, Location, Position, Range, Url};

/// Find the definition of a symbol at a position, in this file or in
/// `other_files` (every other file in the project, as `(uri, source)` pairs):
/// see [`Project::target_at_cursor`], shared with hover, find-references and
/// rename, so they always agree.
///
/// A path segment that names a module rather than a declaration (`std` or
/// `validators` in `use std::validators::StringBounds`) is checked first,
/// jumping to that module's own schema file instead - the same detection
/// hover uses, via [`modules::path_module_at`], so the two always agree on
/// which positions are "a module" versus "a declaration". A dependency's
/// file (std included) comes back with its own URI unchanged
/// (`comline-std:/validators.ids`); the client opens it read-only because
/// nothing it asks the server for can be saved back anywhere, not because
/// of any flag set here.
pub fn find_definition_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    position: Position,
    other_files: &[S],
) -> Option<GotoDefinitionResponse> {
    let offset = position_to_offset(source, position)?;
    let project = Project::with_active(uri, source, other_files);

    if let Some(location) = module_definition(source, uri, offset, &project) {
        return Some(GotoDefinitionResponse::Scalar(location));
    }

    let active = project.index_of(uri)?;
    let target = project.target_at_cursor(active, source, offset)?;

    project
        .declaration(&target)
        .map(GotoDefinitionResponse::Scalar)
}

/// The definition of a module path segment at `offset`: the start of its
/// own schema file, if it has one. `None` for a pure grouping namespace (a
/// directory with no schema of its own, or a dependency's package root) -
/// there's no single file to open for one of those, only a listing (what
/// hover already shows).
fn module_definition(source: &str, uri: &Url, offset: usize, project: &Project) -> Option<Location> {
    let (namespace, _) = modules::path_module_at(source, uri, offset, project)?;
    let doc = project.docs.iter().find(|d| d.namespace == namespace)?;
    Some(Location {
        uri: doc.uri.clone(),
        range: Range::default(),
    })
}

#[cfg(test)]
mod tests;
