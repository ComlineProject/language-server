//! The kinds of file the server reads, told apart by name.
//!
//! What it does with a file is a `match` on its kind, with no catch-all arm: a
//! new kind doesn't compile until every request has an answer for it.

use comline_codegen::config;
use comline_core::schema::idl::constants::SCHEMA_EXTENSION;
use lsp_types::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A `.ids` schema, one of std's virtual ones too.
    Schema,
    /// A package's `config.idp`. A client may answer for some of it itself, as
    /// `comline-vscode` does (its `idpSchema.ts`): hover and completion here are
    /// only what takes the server to know.
    PackageConfig,
    /// A `comline.toml`: what a consumer generates. Or a `comline.<variant>.toml`,
    /// one of several in a directory, which `--config` names.
    ComlineToml,
    /// A formatter config: `format.idf`, or one by another name that it
    /// `extends`.
    FormatConfig,
}

impl FileKind {
    /// The kind of the file at `uri`. `None` for one the server doesn't read.
    pub fn of(uri: &Url) -> Option<Self> {
        let name = uri.path().rsplit('/').next()?;
        if name == config::FILE_NAME || is_variant(name) {
            return Some(Self::ComlineToml);
        }
        match name.rsplit_once('.')?.1 {
            SCHEMA_EXTENSION => Some(Self::Schema),
            "idp" => Some(Self::PackageConfig),
            "idf" => Some(Self::FormatConfig),
            _ => None,
        }
    }
}

/// Whether `name` is `comline.<variant>.toml`. The CLI's `--config` takes a file
/// of any name; this is the one its help and `comline-vscode` go by.
fn is_variant(name: &str) -> bool {
    name.strip_prefix("comline.")
        .and_then(|rest| rest.strip_suffix(".toml"))
        .is_some_and(|variant| !variant.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(uri: &str) -> Option<FileKind> {
        FileKind::of(&Url::parse(uri).unwrap())
    }

    #[test]
    fn a_file_is_known_by_its_name() {
        assert_eq!(kind("file:///p/src/api/users.ids"), Some(FileKind::Schema));
        assert_eq!(kind("comline-std:/http.ids"), Some(FileKind::Schema));
        assert_eq!(kind("file:///p/config.idp"), Some(FileKind::PackageConfig));
        assert_eq!(kind("file:///p/comline.toml"), Some(FileKind::ComlineToml));
        assert_eq!(kind("file:///p/comline.fast.toml"), Some(FileKind::ComlineToml));
        assert_eq!(kind("file:///p/comline.ci.linux.toml"), Some(FileKind::ComlineToml));
        assert_eq!(kind("file:///p/format.idf"), Some(FileKind::FormatConfig));
        assert_eq!(kind("file:///p/shared.idf"), Some(FileKind::FormatConfig));
    }

    #[test]
    fn any_other_file_has_no_kind() {
        for uri in [
            "file:///p/Cargo.toml",
            "file:///p/my-comline.toml",
            "file:///p/my-comline.fast.toml",
            "file:///p/comline..toml",
            "file:///p/comline-fast.toml",
            "file:///p/.comline-generated.toml",
            "file:///p/comline-format.kdl",
            "file:///p/src/ids",
            "file:///p/api.ids/notes.md",
            "file:///p/",
            "untitled:Untitled-1",
        ] {
            assert_eq!(kind(uri), None, "{uri}");
        }
    }
}
