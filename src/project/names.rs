//! What a type name written in a schema names: core's rule, over the view.
//!
//! A qualified reference follows the Rust model (core#290): a name in scope is
//! a declaration of the schema, what a `use` of it brings in (its alias, else
//! its last segment) or a root (`package`, `parent`, `self`, `std`, a
//! dependency's name). A whole-namespace `use` (`use package::types`) brings in
//! only `types`, and a full path from a root needs no `use` at all. The rule is
//! core's [`Scope`], run here over the files the server has: [`Names`] builds
//! the [`ProjectContext`] core reads (each file's declarations and text under
//! its namespace, the dependencies the manifest declares) and asks it, so the
//! editor refuses and resolves exactly the names `comline package build` does.
//!
//! A [`ProjectContext`] holds `Rc`s, so it can't live in the [`Project`] a
//! server keeps across `await`s; a [`Names`] is built for one request, and
//! dropped with it.
//!
//! A file is frozen and its names are looked up in that same context, by core
//! ([`Names::units`], [`Names::imports`]): what validation reads in the editor
//! is what it reads in a build.

use std::cell::Ref;
use std::collections::BTreeSet;

use comline_core::diagnostics::Diagnostic as CoreDiagnostic;
use comline_core::package::config::idl::grammar as config_grammar;
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::schema::ir::compiler::alias_resolution::check_aliases;
use comline_core::schema::ir::compiler::annotation_forms::check_annotation_forms;
use comline_core::schema::ir::compiler::bounds::{self, check_bounds, Foreign, Strict};
use comline_core::schema::ir::compiler::import_resolver::{check_imports, ProjectImports};
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::references::{
    check_references, named_types, names_written, Role, Scope, NOT_IN_SCOPE,
};
use comline_core::schema::ir::context::SchemaContext;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items::Error;
use comline_core::schema::ir::provenance::Provenance;
use comline_core::schema::ir::unverified::chain::{Chains, PackageRef, Tails};
use comline_core::schema::ir::unverified::Acknowledgement;
use comline_core::utils::codemap::CodeMap;

use crate::project::imports::ResolvedUse;
use crate::project::stdlib;
use crate::project::Project;

/// The names of a project, as core's reference rule reads them.
pub struct Names<'p, 'a> {
    project: &'p Project<'a>,
    context: ProjectContext,
}

impl<'p, 'a> Names<'p, 'a> {
    /// `project`'s schemas (each with its declarations and its text, under
    /// the namespace it is seen as) and the dependencies it names.
    pub fn of(project: &'p Project<'a>) -> Self {
        let congregation = config_grammar::parse(&manifest(project))
            .or_else(|_| config_grammar::parse("congregation package"))
            .expect("a bare congregation parses");
        let mut context = ProjectContext::with_config(congregation);
        let mut add = |declarations, namespace: &[String], codemap, provenance| {
            let mut schema =
                SchemaContext::with_declarations(declarations, namespace.to_vec(), codemap);
            schema.provenance = provenance;
            context
                .schema_contexts
                .push(std::rc::Rc::new(std::cell::RefCell::new(schema)));
        };
        for doc in &project.docs {
            let mut codemap = CodeMap::new();
            codemap.insert_file(doc.namespace.join("/"), doc.source);
            let provenance = match doc.dependency {
                Some(stdlib::NAME) => Provenance::Std,
                Some(name) => Provenance::Dependency(name.to_string()),
                None => Provenance::Own,
            };
            add(doc.document.0.clone(), &doc.namespace, codemap, provenance);
        }
        // They exist, so a path to one is no unknown path; what they declare
        // isn't known.
        let dependencies = project
            .dependencies
            .iter()
            .map(|d| d.name.clone())
            .collect();
        for namespace in &project.unparsed {
            let provenance = Provenance::of_namespace(&namespace.join("::"), &dependencies);
            add(vec![], namespace, CodeMap::new(), provenance);
        }
        Self { project, context }
    }

    /// The project these are the names of.
    pub fn project(&self) -> &'p Project<'a> {
        self.project
    }

    /// The names in scope in `docs[doc]`.
    pub fn scope(&self, doc: usize) -> Scope<'_> {
        let doc = &self.project.docs[doc];
        Scope::new(&doc.document.0, &doc.namespace, &self.context)
    }

    /// `docs[doc]` as a build freezes it: in its project.
    ///
    /// Core marks an error the file throws and it finds no declaration of, for
    /// validation to call unknown. The mark is taken off here: where that is a
    /// mistake, [`Names::reference_errors`] reports the name itself, and where
    /// its schema can't be read, it isn't one.
    pub fn units(&self, doc: usize) -> Vec<FrozenUnit> {
        let scope = self.scope(doc);
        let doc = &self.project.docs[doc];
        let mut units = IncrementalInterpreter::from_declarations_with_context(
            doc.document.0.clone(),
            &doc.namespace,
            &self.context,
        );
        for unit in &mut units {
            if let FrozenUnit::Error(Error {
                name,
                imported_from: Some(from),
                ..
            }) = unit
            {
                if !scope.exists(name) {
                    from.clear();
                }
            }
        }
        units.insert(0, FrozenUnit::Namespace(doc.namespace.join("::")));
        units
    }

    /// [`Names::units`], with the maximum the settings of the file's own
    /// package give each string, array and recursion written without one.
    fn bounded_units(&self, doc: usize) -> Vec<FrozenUnit> {
        let mut units = self.units(doc);
        // `std` has no settings of its own: each package compiles it.
        let settings = self.project.docs[doc]
            .dependency
            .and_then(|name| self.project.dependency_settings.get(name))
            .unwrap_or(&self.project.settings);
        bounds::apply_default_bounds(&mut units, settings);
        units
    }

    /// The schemas the sizes of what `docs[doc]` declares follow from, as a
    /// build compiles them: its own first, then each that declares a type one
    /// before it names.
    pub fn sized_from(&self, doc: usize) -> Vec<Vec<FrozenUnit>> {
        let docs = &self.project.docs;
        let mut found = vec![doc];
        let mut next = 0;
        while let Some(&doc) = found.get(next) {
            let scope = self.scope(doc);
            for written in named_types(&docs[doc].document.0) {
                let Some(namespace) = scope.reaches(&written.name) else {
                    continue;
                };
                let declared_in = docs.iter().position(|d| d.namespace == namespace);
                found.extend(declared_in.filter(|other| !found.contains(other)));
            }
            next += 1;
        }
        found.iter().map(|&doc| self.bounded_units(doc)).collect()
    }

    /// What the names in the units of `docs[doc]` mean, as a build looks them
    /// up.
    pub fn imports(&self, doc: usize) -> ProjectImports<'_> {
        let doc = &self.project.docs[doc];
        ProjectImports::new(&doc.document.0, &doc.namespace, &self.context)
    }

    /// The other schema (an index into the project's files) that declares what
    /// `name`, as a unit of `scope`'s file holds it, names, and its name there.
    fn declaration(&self, scope: &Scope, name: &str) -> Option<(usize, String)> {
        let (schema, declared) = scope.frozen_elsewhere(name)?;
        let namespace = &schema.borrow().namespace;
        let index = self
            .project
            .docs
            .iter()
            .position(|d| d.namespace == *namespace)?;
        Some((index, declared))
    }

    /// What `name`, as a unit of `docs[doc]` holds it, is to core's bounds pass
    /// where another file declares it: whether the type holds a value without a
    /// maximum, and the markers that cover all it holds. Only those of the same
    /// package count, as in a build, which keeps its own lookup to itself.
    /// `scope` is the file's own ([`Names::scope`]).
    pub fn foreign(&self, doc: usize, scope: &Scope, name: &str) -> Foreign {
        let Some((declared_in, symbol)) = self.declaration(scope, name) else {
            return Foreign::Bounded;
        };
        let schema = self.bounds_of(declared_in);
        let unbounded = schema.unbounded.borrow();
        if unbounded
            .as_ref()
            .is_some_and(|types| !types.contains(&symbol))
        {
            return Foreign::Bounded;
        }
        let acknowledged = schema.acknowledged.borrow();
        let markers = acknowledged
            .as_ref()
            .and_then(|types| types.get(&symbol))
            .filter(|_| self.of_one_package(doc, declared_in));
        let Some(markers) = markers else {
            return Foreign::Unbounded;
        };
        let from_here = |marker: &Acknowledgement| Acknowledgement {
            path: format!("{}::{}", schema.namespace_joined(), marker.path),
            ..marker.clone()
        };
        Foreign::Acknowledged(markers.iter().map(from_here).collect())
    }

    /// What the chain through `name`, as a unit of `docs[doc]` holds it,
    /// continues with (core#314): each path to a cause that the file declaring
    /// it found, as this package's own or as its dependency's. What the view
    /// has no chain for (a cycle of imports, or a type it can't tell) is unseen.
    pub fn tails(&self, doc: usize, scope: &Scope, name: &str) -> Tails {
        let Some((declared_in, symbol)) = self.declaration(scope, name) else {
            return Tails::Unseen {
                package: None,
                why: format!("the editor's view doesn't have the declaration of `{name}`"),
            };
        };
        let package = match self.project.docs[declared_in].dependency {
            Some(name) if !self.of_one_package(doc, declared_in) => PackageRef::named(name, None),
            _ => PackageRef::own(),
        };
        let schema = self.bounds_of(declared_in);
        let recorded = schema.decl_chains.borrow();
        match recorded.as_ref().and_then(|types| types.get(&symbol)) {
            Some(recorded) if !recorded.chains.is_empty() => {
                let mut all = Chains {
                    truncated: recorded.truncated,
                    ..Chains::default()
                };
                for chain in recorded.chains.clone() {
                    all.add(if package.is_own() {
                        chain
                    } else {
                        chain.rebased(&package)
                    });
                }
                Tails::Seen(all)
            }
            _ => Tails::Unseen {
                why: format!(
                    "`{symbol}` holds a value without a maximum, and the editor's view has no chain behind it"
                ),
                package: (!package.is_own()).then_some(package),
            },
        }
    }

    fn of_one_package(&self, doc: usize, other: usize) -> bool {
        self.project.docs[doc].dependency == self.project.docs[other].dependency
    }

    /// The schema of `docs[doc]` with what a build records of its types for the
    /// schemas that use them: those that hold a value without a maximum, the
    /// markers that cover it and the chains to it. Worked out once, under the
    /// settings of the file's own package. Until then nothing is recorded, which
    /// is what a cycle of imports reads: like a build, it fails closed.
    fn bounds_of(&self, doc: usize) -> Ref<'_, SchemaContext> {
        let schema = self.context.schema_contexts[doc].borrow();
        if schema.frozen_schema.borrow().is_none() {
            let here = &self.project.docs[doc];
            let mut units = self.bounded_units(doc);
            // A chain names a dependency beside the schema, which goes by the
            // name it has there.
            if here.dependency.is_some() {
                units[0] = FrozenUnit::Namespace(here.namespace[1..].join("::"));
            }
            *schema.frozen_schema.borrow_mut() = Some(units.clone());

            let scope = self.scope(doc);
            let foreign = |name: &str| self.foreign(doc, &scope, name);
            let tails = |name: &str| self.tails(doc, &scope, name);
            let imported = |name: &str| !matches!(foreign(name), Foreign::Bounded);
            let unbounded = bounds::unbounded_declarations(&units, &imported);
            let acknowledged = bounds::acknowledged_declarations(&units, &foreign);
            let strict = Strict::default();
            let bounded = bounds::check_bounded_chained(&mut units, &foreign, &tails, &strict);
            *schema.unbounded.borrow_mut() = Some(unbounded);
            *schema.acknowledged.borrow_mut() = Some(acknowledged);
            *schema.decl_chains.borrow_mut() = Some(bounded.chains.declarations);
        }
        schema
    }

    /// Whether `docs[doc]` has a `*` of a schema that doesn't parse right now:
    /// it may bring in any name. Core takes a `*` of a schema it doesn't find
    /// that way, and finds this one, with nothing in it.
    pub fn may_bring_in_any(&self, doc: usize) -> bool {
        self.project.docs[doc].imports.iter().any(|u| {
            let namespace = &u.resolved.absolute_namespace;
            u.resolved.symbols == ["*"] && self.project.unparsed.contains(namespace)
        })
    }

    /// The errors core's [`check_imports`] reports for `docs[doc]`.
    pub fn import_errors(&self, doc: usize) -> Vec<CoreDiagnostic> {
        let doc = &self.project.docs[doc];
        check_imports(&doc.document.0, &doc.namespace, &self.context)
            .err()
            .unwrap_or_default()
    }

    /// The errors core's [`check_references`] reports for `docs[doc]`: a name
    /// nothing brought in, a qualifier that isn't in scope, a name defined
    /// twice, each with its fix. Every one, in source order, but for a bare name
    /// a `*` may have brought in ([`Names::may_bring_in_any`]).
    pub fn reference_errors(&self, doc: usize) -> Vec<CoreDiagnostic> {
        let here = &self.project.docs[doc];
        let mut errors = check_references(&here.document.0, &here.namespace, &self.context)
            .err()
            .unwrap_or_default();
        if self.may_bring_in_any(doc) {
            errors.retain(|error| {
                let written = error
                    .span
                    .and_then(|(start, end)| here.source.get(start..end));
                error.code != NOT_IN_SCOPE || written.is_none_or(|name| name.contains("::"))
            });
        }
        errors
    }

    /// What a build refuses in `docs[doc]` as it is written, before it freezes
    /// it: an alias that leads back to itself, an annotation core doesn't know,
    /// or one written where it doesn't go, twice or in both its forms, a size
    /// no type can have.
    ///
    /// Without what is said better elsewhere: of a name that isn't in scope, by
    /// [`Names::reference_errors`], and of a name declared twice, by validation.
    pub fn form_errors(&self, doc: usize) -> Vec<CoreDiagnostic> {
        let here = &self.project.docs[doc];
        // A dependency's schemas are its own build's to check.
        if here.dependency.is_some() {
            return vec![];
        }
        let declarations = &here.document.0;
        let context = Some((&here.namespace[..], &self.context));
        let mut errors: Vec<CoreDiagnostic> = [
            check_aliases(declarations, context),
            check_annotation_forms(declarations),
            check_bounds(declarations, context),
        ]
        .into_iter()
        .filter_map(Result::err)
        .flatten()
        .collect();

        let scope = self.scope(doc);
        let unknown_size = |(start, end): (usize, usize)| {
            names_written(declarations).iter().any(|written| {
                let within = start <= written.within.0 && written.within.1 <= end;
                within && written.role == Role::Constant && !scope.exists(&written.name)
            })
        };
        errors.retain(|error| match error.code.id {
            "alias::duplicate-definition" | "alias::unknown-target" => false,
            "bounds::size-not-a-constant" => !error.span.is_some_and(unknown_size),
            _ => true,
        });
        errors
    }
}

/// A manifest for core to read the dependencies from: those `config.idp`
/// declares, and any whose files the view holds.
fn manifest(project: &Project) -> String {
    let mut names: BTreeSet<&str> = project
        .dependencies
        .iter()
        .map(|d| d.name.as_str())
        .chain(project.docs.iter().filter_map(|d| d.dependency))
        .collect();
    // Not a dependency's name: `std` is the library's own, and core refuses
    // the prefixes.
    names.retain(|name| {
        *name != stdlib::NAME && !crate::project::modules::is_relative_prefix(name)
    });

    let mut text = String::from("congregation package\n");
    if !names.is_empty() {
        text.push_str("\ndependencies = {\n");
        for name in names {
            text.push_str(&format!("    {name} = {{\n        path = \".\"\n    }}\n"));
        }
        text.push_str("}\n");
    }
    text
}

/// A name a whole-namespace `use` brings in (`use package::types`,
/// `use package::billing::api as b`), and the namespace it stands for: to
/// qualify with, not a type. From `uses`, the `use`s as written, so it reads
/// a file that doesn't parse as well as one that does.
pub fn namespace_bindings(project: &Project, uses: &[ResolvedUse]) -> Vec<(String, Vec<String>)> {
    uses.iter()
        .filter_map(|u| {
            let namespace = &u.resolved.absolute_namespace;
            if !u.resolved.symbols.is_empty() {
                return None;
            }
            let name = u.alias.clone().or_else(|| namespace.last().cloned())?;
            is_namespace(project, namespace).then(|| (name, namespace.clone()))
        })
        .collect()
}

/// Whether `namespace` is a schema or a directory of them, `std` or a
/// dependency's name: something to qualify with.
pub(crate) fn is_namespace(project: &Project, namespace: &[String]) -> bool {
    if let [only] = namespace {
        if only == stdlib::NAME || project.dependencies.iter().any(|d| d.name == *only) {
            return true;
        }
    }
    !namespace.is_empty()
        && project
            .docs
            .iter()
            .map(|d| &d.namespace)
            .chain(&project.unparsed)
            .any(|schema| schema.starts_with(namespace))
}

#[cfg(test)]
mod tests {
    use super::*;
    use comline_core::schema::ir::validation::ImportLookup;
    use lsp_types::Url;

    fn files(list: &[(&str, &str)]) -> Vec<(Url, String)> {
        list.iter()
            .map(|(uri, text)| (Url::parse(uri).unwrap(), text.to_string()))
            .collect()
    }

    const MANIFEST: &str = "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

    fn package() -> Vec<(Url, String)> {
        files(&[
            ("file:///pkg/config.idp", MANIFEST),
            (
                "file:///pkg/src/types.ids",
                "struct User {\n    id: u64\n}\n",
            ),
            (
                "file:///pkg/src/billing/api.ids",
                "struct Invoice {\n    id: u64\n}\n",
            ),
            (
                "file:///pkg/src/app.ids",
                "struct Local {\n    id: u64\n}\n",
            ),
        ])
    }

    fn app(source: &str) -> Vec<(Url, String)> {
        let mut all = package();
        all.retain(|(uri, _)| !uri.path().ends_with("app.ids"));
        all.push((
            Url::parse("file:///pkg/src/app.ids").unwrap(),
            source.to_string(),
        ));
        all
    }

    fn resolved(source: &str, written: &str) -> Option<(Vec<String>, String)> {
        let all = app(source);
        let project = Project::new(all.iter());
        let doc = project.index_of(&Url::parse("file:///pkg/src/app.ids").unwrap())?;
        Names::of(&project).scope(doc).resolve(written).ok()?.target
    }

    fn ns(path: &str) -> Vec<String> {
        path.split("::").map(String::from).collect()
    }

    #[test]
    fn a_whole_namespace_use_brings_in_only_its_name() {
        let source = "use package::types\n\nstruct S {\n    u: types::User\n}\n";
        assert_eq!(
            resolved(source, "types::User"),
            Some((ns("types"), "User".into()))
        );
        assert_eq!(
            resolved(source, "User"),
            None,
            "nothing in `types` is in scope bare"
        );
    }

    #[test]
    fn a_full_path_from_a_root_needs_no_use() {
        let source = "struct S {\n    u: package::types::User\n}\n";
        assert_eq!(
            resolved(source, "package::types::User"),
            Some((ns("types"), "User".into()))
        );
    }

    #[test]
    fn a_path_goes_down_from_a_name_in_scope_and_through_an_alias() {
        let down = "use package::billing\n\nstruct S {\n    i: billing::api::Invoice\n}\n";
        assert_eq!(
            resolved(down, "billing::api::Invoice"),
            Some((ns("billing::api"), "Invoice".into()))
        );
        let alias = "use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n";
        assert_eq!(
            resolved(alias, "b::Invoice"),
            Some((ns("billing::api"), "Invoice".into()))
        );
    }

    #[test]
    fn after_an_alias_the_namespace_s_own_name_is_not_in_scope() {
        let source = "use package::types as t\n\nstruct S {\n    u: types::User\n}\n";
        assert_eq!(resolved(source, "types::User"), None);
        assert_eq!(
            resolved(source, "t::User"),
            Some((ns("types"), "User".into()))
        );
    }

    #[test]
    fn a_qualified_type_freezes_as_its_path_and_reaches_what_it_names() {
        let all = app("use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n");
        let project = Project::new(all.iter());
        let doc = project
            .index_of(&Url::parse("file:///pkg/src/app.ids").unwrap())
            .unwrap();
        let names = Names::of(&project);
        assert_eq!(
            names.scope(doc).frozen("b::Invoice").as_deref(),
            Some("billing::api::Invoice")
        );
        let imports = names.imports(doc);
        assert!(imports.reaches("billing::api::Invoice"));
        assert!(!imports.reaches("billing::api::Nope"));
        assert!(!imports.reaches("billing::Invoice"));
    }

    #[test]
    fn a_namespace_use_is_a_binding_and_an_item_use_is_not() {
        let all = app("use package::types\nuse package::billing::api::Invoice\nuse package::billing::api as b\n");
        let project = Project::new(all.iter());
        let doc = project
            .index_of(&Url::parse("file:///pkg/src/app.ids").unwrap())
            .unwrap();
        assert_eq!(
            namespace_bindings(&project, &project.docs[doc].imports),
            vec![
                ("types".to_string(), ns("types")),
                ("b".to_string(), ns("billing::api")),
            ]
        );
    }
}
