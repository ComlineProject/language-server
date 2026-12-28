//! What a file's names and `use`s leave to report, given the package's other
//! files: each name that isn't in scope, with what its quick fixes are made of,
//! and each `use` that doesn't resolve.
//!
//! What a name means is core's own rule (core#290, core#298), which [`Names`]
//! asks it for.
//!
//! Where a name comes from a schema that can't be read (one of a dependency
//! that isn't fetched, or that doesn't parse right now), there is no way to
//! know what it is, so it gets the benefit of the doubt: `comline package build` sees
//! everything and still catches a real mistake there; the editor shouldn't
//! invent one.

use std::collections::{BTreeMap, BTreeSet};

use comline_core::diagnostics::Diagnostic as CoreDiagnostic;
use comline_core::schema::idl::grammar::Declaration;
use comline_core::schema::ir::compiler::import_resolver::{
    absolute_first_segment, resolve_path, BARE_OWN_SCHEMA_PATH,
};
use comline_core::schema::ir::compiler::references::{
    locate, names_written, Refusal, Role, Written, QUALIFIER_NOT_IN_SCOPE,
};
use comline_core::utils::text::closest;
use lsp_types::SymbolKind;

use crate::project::imports::ResolvedUse;
use crate::project::names::{self, Names};
use crate::project::manifest::DependencyKind;
use crate::project::stdlib;
use crate::project::symbols::Namespace;
use crate::project::{Project, ProjectDoc};
use crate::text::{clamped, follows_keyword, word_occurrences};

/// What [`check`] found for one file.
pub struct ImportCheck {
    /// Each use of a bare name that's declared in another project file but not
    /// brought into scope by any `use` here: core's `reference::not-in-scope`,
    /// and what its quick fixes are made of (every file that declares the
    /// name).
    pub missing: Vec<MissingImport>,
    /// Each `use` that doesn't resolve - `comline package check` / `build` reject it.
    pub unresolved: Vec<UnresolvedImport>,
    /// Each `use` of a declared dependency there are no files for, so it
    /// can't be checked here.
    pub unverified: Vec<UnverifiedImport>,
    /// Each `use` that reaches one of the package's own schemas by a bare path
    /// (`use types::User`, for `use package::types::User`): core's own error
    /// for it, with its fix - see `bare_own_schema_paths`.
    pub bare_own: Vec<CoreDiagnostic>,
    /// What core's reference rule refuses in the file (core#290, core#298): a
    /// name nothing brought into scope, a qualifier that isn't in scope, a name
    /// defined twice - its own errors, with their fixes (see
    /// [`Names::reference_errors`]).
    pub references: Vec<CoreDiagnostic>,
    /// The names core's validation must not judge, as its units hold them, and
    /// where each is written: those of `references`, where the error is already
    /// that, and those of a schema that can't be read.
    pub stand_ins: BTreeMap<String, (usize, usize)>,
}

/// A `use` that doesn't resolve, the way core's `check_imports` sees it.
pub struct UnresolvedImport {
    /// Byte range to underline: the segment or item that doesn't resolve
    /// when it can be pinned down, else the whole `use`.
    pub range: (usize, usize),
    /// Core's wording: `no schema in this package or its dependencies
    /// matches 'typse::User'`, `schema 'types' doesn't declare 'Nope'`.
    pub detail: String,
    /// A close name that could replace `range` (the "did you mean").
    pub suggestion: Option<String>,
}

/// A `use` of a declared dependency there are no files for.
pub struct UnverifiedImport {
    pub range: (usize, usize),
    /// Why there are no files: not fetched yet, a registry source, ...
    pub reason: String,
}

/// One occurrence of a name that needs a `use`.
pub struct MissingImport {
    pub name: String,
    /// Byte range of this occurrence.
    pub range: (usize, usize),
    /// Every project file declaring `name` as what it is written for (a type,
    /// a constant, an error or a validator), in project order.
    pub candidates: Vec<Candidate>,
    /// The alias a `use` here already imports `name` under, if any - core
    /// binds only the alias (`use types::User as U` makes `U` usable, not
    /// `User`).
    pub imported_as: Option<String>,
}

/// A project file a missing name could be imported from.
pub struct Candidate {
    pub namespace: Vec<String>,
    /// Whether the file is one of the package's own. Its schemas are reached
    /// as `package::...`; a dependency's and `std`'s by their own names.
    pub own: bool,
    /// How the file is written through a namespace a `use` here brought in
    /// (`types` after `use package::types`, `b::sub` after
    /// `use package::billing as b`), when one reaches it: the other fix to a
    /// missing `use`.
    pub via: Option<String>,
}

impl Candidate {
    /// The path a `use` for `name` from this file would take:
    /// `package::types::User` for the package's own schema, `shared::models::Thing`
    /// for a dependency's.
    pub fn use_path(&self, name: &str) -> String {
        use_path(self.own, &self.namespace, name)
    }

    /// `name` written through a namespace a `use` here brought in
    /// (`types::User`), if one reaches the file.
    pub fn qualified(&self, name: &str) -> Option<String> {
        self.via.as_ref().map(|via| format!("{via}::{name}"))
    }
}

/// Where one `use` points, as far as the project's files can tell.
pub(crate) enum Target {
    /// A project file (index into `Project::docs`), with the rest of the path
    /// past its namespace (`["User"]` for `use types::User`, empty for
    /// `use types`, `use types::*` or `use types::{A, B}`).
    Found(usize, Vec<String>),
    /// No project file has the namespace (or any prefix of it) - a
    /// dependency that isn't fetched, a mistake, or a file the caller didn't
    /// pass.
    Outside,
}

pub fn check(project: &Project, doc: usize) -> ImportCheck {
    check_with(project, &Names::of(project), doc)
}

/// [`check`], with the project's [`Names`] already built.
pub fn check_with(project: &Project, names: &Names, doc: usize) -> ImportCheck {
    let here = &project.docs[doc];
    let scope = names.scope(doc);
    let any_name = names.may_bring_in_any(doc);
    let mut references = names.reference_errors(doc);
    let bindings = names::namespace_bindings(project, &here.imports);

    let mut stand_ins = BTreeMap::new();
    let mut missing = vec![];
    let written = names_written(&here.document.0);
    let spans = locate(Some(here.source), &written);
    for (written, (range, _)) in written.iter().zip(spans) {
        let refusal = match scope.resolve(&written.name) {
            Ok(found) => {
                // In scope, and all that can be told.
                if found.target.is_none() {
                    stand_ins.insert(found.frozen, range);
                }
                continue;
            }
            Err(refusal) => refusal,
        };
        let refused = references.iter().any(|error| error.span == Some(range));
        // A word written as a value where no constant can stand is an enum's
        // variant, for validation to judge.
        if refused || any_name || written.role != Role::Constant {
            stand_ins.insert(written.name.clone(), range);
        }
        if refused && refusal == (Refusal::NotInScope { namespace: false }) {
            missing.extend(missing_import(project, doc, &bindings, written, range));
        }
    }

    // Without the manifest the view may not be the whole package, so a
    // qualifier nothing here matches may be a dependency's name.
    references.retain(|error| error.code != QUALIFIER_NOT_IN_SCOPE || project.has_manifest);

    let bare_own = bare_own_schema_paths(names, doc);
    let (unresolved, unverified) = resolution(project, doc, &bare_own);
    ImportCheck {
        missing,
        unresolved,
        unverified,
        bare_own,
        references,
        stand_ins,
    }
}

/// Where the bare name `written` in `docs[doc]`, at `range`, could be imported
/// from, if another project file declares it.
fn missing_import(
    project: &Project,
    doc: usize,
    bindings: &[(String, Vec<String>)],
    written: &Written,
    range: (usize, usize),
) -> Option<MissingImport> {
    let name = &written.name;
    let candidates: Vec<Candidate> = project
        .docs
        .iter()
        .enumerate()
        .filter(|(i, d)| *i != doc && declares(d, name, written.role))
        .map(|(_, d)| Candidate {
            namespace: d.namespace.clone(),
            own: d.dependency.is_none(),
            via: through(bindings, &d.namespace),
        })
        .collect();

    let renamed = project.docs[doc].imports.iter().find(|u| {
        let path = &u.resolved.absolute_namespace;
        u.alias.is_some() && path.last() == Some(name) && !names::is_namespace(project, path)
    });
    (!candidates.is_empty()).then(|| MissingImport {
        name: name.clone(),
        range,
        candidates,
        imported_as: renamed.and_then(|u| u.alias.clone()),
    })
}

/// How the schema `namespace` is written from a name a whole-namespace `use`
/// brought in: through the deepest one it is under (`types`, or `b::sub`
/// after `use package::billing as b`).
pub(crate) fn through(bindings: &[(String, Vec<String>)], namespace: &[String]) -> Option<String> {
    let (name, path) = bindings
        .iter()
        .filter(|(_, path)| namespace.starts_with(path))
        .max_by_key(|(_, path)| path.len())?;
    let mut parts = vec![name.as_str()];
    parts.extend(namespace[path.len()..].iter().map(String::as_str));
    Some(parts.join("::"))
}

/// Every `use` in `docs[doc]` that doesn't resolve, by core's own rule
/// (`check_imports`): a path no schema of the project or of `std` matches, or
/// an item the matched schema doesn't declare. Two cases get the benefit of the
/// doubt: a schema that exists but doesn't parse right now, and a declared
/// dependency the project has no files for (reported as unverified, with the
/// reason).
///
/// Only with the package's `config.idp` in the project: without it, the
/// files at hand may not be the whole package (a single file in the
/// playground), and nothing could be called unresolved.
fn resolution(
    project: &Project,
    doc: usize,
    bare_own: &[CoreDiagnostic],
) -> (Vec<UnresolvedImport>, Vec<UnverifiedImport>) {
    if !project.has_manifest {
        return (vec![], vec![]);
    }
    let here = &project.docs[doc];

    let top_level: BTreeSet<&str> = project
        .docs
        .iter()
        .map(|d| &d.namespace)
        .chain(&project.unparsed)
        .filter_map(|namespace| namespace.first().map(String::as_str))
        .collect();
    let declared: BTreeMap<&str, &DependencyKind> = project
        .dependencies
        .iter()
        .map(|d| (d.name.as_str(), &d.kind))
        .collect();
    let indexed: BTreeSet<&str> = project.docs.iter().filter_map(|d| d.dependency).collect();

    let mut unresolved = Vec::new();
    let mut unverified = Vec::new();

    for decl in &here.document.0 {
        let Declaration::Use(use_stmt) = &decl.value else {
            continue;
        };
        let span = decl.span;
        let (_, text) = clamped(here.source, span);

        // Core stops at the bare path: the error is that, and nothing more
        // is said of the `use` until it's written `package::...`.
        if bare_own.iter().any(|d| d.span == Some(span)) {
            continue;
        }

        let resolved = resolve_path(&use_stmt.path, &here.namespace, None);
        let namespace = resolved.absolute_namespace.clone();
        let first = namespace.first().map(String::as_str).unwrap_or_default();
        let use_decl = ResolvedUse {
            resolved,
            alias: use_stmt.alias.as_ref().map(|a| a.name.text.clone()),
            span,
        };

        match target_of(project, Some(doc), &use_decl) {
            Target::Found(sibling, remaining) => {
                let target = &project.docs[sibling];
                let symbols = &use_decl.resolved.symbols;
                let named: Vec<String> =
                    if symbols == &["*"] || (symbols.is_empty() && remaining.is_empty()) {
                        vec![]
                    } else if !symbols.is_empty() {
                        symbols.clone()
                    } else {
                        vec![remaining.join("::")]
                    };

                let importable = importable_names(target);
                for name in named.iter().filter(|name| !importable.contains(*name)) {
                    let item = name.rsplit("::").next().unwrap_or(name);
                    let range = find_in(text, span.0, item, false);
                    unresolved.push(UnresolvedImport {
                        range: range.unwrap_or(span),
                        detail: format!(
                            "schema '{}' doesn't declare '{name}'",
                            target.namespace.join("::")
                        ),
                        suggestion: range.and(closest(item, importable.iter().map(String::as_str))),
                    });
                }
            }
            Target::Outside => {
                // A schema that exists but doesn't parse right now.
                if project
                    .unparsed
                    .iter()
                    .any(|u| !u.is_empty() && namespace.starts_with(u))
                {
                    continue;
                }

                if let Some(kind) = declared.get(first) {
                    if !indexed.contains(first) {
                        unverified.push(UnverifiedImport {
                            range: span,
                            reason: unverified_reason(first, kind),
                        });
                        continue;
                    }
                }

                // A directory of schemas, `std` or a dependency's name on its
                // own is a name to qualify with, as in core (core#290):
                // `use package::billing`, `use shared`.
                if use_decl.resolved.symbols.is_empty()
                    && names::is_namespace(project, &namespace)
                {
                    continue;
                }

                if first == stdlib::NAME {
                    unresolved.push(unknown_std_path(project, text, span, &namespace));
                    continue;
                }

                let known = top_level.contains(first) || declared.contains_key(first);
                let range = if known {
                    None
                } else {
                    find_in(text, span.0, first, true)
                };
                // One of the package's own schemas is reached through
                // `package::`, so that is what is suggested for a bare path to
                // it, as core does (core#286); a dependency's name and `std`
                // are absolute as they are.
                let bare = absolute_first_segment(&use_stmt.path) == Some(first);
                let suggestion = range
                    .and(closest(
                        first,
                        top_level.iter().copied().chain(declared.keys().copied()),
                    ))
                    .map(|closest| {
                        let own = top_level.contains(closest.as_str())
                            && !declared.contains_key(closest.as_str())
                            && !indexed.contains(closest.as_str())
                            && closest != stdlib::NAME;
                        match own && bare {
                            true => format!("package::{closest}"),
                            false => closest,
                        }
                    });
                unresolved.push(UnresolvedImport {
                    range: range.unwrap_or(span),
                    detail: format!(
                        "no schema in this package or its dependencies matches '{}'",
                        namespace.join("::")
                    ),
                    suggestion,
                });
            }
        }
    }

    (unresolved, unverified)
}

/// Every `use` in `docs[doc]` that reaches one of the package's own schemas
/// by a bare path: `use types::User`, where the package's own schemas are
/// reached as `package::...`, `parent::...` or `self::...`. These are core's own
/// errors (`import::bare-own-schema-path`, with the fix that writes
/// `package::`), and so worded, and fixed, as `comline package check` has it.
///
/// Without a `config.idp` in view too: a path that reaches a schema of the files
/// at hand is the package's own whether or not the rest of it is known.
fn bare_own_schema_paths(names: &Names, doc: usize) -> Vec<CoreDiagnostic> {
    let mut errors = names.import_errors(doc);
    errors.retain(|error| error.code == BARE_OWN_SCHEMA_PATH);
    errors
}

/// A `std::` path no std schema matches, worded like the build's, with the
/// closest std namespace (`std::htp` → `std::http`) as the quick fix for the
/// two segments written.
fn unknown_std_path(
    project: &Project,
    text: &str,
    span: (usize, usize),
    namespace: &[String],
) -> UnresolvedImport {
    let first_two = |namespace: &[String]| namespace[..namespace.len().min(2)].join("::");
    let written = first_two(namespace);
    let std_namespaces: BTreeSet<String> = project
        .docs
        .iter()
        .filter(|d| d.dependency == Some(stdlib::NAME))
        .map(|d| first_two(&d.namespace))
        .collect();
    let range = text
        .find(&written)
        .map(|i| (span.0 + i, span.0 + i + written.len()));
    UnresolvedImport {
        range: range.unwrap_or(span),
        detail: format!("std has no schema matching '{}'", namespace.join("::")),
        suggestion: range.and(closest(&written, std_namespaces.iter().map(String::as_str))),
    }
}

fn unverified_reason(name: &str, kind: &DependencyKind) -> String {
    match kind {
        DependencyKind::Git => {
            format!("dependency `{name}` isn't fetched yet — run `comline package check` to fetch it")
        }
        DependencyKind::Registry => {
            format!("dependency `{name}` comes from a registry, which isn't supported yet")
        }
        DependencyKind::Path(path) => format!("dependency `{name}` has no schemas at `{path}`"),
    }
}

/// The byte range of `word` in a `use` line's `text` (starting at `base`):
/// a namespace segment (followed by `::`) or an item (not followed by `::`,
/// and not the alias after `as`).
fn find_in(text: &str, base: usize, word: &str, segment: bool) -> Option<(usize, usize)> {
    word_occurrences(text, word)
        .into_iter()
        .find(|&i| {
            let followed_by_path = text[i + word.len()..].starts_with("::");
            followed_by_path == segment && !follows_keyword(&text[..i], "as")
        })
        .map(|i| (base + i, base + i + word.len()))
}

/// Every name a `use` can import from a schema: its types, protocols and
/// consts, plus errors (`! Name` throws), validators and settings - what
/// core's `check_imports` accepts.
pub(crate) fn importable_names(doc: &ProjectDoc) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = doc
        .symbols
        .all_symbols()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    names.extend(doc.document.0.iter().filter_map(|decl| match &decl.value {
        Declaration::Error(e) => Some(e.name.text.clone()),
        Declaration::Validator(v) => Some(v.name.text.clone()),
        // An unnamed settings block applies implicitly to its own file
        // and isn't importable by name.
        Declaration::Settings(s) => s.name.as_ref().map(|n| n.text.clone()),
        _ => None,
    }));
    names
}

/// The project file a `use` points at: the longest prefix of its namespace
/// that some project file other than `exclude` (the file the `use` is in) has.
/// A deeper file always wins: `use chat::admin::X` means `chat/admin.ids`
/// when it's open, not `chat.ids`.
pub(crate) fn target_of(
    project: &Project,
    exclude: Option<usize>,
    use_decl: &ResolvedUse,
) -> Target {
    let namespace = &use_decl.resolved.absolute_namespace;

    for split_at in (1..=namespace.len()).rev() {
        let prefix = &namespace[..split_at];
        if let Some(i) = (0..project.docs.len())
            .find(|&i| Some(i) != exclude && project.docs[i].namespace == prefix)
        {
            return Target::Found(i, namespace[split_at..].to_vec());
        }
    }

    Target::Outside
}

/// Whether `doc` declares `name` as what a name written for `role` stands for.
fn declares(doc: &ProjectDoc, name: &str, role: Role) -> bool {
    let declared = doc.symbols.get_in(name, Namespace::Declaration);
    declared.is_some_and(|symbol| match role {
        Role::Type => is_type_kind(symbol.kind) || symbol.kind == SymbolKind::EVENT,
        Role::Constant => symbol.kind == SymbolKind::CONSTANT,
        Role::Error => symbol.kind == SymbolKind::EVENT,
        Role::Validator => symbol.kind == SymbolKind::FUNCTION,
    })
}

/// Whether `doc` declares `name` as something usable in a type position.
pub(crate) fn declares_type(doc: &ProjectDoc, name: &str) -> bool {
    doc.symbols
        .get_in(name, Namespace::Declaration)
        .is_some_and(|s| is_type_kind(s.kind))
}

/// Whether `doc` declares a validator named `name`.
pub(crate) fn declares_validator(doc: &ProjectDoc, name: &str) -> bool {
    doc.symbols
        .get_in(name, Namespace::Declaration)
        .is_some_and(|s| s.kind == SymbolKind::FUNCTION)
}

/// Struct, enum and type alias - not protocols or consts.
pub(crate) fn is_type_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::STRUCT | SymbolKind::ENUM | SymbolKind::TYPE_PARAMETER
    )
}

pub(crate) fn file_name(doc: &ProjectDoc) -> String {
    std::path::Path::new(doc.uri.path())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| doc.uri.to_string())
}

/// The path of `name` in the schema at `namespace`: written `package::...`
/// for one of the package's own schemas, as its own schemas are reached; a
/// dependency's (and `std`'s) namespace already starts with its name.
pub(crate) fn use_path(own: bool, namespace: &[String], name: &str) -> String {
    match own {
        true => format!("package::{}", qualified(namespace, name)),
        false => qualified(namespace, name),
    }
}

fn qualified(namespace: &[String], name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{}::{}", namespace.join("::"), name)
    }
}

#[cfg(test)]
mod tests;
