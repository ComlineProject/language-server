//! What a `comline.toml` is checked against: the package it generates.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::package_wire::apply_package_wire;
use comline_core::wire::{official, WireKind, WireMapping as Suggested};

use crate::analysis::manifest::{self, DeclaredLanguage};
use crate::analysis::source::{self, ProjectSource};
use crate::file_kind::FileKind;

/// A wire entry some package in view declares, and which one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownWireEntry {
    pub name: String,
    pub kind: WireKind,
    /// `comline (official)`, `this package`, or a dependency's name.
    pub package: String,
    pub map: BTreeMap<String, Suggested>,
}

/// Name of the package the official wire entries come from, as shown.
pub const OFFICIAL: &str = "comline (official)";
/// The package `comline.toml` sits in, as shown.
pub const THIS_PACKAGE: &str = "this package";

/// What `comline.toml` is checked against: the package next to it.
#[derive(Debug, Default, Clone)]
pub struct Context {
    /// Whether a `config.idp` was found. Without one, nothing about the
    /// package is known and only the file's shape is checked.
    pub has_manifest: bool,
    pub languages: Vec<DeclaredLanguage>,
    /// The package's own and its dependencies' wire entries (the official ones
    /// are always added).
    pub wire_entries: Vec<KnownWireEntry>,
    /// The package's own and its dependencies' wire entry declarations,
    /// frozen with the facts their profiles state where the profile can be
    /// read (`manifest::declared_wire_units`).
    pub declared: Vec<ConfigUnit>,
    /// The wire entries the package's schemas use, canonical. `None` when they
    /// can't all be read (a schema mid-edit): then nothing is called unmapped.
    pub used: Option<BTreeSet<String>>,
    /// The package's schemas as generation's checks read them
    /// ([`package_schemas`]), by namespace. `None` exactly when
    /// [`Context::used`] is.
    ///
    /// [`package_schemas`]: crate::analysis::generation::package_schemas
    pub schemas: Option<Vec<(String, Vec<FrozenUnit>)>>,
    /// The package's `wire.format`.
    pub wire_format: String,
    /// The names the package gives its dependencies: those whose manifests
    /// are in view, sorted.
    pub dependencies: Vec<String>,
    /// `comline.toml`'s directory, for `generator` paths. `None`: unchecked.
    pub base_dir: Option<PathBuf>,
}

impl Context {
    /// The context from the package's files in view: its `config.idp`, its
    /// schemas, and its dependencies' manifests (as `Backend::package_view`
    /// gives them).
    pub fn from_files<S: ProjectSource>(files: &[S], base_dir: Option<PathBuf>) -> Self {
        let mut context = Context {
            base_dir,
            ..Default::default()
        };
        let mut wire = manifest::DeclaredWire::default();
        let mut config = Vec::new();
        let mut schemas = Vec::new();
        let mut complete = true;
        for file in files {
            let (uri, text) = (file.uri(), file.text());
            if source::is_manifest(uri) {
                let package = file
                    .dependency()
                    .map(str::to_string)
                    .unwrap_or_else(|| THIS_PACKAGE.to_string());
                if let Some(name) = file.dependency() {
                    if !context.dependencies.iter().any(|d| d == name) {
                        context.dependencies.push(name.to_string());
                    }
                } else {
                    context.has_manifest = true;
                    context.languages = manifest::declared_languages(text);
                    wire = manifest::declared_wire(text);
                    config = manifest::declared_config(text).unwrap_or_default();
                }
                // Profiles are read from beside the manifest, on disk; in
                // a browser there's none, and declarations state nothing.
                #[cfg(not(target_arch = "wasm32"))]
                let path = uri.to_file_path().ok();
                #[cfg(target_arch = "wasm32")]
                let path: Option<PathBuf> = None;
                context
                    .declared
                    .extend(manifest::declared_wire_units(text, path.as_deref()));
                context
                    .wire_entries
                    .extend(
                        manifest::declared_wire_details(text)
                            .into_iter()
                            .map(|e| KnownWireEntry {
                                name: e.name,
                                kind: e.kind,
                                package: package.clone(),
                                map: e.map,
                            }),
                    );
                continue;
            }
            if file.dependency().is_some()
                || crate::analysis::stdlib::is_std(uri)
                || FileKind::of(uri) != Some(FileKind::Schema)
            {
                continue;
            }
            match crate::parser::parse_document(text) {
                Some(document) => {
                    let units = IncrementalInterpreter::from_declarations(document.0.clone());
                    schemas.push((crate::analysis::imports::namespace_of(uri).join("/"), units));
                }
                None => complete = false,
            }
        }
        context.dependencies.sort();
        if complete {
            // As core's compiler freezes them, and each envelope judged by
            // its declaration's frozen facts, as `comline generation` does.
            let mut units: Vec<&mut [comline_core::schema::ir::frozen::unit::FrozenUnit]> = schemas
                .iter_mut()
                .map(|(_, units)| units.as_mut_slice())
                .collect();
            apply_package_wire(&mut units, &config);
            context.used = Some(comline_codegen::wire::used_as_declared(
                &schemas,
                &wire.format,
                official::units(),
                &context.declared,
            ));
            // In namespace order, as `generation::package_schemas` has them.
            schemas.sort_by(|a, b| a.0.cmp(&b.0));
            context.schemas = Some(schemas);
            context.wire_format = wire.format;
        }
        context
    }

    /// Every wire entry in view, the official ones first.
    pub fn all_wire_entries(&self) -> Vec<KnownWireEntry> {
        let mut all: Vec<KnownWireEntry> = official::units()
            .iter()
            .filter_map(|unit| match unit {
                ConfigUnit::WireDeclaration {
                    name, kind, map, ..
                } => Some(KnownWireEntry {
                    name: name.clone(),
                    kind: *kind,
                    package: OFFICIAL.to_string(),
                    map: map.clone(),
                }),
                _ => None,
            })
            .collect();
        all.extend(self.wire_entries.iter().cloned());
        all
    }

    /// The wire entry `name` (as written in `comline.toml`) means, if any.
    pub fn wire_entry(&self, name: &str) -> Option<KnownWireEntry> {
        let canonical = comline_codegen::wire::canonical(name);
        self.all_wire_entries()
            .into_iter()
            .find(|e| e.name == name || comline_codegen::wire::canonical(&e.name) == canonical)
    }

    pub fn declares(&self, language: &str) -> Option<&DeclaredLanguage> {
        self.languages
            .iter()
            .find(|d| d.language.eq_ignore_ascii_case(language))
    }
}

/// How a wire entry reads in hover: its kind, who declares it, and its
/// suggested mapping per language.
pub fn describe_wire_entry(entry: &KnownWireEntry) -> String {
    let kind = match entry.kind {
        WireKind::Format => "format",
        WireKind::Envelope => "envelope",
        WireKind::Handshake => "handshake",
    };
    let article = if kind == "envelope" { "an" } else { "a" };
    let mut out = format!(
        "**`{}`** - {article} {kind}, declared by {}",
        entry.name, entry.package
    );
    if entry.map.is_empty() {
        out.push_str("\n\nNo suggested mapping: map it here for each target.");
    } else {
        out.push_str("\n\nSuggested mapping:");
        for (language, mapping) in &entry.map {
            out.push_str(&format!("\n- {language}: `{}`", mapping.ty));
            if let Some(package) = &mapping.package {
                out.push_str(&format!(" from `{package}`"));
                if let Some(version) = &mapping.version {
                    out.push_str(&format!(" `{version}`"));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use comline_core::schema::idl::annotations;
    use lsp_types::Url;

    use super::*;

    #[test]
    fn the_context_reads_the_package() {
        use crate::analysis::source::SourceFile;
        let manifest = Url::parse("file:///p/config.idp").unwrap();
        let schema = Url::parse("file:///p/src/app.ids").unwrap();
        let dep = Url::parse("file:///d/config.idp").unwrap();
        let files = vec![
            SourceFile::local(manifest, "congregation p\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n".into()),
            SourceFile::local(schema, "struct S {\n    id: u64\n}\n".into()),
            SourceFile::of_dependency(
                dep,
                "congregation d\nwire = { declares = {\n    \"com.acme.x@1\" = { kind = \"format\" profile = \"x.json\" map = { rust = { type = \"acme::X\" package = \"acme\" } } }\n} }\n".into(),
                "d",
                vec!["d".into()],
            ),
        ];
        let context = Context::from_files(&files, None);
        assert!(context.has_manifest);
        assert_eq!(context.languages[0].language, "rust");
        assert_eq!(context.wire_entries[0].package, "d");
        assert_eq!(context.wire_entries[0].map["rust"].ty, "acme::X");
        assert_eq!(
            context.used,
            Some(BTreeSet::from([annotations::DEFAULT_FORMAT.to_string()]))
        );
    }
}
