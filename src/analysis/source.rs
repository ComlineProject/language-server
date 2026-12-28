//! What the analysis layer is told about each file of a project view.
//!
//! Most files say everything with their URI and text: a schema's namespace
//! follows from its path under `src/`. A dependency's files can't: to its own
//! package, `shared-types/src/models.ids` is `models`; to a package that
//! declares it as `shared_types`, it's `shared_types::models`. So a file can
//! also carry the namespace it's seen under, and the dependency it comes from,
//! which makes it read-only to the package being edited.
//!
//! The package's own manifest, `config.idp`, can be part of the view too:
//! that's where the analysis learns which dependencies are declared, so a
//! `use` of one it has no files for isn't mistaken for a typo. What it says is
//! read in `analysis::manifest`.

use lsp_types::Url;

use crate::file_kind::FileKind;

/// One file of a project view.
pub trait ProjectSource {
    fn uri(&self) -> &Url;
    fn text(&self) -> &str;
    /// The namespace this file is seen under. `None`: derive it from the URI.
    fn namespace(&self) -> Option<&[String]> {
        None
    }
    /// The dependency this file belongs to, `None` for the package's own.
    fn dependency(&self) -> Option<&str> {
        None
    }
}

impl ProjectSource for (Url, String) {
    fn uri(&self) -> &Url {
        &self.0
    }
    fn text(&self) -> &str {
        &self.1
    }
}

/// A [`ProjectSource`] that can carry all of it - what the server hands over.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub uri: Url,
    pub text: String,
    pub namespace: Option<Vec<String>>,
    pub dependency: Option<String>,
}

impl SourceFile {
    /// A file of the package itself (or its `config.idp`).
    pub fn local(uri: Url, text: String) -> Self {
        Self {
            uri,
            text,
            namespace: None,
            dependency: None,
        }
    }

    /// A file of the dependency declared as `name`, seen under `namespace`.
    pub fn of_dependency(uri: Url, text: String, name: &str, namespace: Vec<String>) -> Self {
        Self {
            uri,
            text,
            namespace: Some(namespace),
            dependency: Some(name.to_string()),
        }
    }
}

impl ProjectSource for SourceFile {
    fn uri(&self) -> &Url {
        &self.uri
    }
    fn text(&self) -> &str {
        &self.text
    }
    fn namespace(&self) -> Option<&[String]> {
        self.namespace.as_deref()
    }
    fn dependency(&self) -> Option<&str> {
        self.dependency.as_deref()
    }
}

/// Whether `uri` is a package manifest (`config.idp`) rather than a schema.
pub fn is_manifest(uri: &Url) -> bool {
    FileKind::of(uri) == Some(FileKind::PackageConfig)
}

/// The package's own `config.idp` among `files`, not a dependency's.
pub fn own_manifest<S: ProjectSource>(files: &[S]) -> Option<&S> {
    files
        .iter()
        .find(|file| is_manifest(file.uri()) && file.dependency().is_none())
}

/// Where `uri` is on disk, if it is. [`Url::to_file_path`] doesn't exist on
/// `wasm32-unknown-unknown` (see `analysis::imports`), where nothing is.
#[cfg(any(unix, windows, target_os = "redox", target_os = "wasi"))]
pub fn disk_path(uri: &Url) -> Option<std::path::PathBuf> {
    uri.to_file_path().ok()
}

#[cfg(not(any(unix, windows, target_os = "redox", target_os = "wasi")))]
pub fn disk_path(_: &Url) -> Option<std::path::PathBuf> {
    None
}
