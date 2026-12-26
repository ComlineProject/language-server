//! `comline.toml`: the consumer's code-generation config, checked the way
//! `comline generation` reads it.
//!
//! The file's shape comes from `comline_codegen::config` - its types, and the
//! JSON Schema derived from them - so every key, type and enum value here is
//! the CLI's own. The text is read with `toml_edit` for spans, walked against
//! that schema so that every problem is reported at once (serde stops at the
//! first), and then parsed with [`ComlineToml::parse`] as well: anything the
//! walk let through that the CLI would still refuse is reported too.
//!
//! On top of the shape, what only the package can say: the languages
//! `config.idp` declares, the versions this build's generators handle, the
//! wire entries a visible package declares and the ones the package uses, and
//! whether a `generator` is a file or an installed component. Nothing here ever runs a generator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use comline_codegen::checks;
use comline_codegen::config::{self, ComlineToml};
use comline_codegen::protocol::{only_language, select, WireMapping};
use comline_codegen::Unresolved;
use comline_components::{Installed, Kind};
use comline_core::wire::{official, WireKind, WireMapping as Suggested};
use comline_core::package::config::ir::frozen::FrozenUnit as ConfigUnit;
use comline_core::schema::idl::annotations;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::package_wire::apply_package_wire;
use lsp_types::{Diagnostic, DiagnosticSeverity, Url};
use serde_json::{json, Value as Json};
use toml_edit::{ImDocument, Item, TableLike, Value};

use crate::analysis::diagnostics::lsp_severity;
use crate::analysis::components::{self, Missing, Unusable};
use crate::analysis::generation;
use crate::analysis::source::{self, DeclaredLanguage, ProjectSource};
use crate::util::{byte_range_to_lsp_range, comline_diagnostic};

/// The text isn't TOML.
pub const SYNTAX: &str = "comline-toml::syntax";
/// A key the file doesn't have.
pub const UNKNOWN_KEY: &str = "comline-toml::unknown-key";
/// A value of the wrong type.
pub const WRONG_TYPE: &str = "comline-toml::wrong-type";
/// A value outside what the key accepts.
pub const BAD_VALUE: &str = "comline-toml::bad-value";
/// A key that moved out of `comline.toml`.
pub const MOVED_KEY: &str = "comline-toml::moved-key";
/// Anything else `comline generation` refuses in the file's shape.
pub const INVALID: &str = "comline-toml::invalid";
/// A language `config.idp` doesn't declare.
pub const UNDECLARED_LANGUAGE: &str = "comline-toml::undeclared-language";
/// A version its generator doesn't handle, or a language without one.
pub const LANG_VERSION: &str = "comline-toml::lang-version";
/// A `wire` key no visible package declares.
pub const UNDECLARED_WIRE_ENTRY: &str = "comline-toml::undeclared-wire-entry";
/// A wire entry the package uses that a target has no mapping for.
pub const UNMAPPED_WIRE_ENTRY: &str = "comline-toml::unmapped-wire-entry";
/// A `generator` path that isn't a file.
pub const GENERATOR_PATH: &str = "comline-toml::generator-path";
/// An installed component that is named and isn't there, or can't be used.
pub const COMPONENT: &str = "comline-toml::component";
/// An installed component that the user hasn't trusted yet.
pub const UNTRUSTED: &str = "comline-toml::untrusted-component";
/// A `package` that isn't a directory with a `config.idp`.
pub const PACKAGE_PATH: &str = "comline-toml::package-path";
/// A `[generate.target.dependency.<name>]` that configures what isn't
/// there: a dependency the package doesn't have, or a `config` file that's
/// missing.
pub const DEPENDENCY_CONFIG: &str = "comline-toml::dependency-config";

/// The fix a diagnostic's `data` carries.
pub const FIX_REPLACE: &str = "replace";
pub const FIX_DECLARE_LANGUAGE: &str = "declare-language";

/// Whether `uri` names a `comline.toml`.
pub fn is_comline_toml(uri: &Url) -> bool {
    uri.path().rsplit('/').next() == Some(config::FILE_NAME)
}

/// The package a `comline.toml` names (`package = "../api"`, or
/// `package = { path = "../api" }`), as written: relative to the file's
/// directory. `None` when it names none, and the package is the one in its
/// own directory (docs#217).
pub fn package_path(text: &str) -> Option<String> {
    package_entry(&analyse(text)).and_then(|e| e.text.clone())
}

/// The entry holding the `package` path, in either form.
fn package_entry(analysis: &Analysis) -> Option<&Entry> {
    analysis
        .entries
        .iter()
        .find(|e| (e.path == ["package"] || e.path == ["package", "path"]) && e.text.is_some())
}

/// The schema of `comline.toml`, derived from the CLI's own types.
pub fn schema() -> &'static Json {
    static SCHEMA: std::sync::OnceLock<Json> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(config::json_schema)
}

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
    /// read (`source::declared_wire_units`).
    pub declared: Vec<ConfigUnit>,
    /// The wire entries the package's schemas use, canonical. `None` when they
    /// can't all be read (a schema mid-edit): then nothing is called unmapped.
    pub used: Option<BTreeSet<String>>,
    /// The package's schemas as generation's checks read them
    /// ([`generation::package_schemas`]), by namespace. `None` exactly when
    /// [`Context::used`] is.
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
        let mut wire = source::DeclaredWire::default();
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
                    context.languages = source::declared_languages(text);
                    wire = source::declared_wire(text);
                    config = source::declared_config(text).unwrap_or_default();
                }
                // Profiles are read from beside the manifest, on disk; in
                // a browser there's none, and declarations state nothing.
                #[cfg(not(target_arch = "wasm32"))]
                let path = uri.to_file_path().ok();
                #[cfg(target_arch = "wasm32")]
                let path: Option<PathBuf> = None;
                context
                    .declared
                    .extend(source::declared_wire_units(text, path.as_deref()));
                context
                    .wire_entries
                    .extend(
                        source::declared_wire_details(text)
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
                || !uri.path().ends_with(".ids")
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

    fn declares(&self, language: &str) -> Option<&DeclaredLanguage> {
        self.languages
            .iter()
            .find(|d| d.language.eq_ignore_ascii_case(language))
    }
}

/// One key (or array element) of the file, where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Keys from the root; an array's elements share their key's path.
    pub path: Vec<String>,
    /// The `[[generate.target]]` block it's in, by index.
    pub target: Option<usize>,
    pub key: (usize, usize),
    pub value: Option<(usize, usize)>,
    /// The value, when it's a string.
    pub text: Option<String>,
}

/// A `[[generate.target]]` block.
#[derive(Debug, Clone, Default)]
struct Block {
    header: (usize, usize),
}

/// The file read: every key, and what's wrong with its shape.
pub struct Analysis {
    pub entries: Vec<Entry>,
    blocks: Vec<Block>,
    generate_header: Option<(usize, usize)>,
    problems: Vec<Problem>,
    parsed: bool,
}

struct Problem {
    span: (usize, usize),
    code: &'static str,
    severity: DiagnosticSeverity,
    message: String,
    data: Option<Json>,
}

impl Problem {
    /// An error with no fix data; anything else is set on top with `..`.
    fn error(span: (usize, usize), code: &'static str, message: String) -> Self {
        Problem {
            span,
            code,
            severity: DiagnosticSeverity::ERROR,
            message,
            data: None,
        }
    }

    /// `component`, used at `span`, isn't trusted yet. Nothing's wrong with the
    /// file, and the CLI asks.
    fn untrusted(span: (usize, usize), component: &Installed) -> Option<Self> {
        let why = components::untrusted(component)?;
        Some(Problem {
            severity: DiagnosticSeverity::WARNING,
            ..Problem::error(span, UNTRUSTED, why)
        })
    }
}

impl Analysis {
    /// The entry whose key or value is at `offset`, innermost first.
    pub fn entry_at(&self, offset: usize) -> Option<&Entry> {
        let within = |s: (usize, usize)| s.0 <= offset && offset <= s.1;
        self.entries
            .iter()
            .filter(|e| within(e.key) || e.value.is_some_and(within))
            .min_by_key(|e| {
                e.value
                    .map_or(e.key.1 - e.key.0, |v| v.1.max(e.key.1) - e.key.0)
            })
    }

    /// The string value of `key` in target block `target`.
    fn target_value(&self, target: usize, key: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.target == Some(target) && e.path.len() == 3 && e.path[2] == key)
    }

    /// The installed component that `key` names, `{ name = "acme/go" }`, at
    /// `path` in the target block `target`, and where it's named. The error is at
    /// the part that's wrong. `None` when it names none, or no store is known.
    fn component(
        &self,
        kind: Kind,
        target: Option<usize>,
        path: &[&str],
    ) -> Option<Result<(Installed, (usize, usize)), Problem>> {
        let part = |key: &str| {
            self.entries.iter().find(|e| {
                e.target == target
                    && e.path.split_last().is_some_and(|(k, p)| k == key && p == path)
            })
        };
        let name = part("name")?;
        let version = part("version");
        let at = |e: &Entry| e.value.unwrap_or(e.key);
        let error = |e: &Entry, code, message| Problem::error(at(e), code, message);
        // One that isn't a string was reported already.
        let written = match version {
            Some(version) => Some((version, version.text.as_deref()?)),
            None => None,
        };
        let found = components::named(kind, name.text.as_deref()?, written.map(|(_, v)| v))?;
        Some(found.map(|component| (component, at(name))).map_err(|e| match e {
            Unusable::Name(why) => error(name, BAD_VALUE, why),
            Unusable::Version(why) => error(version.unwrap_or(name), BAD_VALUE, why),
            Unusable::MissingVersion(why) => error(version.unwrap_or(name), COMPONENT, why),
            Unusable::Missing(why) | Unusable::Component(why) => error(name, COMPONENT, why),
        }))
    }

    /// [`Analysis::component`] for the `generator` of target block `target`.
    fn target_component(
        &self,
        target: usize,
    ) -> Option<Result<(Installed, (usize, usize)), Problem>> {
        self.component(
            Kind::Generator,
            Some(target),
            &["generate", "target", "generator"],
        )
    }
}

/// Read `text`, collecting every key and every shape problem.
pub fn analyse(text: &str) -> Analysis {
    let mut analysis = Analysis {
        entries: vec![],
        blocks: vec![],
        generate_header: None,
        problems: vec![],
        parsed: false,
    };
    let document = match ImDocument::parse(text) {
        Ok(document) => document,
        Err(e) => {
            let span = e.span().map_or((0, 0), |r| (r.start, r.end.max(r.start)));
            analysis.problems.push(Problem::error(span, SYNTAX, e.message().trim().to_string()));
            return analysis;
        }
    };
    analysis.parsed = true;
    let root = document.as_table();
    let mut walk = Walk {
        analysis: &mut analysis,
        text,
    };
    walk.table(
        root,
        root.span().map(range).unwrap_or((0, 0)),
        schema(),
        &[],
        None,
    );
    analysis
}

fn range(r: std::ops::Range<usize>) -> (usize, usize) {
    (r.start, r.end)
}

/// The TOML value walked, whatever holds it.
enum Node<'a> {
    Table(&'a dyn TableLike),
    Array(Vec<(Node<'a>, (usize, usize))>),
    Str(&'a str),
    Int(i64),
    Float,
    Bool,
    Datetime,
}

impl Node<'_> {
    fn type_name(&self) -> &'static str {
        match self {
            Node::Table(_) => "object",
            Node::Array(_) => "array",
            Node::Str(_) => "string",
            Node::Int(_) => "integer",
            Node::Float => "number",
            Node::Bool => "boolean",
            Node::Datetime => "datetime",
        }
    }

    fn shown(&self) -> &'static str {
        match self {
            Node::Table(_) => "a table",
            Node::Array(_) => "an array",
            Node::Str(_) => "a string",
            Node::Int(_) => "an integer",
            Node::Float => "a float",
            Node::Bool => "a boolean",
            Node::Datetime => "a date-time",
        }
    }
}

fn shown_type(schema_type: &str) -> &'static str {
    match schema_type {
        "object" => "a table",
        "array" => "an array",
        "string" => "a string",
        "integer" => "an integer",
        "number" => "a number",
        "boolean" => "a boolean (`true` or `false`)",
        _ => "something else",
    }
}

fn node_of(item: &Item) -> Option<(Node<'_>, Option<(usize, usize)>)> {
    Some(match item {
        Item::None => return None,
        Item::Table(t) => (Node::Table(t), t.span().map(range)),
        Item::ArrayOfTables(a) => (
            Node::Array(
                a.iter()
                    .map(|t| (Node::Table(t), t.span().map(range).unwrap_or((0, 0))))
                    .collect(),
            ),
            a.span().map(range),
        ),
        Item::Value(v) => (value_node(v), v.span().map(range)),
    })
}

fn value_node(value: &Value) -> Node<'_> {
    match value {
        Value::String(s) => Node::Str(s.value()),
        Value::Integer(i) => Node::Int(*i.value()),
        Value::Float(_) => Node::Float,
        Value::Boolean(_) => Node::Bool,
        Value::Datetime(_) => Node::Datetime,
        Value::Array(a) => Node::Array(
            a.iter()
                .map(|v| (value_node(v), v.span().map(range).unwrap_or((0, 0))))
                .collect(),
        ),
        Value::InlineTable(t) => Node::Table(t),
    }
}

/// `node` with `$ref`s and single-branch `allOf`s followed.
pub fn deref(mut node: &Json) -> &Json {
    loop {
        if let Some(reference) = node.get("$ref").and_then(Json::as_str) {
            let name = reference.rsplit('/').next().unwrap_or_default();
            node = &schema()["definitions"][name];
        } else if let Some([only]) = node
            .get("allOf")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
        {
            node = only;
        } else {
            return node;
        }
    }
}

/// `node`, or of a value of several types (`generator`: a path, or `{ name =
/// "acme/go" }`), its table.
fn table_of(node: &Json) -> &Json {
    let node = deref(node);
    node.get("anyOf")
        .or_else(|| node.get("oneOf"))
        .and_then(Json::as_array)
        .and_then(|branches| {
            branches
                .iter()
                .map(deref)
                .find(|b| b.get("type").and_then(Json::as_str) == Some("object"))
        })
        .unwrap_or(node)
}

/// The schema of the value at `path` (keys from the root; `target` is an
/// array, so its element), and of its key's own entry, for its description.
pub fn schema_at(path: &[String]) -> Option<&'static Json> {
    let mut node = schema();
    for key in path {
        let here = table_of(node);
        node = match here.get("properties").and_then(|p| p.get(key.as_str())) {
            Some(property) => property,
            None => match here.get("additionalProperties") {
                Some(additional) if additional.is_object() => additional,
                _ => return None,
            },
        };
        if key == "target" {
            node = deref(node).get("items").unwrap_or(node);
        }
    }
    Some(node)
}

/// The description of the key at `path`: its own, else its type's.
pub fn description(path: &[String]) -> Option<String> {
    let node = schema_at(path)?;
    node.get("description")
        .or_else(|| deref(node).get("description"))
        .and_then(Json::as_str)
        .map(str::to_string)
}

/// The keys a table at `path` has, with their descriptions.
pub fn keys_at(path: &[String]) -> Vec<(String, String)> {
    let Some(node) = schema_at(path) else {
        return vec![];
    };
    let node = table_of(node);
    let node = node.get("items").map(deref).unwrap_or(node);
    node.get("properties")
        .and_then(Json::as_object)
        .map(|properties| {
            properties
                .iter()
                .map(|(k, v)| {
                    let doc = v.get("description").or_else(|| deref(v).get("description"));
                    (
                        k.clone(),
                        doc.and_then(Json::as_str).unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The values the key at `path` takes, when it's an enum or a boolean.
pub fn values_at(path: &[String]) -> Vec<String> {
    let Some(node) = schema_at(path) else {
        return vec![];
    };
    let node = deref(node);
    // Of several types, the named values come from the string branch.
    let node = node
        .get("anyOf")
        .or_else(|| node.get("oneOf"))
        .and_then(Json::as_array)
        .and_then(|branches| branches.iter().map(deref).find(|b| b.get("enum").is_some()))
        .unwrap_or(node);
    if let Some(values) = node.get("enum").and_then(Json::as_array) {
        return values
            .iter()
            .filter_map(Json::as_str)
            .map(|v| format!("\"{v}\""))
            .collect();
    }
    if node.get("type").and_then(Json::as_str) == Some("boolean") {
        return vec!["true".into(), "false".into()];
    }
    vec![]
}

struct Walk<'a, 'b> {
    analysis: &'a mut Analysis,
    text: &'b str,
}

impl Walk<'_, '_> {
    fn problem(
        &mut self,
        span: (usize, usize),
        code: &'static str,
        message: String,
        data: Option<Json>,
    ) {
        self.analysis.problems.push(Problem {
            data,
            ..Problem::error(span, code, message)
        });
    }

    fn table(
        &mut self,
        table: &dyn TableLike,
        span: (usize, usize),
        node: &Json,
        path: &[String],
        target: Option<usize>,
    ) {
        let node = deref(node);
        let properties = node.get("properties").and_then(Json::as_object);
        let additional = node.get("additionalProperties").filter(|a| a.is_object());
        for (key, item) in table.iter() {
            let Some((key_ref, _)) = table.get_key_value(key) else {
                continue;
            };
            let key_span = key_ref.span().map(range).unwrap_or(span);
            let mut here = path.to_vec();
            here.push(key.to_string());
            let child = properties.and_then(|p| p.get(key)).or(additional);
            let Some(child) = child else {
                self.unknown(key, key_span, &here, properties, item, target);
                continue;
            };
            let Some((value, value_span)) = node_of(item) else {
                continue;
            };
            let text = match &value {
                Node::Str(s) => Some(s.to_string()),
                _ => None,
            };
            self.analysis.entries.push(Entry {
                path: here.clone(),
                target,
                key: key_span,
                value: value_span
                    .filter(|_| !matches!(item, Item::Table(_) | Item::ArrayOfTables(_))),
                text,
            });
            if here == ["generate"] {
                self.analysis.generate_header = Some(value_span.unwrap_or(key_span));
            }
            self.value(value, value_span.unwrap_or(key_span), child, &here, target);
        }
        if let Some(required) = node.get("required").and_then(Json::as_array) {
            for name in required.iter().filter_map(Json::as_str) {
                if !table.contains_key(name) {
                    self.problem(span, INVALID, format!("this needs `{name}`"), None);
                }
            }
        }
    }

    fn unknown(
        &mut self,
        key: &str,
        span: (usize, usize),
        path: &[String],
        properties: Option<&serde_json::Map<String, Json>>,
        item: &Item,
        target: Option<usize>,
    ) {
        let parent = &path[..path.len() - 1];
        if key == "default_envelope" && (parent == ["generate"] || target.is_some()) {
            let written = item.as_str().unwrap_or(annotations::DEFAULT_ENVELOPE);
            let envelope = annotations::canonical_value("envelope", written).unwrap_or(written);
            let span = item.span().map(|v| (span.0, v.end)).unwrap_or(span);
            self.problem(
                span,
                MOVED_KEY,
                format!(
                    "`default_envelope` moved from {} to config.idp\n  help: drop it here, and declare the \
                     package's envelope in config.idp:\n      wire = {{ envelope = \"{envelope}\" }}\n  Protocols \
                     with no `@envelope` default to `{}` without it.",
                    config::FILE_NAME,
                    annotations::DEFAULT_ENVELOPE
                ),
                Some(json!({ "fix": FIX_REPLACE, "candidates": [], "remove_line": true })),
            );
            return;
        }
        let names: Vec<&str> = properties
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let candidates = closest(key, &names);
        let place = if parent.is_empty() {
            "at the top level".to_string()
        } else if let (Some(_), Some(within @ [_, ..])) = (target, parent.get(2..)) {
            format!("in the target's `{}`", within.join("."))
        } else if target.is_some() {
            "in `[[generate.target]]`".to_string()
        } else {
            format!("in `[{}]`", parent.join("."))
        };
        let mut message = format!("unknown key `{key}` {place}");
        match candidates.first() {
            Some(best) => message.push_str(&format!(" - did you mean `{best}`?")),
            None if !names.is_empty() => message.push_str(&format!(
                " - expected one of {}",
                names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            None => {}
        }
        self.problem(
            span,
            UNKNOWN_KEY,
            message,
            Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
        );
    }

    fn value(
        &mut self,
        value: Node<'_>,
        span: (usize, usize),
        node: &Json,
        path: &[String],
        target: Option<usize>,
    ) {
        let node = deref(node);
        let key = path.last().map(String::as_str).unwrap_or_default();
        // A value of one of several types (`validate_on_decode`: a mode, or
        // `{ off = "why" }`): checked against the branch of its type.
        if let Some(branches) = node
            .get("anyOf")
            .or_else(|| node.get("oneOf"))
            .and_then(Json::as_array)
        {
            let matching = branches
                .iter()
                .find(|b| deref(b).get("type").and_then(Json::as_str) == Some(value.type_name()));
            match matching {
                Some(branch) => self.value(value, span, branch, path, target),
                None => {
                    let expected: Vec<&str> = branches
                        .iter()
                        .filter_map(|b| deref(b).get("type").and_then(Json::as_str))
                        .map(shown_type)
                        .collect();
                    self.problem(
                        span,
                        WRONG_TYPE,
                        format!(
                            "`{key}` should be {}, not {}",
                            expected.join(" or "),
                            value.shown()
                        ),
                        None,
                    );
                }
            }
            return;
        }
        if let Some(expected) = node.get("type").and_then(Json::as_str) {
            if expected != value.type_name() {
                self.problem(
                    span,
                    WRONG_TYPE,
                    format!(
                        "`{key}` should be {}, not {}",
                        shown_type(expected),
                        value.shown()
                    ),
                    None,
                );
                return;
            }
        }
        match value {
            Node::Str(s) if key == "validate_on_decode" && s == "off" => {
                // Not running validators is a give-up, and says why (core#98).
                self.problem(
                    span,
                    BAD_VALUE,
                    "`validate_on_decode = \"off\"` - not running validators is a give-up and \
                     needs its reason: `validate_on_decode = { off = \"why\" }`"
                        .to_string(),
                    Some(json!({ "fix": FIX_REPLACE, "candidates": ["{ off = \"why\" }"] })),
                );
            }
            Node::Str(s) => {
                if let Some(allowed) = node.get("enum").and_then(Json::as_array) {
                    let allowed: Vec<&str> = allowed.iter().filter_map(Json::as_str).collect();
                    if !allowed.contains(&s) {
                        let candidates = quoted_closest(s, &allowed);
                        self.problem(
                            span,
                            BAD_VALUE,
                            format!(
                                "`{key} = \"{s}\"` - expected one of {}",
                                allowed
                                    .iter()
                                    .map(|a| format!("`{a}`"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
                        );
                    }
                }
            }
            Node::Int(i) => {
                if let Some(min) = node.get("minimum").and_then(Json::as_i64) {
                    if i < min {
                        let message = if key == "timeout" {
                            format!("`timeout = {i}` - it's in seconds, and must be at least {min}")
                        } else {
                            format!("`{key}` must be at least {min}")
                        };
                        self.problem(span, BAD_VALUE, message, None);
                    }
                }
            }
            Node::Table(table) => self.table(table, span, node, path, target),
            Node::Array(items) => {
                let item_schema = node.get("items").cloned().unwrap_or(Json::Null);
                for (index, (item, item_span)) in items.into_iter().enumerate() {
                    let target = if path == ["generate", "target"] {
                        self.analysis.blocks.push(Block {
                            header: header_span(self.text, item_span),
                        });
                        Some(index)
                    } else {
                        target
                    };
                    if let Node::Str(s) = &item {
                        self.analysis.entries.push(Entry {
                            path: path.to_vec(),
                            target,
                            key: item_span,
                            value: Some(item_span),
                            text: Some(s.to_string()),
                        });
                    }
                    self.value(item, item_span, &item_schema, path, target);
                }
            }
            Node::Float | Node::Bool | Node::Datetime => {}
        }
    }
}

/// A `[[generate.target]]` table's header line, from the table's span.
fn header_span(text: &str, span: (usize, usize)) -> (usize, usize) {
    let start = span.0.min(text.len());
    let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
    (start, end.min(span.1.max(start)).max(start))
}

/// [`closest`], each quoted as a TOML string - what a "replace with" fix
/// writes.
fn quoted_closest(written: &str, names: &[&str]) -> Vec<String> {
    closest(written, names)
        .into_iter()
        .map(|c| format!("\"{c}\""))
        .collect()
}

/// Up to three of `names` closest to `written` by edit distance, within a
/// threshold that grows with the name's length; nearest first.
pub fn closest(written: &str, names: &[&str]) -> Vec<String> {
    let lower = written.to_lowercase();
    let threshold = match lower.chars().count() {
        0..=3 => 1,
        4..=8 => 2,
        _ => 3,
    };
    let mut scored: Vec<(usize, &str)> = names
        .iter()
        .map(|n| (distance(&lower, &n.to_lowercase()), *n))
        .filter(|(d, _)| *d <= threshold)
        .collect();
    scored.sort();
    scored
        .into_iter()
        .take(3)
        .map(|(_, n)| n.to_string())
        .collect()
}

/// Optimal string alignment distance: insertions, deletions, substitutions
/// and adjacent transpositions each cost one.
pub fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// Every diagnostic for `text`, a `comline.toml`, in `context`.
pub fn diagnostics(text: &str, context: &Context) -> Vec<Diagnostic> {
    let mut analysis = analyse(text);
    if analysis.parsed {
        let shape_problems = analysis.problems.len();
        let read = ComlineToml::parse(text);
        semantic(&mut analysis, context, read.as_ref().ok());
        // The walk covers the schema; serde is the CLI's own reader, so
        // anything it still refuses is reported too.
        if shape_problems == 0 {
            if let Err(e) = read {
                let span = e.span().map_or((0, 0), range);
                analysis.problems.push(Problem::error(span, INVALID, e.message().trim().to_string()));
            }
        }
    }
    analysis
        .problems
        .into_iter()
        .map(|p| Diagnostic {
            data: p.data,
            ..comline_diagnostic(
                byte_range_to_lsp_range(text, p.span.0, p.span.1),
                p.severity,
                Some(p.code),
                p.message,
            )
        })
        .collect()
}

fn semantic(analysis: &mut Analysis, context: &Context, read: Option<&ComlineToml>) {
    let mut problems = Vec::new();

    // `package`: a directory with a `config.idp`, from this file's. Only
    // looked at; the rest of the file is checked against it.
    if let (Some(entry), Some(dir)) = (package_entry(analysis), &context.base_dir) {
        let written = entry.text.clone().unwrap_or_default();
        let path = dir.join(&written);
        let message = if !path.is_dir() {
            Some(format!(
                "`package = \"{written}\"` doesn't exist - it's relative to {}'s directory ({})",
                config::FILE_NAME,
                path.display()
            ))
        } else if !comline_core::package::config::is_package_path(&path) {
            Some(format!(
                "`package = \"{written}\"` has no config.idp, so it isn't a Comline package ({})",
                path.display()
            ))
        } else {
            None
        };
        if let Some(message) = message {
            problems.push(Problem::error(
                entry.value.unwrap_or(entry.key),
                PACKAGE_PATH,
                message,
            ));
        }
    }
    dependency_config_problems(analysis, context, &mut problems);

    let declared_names: Vec<&str> = context
        .languages
        .iter()
        .map(|d| d.language.as_str())
        .collect();
    let check_declared = context.has_manifest && !context.languages.is_empty();

    let undeclared = |language: &str, span: (usize, usize), message: String| Problem {
        data: Some(json!({
            "fix": FIX_DECLARE_LANGUAGE,
            "language": language,
            "candidates": quoted_closest(language, &declared_names),
        })),
        ..Problem::error(span, UNDECLARED_LANGUAGE, message)
    };

    // `[generate] only`.
    for entry in analysis
        .entries
        .iter()
        .filter(|e| e.path == ["generate", "only"] && e.text.is_some())
    {
        let language = entry.text.as_deref().unwrap_or_default();
        if check_declared && context.declares(language).is_none() {
            problems.push(undeclared(
                language,
                entry.key,
                format!("`[generate] only` names `{language}`, which config.idp does not declare"),
            ));
        }
    }

    // Each `[[generate.target]]`.
    for (index, block) in analysis.blocks.iter().enumerate() {
        let language = analysis.target_value(index, "language");
        let generator = analysis.target_value(index, "generator");
        let lang_version = analysis.target_value(index, "lang_version");
        let language_text = language.and_then(|e| e.text.clone()).unwrap_or_default();

        if language_text.is_empty() && generator.is_none() {
            problems.push(Problem::error(
                block.header,
                INVALID,
                "a `[[generate.target]]` sets no `language`".to_string(),
            ));
        }
        if let (Some(entry), true) = (language, !language_text.is_empty()) {
            if check_declared && context.declares(&language_text).is_none() {
                problems.push(undeclared(
                    &language_text,
                    entry.value.unwrap_or(entry.key),
                    format!(
                        "`[[generate.target]]` names `{language_text}`, which config.idp does not declare - add \
                         `{language_text}#<version> = {{}}` to `code_generation.languages`, or drop the block"
                    ),
                ));
            }
        }

        // The version, unless the generator is a file: that says what it
        // handles itself, and is never run to ask. An installed one said so
        // when it was installed.
        let installed = match analysis.target_component(index) {
            Some(Ok((component, at))) => {
                problems.extend(Problem::untrusted(at, &component));
                Some(component)
            }
            Some(Err(problem)) => {
                problems.push(problem);
                None
            }
            None => None,
        };
        let mut language_text = language_text;
        if let (Some(component), true) = (&installed, language_text.is_empty()) {
            let manifest = &component.manifest;
            match only_language(manifest.name.as_str(), &manifest.description) {
                Ok(one) => language_text = one,
                Err(e) => problems.push(Problem::error(block.header, INVALID, e)),
            }
        }
        if let (None, Some(entry)) = (generator, language) {
            let default = components::default_generator(&language_text);
            let at = entry.value.unwrap_or(entry.key);
            problems.extend(default.and_then(|c| Problem::untrusted(at, &c)));
        }
        if (generator.is_none() || installed.is_some()) && !language_text.is_empty() {
            let declared = context.declares(&language_text);
            let raised = lang_version.and_then(|e| e.text.clone());
            let at = lang_version
                .or(language)
                .map(|e| e.value.unwrap_or(e.key))
                .unwrap_or(block.header);
            if let (Some(raised), Some(declared)) = (&raised, declared) {
                use comline_codegen::versions::LangVersion;
                if let (Some(r), Some(d)) = (
                    LangVersion::parse(raised),
                    LangVersion::parse(&declared.version),
                ) {
                    if r < d {
                        problems.push(Problem::error(
                            at,
                            LANG_VERSION,
                            format!(
                                "target `{language_text}` sets `lang_version = \"{raised}\"`, below config.idp's \
                                 `{language_text}#{}` - {} can raise a target's version, never lower it: the \
                                 package is only proven from `{}` on",
                                declared.version,
                                config::FILE_NAME,
                                declared.version
                            ),
                        ));
                    }
                }
            }
            let version = raised.or_else(|| declared.map(|d| d.version.clone()));
            if let Some(version) = version {
                let mut severity = DiagnosticSeverity::ERROR;
                let refused = match &installed {
                    Some(component) => {
                        let manifest = &component.manifest;
                        select(
                            manifest.name.as_str(),
                            &manifest.description,
                            &language_text,
                            &version,
                        )
                        .err()
                    }
                    None => match generation::resolve(&language_text, &version) {
                        Ok(_) => None,
                        Err(Unresolved::UnknownLanguage { language }) => {
                            Some(match components::generators().missing(&language) {
                                Missing::NotInstalled(why) => {
                                    severity = DiagnosticSeverity::WARNING;
                                    why
                                }
                                Missing::None(why) => why,
                            })
                        }
                        Err(e) => Some(e.to_string()),
                    },
                };
                if let Some(refused) = refused {
                    problems.push(Problem {
                        severity,
                        ..Problem::error(at, LANG_VERSION, refused)
                    });
                }
            }
        }

        // `timeout` limits the `generator` named.
        if let Some(timeout) = analysis.target_value(index, "timeout") {
            if generator.is_none() {
                problems.push(Problem::error(
                    timeout.key,
                    INVALID,
                    format!(
                        "target `{language_text}`: `timeout` limits the `generator` a target names, and this one \
                         names none"
                    ),
                ));
            }
        }

        // The `generator` path; only looked at, never run. An installed
        // component is a table, with no path to look at.
        let path = generator.and_then(|e| Some((e, e.text.as_deref()?)));
        if let (Some((entry, written)), Some(dir)) = (path, &context.base_dir) {
            let path = dir.join(written);
            let message = match std::fs::metadata(&path) {
                Ok(m) if m.is_file() => None,
                Ok(_) => Some(format!("`generator = \"{written}\"` isn't a file ({})", path.display())),
                Err(_) => Some(format!(
                    "`generator = \"{written}\"` doesn't exist - it's relative to {}'s directory ({})",
                    config::FILE_NAME,
                    path.display()
                )),
            };
            if let Some(message) = message {
                problems.push(Problem::error(
                    entry.value.unwrap_or(entry.key),
                    GENERATOR_PATH,
                    message,
                ));
            }
        }
    }

    // `[doc] renderer`, when it names an installed one.
    match analysis.component(Kind::Renderer, None, &["doc", "renderer"]) {
        Some(Ok((component, at))) => problems.extend(Problem::untrusted(at, &component)),
        Some(Err(problem)) => problems.push(problem),
        None => {}
    }

    // `wire` keys: declared somewhere in view.
    let known: Vec<String> = context
        .all_wire_entries()
        .into_iter()
        .map(|e| e.name)
        .collect();
    let known_refs: Vec<&str> = known.iter().map(String::as_str).collect();
    for entry in analysis.entries.iter().filter(|e| is_wire_key(&e.path)) {
        let name = entry.path.last().map(String::as_str).unwrap_or_default();
        if context.wire_entry(name).is_none() {
            let candidates = quoted_closest(name, &known_refs);
            problems.push(Problem {
                severity: DiagnosticSeverity::WARNING,
                data: Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
                ..Problem::error(
                    entry.key,
                    UNDECLARED_WIRE_ENTRY,
                    format!(
                        "no package in view declares the wire entry `{name}` - not this package's config.idp, its \
                         dependencies', nor the official ones"
                    ),
                )
            });
        }
    }

    // A used wire entry with no mapping, target by target, as `comline
    // generate` resolves it.
    if let (true, Some(used)) = (context.has_manifest, &context.used) {
        let declared_units: Vec<ConfigUnit> = context
            .wire_entries
            .iter()
            .map(|e| source::bare_wire_entry(e.name.clone(), e.kind, e.map.clone()))
            .collect();
        let overrides = |target: Option<usize>| {
            analysis
                .entries
                .iter()
                .filter(|e| is_wire_key(&e.path) && (e.target.is_none() || e.target == target))
                .map(|e| {
                    let name = e.path.last().cloned().unwrap_or_default();
                    let mapping = WireMapping {
                        type_path: e.text.clone().unwrap_or_default(),
                        ..Default::default()
                    };
                    (comline_codegen::wire::canonical(&name), mapping)
                })
                .collect::<BTreeMap<_, _>>()
        };
        let only: Vec<String> = analysis
            .entries
            .iter()
            .filter(|e| e.path == ["generate", "only"])
            .filter_map(|e| e.text.clone())
            .collect();
        // (language, block) for every target `comline generation` would build.
        let mut targets: Vec<(String, Option<usize>)> = Vec::new();
        let block_language = |i: usize| {
            analysis
                .target_value(i, "language")
                .and_then(|e| e.text.clone())
                .unwrap_or_default()
        };
        if context.languages.is_empty() {
            targets.extend((0..analysis.blocks.len()).map(|i| (block_language(i), Some(i))));
        } else {
            for d in &context.languages {
                if !only.is_empty() && !only.iter().any(|l| l.eq_ignore_ascii_case(&d.language)) {
                    continue;
                }
                let blocks: Vec<usize> = (0..analysis.blocks.len())
                    .filter(|i| block_language(*i).eq_ignore_ascii_case(&d.language))
                    .collect();
                if blocks.is_empty() {
                    targets.push((d.language.clone(), None));
                } else {
                    targets.extend(blocks.into_iter().map(|i| (d.language.clone(), Some(i))));
                }
            }
        }
        for (language, block) in targets.iter().filter(|(l, _)| !l.is_empty()) {
            let (language, block) = (language.clone(), *block);
            let result = comline_codegen::wire::resolve(
                &language,
                official::units(),
                &declared_units,
                &overrides(block),
                used,
            );
            if let Err(e) = result {
                let at = block
                    .map(|i| analysis.blocks[i].header)
                    .or(analysis.generate_header)
                    .unwrap_or((0, 0));
                for line in e.to_string().lines() {
                    let name = line.split('`').nth(1).unwrap_or_default().to_string();
                    let suggested = context
                        .wire_entry(&name)
                        .and_then(|enc| enc.map.get(&language).cloned());
                    problems.push(Problem {
                        data: Some(
                            json!({ "wire_entry": name, "language": language, "suggested": suggested.map(|s| s.ty) }),
                        ),
                        ..Problem::error(at, UNMAPPED_WIRE_ENTRY, line.to_string())
                    });
                }
            }
        }
        if let Some(read) = read {
            problems.extend(generation_problems(analysis, context, read, &targets));
        }
    }

    analysis.problems.extend(problems);
}

/// `[generate.target.dependency.<name>]` that sets `config`: `<name>` a
/// dependency of the package, and the file there, relative to this one.
fn dependency_config_problems(analysis: &Analysis, context: &Context, problems: &mut Vec<Problem>) {
    for entry in &analysis.entries {
        let (Some(written), Some(span)) = (entry.text.as_deref(), entry.value) else {
            continue;
        };
        let [generate, target, table, dependency, key] = entry.path.as_slice() else {
            continue;
        };
        if generate != "generate" || target != "target" || table != "dependency" || key != "config" {
            continue;
        }
        // At `config`: the table's name is in its header, which has no entry.
        if context.has_manifest && !context.dependencies.contains(dependency) {
            problems.push(Problem::error(
                entry.key,
                DEPENDENCY_CONFIG,
                format!("`{dependency}` isn't a dependency of this package, so there's nothing to configure"),
            ));
            continue;
        }
        if let Some(dir) = &context.base_dir {
            if !dir.join(written).is_file() {
                problems.push(Problem::error(
                    span,
                    DEPENDENCY_CONFIG,
                    format!(
                        "`{written}` doesn't exist - a configuration file is relative to {}'s directory",
                        config::FILE_NAME
                    ),
                ));
            }
        }
    }
}

/// What `comline generation` says before it generates each of `targets`
/// ((language, block), as it would build them) that depends on the target,
/// from `comline_codegen::checks::generation` over the package's schemas:
///
/// - that `async = true` does nothing ([`checks::ASYNC_UNUSED`]), at the
///   `async` key that set it, the target's own or `[generate]`'s;
/// - that no protocol is on a connection
///   ([`checks::NO_CONNECTION_PROTOCOLS`]), at the target's `language`. A
///   target that is only declared in config.idp has no entry to put it at,
///   and goes without.
///
/// The rest of what that call says is shown elsewhere: what a generator
/// ignores at each use in the schemas, and the package's connection at the
/// protocol that breaks it, so neither is taken from here. A key several
/// targets share (`[generate] async`) is shown once.
fn generation_problems(
    analysis: &Analysis,
    context: &Context,
    read: &ComlineToml,
    targets: &[(String, Option<usize>)],
) -> Vec<Problem> {
    let Some(schemas) = &context.schemas else {
        return vec![];
    };
    let envelopes = comline_codegen::targets::declared_wire(&context.declared);
    let section_async = analysis
        .entries
        .iter()
        .find(|e| e.path == ["generate", "async"]);
    let mut problems: Vec<Problem> = Vec::new();

    for (language, block) in targets.iter().filter(|(l, _)| !l.is_empty()) {
        let own = block.and_then(|i| read.generate.targets.get(i));
        let async_api = own
            .and_then(|t| t.async_api)
            .or(read.generate.async_api)
            .unwrap_or(false);
        let async_entry = block
            .and_then(|i| analysis.target_value(i, "async"))
            .or(section_async);
        let language_entry = block.and_then(|i| analysis.target_value(i, "language"));

        // The page on connections of the generator used where none is named:
        // one that's a file is never run to ask.
        let version = block
            .and_then(|i| analysis.target_value(i, "lang_version"))
            .and_then(|e| e.text.clone())
            .or_else(|| context.declares(language).map(|d| d.version.clone()));
        let external = block.is_some_and(|i| analysis.target_value(i, "generator").is_some());
        let connections_doc = match (&version, external) {
            (Some(version), false) => generation::connections_doc(language, version),
            _ => None,
        };

        // Neither check reads the target or the generator's support, so the
        // request is the package's and `async`, and no `resolved`.
        let request = generation::request(
            schemas.clone(),
            context.dependencies.clone(),
            &context.wire_format,
            envelopes.clone(),
            async_api,
        );
        for diagnostic in checks::generation(&request, None, connections_doc) {
            let at = if diagnostic.code == checks::ASYNC_UNUSED {
                async_entry.map(|e| e.key)
            } else if diagnostic.code == checks::NO_CONNECTION_PROTOCOLS {
                language_entry.map(|e| e.value.unwrap_or(e.key))
            } else {
                None
            };
            let Some(span) = at else { continue };
            let seen = problems.iter().any(|p| {
                p.span == span && p.code == diagnostic.code.id && p.message == diagnostic.message
            });
            if !seen {
                problems.push(Problem {
                    span,
                    code: diagnostic.code.id,
                    severity: lsp_severity(diagnostic.code.severity),
                    message: diagnostic.message,
                    data: None,
                });
            }
        }
    }
    problems
}

/// Whether `path` is an `wire` key: `generate.wire.<name>` or
/// `generate.target.wire.<name>`.
pub fn is_wire_key(path: &[String]) -> bool {
    matches!(path, [g, e, _] if g == "generate" && e == "wire")
        || matches!(path, [g, t, e, _] if g == "generate" && t == "target" && e == "wire")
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
    use super::*;
    use crate::analysis::components::tests::TestStore;
    use lsp_types::NumberOrString;

    fn codes(text: &str, context: &Context) -> Vec<(String, String)> {
        diagnostics(text, context)
            .into_iter()
            .map(|d| match d.code {
                Some(NumberOrString::String(c)) => (c, d.message),
                _ => (String::new(), d.message),
            })
            .collect()
    }

    fn rust_package() -> Context {
        Context {
            has_manifest: true,
            dependencies: vec![],
            declared: vec![],
            languages: vec![DeclaredLanguage {
                language: "rust".into(),
                version: "1.85.0".into(),
            }],
            wire_entries: vec![KnownWireEntry {
                name: "com.acme.lines@1".into(),
                kind: WireKind::Envelope,
                package: "acme".into(),
                map: BTreeMap::from([(
                    "rust".to_string(),
                    Suggested {
                        ty: "acme::Lines".into(),
                        package: Some("acme".into()),
                        version: Some("^1".into()),
                    },
                )]),
            }],
            used: Some(BTreeSet::new()),
            schemas: None,
            wire_format: String::new(),
            base_dir: None,
        }
    }

    #[test]
    fn a_valid_file_has_no_diagnostics() {
        let text = "[generate]\nout = \"gen\"\nmode = \"lib\"\nvalidate_on_decode = \"collect\"\n\n[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"1.90.0\"\nwire = { \"com.acme.lines@1\" = \"mine::Lines\" }\n";
        assert_eq!(codes(text, &rust_package()), vec![]);
    }

    #[test]
    fn a_syntax_error_has_its_span() {
        let d = diagnostics("[generate\nout = 1", &Context::default());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].code, Some(NumberOrString::String(SYNTAX.into())));
        assert_eq!(d[0].range.start.line, 0);
    }

    #[test]
    fn validate_on_decode_off_is_a_give_up_with_its_reason() {
        let ok = "[generate]\nvalidate_on_decode = { off = \"checked upstream\" }\n";
        assert_eq!(codes(ok, &Context::default()), vec![]);
        let found = codes(
            "[generate]\nvalidate_on_decode = \"off\"\n",
            &Context::default(),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, BAD_VALUE);
        assert!(found[0].1.contains("{ off = \"why\" }"), "{found:?}");
        let found = codes(
            "[generate]\nvalidate_on_decode = { of = \"x\" }\n",
            &Context::default(),
        );
        assert_eq!(
            found.iter().filter(|(c, _)| c == UNKNOWN_KEY).count(),
            1,
            "{found:?}"
        );
        let found = codes("[generate]\nvalidate_on_decode = 3\n", &Context::default());
        assert_eq!(found[0].0, WRONG_TYPE, "{found:?}");
    }

    #[test]
    fn every_shape_problem_is_reported_at_once() {
        let text = "colour = 1\n[generate]\nmdoe = \"code\"\nmode = \"libb\"\nout = 3\nvalidate_on_decode = \"frist\"\n\n[[generate.target]]\nlanguage = \"rust\"\ntimeout = 0\ngenerator = \"g.wasm\"\nflaten = true\n";
        let found = codes(text, &Context::default());
        let got: Vec<&str> = found.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(
            got.iter().filter(|c| **c == UNKNOWN_KEY).count(),
            3,
            "{found:?}"
        );
        assert_eq!(
            got.iter().filter(|c| **c == BAD_VALUE).count(),
            3,
            "{found:?}"
        );
        assert_eq!(
            got.iter().filter(|c| **c == WRONG_TYPE).count(),
            1,
            "{found:?}"
        );
        assert!(
            found.iter().any(|(_, m)| m.contains("did you mean `mode`")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|(_, m)| m.contains("did you mean `flatten`")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|(_, m)| m.contains("`timeout = 0` - it's in seconds")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|(_, m)| m == "`out` should be a string, not an integer"),
            "{found:?}"
        );
    }

    #[test]
    fn a_typo_carries_its_replacements() {
        let d = diagnostics("[generate]\nmode = \"cod\"\n", &Context::default());
        assert_eq!(
            d[0].data.as_ref().unwrap()["candidates"],
            json!(["\"code\""])
        );
        assert_eq!(
            (d[0].range.start.character, d[0].range.end.character),
            (7, 12)
        );
        let d = diagnostics("[generate]\nlayuot = \"x\"\n", &Context::default());
        assert_eq!(d[0].data.as_ref().unwrap()["candidates"], json!(["layout"]));
        assert_eq!(
            (d[0].range.start.character, d[0].range.end.character),
            (0, 6)
        );
    }

    #[test]
    fn timeout_without_a_generator_is_refused() {
        let found = codes(
            "[[generate.target]]\nlanguage = \"rust\"\ntimeout = 5\n",
            &rust_package(),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0]
            .1
            .contains("`timeout` limits the `generator` a target names"));
    }

    #[test]
    fn an_installed_generator_is_a_table_not_a_path() {
        let mut context = rust_package();
        context.base_dir = Some(std::env::temp_dir());
        let block = |generator: &str| {
            format!(
                "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\ntimeout = 5\n\
                 generator = {generator}\n"
            )
        };
        for generator in [
            "{ name = \"acme/rust\" }",
            "{ name = \"acme/rust\", version = \"0.2.0\" }",
        ] {
            assert_eq!(codes(&block(generator), &context), vec![]);
        }
        for (generator, code, why) in [
            ("{ version = \"0.2.0\" }", INVALID, "this needs `name`"),
            (
                "{ name = \"acme/rust\", versoin = \"0.2.0\" }",
                UNKNOWN_KEY,
                "unknown key `versoin` in the target's `generator` - did you mean `version`?",
            ),
            ("5", WRONG_TYPE, "should be a string or a table"),
        ] {
            let found = codes(&block(generator), &context);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].0, code);
            assert!(found[0].1.contains(why), "{found:?}");
        }
    }

    #[test]
    fn a_named_component_is_checked_against_what_is_installed() {
        let store = TestStore::new("comline-toml");
        store.generator("acme/rust", "1.0.0", "rust", "1.90.0");
        store.renderer("acme/pages", "0.1.0");
        let target = |rest: &str| format!("[[generate.target]]\n{rest}\n");
        let one = |text: &str| {
            let mut found = codes(text, &rust_package());
            assert_eq!(found.len(), 1, "{found:?}");
            found.remove(0)
        };

        let raised = "language = \"rust\"\nlang_version = \"1.91.0\"\n";
        let text = target(&format!("{raised}generator = {{ name = \"acme/rust\" }}"));
        assert_eq!(codes(&text, &rust_package()), vec![]);
        // Its own floor, above what config.idp declares, with the language
        // written or taken from it.
        for language in ["language = \"rust\"\n", ""] {
            let text = target(&format!("{language}generator = {{ name = \"acme/rust\" }}"));
            let (code, why) = one(&text);
            assert_eq!(code, LANG_VERSION);
            assert!(why.contains("acme/rust") && why.contains("1.90.0"), "{why}");
        }

        for (component, code, why) in [
            ("name = \"rust\"", BAD_VALUE, "isn't a component's name"),
            ("name = \"acme/go\"", COMPONENT, "`acme/go` isn't installed"),
            ("name = \"acme/pages\"", COMPONENT, "not a generator"),
            (
                "name = \"acme/rust\", version = \"2.0.0\"",
                COMPONENT,
                "installed: 1.0.0",
            ),
        ] {
            let found = one(&target(&format!("{raised}generator = {{ {component} }}")));
            assert_eq!(found.0, code, "{found:?}");
            assert!(found.1.contains(why), "{found:?}");
        }

        let doc = |name: &str| format!("[doc]\nrenderer = {{ name = \"{name}\" }}\n");
        assert_eq!(codes(&doc("acme/pages"), &rust_package()), vec![]);
        assert!(one(&doc("acme/rust")).1.contains("not a documentation renderer"));
    }

    #[test]
    fn a_component_that_is_not_trusted_is_a_warning_where_it_is_used() {
        let context = Context {
            languages: vec![DeclaredLanguage {
                language: "go".into(),
                version: "1.21".into(),
            }],
            wire_entries: vec![],
            ..rust_package()
        };
        let store = TestStore::new("comline-toml-trust");
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.renderer("acme/pages", "0.1.0");
        let texts = [
            "[[generate.target]]\nlanguage = \"go\"\ngenerator = { name = \"acme/go\" }\n",
            // Nothing names it, and it's the one for its language.
            "[[generate.target]]\nlanguage = \"go\"\n",
            "[doc]\nrenderer = { name = \"acme/pages\" }\n",
        ];
        let untrusted = |text: &str| {
            let mut found = codes(text, &context);
            found.retain(|(code, _)| code == UNTRUSTED);
            found.len()
        };
        for text in texts {
            assert_eq!(untrusted(text), 0, "{text}");
        }
        store.trusted(|t| t.components.clear());
        for text in texts {
            assert_eq!(untrusted(text), 1, "{text}");
        }
    }

    #[test]
    fn an_installed_generator_is_the_default_for_its_language() {
        let context = Context {
            languages: vec![DeclaredLanguage {
                language: "go".into(),
                version: "1.21".into(),
            }],
            wire_entries: vec![],
            ..rust_package()
        };
        let text = "[[generate.target]]\nlanguage = \"go\"\n";
        let found = codes(text, &context);
        assert!(found[0].1.contains("no go generator"), "{found:?}");
        let store = TestStore::new("comline-toml-default");
        store.generator("acme/go", "1.0.0", "go", "1.20");
        assert_eq!(codes(text, &context), vec![]);
        store.generator("other/go", "1.0.0", "go", "1.20");
        let found = codes(text, &context);
        assert!(found[0].1.contains("`acme/go`, `other/go`"), "{found:?}");
    }

    #[test]
    fn default_envelope_says_where_it_went() {
        let found = codes(
            "[generate]\ndefault_envelope = \"comline.call@1\"\n",
            &Context::default(),
        );
        assert_eq!(found[0].0, MOVED_KEY);
        assert!(
            found[0]
                .1
                .starts_with("`default_envelope` moved from comline.toml to config.idp"),
            "{found:?}"
        );
        assert!(
            found[0].1.contains("wire = { envelope = \"comline.call@1\" }")
                || found[0].1.contains("wire = { envelope = \""),
            "{found:?}"
        );
    }

    #[test]
    fn an_undeclared_language_is_an_error_with_its_fix_data() {
        let d = diagnostics(
            "[generate]\nonly = [\"rsut\"]\n\n[[generate.target]]\nlanguage = \"typescript\"\n",
            &rust_package(),
        );
        let undeclared: Vec<&Diagnostic> = d
            .iter()
            .filter(|d| d.code == Some(NumberOrString::String(UNDECLARED_LANGUAGE.into())))
            .collect();
        assert_eq!(undeclared.len(), 2, "{d:?}");
        assert_eq!(
            undeclared[0].data.as_ref().unwrap()["candidates"],
            json!(["\"rust\""])
        );
        assert_eq!(
            undeclared[1].data.as_ref().unwrap()["language"],
            json!("typescript")
        );
        assert!(undeclared[1]
            .message
            .contains("which config.idp does not declare"));
    }

    #[test]
    fn a_version_no_builtin_handles_is_an_error_but_not_for_an_external_generator() {
        let found = codes(
            "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"1.10\"\n",
            &rust_package(),
        );
        assert_eq!(
            found.iter().filter(|(c, _)| c == LANG_VERSION).count(),
            2,
            "{found:?}"
        );
        let found = codes(
            "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\n",
            &rust_package(),
        );
        assert!(
            found
                .iter()
                .any(|(c, m)| c == LANG_VERSION && m.contains("isn't a version")),
            "{found:?}"
        );
        let found = codes(
            "[[generate.target]]\nlanguage = \"rust\"\nlang_version = \"nightly\"\ngenerator = \"g.wasm\"\n",
            &rust_package(),
        );
        assert!(!found.iter().any(|(c, _)| c == LANG_VERSION), "{found:?}");
    }

    #[test]
    fn an_undeclared_wire_key_is_a_warning() {
        let d = diagnostics(
            "[generate]\nwire = { \"com.acme.lnes@1\" = \"x\", \"json-rpc\" = \"y\" }\n",
            &rust_package(),
        );
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(
            d[0].data.as_ref().unwrap()["candidates"],
            json!(["\"com.acme.lines@1\""])
        );
    }

    #[test]
    fn a_used_wire_entry_left_unmapped_is_an_error_per_target() {
        let mut context = rust_package();
        context.wire_entries[0].map.clear();
        context.used = Some(BTreeSet::from(["com.acme.lines@1".to_string()]));
        let found = codes("[generate]\nout = \"g\"\n", &context);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, UNMAPPED_WIRE_ENTRY);
        assert!(found[0]
            .1
            .starts_with("wire entry `com.acme.lines@1` has no rust mapping"));
        let mapped = "[[generate.target]]\nlanguage = \"rust\"\nwire = { \"com.acme.lines@1\" = \"mine::Lines\" }\n";
        assert_eq!(codes(mapped, &context), vec![]);
        // Unknown use (a schema mid-edit): nothing is called unmapped.
        context.used = None;
        assert_eq!(codes("[generate]\n", &context), vec![]);
    }

    #[test]
    fn a_generator_path_must_be_a_file() {
        let dir = std::env::temp_dir().join(format!("comline-toml-gen-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("gens")).unwrap();
        std::fs::write(dir.join("g.wasm"), b"").unwrap();
        let mut context = rust_package();
        context.base_dir = Some(dir.clone());
        let block =
            |g: &str| format!("[[generate.target]]\nlanguage = \"rust\"\ngenerator = \"{g}\"\n");
        assert_eq!(codes(&block("g.wasm"), &context), vec![]);
        let found = codes(&block("missing.wasm"), &context);
        assert!(
            found
                .iter()
                .any(|(c, m)| c == GENERATOR_PATH && m.contains("doesn't exist")),
            "{found:?}"
        );
        let found = codes(&block("gens"), &context);
        assert!(
            found
                .iter()
                .any(|(c, m)| c == GENERATOR_PATH && m.contains("isn't a file")),
            "{found:?}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn package_names_a_directory_with_a_config_idp() {
        let dir = std::env::temp_dir().join(format!("comline-toml-pkg-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("client")).unwrap();
        std::fs::create_dir_all(dir.join("api")).unwrap();
        std::fs::write(dir.join("api/config.idp"), "").unwrap();
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        let mut context = rust_package();
        context.base_dir = Some(dir.join("client"));

        assert_eq!(codes("package = \"../api\"\n", &context), vec![]);
        assert_eq!(codes("package = { path = \"../api\" }\n", &context), vec![]);
        let found = codes("package = \"../missing\"\n", &context);
        assert!(
            found
                .iter()
                .any(|(c, m)| c == PACKAGE_PATH && m.contains("doesn't exist")),
            "{found:?}"
        );
        let found = codes("package = { path = \"../empty\" }\n", &context);
        assert!(
            found
                .iter()
                .any(|(c, m)| c == PACKAGE_PATH && m.contains("has no config.idp")),
            "{found:?}"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    /// `[generate.target.dependency.<name>] config` names a file, relative
    /// to comline.toml, configuring a dependency of the package. A package's
    /// own `[variants]`, and `[generate.variants]`, aren't keys anymore.
    #[test]
    fn a_dependency_config_is_a_file_for_a_dependency() {
        let dir = std::env::temp_dir().join(format!("comline-toml-dependency-config-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(dir.join("app/shapes-fast.toml"), "").unwrap();
        let mut context = rust_package();
        context.base_dir = Some(dir.join("app"));
        context.dependencies = vec!["shapes".into()];
        let configuring = |dependency: &str, file: &str| -> Vec<String> {
            let text = format!(
                "[[generate.target]]\nlanguage = \"rust\"\ndependencies = \"link\"\n\n\
                 [generate.target.dependency.{dependency}]\nconfig = \"{file}\"\n"
            );
            codes(&text, &context)
                .into_iter()
                .filter(|(c, _)| c == DEPENDENCY_CONFIG)
                .map(|(_, m)| m)
                .collect()
        };

        assert_eq!(configuring("shapes", "shapes-fast.toml"), Vec::<String>::new());
        assert_eq!(
            configuring("shapes", "../elsewhere/comline.toml"),
            vec!["`../elsewhere/comline.toml` doesn't exist - a configuration file is relative to comline.toml's \
                  directory"]
        );
        assert_eq!(
            configuring("shape", "shapes-fast.toml"),
            vec!["`shape` isn't a dependency of this package, so there's nothing to configure"]
        );

        let removed = codes("[variants]\nfast = \"comline.fast.toml\"\n\n[generate.variants]\nshapes = \"fast\"\n", &context);
        assert!(removed.iter().filter(|(c, _)| c == UNKNOWN_KEY).count() >= 2, "{removed:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn package_path_reads_either_form() {
        assert_eq!(package_path("package = \"../api\"\n").as_deref(), Some("../api"));
        assert_eq!(
            package_path("package = { path = \"../api\" }\n").as_deref(),
            Some("../api")
        );
        assert_eq!(package_path("[generate]\nout = \"x\"\n"), None);
    }

    #[test]
    fn closest_has_a_threshold() {
        assert_eq!(closest("mdoe", &["mode", "out"]), vec!["mode"]);
        assert_eq!(
            closest("completely", &["mode", "out"]),
            Vec::<String>::new()
        );
        assert_eq!(distance("flaten", "flatten"), 1);
    }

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

    /// The context of a package declaring rust and typescript, whose one
    /// schema is `schema`.
    fn package_of(schema: &str) -> Context {
        use crate::analysis::source::SourceFile;
        let manifest = "congregation p\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n        typescript#5.0 = {}\n    }\n}\n";
        let files = vec![
            SourceFile::local(Url::parse("file:///p/config.idp").unwrap(), manifest.into()),
            SourceFile::local(Url::parse("file:///p/src/app.ids").unwrap(), schema.into()),
        ];
        Context::from_files(&files, None)
    }

    /// A schema whose one protocol is server-provided on JSON-RPC: lockstep,
    /// so on no connection.
    const LOCKSTEP: &str = "@envelope = \"jsonrpc\"\nprotocol Chat {\n    function ping();\n}\n";

    const ASYNC_UNUSED: &str = "generation::async-unused";

    /// The code of each of generation's checks `text` has diagnostics for.
    fn codes_of(text: &str, context: &Context) -> Vec<String> {
        diagnostics(text, context)
            .into_iter()
            .filter_map(|d| match d.code {
                Some(NumberOrString::String(code)) if code.starts_with("generation::") => {
                    Some(code)
                }
                _ => None,
            })
            .collect()
    }

    /// The text each diagnostic of generation's check `code` is at.
    fn checked_at(text: &str, context: &Context, code: &str) -> Vec<String> {
        diagnostics(text, context)
            .into_iter()
            .filter(|d| d.code == Some(NumberOrString::String(code.to_string())))
            .map(|d| {
                let line = text.lines().nth(d.range.start.line as usize).unwrap();
                line[d.range.start.character as usize..d.range.end.character as usize].to_string()
            })
            .collect()
    }

    #[test]
    fn async_where_no_protocol_is_on_a_connection_is_a_warning_at_the_key() {
        let context = package_of(LOCKSTEP);

        let section = "[generate]\nout = \"gen\"\nasync = true\n";
        let found = diagnostics(section, &context);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String("generation::async-unused".into()))
        );
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(found[0].source.as_deref(), Some("comline"));
        assert_eq!(found[0].range.start.line, 2);
        assert!(
            found[0].message.starts_with(
                "`async = true`, but no protocol runs on a connection, so the output is the same \
                 as without it - every protocol here is lockstep: on JSON-RPC"
            ),
            "{}",
            found[0].message
        );
        // Two languages are built with `[generate]`'s key: one diagnostic at it.
        assert_eq!(checked_at(section, &context, ASYNC_UNUSED), ["async"]);

        // A target's own key is where its own is, and over the section's.
        let own =
            "[generate]\nasync = false\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = true\n";
        let found: Vec<_> = diagnostics(own, &context)
            .into_iter()
            .filter(|d| d.code == Some(NumberOrString::String(ASYNC_UNUSED.to_string())))
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].range.start.line, 5);
        let off =
            "[generate]\nasync = true\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = false\n";
        assert_eq!(
            checked_at(off, &context, ASYNC_UNUSED),
            ["async"],
            "typescript still takes the section's `async = true`"
        );
        let off = "[generate]\nasync = true\nonly = [\"rust\"]\n\n[[generate.target]]\nlanguage = \"rust\"\nasync = false\n";
        assert_eq!(
            checked_at(off, &context, ASYNC_UNUSED),
            Vec::<String>::new()
        );
    }

    #[test]
    fn async_where_a_protocol_is_on_a_connection_says_nothing() {
        let context = package_of("protocol Chat {\n    function ping();\n}\n");
        let text = "[generate]\nasync = true\n";
        assert_eq!(codes_of(text, &context), Vec::<String>::new());
        // Nor does a package with nothing it can be judged by.
        assert_eq!(codes_of(text, &rust_package()), Vec::<String>::new());
    }

    #[test]
    fn no_protocol_on_a_connection_is_a_note_at_the_targets_language() {
        let context = package_of(LOCKSTEP);
        let text = "[[generate.target]]\nlanguage = \"rust\"\n";
        let found = diagnostics(text, &context);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].code,
            Some(NumberOrString::String(
                "generation::no-connection-protocols".into()
            ))
        );
        assert_eq!(found[0].severity, Some(DiagnosticSeverity::INFORMATION));
        assert_eq!(found[0].range.start.line, 1);
        assert_eq!(
            (found[0].range.start.character, found[0].range.end.character),
            (11, 17),
            "at the language's name"
        );
        assert!(
            found[0].message.starts_with(
                "no package `Services` / `serve` / `connect` - every protocol is server-provided \
                 on JSON-RPC (its frames don't name the protocol, and none of its protocols is \
                 client-provided), and none is on a connection"
            ),
            "{}",
            found[0].message
        );

        // A target only declared in config.idp has no entry to show it at.
        assert_eq!(
            codes_of("[generate]\nout = \"g\"\n", &context),
            Vec::<String>::new()
        );
        // And one on a connection has nothing to note.
        let connected = package_of("protocol Chat {\n    function ping();\n}\n");
        assert_eq!(codes_of(text, &connected), Vec::<String>::new());
    }

    #[test]
    fn a_dependencys_envelope_is_judged_by_its_frozen_facts() {
        use crate::analysis::source::SourceFile;
        // A dependency declares `com.acme.lines@1`, its profile beside its
        // config.idp: whether it writes JSON is that profile's `payload`,
        // frozen on the declaration, as `comline generation` reads it.
        let used = |payload: Option<&str>| {
            let root = std::env::temp_dir().join(format!(
                "comline-lsp-envelope-facts-{}-{}",
                payload.unwrap_or("none"),
                std::process::id()
            ));
            let dep = root.join("d");
            std::fs::create_dir_all(dep.join("profiles")).unwrap();
            if let Some(payload) = payload {
                std::fs::write(
                    dep.join("profiles/lines.json"),
                    format!(
                        r#"{{ "name": "com.acme.lines@1", "kind": "envelope", "facts": {{
                            "calls": {{ "value": "by_name", "proven_by": [] }},
                            "directions": {{ "value": "both", "proven_by": [] }},
                            "errors": {{ "value": "by_name", "proven_by": [] }},
                            "payload": {{ "value": "{payload}", "proven_by": [] }},
                            "protocol": {{ "value": "unnamed", "proven_by": [] }}
                        }} }}"#
                    ),
                )
                .unwrap();
            }
            let dep_manifest = "congregation d
wire = { declares = {
    \"com.acme.lines@1\" = { kind = \"envelope\" \
                profile = \"profiles/lines.json\" map = { rust = { type = \"acme::Lines\" } } }
} }
";
            let files = vec![
                SourceFile::local(
                    Url::from_file_path(root.join("p/config.idp")).unwrap(),
                    "congregation p\n".into(),
                ),
                SourceFile::local(
                    Url::from_file_path(root.join("p/src/app.ids")).unwrap(),
                    "@envelope = \"com.acme.lines@1\"\nprotocol Chat {\n    function ping();\n}\n"
                        .into(),
                ),
                SourceFile::of_dependency(
                    Url::from_file_path(dep.join("config.idp")).unwrap(),
                    dep_manifest.into(),
                    "d",
                    vec!["d".into()],
                ),
            ];
            let context = Context::from_files(&files, None);
            let _ = std::fs::remove_dir_all(&root);
            context.used.unwrap()
        };
        // No format named: the package's is `comline.packed@1`, but a JSON payload
        // needs `json@1`'s mapping too.
        let json = used(Some("json"));
        assert!(json.contains("json@1"), "{json:?}");
        assert!(json.contains("com.acme.lines@1"), "{json:?}");
        let opaque = used(Some("opaque"));
        assert!(!opaque.contains("json@1"), "{opaque:?}");
        // A profile the editor can't read states nothing.
        assert!(!used(None).contains("json@1"));
        // The same set `comline generation` resolves through generation.
        let mut schemas = vec![(
            "app".to_string(),
            IncrementalInterpreter::from_declarations(
                crate::parser::parse(
                    "@envelope = \"com.acme.lines@1\"\nprotocol Chat {\n    function ping();\n}\n",
                )
                .unwrap()
                .document
                .unwrap()
                .0,
            ),
        )];
        let mut units: Vec<&mut [comline_core::schema::ir::frozen::unit::FrozenUnit]> =
            schemas.iter_mut().map(|(_, u)| u.as_mut_slice()).collect();
        apply_package_wire(&mut units, &[]);
        let mut declared = ConfigUnit::WireDeclaration {
            name: "com.acme.lines@1".into(),
            kind: WireKind::Envelope,
            profile_hash: String::new(),
            map: BTreeMap::new(),
            establishes: Vec::new(),
            has_vectors: false,
            grammar: Some("json".into()),
            calls: None,
            directions: None,
            facts: BTreeMap::new(),
        };
        if let ConfigUnit::WireDeclaration { calls, .. } = &mut declared {
            *calls = Some("by_name".into());
        }
        assert_eq!(
            comline_codegen::wire::used_as_declared(
                &schemas,
                annotations::DEFAULT_FORMAT,
                official::units(),
                &[declared],
            ),
            json
        );
    }

    #[test]
    fn a_package_taking_the_defaults_uses_datagram3_and_comline2() {
        use crate::analysis::source::SourceFile;
        let used = |config: &str, schema: &str| {
            let files = vec![
                SourceFile::local(
                    Url::parse("file:///p/config.idp").unwrap(),
                    format!("congregation p\n{config}"),
                ),
                SourceFile::local(
                    Url::parse("file:///p/src/app.ids").unwrap(),
                    schema.to_string(),
                ),
            ];
            Context::from_files(&files, None).used.unwrap()
        };
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
        let plain = "protocol Chat {\n    function ping();\n}\n";
        assert_eq!(
            used("", plain),
            set(&["comline.packed@1", "comline.call@3", "comline.handshake@2"])
        );
        // The old envelope stated keeps the old handshake.
        assert_eq!(
            used("wire = { envelope = \"comline.call@2\" }\n", plain),
            set(&["comline.packed@1", "comline.call@2", "comline.handshake@1"])
        );
        // A protocol off `comline.call@3` keeps `comline.handshake@1` for the package.
        let mixed = "protocol Chat {\n    function ping();\n}\n\
            @envelope = \"jsonrpc\"\nprotocol Rpc {\n    function ping();\n}\n";
        assert_eq!(
            used("", mixed),
            set(&["comline.packed@1", "json@1", "jsonrpc@1", "comline.call@3", "comline.handshake@1"])
        );
        // A stated handshake wins.
        assert_eq!(
            used("wire = { handshake = \"none\" }\n", plain),
            set(&["comline.packed@1", "comline.call@3"])
        );
    }
}
