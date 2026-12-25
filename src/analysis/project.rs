//! A parsed view of every file the language server can see, and the one
//! name-resolution rule go-to-definition, find-references and rename all
//! share: [`Project::resolve`]. References are then, by construction,
//! exactly the places whose go-to-definition lands on the same declaration.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::schema::idl::grammar::{
    Annotation, AnnotationValue, Declaration, Document, Field, Type,
};
use comline_core::schema::idl::module_docs::module_docs;
use comline_core::schema::ir::compiler::references::Scope;
use lsp_types::{Location, Url};

use crate::analysis::imports::{self, ProjectFile, ResolvedUse};
use crate::analysis::modules;
use crate::analysis::names::Names;
use crate::analysis::parse_cache;
use crate::analysis::source::{self, DeclaredDependency, ProjectSource};
use crate::analysis::symbols::{self, Namespace, Symbol, SymbolTable};
use crate::util::{byte_range_to_lsp_range, clamped, follows_keyword, word_occurrences};

/// One parsed project file.
pub struct ProjectDoc<'a> {
    pub uri: &'a Url,
    pub source: &'a str,
    pub document: Arc<Document>,
    pub symbols: SymbolTable,
    pub imports: Vec<ResolvedUse>,
    pub namespace: Vec<String>,
    /// The dependency this file belongs to (see [`ProjectSource::dependency`]):
    /// read-only to the package being edited, and not part of it.
    pub dependency: Option<&'a str>,
    /// The module's docs: the `//!` lines the file starts with.
    pub docs: Option<String>,
}

/// Every schema that parses, in the order given. The order matters only for
/// the flat fallback in [`Project::resolve`]: from a given file, the first
/// *other* file (in this order) declaring the name wins.
pub struct Project<'a> {
    pub docs: Vec<ProjectDoc<'a>>,
    /// The namespaces of schemas that were given but don't parse (mid-edit):
    /// they exist, so a `use` of one isn't unresolved, but what they declare
    /// is unknown.
    pub unparsed: Vec<Vec<String>>,
    /// Whether the package's `config.idp` was given - the sign this is the
    /// whole package, not just whatever files happened to be at hand, so an
    /// import nothing here matches really is unresolved.
    pub has_manifest: bool,
    /// The package's name, as its `config.idp` gives it (`congregation app`);
    /// empty without a manifest that parses.
    pub name: String,
    /// The languages that `config.idp` declares (`code_generation.languages`).
    pub languages: Vec<source::DeclaredLanguage>,
    /// What that `config.idp` declares.
    pub dependencies: Vec<DeclaredDependency>,
    /// The docs of each dependency's package (std included), by the name it's
    /// imported under: the `//!` lines its own `config.idp` starts with.
    pub package_docs: BTreeMap<String, String>,
    /// The package-level `settings` dict that `config.idp` declares - empty
    /// when there's no manifest, or it has no `settings` key. Checked by
    /// settings enforcement alongside each schema's own effective settings.
    /// A cross-package reference (`settings = dep::settings::Name`) is
    /// already resolved here when it succeeds; see [`settings_error`] when
    /// it doesn't.
    ///
    /// [`settings_error`]: Project::settings_error
    pub settings: comline_core::settings::SettingsDict,
    /// Set when `settings` is a cross-package reference that failed to
    /// resolve (undeclared dependency, missing block, ambiguous block, or
    /// a malformed shape) - `settings` above is left empty in that case.
    /// Surfaced as a diagnostic on the manifest's `settings` line.
    pub settings_error: Option<String>,
    /// The wire entries the package's `config.idp` and its dependencies'
    /// declare under `wire.declares`, by name and kind - what `@envelope` and
    /// `@handshake` may name beyond the official ones.
    pub wire_entries: Vec<(String, comline_core::wire::WireKind)>,
    /// The package's `config.idp` as core freezes it: its `wire`
    /// defaults, the wire entries it declares with their facts. `None`
    /// without a manifest in view, or one core can't interpret: nothing is
    /// then known of the package's wire.
    pub config: Option<Vec<ConfigUnit>>,
    /// Each dependency's frozen `config.idp`, under its declared name - the
    /// manifests the view has, which are the direct dependencies' only.
    pub dependency_configs: Vec<(String, Vec<ConfigUnit>)>,
    /// Each dependency's package-level settings, under its declared name: what
    /// its own schemas' default bounds come from.
    pub dependency_settings: BTreeMap<String, comline_core::settings::SettingsDict>,
    /// Whether the view holds everything `comline build` judges `@unverified`
    /// by: see [`Project::wire_entries_for`]. When it doesn't, a claim that a
    /// protocol gives nothing up can't be made.
    pub wire_entries_complete: bool,
    /// The edition `config.idp` names (core#102): what its schemas are
    /// checked for deprecated words against. The newest without one.
    pub edition: comline_core::edition::Edition,
    /// The entries of `config.idp`'s `connections` table (core#301): the
    /// sets it states a wire for.
    pub connections: Vec<crate::analysis::connections::TableEntry>,
}

/// A declaration [`Project::resolve`] found: which file (an index into
/// [`Project::docs`]) and which symbol within it.
///
/// The symbol is an index, not a name. Keyed by name, a target could not
/// tell `struct Test` from a `settings Test` in the same file - so
/// go-to-definition, find-references and rename all followed whichever one
/// the symbol table happened to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub doc: usize,
    pub symbol: usize,
}

/// One place a [`Target`] is referred to.
pub struct Reference {
    pub location: Location,
    /// Whether this occurrence is written as the target's own name, as
    /// opposed to an `as` alias of it - rename edits only these.
    pub spelled_as_target: bool,
}

impl<'a> Project<'a> {
    /// A project over `files`. Schemas are parsed through
    /// [`parse_cache`](crate::analysis::parse_cache); the ones that don't
    /// parse are left out of [`Project::docs`] (their namespaces kept in
    /// [`Project::unparsed`]). A manifest (`config.idp`) among them supplies
    /// [`Project::dependencies`].
    pub fn new<S: ProjectSource + 'a>(files: impl IntoIterator<Item = &'a S>) -> Self {
        Self::build(files.into_iter().map(Input::of))
    }

    /// The active file first, then every other file - the shape every
    /// handler has.
    pub fn with_active<S: ProjectSource>(
        uri: &'a Url,
        source: &'a str,
        other_files: &'a [S],
    ) -> Self {
        let active = Input {
            uri,
            text: source,
            namespace: None,
            dependency: None,
        };
        Self::build(std::iter::once(active).chain(other_files.iter().map(Input::of)))
    }

    /// Like [`Project::new`], from schemas the caller already parsed.
    pub fn from_parsed(files: impl IntoIterator<Item = (&'a Url, &'a str, Arc<Document>)>) -> Self {
        let docs = files
            .into_iter()
            .map(|(uri, source, document)| {
                ProjectDoc::new(uri, source, document, imports::namespace_of(uri), None)
            })
            .collect();

        Self::empty(docs)
    }

    /// `docs` and nothing else: no manifest, so no dependencies, settings or
    /// wire entries.
    fn empty(docs: Vec<ProjectDoc<'a>>) -> Self {
        Self {
            docs,
            unparsed: vec![],
            has_manifest: false,
            name: String::new(),
            languages: vec![],
            dependencies: vec![],
            package_docs: BTreeMap::new(),
            settings: Default::default(),
            settings_error: None,
            wire_entries: vec![],
            config: None,
            dependency_configs: vec![],
            dependency_settings: BTreeMap::new(),
            wire_entries_complete: false,
            edition: comline_core::edition::Edition::LATEST,
            connections: vec![],
        }
    }

    fn build(inputs: impl Iterator<Item = Input<'a>>) -> Self {
        // Materialized up front (not just streamed) so a cross-package
        // `settings` reference can be resolved against every dependency
        // file regardless of where in the input order the local manifest
        // happens to fall relative to them.
        let inputs: Vec<Input<'a>> = inputs.collect();

        let mut project = Self::empty(vec![]);
        // What the guarantee check needs of the manifests, noted as they pass.
        let mut own_frozen = false;
        // Each dependency manifest: its name, whether it froze whole, and
        // whether it has dependencies of its own (which the view doesn't hold).
        let mut dependency_manifests: Vec<(String, bool, bool)> = vec![];

        for &input in &inputs {
            if source::is_manifest(input.uri) {
                match input.dependency {
                    // A dependency's own manifest: what its package says about itself.
                    Some(name) => {
                        project
                            .wire_entries
                            .extend(source::declared_wire_entries(input.text));
                        let frozen = source::frozen_config(
                            input.text,
                            source::disk_path(input.uri).as_deref(),
                        );
                        dependency_manifests.push((
                            name.to_string(),
                            frozen.complete,
                            !source::declared_dependencies(input.text).is_empty(),
                        ));
                        if let Some(units) = frozen.units {
                            project.dependency_configs.push((name.to_string(), units));
                        }
                        project
                            .dependency_settings
                            .insert(name.to_string(), source::declared_settings(input.text));
                        if let Some(docs) = module_docs(input.text) {
                            project.package_docs.insert(name.to_string(), docs);
                        }
                    }
                    None => {
                        project.has_manifest = true;
                        project.name = crate::parser::parse_congregation(input.text)
                            .map(|congregation| congregation.name.value)
                            .unwrap_or_default();
                        project
                            .wire_entries
                            .extend(source::declared_wire_entries(input.text));
                        project.dependencies = source::declared_dependencies(input.text);
                        project.languages = source::declared_languages(input.text);
                        project.edition = source::declared_edition(input.text);
                        project.connections =
                            crate::analysis::connections::declared_table(input.text);
                        let frozen = source::frozen_config(
                            input.text,
                            source::disk_path(input.uri).as_deref(),
                        );
                        own_frozen = frozen.complete && frozen.units.is_some();
                        project.config = frozen.units;
                        match source::resolve_cross_package_settings(input.text, &inputs) {
                            Some(Ok(dict)) => project.settings = dict,
                            Some(Err(message)) => project.settings_error = Some(message),
                            None => project.settings = source::declared_settings(input.text),
                        }
                    }
                }
                continue;
            }

            let namespace = input
                .namespace
                .map(<[String]>::to_vec)
                .unwrap_or_else(|| imports::namespace_of(input.uri));
            match parse_cache::parse(input.uri, input.text) {
                Some(document) => project.docs.push(ProjectDoc::new(
                    input.uri,
                    input.text,
                    document,
                    namespace,
                    input.dependency,
                )),
                None => project.unparsed.push(namespace),
            }
        }

        // Complete when the build's own view is: the package's manifest, whole;
        // every dependency it declares, with its manifest, whole, and none of
        // those declaring dependencies the view doesn't hold; and a package
        // setting that resolved. (A schema that doesn't parse might be the
        // one that states the package's handshake.)
        project.wire_entries_complete = own_frozen
            && project.settings_error.is_none()
            && project.unparsed.is_empty()
            && project.dependencies.iter().all(|declared| {
                dependency_manifests
                    .iter()
                    .any(|(name, complete, _)| *name == declared.name && *complete)
            })
            && dependency_manifests
                .iter()
                .all(|(_, complete, has_own)| *complete && !has_own);

        project
    }

    /// What core's guarantee check reads of `docs[doc]`'s package: the
    /// wire entries its manifest and its dependencies' declare, and its `wire`
    /// defaults - core's [`WireEntries::of`], from the manifests this view has
    /// rather than a `ProjectContext` (which holds `Rc`s, and so can't live in
    /// a view an async server holds).
    ///
    /// [`WireEntries::complete`] says whether the view is the whole picture. Where
    /// it isn't - no manifest, a profile or a dependency that can't be read,
    /// a dependency's own dependencies not in view - the answer is core's
    /// incomplete one, which skips what it can't see instead of guessing.
    /// A dependency's own schemas are judged by its own package, not this one.
    ///
    /// [`WireEntries::of`]: comline_core::schema::ir::unverified::WireEntries::of
    /// [`WireEntries::complete`]: comline_core::schema::ir::unverified::WireEntries::complete
    pub fn wire_entries_for(&self, doc: usize) -> comline_core::schema::ir::unverified::WireEntries<'_> {
        use comline_core::package::config::ir::frozen;
        use comline_core::schema::idl::annotations::DEFAULT_ENVELOPE;

        let (Some(own), None) = (self.config.as_deref(), self.docs[doc].dependency) else {
            return Default::default();
        };
        let dependencies = self.dependency_configs.iter().flat_map(|(_, units)| units);
        let (format, envelope) = frozen::wire(own);
        comline_core::schema::ir::unverified::WireEntries {
            declared: own.iter().chain(dependencies).collect(),
            format,
            envelope: Some(envelope.unwrap_or(DEFAULT_ENVELOPE)),
            complete: self.wire_entries_complete,
        }
    }

    /// What `connections` states for each set, as core's checks take it.
    pub fn connection_table(
        &self,
    ) -> Vec<(
        String,
        comline_core::package::config::ir::interpreter::freezing::SetWire,
    )> {
        self.connections
            .iter()
            .map(|entry| (entry.name.clone(), entry.wire.clone()))
            .collect()
    }

    pub fn index_of(&self, uri: &Url) -> Option<usize> {
        self.docs.iter().position(|d| d.uri == uri)
    }

    /// What `written`, a name in a type position of `docs[doc]`, refers to, by
    /// the file's own scope - the way `comline build` sees it (core#290):
    /// 1. a declaration in that same file;
    /// 2. what one of that file's own `use`s brings in: a name it imports (or
    ///    its `as` alias, so the target's real name comes back), or a
    ///    namespace to qualify with (`types::User`, `b::Invoice`);
    /// 3. a full path from a root, which needs no `use` (`package::types::User`).
    ///
    /// A whole-namespace `use` brings in only its own name: after
    /// `use package::types`, `types::User` refers to `User` and a bare `User`
    /// to nothing. Nothing else: a name the file never brings in refers to
    /// nothing, even where another file declares it - for diagnostics,
    /// references and rename, and for go-to-definition and hover alike. The
    /// missing `use` is the diagnostic's to report, and its quick fix's to add.
    pub fn resolve(&self, doc: usize, written: &str, namespace: Namespace) -> Option<Target> {
        if let Some(target) = self.local(doc, written, namespace) {
            return Some(target);
        }
        if namespace != Namespace::Declaration {
            return None;
        }
        let names = Names::of(self);
        self.resolve_in(&names.scope(doc), doc, written, namespace)
    }

    /// A declaration of `docs[doc]` itself named `written` (a bare name).
    fn local(&self, doc: usize, written: &str, namespace: Namespace) -> Option<Target> {
        if written.contains("::") {
            return None;
        }
        let symbol = self.docs[doc].symbols.index_in(written, namespace)?;
        Some(Target { doc, symbol })
    }

    /// [`Project::resolve`] with the file's `scope` already built: what a loop
    /// over many names asks.
    pub(crate) fn resolve_in(
        &self,
        scope: &Scope<'_>,
        doc: usize,
        written: &str,
        namespace: Namespace,
    ) -> Option<Target> {
        if let Some(target) = self.local(doc, written, namespace) {
            return Some(target);
        }
        if namespace != Namespace::Declaration {
            return None;
        }
        match scope.resolve(written) {
            Ok(resolved) => match resolved.target {
                Some((schema, name)) => {
                    let index = self.docs.iter().position(|d| d.namespace == schema)?;
                    let symbol = self.docs[index].symbols.index_in(&name, namespace)?;
                    Some(Target { doc: index, symbol })
                }
                // A `use` core can't read into a schema (the legacy `import`,
                // one that doesn't resolve): by the older rule, where it stood
                // for its own name.
                None if !written.contains("::") => self.resolve_wide(doc, written, namespace),
                None => None,
            },
            Err(_) => None,
        }
    }

    /// What `name`, written in `docs[doc]`, refers to by the older, wider rule:
    /// a declaration in that same file, or a sibling that one of that file's
    /// own `use`/`import`s brings `name` into scope from
    /// (`imports::resolve_symbol`), where a whole-namespace `use` brings in
    /// every name the schema has. Still how a validator, a constant or an error
    /// a `use` brings in is read, as core reads them.
    pub(crate) fn resolve_wide(
        &self,
        doc: usize,
        name: &str,
        namespace: Namespace,
    ) -> Option<Target> {
        let here = &self.docs[doc];

        if let Some(symbol) = here.symbols.index_in(name, namespace) {
            return Some(Target { doc, symbol });
        }

        // A settings preset is only ever named by an `@settings = Name` in
        // the same schema - there is no `use` that brings one into scope -
        // so the cross-file steps below are the declaration namespace's.
        if namespace != Namespace::Declaration {
            return None;
        }

        let indices: Vec<usize> = self.others(doc).map(|(i, _)| i).collect();
        let files: Vec<ProjectFile> = self.others(doc).map(|(_, d)| d.as_file()).collect();

        let found = imports::resolve_symbol(name, &here.imports, &files)?;
        let index = indices[files.iter().position(|f| std::ptr::eq(f, found.file))?];
        let symbol = self.docs[index]
            .symbols
            .index_in(&found.real_name, namespace)?;
        Some(Target { doc: index, symbol })
    }

    /// The declaration a cursor sits directly on - its own name, in
    /// whatever namespace it belongs to.
    ///
    /// Resolved by position, so it is exact: the right answer needs no
    /// guess about which namespace the name was meant in, and holds even
    /// where two declarations do share a name.
    pub fn target_at(&self, doc: usize, offset: usize) -> Option<Target> {
        self.docs[doc]
            .symbols
            .index_at_offset(offset)
            .map(|symbol| Target { doc, symbol })
    }

    /// What the cursor at `offset` names.
    ///
    /// A declaration's own name resolves by position; anything else is a
    /// reference, resolved by name in whatever namespace its position
    /// allows. Shared by go-to-definition, find-references and rename so
    /// the three cannot disagree about which `Test` is meant.
    pub fn target_at_cursor(&self, doc: usize, source: &str, offset: usize) -> Option<Target> {
        if let Some(target) = self.target_at(doc, offset) {
            return Some(target);
        }
        let (start, end) = crate::util::word_range_at(source, offset)?;
        let namespace = symbols::namespace_at(source, offset);
        // In a type position the name is the whole path the cursor ends
        // (`types::User`, `b::Invoice`, `package::types::User`); its other
        // segments name a namespace, not a declaration. A `use`'s path is
        // read as it always was, by the name under the cursor.
        let written = match crate::util::path_at(source, offset) {
            Some(path) if !modules::in_use_statement(source, offset) => {
                if path.continues {
                    return None;
                }
                path.segments.join("::")
            }
            // In a `use`, the name written is the item it imports, whatever it
            // is bound as here (`Message` in `use a::Message as Msg`).
            _ => {
                let word = &source[start..end];
                return self
                    .resolve(doc, word, namespace)
                    .or_else(|| self.resolve_wide(doc, word, namespace));
            }
        };
        self.resolve(doc, &written, namespace)
    }

    /// The symbol `target` names.
    pub fn symbol(&self, target: &Target) -> Option<&Symbol> {
        self.docs[target.doc].symbols.by_index(target.symbol)
    }

    /// The declaration site of `target`.
    pub fn declaration(&self, target: &Target) -> Option<Location> {
        self.symbol(target).map(|s| s.location.clone())
    }

    /// Every reference to `target` across the project, declaration
    /// excluded: type positions anywhere that resolve to it (written as
    /// its name or as an `as` alias of it), plus the name as written inside
    /// a `use` line that imports it.
    pub fn references(&self, target: &Target) -> Vec<Reference> {
        let mut found = Vec::new();
        let Some(target_name) = self.symbol(target).map(|s| s.name.as_str()) else {
            return found;
        };
        let names = Names::of(self);

        for (index, doc) in self.docs.iter().enumerate() {
            // A dependency's own files aren't this package's to search: their
            // `use`s are written against the dependency, not under its name.
            if doc.dependency.is_some() {
                continue;
            }
            let mut seen = BTreeSet::new();
            let scope = names.scope(index);

            for span in type_spans(&doc.document) {
                // Each name as written (`User`, `types::User`); the symbol it
                // names is the last segment.
                for written in named_types(span.1) {
                    // A type position, so the declaration namespace - a
                    // settings preset of the same name is a different
                    // symbol and must not be swept up here.
                    // In scope only: a file naming `User` without importing
                    // it doesn't refer to this one, and rename mustn't edit it.
                    if self
                        .resolve_in(&scope, index, written, Namespace::Declaration)
                        .as_ref()
                        != Some(target)
                    {
                        continue;
                    }
                    let name = written.rsplit("::").next().unwrap_or(written);
                    for offset in path_occurrences(doc.source, span.0, written) {
                        if seen.insert(offset) {
                            found.push(self.reference(doc, offset, name, name == target_name));
                        }
                    }
                }
            }

            if index != target.doc {
                found.extend(self.use_line_references(index, target));
            }
        }

        found
    }

    /// The target's own name written in a `use` line of `docs[doc]` that
    /// actually imports it from the target's file (`use types::User`,
    /// `use types::{User, Post}`, the `User` in `use types::User as U`).
    fn use_line_references(&self, doc: usize, target: &Target) -> Vec<Reference> {
        let here = &self.docs[doc];
        let siblings: Vec<ProjectFile> = self.others(doc).map(|(_, d)| d.as_file()).collect();
        let target_uri = self.docs[target.doc].uri;
        let Some(target_name) = self.symbol(target).map(|s| s.name.clone()) else {
            return Vec::new();
        };

        here.imports
            .iter()
            .filter(|u| {
                imports::resolve_symbol(&target_name, std::slice::from_ref(*u), &siblings)
                    .is_some_and(|r| r.file.uri == target_uri && r.real_name == target_name)
            })
            .flat_map(|u| {
                occurrences_in(here.source, u.span, &target_name)
                    .into_iter()
                    .filter(move |&offset| !follows_keyword(&here.source[u.span.0..offset], "as"))
            })
            .map(|offset| self.reference(here, offset, &target_name, true))
            .collect()
    }

    fn reference(
        &self,
        doc: &ProjectDoc,
        offset: usize,
        name: &str,
        spelled_as_target: bool,
    ) -> Reference {
        Reference {
            location: Location {
                uri: doc.uri.clone(),
                range: byte_range_to_lsp_range(doc.source, offset, offset + name.len()),
            },
            spelled_as_target,
        }
    }

    fn others(&self, doc: usize) -> impl Iterator<Item = (usize, &ProjectDoc<'a>)> {
        self.docs.iter().enumerate().filter(move |(i, _)| *i != doc)
    }
}

/// One file handed to [`Project::build`].
#[derive(Clone, Copy)]
struct Input<'a> {
    uri: &'a Url,
    text: &'a str,
    namespace: Option<&'a [String]>,
    dependency: Option<&'a str>,
}

impl<'a> Input<'a> {
    fn of<S: ProjectSource>(file: &'a S) -> Self {
        Input {
            uri: file.uri(),
            text: file.text(),
            namespace: file.namespace(),
            dependency: file.dependency(),
        }
    }
}

impl<'a> ProjectSource for Input<'a> {
    fn uri(&self) -> &Url {
        self.uri
    }
    fn text(&self) -> &str {
        self.text
    }
    fn namespace(&self) -> Option<&[String]> {
        self.namespace
    }
    fn dependency(&self) -> Option<&str> {
        self.dependency
    }
}

impl<'a> ProjectDoc<'a> {
    fn new(
        uri: &'a Url,
        source: &'a str,
        document: Arc<Document>,
        namespace: Vec<String>,
        dependency: Option<&'a str>,
    ) -> Self {
        let symbols = symbols::build_symbol_table(&document, uri, source);
        let imports = imports::resolved_imports(&document, &namespace);
        let docs = module_docs(source);
        Self {
            uri,
            source,
            document,
            symbols,
            imports,
            namespace,
            dependency,
            docs,
        }
    }

    fn as_file(&self) -> ProjectFile<'a> {
        ProjectFile {
            uri: self.uri,
            source: self.source,
            namespace: self.namespace.clone(),
        }
    }
}

/// Whole-word occurrences of `name` inside `span` that name a symbol, not a
/// namespace segment - i.e. not immediately followed by `::` (in
/// `use User::User`, only the second one).
fn occurrences_in(source: &str, span: (usize, usize), name: &str) -> Vec<usize> {
    let (start, text) = clamped(source, span);

    word_occurrences(text, name)
        .into_iter()
        .filter(|&i| !text[i + name.len()..].starts_with("::"))
        .map(|i| start + i)
        .collect()
}

/// Where the last segment of `written` (`User` in `types::User`) is in `span`
/// each time `written` is written there as a whole path - not part of a longer
/// one, and, for a bare name, not the end of a qualified one: in
/// `use User::User`, only the second `User` is the symbol.
fn path_occurrences(source: &str, span: (usize, usize), written: &str) -> Vec<usize> {
    let (start, text) = clamped(source, span);
    let name_len = written.rsplit("::").next().map_or(0, str::len);
    let part_of_path = |c: char| crate::util::is_ident_char(c) || c == ':';

    text.match_indices(written)
        .filter(|&(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + written.len()..].chars().next();
            !before.is_some_and(part_of_path) && !after.is_some_and(part_of_path)
        })
        .map(|(i, _)| start + i + written.len() - name_len)
        .collect()
}

/// Every type position in a document, with its byte span.
fn type_spans(document: &Document) -> Vec<((usize, usize), &Type)> {
    let mut spans = Vec::new();

    for decl in &document.0 {
        match &**decl {
            Declaration::Struct(s) => spans.extend(field_type_spans(s.fields())),
            Declaration::Error(e) => spans.extend(field_type_spans(e.fields())),
            Declaration::Validator(v) => {
                spans.extend(
                    v.properties
                        .iter()
                        .map(|p| (p.property_type.span, &p.property_type.value)),
                );
            }
            Declaration::Protocol(p) => {
                for func in p.functions() {
                    if let Some(args) = func.args() {
                        spans.push((args.first().arg_type_span(), args.first().arg_type()));
                        for arg in args.rest() {
                            let arg = arg.arg_type();
                            spans.push((arg.arg_type_span(), arg.arg_type()));
                        }
                    }
                    if let Some(ret) = func.return_type() {
                        spans.push((ret.return_type_span(), ret.return_type()));
                    }
                }
            }
            Declaration::Const(c) => spans.push((c.type_def_span(), c.type_def())),
            Declaration::TypeAlias(t) => spans.push((t.target_type_span(), t.target_type())),
            Declaration::Import(_)
            | Declaration::Use(_)
            | Declaration::Enum(_)
            | Declaration::Settings(_) => {}
        }
    }

    spans
}

/// Each field's type, with its span.
fn field_type_spans(
    fields: &[rust_sitter::Spanned<Field>],
) -> impl Iterator<Item = ((usize, usize), &Type)> {
    fields.iter().map(|f| (f.field_type_span(), f.field_type()))
}

/// The named types `ty` refers to, as written (`User`, or qualified
/// `types::User`), through arrays and unions.
fn named_types(ty: &Type) -> BTreeSet<&str> {
    match ty {
        Type::Named(name) => BTreeSet::from([name.text.as_str()]),
        Type::Array(array) => named_types(array.elem_type()),
        Type::Union(union) => union.members().iter().flat_map(named_types).collect(),
        _ => BTreeSet::new(),
    }
}

/// Every named type written in `doc`'s type positions: its text as written
/// (`Message`, or qualified `types::Message`) and the byte offset each
/// occurrence starts at. A bare name is never matched inside a qualified one.
pub(crate) fn named_type_sites(doc: &ProjectDoc) -> Vec<(String, usize)> {
    let mut sites = BTreeSet::new();

    for (span, ty) in type_spans(&doc.document) {
        let (start, text) = clamped(doc.source, span);
        for name in named_types(ty) {
            for i in word_occurrences(text, name) {
                if !text[..i].ends_with("::") && !text[i + name.len()..].starts_with("::") {
                    sites.insert((start + i, name.to_string()));
                }
            }
        }
    }

    sites
        .into_iter()
        .map(|(offset, name)| (name, offset))
        .collect()
}

/// Each field's annotations, with the field's span.
fn field_annotations(
    fields: &[rust_sitter::Spanned<Field>],
) -> impl Iterator<Item = ((usize, usize), Vec<&Annotation>)> {
    fields.iter().map(|f| (f.span, f.annotations()))
}

/// Every validator a file names in a `@validators = [...]` list, called or
/// bare, with the byte offset of each occurrence - on a field (of a struct or an error) or
/// a `type` alias, the places core accepts the list.
pub(crate) fn validator_sites(doc: &ProjectDoc) -> Vec<(String, usize)> {
    let mut spans: Vec<((usize, usize), Vec<&Annotation>)> = Vec::new();
    for decl in &doc.document.0 {
        match &**decl {
            Declaration::Struct(s) => spans.extend(field_annotations(s.fields())),
            Declaration::Error(e) => spans.extend(field_annotations(e.fields())),
            Declaration::TypeAlias(t) => spans.push((decl.span, t.annotations())),
            _ => {}
        }
    }

    let mut sites = BTreeSet::new();
    for (span, annotations) in spans {
        let names: BTreeSet<&str> = annotations
            .iter()
            .filter(|a| a.key.text == "validators")
            .filter_map(|a| match &a.assignment.as_ref()?.value {
                AnnotationValue::List(list) => {
                    Some(list.items.iter().map(|call| call.name.text.as_str()))
                }
                AnnotationValue::Scalar(_) | AnnotationValue::Dict(_) => None,
            })
            .flatten()
            .collect();

        let (start, text) = clamped(doc.source, span);
        for name in names {
            for i in word_occurrences(text, name) {
                // An entry in the list: `[Name(`, `, Name]`, a bare `Name,`.
                let entry = text[i + name.len()..]
                    .trim_start()
                    .starts_with(['(', ',', ']']);
                let listed = text[..i].trim_end().ends_with(['[', ',']);
                if entry && listed {
                    sites.insert((start + i, name.to_string()));
                }
            }
        }
    }

    sites
        .into_iter()
        .map(|(offset, name)| (name, offset))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::source::SourceFile;

    fn files(list: &[(&str, &str)]) -> Vec<(Url, String)> {
        list.iter()
            .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
            .collect()
    }

    fn lines(refs: &[Reference]) -> Vec<(String, u32, u32)> {
        let mut out: Vec<_> = refs
            .iter()
            .map(|r| {
                let file = r
                    .location
                    .uri
                    .path()
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_string();
                (
                    file,
                    r.location.range.start.line,
                    r.location.range.start.character,
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn validator_sites_are_the_calls_in_a_validators_list() {
        let all = files(&[(
            "file:///a.ids",
            "@validators = [Len(max = 3), Pos]\ntype T = string\n\nstruct S {\n    @validators = [ Len() ]\n    Len: string\n}\n",
        )]);
        let project = Project::new(all.iter());
        let sites = validator_sites(&project.docs[0]);
        let source = &all[0].1;
        let at = |n: usize| source.match_indices("Len").nth(n).unwrap().0;
        assert_eq!(
            sites,
            vec![
                ("Len".to_string(), at(0)),
                ("Pos".to_string(), source.find("Pos").unwrap()),
                ("Len".to_string(), at(1)),
            ],
            "not the field named `Len`"
        );
    }

    #[test]
    fn every_reference_has_its_own_position() {
        // The old handler found each reference with `source.find(name)` -
        // every one of them landed on the first `User` in the file.
        let all = files(&[(
            "file:///a.ids",
            "struct User {\n    name: string\n}\n\nstruct A {\n    u: User\n}\n\nstruct B {\n    list: User[]\n}\n",
        )]);
        let project = Project::new(all.iter());
        let target = project.resolve(0, "User", Namespace::Declaration).unwrap();

        let refs = project.references(&target);
        assert_eq!(
            lines(&refs),
            vec![("a.ids".into(), 5, 7), ("a.ids".into(), 9, 10)]
        );
    }

    /// A file naming `User` without importing it doesn't refer to another
    /// file's `User` - so rename leaves it alone, and navigation doesn't go
    /// there either.
    #[test]
    fn a_name_the_file_never_imports_refers_to_nothing() {
        let all = files(&[
            ("file:///types.ids", "struct User {\n    name: string\n}\n"),
            ("file:///api.ids", "struct S {\n    u: User\n}\n"),
        ]);
        let project = Project::new(all.iter());
        let target = project.resolve(0, "User", Namespace::Declaration).unwrap();
        assert_eq!(
            lines(&project.references(&target)),
            Vec::<(String, u32, u32)>::new()
        );

        assert_eq!(project.resolve(1, "User", Namespace::Declaration), None);
    }

    #[test]
    fn references_follow_use_scoping_across_files() {
        let all = files(&[
            ("file:///types.ids", "struct Message {\n    text: string\n}\n"),
            ("file:///other.ids", "struct Message {\n    other: bool\n}\n"),
            ("file:///chat.ids", "use package::types::Message\n\nprotocol Chat {\n    function send(Message) -> Message;\n}\n"),
            ("file:///unrelated.ids", "use package::other::Message\n\nstruct S {\n    m: Message\n}\n"),
        ]);
        let project = Project::new(all.iter());
        let target = project
            .resolve(0, "Message", Namespace::Declaration)
            .unwrap();

        let refs = project.references(&target);
        assert_eq!(
            lines(&refs),
            vec![
                ("chat.ids".into(), 0, 20),
                ("chat.ids".into(), 3, 18),
                ("chat.ids".into(), 3, 30)
            ],
            "only `chat.ids` imports `types::Message`; `unrelated.ids` imports `other`'s"
        );
    }

    #[test]
    fn an_alias_counts_as_a_reference_but_is_not_spelled_as_the_target() {
        let all = files(&[
            (
                "file:///types.ids",
                "struct Message {\n    text: string\n}\n",
            ),
            (
                "file:///chat.ids",
                "use package::types::Message as Msg\n\nstruct S {\n    m: Msg\n}\n",
            ),
        ]);
        let project = Project::new(all.iter());
        let target = project.resolve(1, "Msg", Namespace::Declaration).unwrap();
        assert_eq!(target.doc, 0);
        assert_eq!(project.symbol(&target).unwrap().name, "Message");

        let refs = project.references(&target);
        let mut spelled: Vec<_> = refs
            .iter()
            .map(|r| (r.location.range.start.line, r.spelled_as_target))
            .collect();
        spelled.sort();
        assert_eq!(
            spelled,
            vec![(0, true), (3, false)],
            "the `use` line's `Message`, then `m: Msg`"
        );
    }

    #[test]
    fn a_namespace_segment_with_the_same_name_is_not_a_reference() {
        let all = files(&[
            (
                "file:///pkg/src/User.ids",
                "struct User {\n    name: string\n}\n",
            ),
            (
                "file:///pkg/src/app.ids",
                "use User::User\n\nstruct S {\n    u: User\n}\n",
            ),
        ]);
        let project = Project::new(all.iter());
        let target = project.resolve(0, "User", Namespace::Declaration).unwrap();

        let refs = project.references(&target);
        assert_eq!(
            lines(&refs),
            vec![("app.ids".into(), 0, 10), ("app.ids".into(), 3, 7)],
            "the namespace `User::` at column 4 is not the struct"
        );
    }

    #[test]
    fn a_local_declaration_shadows_an_import() {
        let all = files(&[
            ("file:///types.ids", "struct Message {\n    text: string\n}\n"),
            ("file:///chat.ids", "use package::types::Message\n\nstruct Message {\n    local: bool\n}\n\nstruct S {\n    m: Message\n}\n"),
        ]);
        let project = Project::new(all.iter());
        let target = project
            .resolve(0, "Message", Namespace::Declaration)
            .unwrap();

        let refs = project.references(&target);
        assert_eq!(
            lines(&refs),
            vec![("chat.ids".into(), 0, 20)],
            "`m: Message` is the local struct; only the `use` line names `types`'s"
        );
    }

    #[test]
    fn a_resolved_cross_package_settings_reference_becomes_the_projects_settings() {
        use comline_core::settings::value::SettingsValue;

        let manifest = "congregation app\nspecification_version = 1\n\n\
            dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n\n\
            settings = shared::settings::Strict\n";
        let other = [
            SourceFile::local(
                Url::parse("file:///pkg/config.idp").unwrap(),
                manifest.to_string(),
            ),
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/policy.ids").unwrap(),
                "settings Strict {\n    max_depth = 4\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "policy".to_string()],
            ),
        ];
        let project = Project::new(other.iter());

        assert_eq!(
            project.settings.get("max_depth"),
            Some(&SettingsValue::Integer(4))
        );
        assert!(
            project.settings_error.is_none(),
            "{:?}",
            project.settings_error
        );
    }

    #[test]
    fn an_unresolvable_cross_package_settings_reference_sets_settings_error() {
        let manifest = "congregation app\nspecification_version = 1\n\n\
            settings = nonexistent::settings::Strict\n";
        let other = [SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            manifest.to_string(),
        )];
        let project = Project::new(other.iter());

        assert!(project.settings.is_empty());
        let error = project
            .settings_error
            .expect("should carry the resolution error");
        assert!(
            error.contains("no dependency named `nonexistent`"),
            "got: {error}"
        );
    }

    #[test]
    fn input_order_does_not_matter_for_cross_package_settings_resolution() {
        // The dependency file arriving BEFORE the local manifest in the
        // input iterator must still resolve - `build` materializes inputs
        // up front specifically so this doesn't depend on caller ordering
        // (unlike backend.rs's real package_view, which happens to push
        // local files first today).
        use comline_core::settings::value::SettingsValue;

        let manifest = "congregation app\nspecification_version = 1\n\n\
            dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n\n\
            settings = shared::settings::Strict\n";
        let other = [
            SourceFile::of_dependency(
                Url::parse("file:///shared/src/policy.ids").unwrap(),
                "settings Strict {\n    max_depth = 4\n}\n".to_string(),
                "shared",
                vec!["shared".to_string(), "policy".to_string()],
            ),
            SourceFile::local(
                Url::parse("file:///pkg/config.idp").unwrap(),
                manifest.to_string(),
            ),
        ];
        let project = Project::new(other.iter());

        assert_eq!(
            project.settings.get("max_depth"),
            Some(&SettingsValue::Integer(4))
        );
    }

    // ---- qualified references (ComlineProject/language-server#124, core#290) ----

    #[test]
    fn a_whole_namespace_use_brings_in_only_its_name() {
        let all = files(&[
            ("file:///pkg/src/types.ids", "struct User {\n    name: string\n}\n"),
            (
                "file:///pkg/src/chat.ids",
                "use package::types\n\nstruct S {\n    a: types::User\n    b: User\n}\n",
            ),
        ]);
        let project = Project::new(all.iter());
        let target = project
            .resolve(1, "types::User", Namespace::Declaration)
            .expect("through the namespace");
        assert_eq!(
            (target.doc, project.symbol(&target).unwrap().name.as_str()),
            (0, "User")
        );
        assert_eq!(
            project.resolve(1, "User", Namespace::Declaration),
            None,
            "nothing in `types` is in scope bare"
        );

        // Only the qualified one refers to it, and at its own `User`.
        assert_eq!(lines(&project.references(&target)), vec![("chat.ids".into(), 3, 14)]);
    }

    #[test]
    fn every_spelling_of_a_path_reaches_the_same_declaration() {
        let chat = "use package::billing\nuse package::billing::api as b\nuse package::billing::api::Invoice\n\n\
            struct S {\n    a: billing::api::Invoice\n    b: b::Invoice\n    c: package::billing::api::Invoice\n    d: Invoice\n}\n";
        let all = files(&[
            (
                "file:///pkg/src/billing/api.ids",
                "struct Invoice {\n    id: u64\n}\n",
            ),
            ("file:///pkg/src/chat.ids", chat),
        ]);
        let project = Project::new(all.iter());
        let want = project
            .resolve(1, "Invoice", Namespace::Declaration)
            .expect("by its `use`");
        assert_eq!(want.doc, 0);
        for written in [
            "billing::api::Invoice",
            "b::Invoice",
            "package::billing::api::Invoice",
        ] {
            assert_eq!(
                project.resolve(1, written, Namespace::Declaration).as_ref(),
                Some(&want),
                "{written}"
            );
        }

        // Each is a reference at its last segment, and the `use` that imports it.
        assert_eq!(
            lines(&project.references(&want)),
            vec![
                ("chat.ids".into(), 2, 27),
                ("chat.ids".into(), 5, 21),
                ("chat.ids".into(), 6, 10),
                ("chat.ids".into(), 7, 30),
                ("chat.ids".into(), 8, 7),
            ]
        );
    }

    #[test]
    fn a_name_that_is_no_qualifier_resolves_nothing() {
        let all = files(&[
            ("file:///pkg/src/types.ids", "struct User {\n    name: string\n}\n"),
            (
                "file:///pkg/src/chat.ids",
                "use package::types as t\nuse package::types::User\n\nstruct S {\n    a: User\n}\n",
            ),
        ]);
        let project = Project::new(all.iter());
        // After an alias the namespace's own name isn't in scope, and an
        // imported item has nothing under it.
        assert_eq!(project.resolve(1, "types::User", Namespace::Declaration), None);
        assert_eq!(project.resolve(1, "User::User", Namespace::Declaration), None);
        assert!(project.resolve(1, "t::User", Namespace::Declaration).is_some());
    }

    #[test]
    fn a_cursor_on_a_path_resolves_by_the_whole_path() {
        let chat = "use package::billing\n\nstruct Invoice {\n    mine: bool\n}\n\n\
            struct S {\n    a: billing::api::Invoice\n    b: Invoice\n}\n";
        let all = files(&[
            (
                "file:///pkg/src/billing/api.ids",
                "struct Invoice {\n    id: u64\n}\n",
            ),
            ("file:///pkg/src/chat.ids", chat),
        ]);
        let project = Project::new(all.iter());
        let at = |needle: &str| {
            let offset = chat.find(needle).unwrap();
            project.target_at_cursor(1, chat, offset)
        };
        // The qualified one is billing's, the bare one is this file's own.
        let qualified = at("Invoice\n    b").expect("through the path");
        assert_eq!(qualified.doc, 0);
        let bare = at("Invoice\n}").expect("the local struct");
        assert_eq!(bare.doc, 1);
        // A qualifier is a namespace, not a declaration.
        assert_eq!(at("billing::api"), None);
    }
}
