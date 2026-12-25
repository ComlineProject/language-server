//! Schema hover handler - provides type information on hover

#[cfg(test)]
mod tests;

use crate::analysis::connections;
use crate::analysis::modules::{self, Module};
use crate::analysis::names::Names;
use crate::analysis::project::Project;
use crate::analysis::source::{self, ProjectSource};
use crate::analysis::symbols::Symbol;
use crate::handlers::annotation_hover::AnnotationHover;
use crate::handlers::{code, hover, recognized_keys};
use crate::util::{byte_range_to_lsp_range, in_comment_or_string, position_to_offset, word_range_at};

use comline_core::package::config::ir::frozen::wire_format;
use comline_core::schema::idl::annotations;
use comline_core::schema::idl::grammar::{
    ArraySize, Declaration, Document, Expression, Field, Setting, Settings, SizeValue, Type,
};
use comline_core::schema::idl::module_docs::summary;
use comline_core::schema::idl::vocabulary;
use comline_core::wire::{official, WireKind};
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::types::TypeRef;
use comline_core::schema::ir::frozen::unit::FrozenUnit;
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::resolve::{Found, Resolver};
use comline_core::schema::ir::size::{self, Range, Sizes};
use comline_core::settings::catalog;
use comline_core::settings::effective::{
    effective_declaration_settings, effective_schema_settings, schema_settings,
};
use lsp_types::{Hover, HoverContents, MarkedString, Position, Url};


/// Get hover information at a position, also searching `other_files` (every
/// other file in the project, as `(uri, source)` pairs) for a struct/enum/
/// protocol/const the hovered word might name if it isn't declared in this
/// file: what the word names is what go-to-definition finds
/// ([`Project::target_at_cursor`]).
pub fn get_hover_info_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    position: Position,
    other_files: &[S],
) -> Option<Hover> {
    // Convert position to byte offset
    let offset = position_to_offset(source, position)?;

    // Inside a `//` comment or a string literal, nothing here is Comline
    // syntax — not an annotation key, not a symbol reference — regardless
    // of what text happens to sit under the cursor (`//@settings = Test`
    // must not hover as the `@settings` annotation). Same guard
    // `completion` and `modules::path_module_at` already use.
    if in_comment_or_string(source, offset) {
        return None;
    }

    let project = Project::with_active(uri, source, other_files);

    // A segment of a `::` path (`std`, `validators` in `use std::validators::X`):
    // the module it names. Only needs the text, so it works while the rest of
    // the file doesn't parse.
    if let Some(hover) = module_hover(source, uri, offset, &project) {
        return Some(hover);
    }

    // A set named in a `@connection`: the protocols in it and what it runs
    // on. Read from the text too, so it works while the file doesn't parse.
    if let Some(set) = connections::set_at(source, offset) {
        if let Some(hover) = crate::handlers::connections::set_hover_in(
            &set.name,
            Some((uri, source)),
            other_files,
        ) {
            return Some(hover);
        }
    }

    let active = project.index_of(uri)?;
    let document = &*project.docs[active].document;

    // Cursor is literally inside a `settings { ... }` block's own text
    // (named or unnamed) — checked directly by span, not through the
    // symbol table (which only tracks *named* settings blocks, since an
    // unnamed one has no name to be a symbol under — see `symbols.rs`).
    // Ahead of the word and `@` annotation lookups.
    // This only needs `other_files` directly (for the manifest's package-
    // level settings), not any parsed sibling `Document`.
    if let Some(settings) = settings_block_at(document, offset) {
        return Some(create_settings_hover(
            settings,
            offset,
            document,
            other_files,
        ));
    }

    // Find what's at this position
    let (word_start, word_end) = word_range_at(source, offset)?;
    let word = &source[word_start..word_end];

    // An annotation key (`@timeout_ms`) — checked first since `@`
    // immediately before the word is an unambiguous signal, independent of
    // whether the same text happens to also name a symbol or a field
    // elsewhere (a field literally named `timeout_ms` is a real,
    // if confusing, possibility).
    if source[..word_start].ends_with('@') {
        return Some(match annotations::lookup(word) {
            Some(info) => create_annotation_hover(info),
            None => create_unknown_annotation_hover(word),
        });
    }

    // The declaration the cursor sits on, or the one the name there refers to:
    // whatever the file's own scope names there (core#290) - a declaration of
    // this file, a name a `use` brought in (through its `as` alias too: the
    // declaration's own name is what's shown), a path through a namespace it
    // brought in (`types::User`, `b::Invoice`, `billing::api::Invoice`), or a
    // full path from a root (`package::types::User`, `std::http::Request`).
    // Resolved in whatever namespace its position allows, as go-to-definition
    // does.
    let target = project.target_at_cursor(active, source, offset);
    let declared = target.and_then(|t| Some((t.doc, project.symbol(&t)?)));
    if let Some((doc, symbol)) = declared {
        let schemas = Names::of(&project).sized_from(doc);
        return Some(create_symbol_hover(
            symbol,
            &project.docs[doc].document,
            &WireSizes::new(&schemas, &project),
        ));
    }

    // The name of a field, of a struct or an error.
    let on_name = |(start, end): (usize, usize)| start <= offset && offset <= end;
    let symbols = project.docs[active].symbols.all_symbols();
    let member = symbols.iter().find_map(|symbol| {
        let mut children = symbol.children.iter();
        let index = children.position(|member| on_name(member.name_span))?;
        Some((symbol, index))
    });
    if let Some((container, index)) = member {
        let schemas = Names::of(&project).sized_from(active);
        let sizes = WireSizes::new(&schemas, &project);
        return create_field_hover(container, index, document, &sizes);
    }

    // A primitive type.
    let primitive = vocabulary::primitive(word)?;
    Some(create_type_hover(word, primitive.description))
}

/// A range in each format that has one, by the format's name.
type Ranges = Vec<(&'static str, Range)>;

/// The bytes the types of a schema take on the wire, as a build works them
/// out: from the compiled schemas, a name in them being what core takes it for.
struct WireSizes<'a> {
    /// The schema's units: the first of those the names are looked up in.
    units: &'a [FrozenUnit],
    names: Resolver<'a>,
    formats: Vec<SizeFormat>,
}

impl<'a> WireSizes<'a> {
    /// Of the first of `schemas` (see [`Names::sized_from`]), in the formats
    /// `project`'s hovers show.
    fn new(schemas: &'a [Vec<FrozenUnit>], project: &Project) -> Self {
        let own_format = project
            .config
            .as_deref()
            .map_or(annotations::DEFAULT_FORMAT, wire_format);
        let packages = project.docs.iter().filter_map(|doc| doc.dependency);
        Self {
            units: &schemas[0],
            names: Resolver::new(schemas.iter().map(Vec::as_slice), packages),
            formats: size_formats(own_format),
        }
    }

    /// What the declaration at `span` compiled to, where that has a size or
    /// stands for a type.
    fn unit(&self, span: (usize, usize)) -> Option<&'a FrozenUnit> {
        self.units.iter().find(|unit| match unit {
            FrozenUnit::Struct(unit_items::Struct { span: at, .. })
            | FrozenUnit::Enum(unit_items::Enum { span: at, .. })
            | FrozenUnit::Constant(unit_items::Constant { span: at, .. })
            | FrozenUnit::TypeAlias(unit_items::TypeAlias { span: at, .. }) => *at == span,
            FrozenUnit::Error(unit_items::Error { span: at, .. }) => *at == Some(span),
            _ => false,
        })
    }

    /// What a value of `ty` takes, written in the schema.
    fn of(&self, ty: &TypeRef) -> Ranges {
        self.in_each_format(|rules| size::range(ty, rules, &self.names, 0))
    }

    /// What `field` takes in a format: its type, or absent where it's optional.
    fn of_field(&self, field: &unit_items::Field, rules: &Sizes) -> Option<Range> {
        if field.optional {
            size::range_optional(&field.ty, rules, &self.names, 0)
        } else {
            size::range(&field.ty, rules, &self.names, 0)
        }
    }

    /// `range_of` each format, those it has none in left out.
    fn in_each_format(&self, range_of: impl Fn(&Sizes) -> Option<Range>) -> Ranges {
        self.formats
            .iter()
            .filter_map(|format| Some((format.name, range_of(format.rules)?)))
            .collect()
    }

    /// The type `ty` stands for in the end, past every `type` alias, also one
    /// of another schema's.
    fn past_aliases(&self, mut ty: &'a TypeRef) -> &'a TypeRef {
        let mut schema = 0;
        // Not without end: aliases can be written to lead to each other.
        for _ in 0..16 {
            let TypeRef::Named(name) = ty else { break };
            let Ok(found) = self.names.resolve(schema, name) else {
                break;
            };
            let Found {
                unit: FrozenUnit::TypeAlias(alias),
                ..
            } = found
            else {
                break;
            };
            (ty, schema) = (&alias.target, found.schema);
        }
        ty
    }
}

/// A format the hover shows sizes in, with its size rules.
struct SizeFormat {
    name: &'static str,
    rules: &'static Sizes,
}

/// The formats a size is shown in: the package's own first (its
/// `wire.format`, as `config.idp` writes it), then each other official
/// format that has size rules. A format of the package's own declaring has
/// none, so isn't shown.
fn size_formats(own: &str) -> Vec<SizeFormat> {
    let mut names: Vec<&'static str> = official::resolve(WireKind::Format, own)
        .into_iter()
        .collect();
    for name in official::names(WireKind::Format) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            Some(SizeFormat {
                name,
                rules: size::rules(name)?,
            })
        })
        .collect()
}

/// A range as bytes: `8 B`, `9–137 B`, `9 B–unbounded` where
/// nothing bounds it, `9 B, at most 137 B` where the maximum is only a bound.
fn render_range(range: Range) -> String {
    match range.max {
        Some(max) if range.upper_bound => format!("{} B, at most {max} B", range.min),
        Some(max) if max == range.min => format!("{max} B"),
        Some(max) => format!("{}\u{2013}{max} B", range.min),
        None => format!("{} B\u{2013}unbounded", range.min),
    }
}

/// One bullet per format: `- comline.packed@1: 9–137 B`.
fn render_format_ranges(ranges: &[(&str, Range)]) -> String {
    ranges
        .iter()
        .map(|(format, range)| format!("- {format}: {}", render_range(*range)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A declaration's size block: `**Wire size**` and its total in each format,
/// then for a struct a per-field breakdown in the first (the package's own),
/// one field per line, prefixed with its wire index - the position
/// `comline-rust`'s positional (array-form) MsgPack encoding actually keys on,
/// and the number the append-only field discipline (see Versioning rules)
/// protects. `- #0 name: 8 B` / `- #1 name: 1 B–unbounded`; a field with no
/// size in that format is listed without one.
fn render_size_block(unit: &FrozenUnit, sizes: &WireSizes) -> Option<String> {
    let (total, fields) = match unit {
        FrozenUnit::Struct(unit_items::Struct { name, fields, .. }) => {
            (sizes.of(&TypeRef::Named(name.clone())), fields.as_slice())
        }
        FrozenUnit::Enum(unit_items::Enum { name, .. }) => {
            (sizes.of(&TypeRef::Named(name.clone())), &[][..])
        }
        FrozenUnit::Constant(unit_items::Constant { ty, .. }) => (sizes.of(ty), &[][..]),
        _ => return None,
    };

    let mut parts = vec![];
    if !total.is_empty() {
        parts.push(format!("**Wire size**\n\n{}", render_format_ranges(&total)));
    }
    if !fields.is_empty() {
        parts.push(render_field_sizes(fields, sizes));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn render_field_sizes(fields: &[FrozenUnit], sizes: &WireSizes) -> String {
    let own = sizes.formats.first();

    fields
        .iter()
        .filter_map(|unit| match unit {
            FrozenUnit::Field(field) => Some(field),
            _ => None,
        })
        .enumerate()
        .map(|(index, field)| {
            let size = own
                .and_then(|format| sizes.of_field(field, format.rules))
                .map(|range| format!(": {}", render_range(range)))
                .unwrap_or_default();
            format!("- #{index} {}{size}", field.name)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How many entries of a module's contents a hover lists before "and N more".
const LISTED: usize = 20;

/// Hover on a segment of a `::` path - `std` and `validators` in
/// `use std::validators::StringBounds`, or in a qualified type name: the
/// module that segment names, with its docs (`//!`), the modules below it and
/// the types it declares. Relative prefixes (`parent`, `self`) show the
/// module they stand for.
///
/// `None` when the cursor isn't on such a segment, when it's in a comment or
/// string, and for a last segment that names a declaration (`StringBounds`):
/// that's the declaration's hover.
fn module_hover(source: &str, uri: &Url, offset: usize, project: &Project) -> Option<Hover> {
    let (namespace, range) = modules::path_module_at(source, uri, offset, project)?;

    let module = modules::module(project, &namespace)?;
    Some(Hover {
        contents: HoverContents::Array(module_contents(&module)),
        range: Some(byte_range_to_lsp_range(source, range.0, range.1)),
    })
}

/// A module's hover: what it is, its docs, then what's in it.
fn module_contents(module: &Module) -> Vec<MarkedString> {
    let kind = if module.package { "package" } else { "module" };
    let mut contents = vec![MarkedString::from_language_code(
        "comline".to_string(),
        format!("{kind} {}", module.namespace.join("::")),
    )];

    if let Some(docs) = &module.docs {
        contents.push(MarkedString::from_markdown(docs.clone()));
    }

    let mut lists = Vec::new();

    if !module.modules.is_empty() {
        let entries: Vec<(String, Option<&str>)> = module
            .modules
            .iter()
            .map(|m| (format!("`{}`", m.name), m.docs.as_deref()))
            .collect();
        lists.push(entries_list("Modules", &entries));
    }

    if !module.declarations.is_empty() {
        let entries: Vec<(String, Option<&str>)> = module
            .declarations
            .iter()
            .map(|d| {
                (
                    format!("`{} {}`", d.kind.keyword(), d.name),
                    d.docs.as_deref(),
                )
            })
            .collect();
        lists.push(entries_list("Declares", &entries));
    }

    if !lists.is_empty() {
        contents.push(MarkedString::from_markdown(lists.join("\n\n")));
    }

    contents
}

/// `**Heading**` and a bullet per entry: its label, then the first line of
/// its docs. Long lists are cut.
fn entries_list(heading: &str, entries: &[(String, Option<&str>)]) -> String {
    let mut lines = vec![format!("**{heading}**"), String::new()];

    for (label, docs) in entries.iter().take(LISTED) {
        match docs.map(summary).filter(|s| !s.is_empty()) {
            Some(summary) => lines.push(format!("- {label} — {summary}")),
            None => lines.push(format!("- {label}")),
        }
    }

    if entries.len() > LISTED {
        lines.push(format!("- …and {} more", entries.len() - LISTED));
    }

    lines.join("\n")
}

/// Create hover for a symbol (struct, enum, protocol, const, ...), from its
/// declaration in `document` - found by span, so a `struct Test` beside a
/// `settings Test` can't answer for the other.
fn create_symbol_hover(symbol: &Symbol, document: &Document, sizes: &WireSizes) -> Hover {
    let name = &symbol.name;
    let declaration = document.0.iter().find(|d| d.span == symbol.decl_span);
    let unit = sizes.unit(symbol.decl_span);

    // Its signature, its doc-comment when present, and what its children are
    // called.
    let (signature, doc, children) = match declaration.map(|d| &**d) {
        Some(Declaration::Struct(s)) => (
            block(&format!("struct {name}"), field_lines(s.fields())),
            s.docstring(),
            "fields",
        ),
        Some(Declaration::Enum(e)) => (
            block(
                &format!("enum {name}"),
                e.variants()
                    .iter()
                    .map(|v| format!("  {}", v.identifier().text))
                    .collect(),
            ),
            e.docstring(),
            "variants",
        ),
        Some(Declaration::Protocol(p)) => {
            let functions = p
                .functions()
                .iter()
                .map(|f| {
                    let args = f
                        .args()
                        .as_ref()
                        .map(|args| {
                            std::iter::once(args.first().arg_type())
                                .chain(args.rest().iter().map(|ca| ca.arg_type().arg_type()))
                                .map(format_type)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    let ret = f
                        .return_type()
                        .as_ref()
                        .map(|rt| format!(" -> {}", format_type(rt.return_type())))
                        .unwrap_or_default();
                    format!("  function {}({args}){ret}", f.name())
                })
                .collect();
            (
                block(&format!("protocol {name}"), functions),
                p.docstring(),
                "functions",
            )
        }
        Some(Declaration::Const(c)) => (
            format!("const {}: {}", c.name(), format_type(c.type_def())),
            c.docstring(),
            "",
        ),
        Some(Declaration::TypeAlias(t)) => (
            // Its annotations above it, as written - an alias's
            // `@validators` run wherever it's used, so they belong in
            // what it is.
            format!(
                "{}type {name} = {}",
                t.annotations()
                    .iter()
                    .map(|a| match a.value() {
                        Some(value) => format!("@{} = {value}\n", a.key()),
                        None => format!("@{}\n", a.key()),
                    })
                    .collect::<String>(),
                format_type(t.target_type()),
            ),
            alias_doc(t.docstring(), unit, sizes),
            "",
        ),
        Some(Declaration::Error(e)) => (
            block(&format!("error {name}"), field_lines(e.fields())),
            e.docstring(),
            "fields",
        ),
        Some(Declaration::Validator(v)) => {
            let params: Vec<String> = v
                .properties()
                .iter()
                .map(|p| format!("{}: {}", p.name(), format_type(p.property_type())))
                .collect();
            (
                format!("validator {name}({})", params.join(", ")),
                v.docstring(),
                "parameters",
            )
        }
        Some(Declaration::Settings(s)) => (settings_signature(s), s.docstring(), "settings"),
        _ => (name.clone(), None, ""),
    };
    let size_block = unit.and_then(|unit| render_size_block(unit, sizes));

    let mut contents = vec![code(signature)];
    contents.extend(doc.into_iter().chain(size_block).map(MarkedString::from_markdown));
    if !symbol.children.is_empty() && !children.is_empty() {
        contents.push(MarkedString::from_markdown(format!(
            "*{} {children}*",
            symbol.children.len()
        )));
    }
    hover(contents)
}

/// A type alias's doc-comment, then the type it fully resolves to - only
/// called out when that differs from the one-level target written in the
/// source, matching Rust-IDE hover-reveals-the-aliased-type behavior,
/// without a redundant second line for the common `type X = <primitive>`
/// case.
fn alias_doc<'a>(
    doc: Option<String>,
    unit: Option<&'a FrozenUnit>,
    sizes: &WireSizes<'a>,
) -> Option<String> {
    let Some(FrozenUnit::TypeAlias(alias)) = unit else {
        return doc;
    };
    let resolved = sizes.past_aliases(&alias.target);
    if *resolved == alias.target {
        return doc;
    }
    let resolves_to = format!("*resolves to* `{resolved}`");
    Some(match doc {
        Some(doc) => format!("{doc}\n\n{resolves_to}"),
        None => resolves_to,
    })
}

/// `head {`, one line per entry, `}`.
fn block(head: &str, lines: Vec<String>) -> String {
    format!("{head} {{\n{}\n}}", lines.join("\n"))
}

/// A struct's or error's fields, one `  optional name: type` line each.
fn field_lines(fields: &[rust_sitter::Spanned<Field>]) -> Vec<String> {
    fields
        .iter()
        .map(|f| format!("  {}", field_signature(f)))
        .collect()
}

/// `optional name: type`, as written.
fn field_signature(field: &Field) -> String {
    let opt = if field.optional() { "optional " } else { "" };
    format!("{opt}{}: {}", field.name(), format_type(field.field_type()))
}

/// A settings block as written, named or not.
fn settings_signature(settings: &Settings) -> String {
    let head = match settings.name() {
        Some(name) => format!("settings {name}"),
        None => "settings".to_string(),
    };
    let entries = settings
        .entries()
        .iter()
        .map(|e| format!("  {} = {}", e.key(), e.value_string()))
        .collect();
    block(&head, entries)
}

/// Find the `settings { ... }` (or `settings Name { ... }`) declaration
/// whose own span contains `offset`, by position rather than by name — the
/// symbol table only tracks *named* blocks (see `symbols.rs`), so this is
/// the only way to reach an unnamed one at all.
fn settings_block_at(document: &Document, offset: usize) -> Option<&Settings> {
    document.0.iter().find_map(|decl| {
        let (start, end) = decl.span;
        if offset >= start && offset < end {
            if let Declaration::Settings(s) = &**decl {
                return Some(s);
            }
        }
        None
    })
}

/// Hover for a `settings` block the cursor is literally inside of —
/// dispatches to entry-level (cursor on one specific `key = value` line)
/// or block-level (cursor on the `settings` keyword, the block's name, or
/// anywhere else in the block that isn't one specific entry).
fn create_settings_hover<S: ProjectSource>(
    settings: &Settings,
    offset: usize,
    document: &Document,
    other_files: &[S],
) -> Hover {
    match settings
        .entries()
        .iter()
        .find(|e| offset >= e.span.0 && offset < e.span.1)
    {
        Some(entry) => create_settings_entry_hover(settings, entry, document, other_files),
        None => create_settings_block_hover(settings),
    }
}

/// Block-level: the same raw signature/entries rendering the symbol-table
/// path uses for named blocks ([`settings_signature`]) — also reachable for
/// unnamed ones here — plus a "what's recognized here" catalog listing.
fn create_settings_block_hover(settings: &Settings) -> Hover {
    let mut contents = vec![code(settings_signature(settings))];
    if let Some(doc) = settings.docstring() {
        contents.push(MarkedString::from_markdown(doc));
    }

    contents.push(recognized_keys());

    contents.push(MarkedString::from_markdown(format!(
        "*{} settings*",
        settings.entries().len()
    )));

    hover(contents)
}

/// Entry-level: the raw as-written `key = value` (unchanged content), a
/// catalog match for what this key actually controls (if it matches a
/// shape `settings::enforcement` recognizes), and the resolved effective
/// value after package+schema(+preset) layering — not just the raw one.
fn create_settings_entry_hover<S: ProjectSource>(
    settings: &Settings,
    entry: &rust_sitter::Spanned<Setting>,
    document: &Document,
    other_files: &[S],
) -> Hover {
    let key = entry.key();
    let mut contents = vec![code(format!("{} = {}", key, entry.value_string()))];

    let key_path = entry.key_path();
    let segments: Vec<&str> = key_path.iter().map(String::as_str).collect();
    if let Some(m) = catalog::match_path(&segments) {
        contents.push(MarkedString::from_markdown(
            catalog::doc_for(&m).description.to_string(),
        ));
    }

    let package_settings = source::own_manifest(other_files)
        .map(
            |f| match source::resolve_cross_package_settings(f.text(), other_files) {
                Some(Ok(dict)) => dict,
                Some(Err(_)) => source::base_settings(),
                None => source::declared_settings(f.text()),
            },
        )
        .unwrap_or_else(source::base_settings);
    let schema_units = IncrementalInterpreter::from_declarations(document.0.clone());
    let schema = schema_settings(&schema_units);
    let schema_effective = effective_schema_settings(&package_settings, &schema);
    let effective =
        effective_declaration_settings(&schema_effective, &schema, settings.name().as_deref());

    // `{value}`, not `{value:?}`: the latter printed `Bool(false)` where
    // the file said `false`.
    let effective_line = match effective.get_path(&key) {
        Some(value) => format!("effective: `{value}`"),
        None => "effective: not set — allowed by default".to_string(),
    };
    let effective_line = match settings.name() {
        Some(name) => {
            format!("{effective_line} (applies to declarations using `@settings = {name}`)")
        }
        None => effective_line,
    };
    contents.push(MarkedString::from_markdown(effective_line));

    hover(contents)
}

/// Create hover for a type reference
fn create_type_hover(type_name: &str, type_kind: &str) -> Hover {
    hover(vec![
        code(type_name.to_string()),
        MarkedString::from_markdown(format!("*{type_kind}*")),
    ])
}

/// Hover for a known `@key` — its own name, description, default when
/// absent, expected value shape, and what actually reads it (or that
/// nothing does yet). Sourced from [`annotations::KNOWN_ANNOTATIONS`], the
/// same table `completion` reads for the key's suggestion, so the two
/// can't describe one key two different ways.
fn create_annotation_hover(info: &annotations::AnnotationInfo) -> Hover {
    let hover = AnnotationHover::new(info.key)
        .description(info.description)
        .default(info.default)
        .value(annotations::describe_value(info));

    if info.consumed_by.is_empty() {
        hover.warning("not consumed anywhere yet — decided, advisory metadata only")
    } else {
        hover.note(format!("consumed by: {}", info.consumed_by.join(", ")))
    }
    .build()
}

/// Hover for an `@key` this server doesn't have a description for.
/// `@key=value` is an open namespace — an unrecognised key is still
/// perfectly valid, just not one this server knows the meaning of (yet).
fn create_unknown_annotation_hover(key: &str) -> Hover {
    hover(vec![
        code(format!("@{key}")),
        MarkedString::from_markdown(
            "Not a recognised annotation — still parses and freezes fine (`@key=value` is \
             an open namespace), but nothing this server knows about reads it."
                .to_string(),
        ),
    ])
}

/// Hover for the field that is `container`'s child `index`: its signature, its
/// docstring (if any), then a detail block with its wire index, size, and any
/// other attributes it carries. `None` for a child that isn't a field (an
/// enum's variant, a protocol's function).
fn create_field_hover(
    container: &Symbol,
    index: usize,
    document: &Document,
    sizes: &WireSizes,
) -> Option<Hover> {
    let declaration = document.0.iter().find(|d| d.span == container.decl_span)?;
    let field = match &**declaration {
        Declaration::Struct(s) => s.fields().get(index)?,
        Declaration::Error(e) => e.fields().get(index)?,
        _ => return None,
    };

    let default = field
        .default_value()
        .map(|value| format!(" = {}", format_expression(value)))
        .unwrap_or_default();
    let mut contents = vec![code(format!("{}{default}", field_signature(field)))];
    contents.extend(field.docstring().map(MarkedString::from_markdown));

    let total = container.children.len();
    let mut detail = vec![format!(
        "field **#{index}** of `{}` ({total} field{})",
        container.name,
        if total == 1 { "" } else { "s" }
    )];
    let compiled = match sizes.unit(container.decl_span) {
        Some(FrozenUnit::Struct(s)) => s.fields.get(index),
        Some(FrozenUnit::Error(e)) => e.fields.get(index),
        _ => None,
    };
    if let Some(FrozenUnit::Field(compiled)) = compiled {
        let ranges = sizes.in_each_format(|rules| sizes.of_field(compiled, rules));
        if !ranges.is_empty() {
            detail.push(format!("size:\n\n{}", render_format_ranges(&ranges)));
        }
    }
    detail.push(format!(
        "optional: {}",
        if field.optional() { "yes" } else { "no" }
    ));
    let annotations: Vec<String> = field
        .annotations()
        .iter()
        .map(|a| match a.value() {
            Some(v) => format!("@{}={}", a.key(), v),
            None => format!("@{}", a.key()),
        })
        .collect();
    if !annotations.is_empty() {
        detail.push(format!("annotations: {}", annotations.join(", ")));
    }
    contents.push(MarkedString::from_markdown(detail.join("\n\n")));

    Some(hover(contents))
}

/// A size as written: `N` (exactly N) or `max N` (at most N, a bound),
/// N being an integer or a constant's name.
fn format_size(size: &ArraySize) -> String {
    let value = |v: &SizeValue| match v {
        SizeValue::Integer(i) => i.value().to_string(),
        SizeValue::Constant(c) => c.text.clone(),
    };
    match size {
        ArraySize::Max(max) => format!("max {}", value(&max.value)),
        ArraySize::Exact(exact) => value(exact),
    }
}

/// Format a type for display. Primitive arms delegate to
/// `vocabulary::primitive_name_of`; the rest (`Named`/`Array`/`Union`/
/// `Unit`) stay here since `vocabulary` has no opinion on composite
/// shapes (the array arm renders a literal `[N]`, which it never would).
fn format_type(ty: &Type) -> String {
    if let Some(name) = vocabulary::primitive_name_of(ty) {
        return name.to_string();
    }
    match ty {
        Type::Named(name) => name.text.clone(),
        Type::Array(arr) => {
            if let Some(size) = &arr.size {
                format!("{}[{}]", format_type(arr.elem_type()), format_size(size))
            } else {
                format!("{}[]", format_type(arr.elem_type()))
            }
        }
        Type::Union(u) => u
            .members()
            .iter()
            .map(format_type)
            .collect::<Vec<_>>()
            .join(" | "),
        Type::Unit(_) => "()".to_string(),
        // Every primitive variant returned above already.
        _ => unreachable!("primitive_name_of covers every Type variant not matched here"),
    }
}

/// Render a field default / annotation-value expression back to source-like
/// text — just enough for a hover line, not a general pretty-printer.
fn format_expression(e: &Expression) -> String {
    match e {
        Expression::Bool(b) => b.as_text().to_string(),
        Expression::Integer(i) => i.value.to_string(),
        Expression::String(s) => format!("\"{}\"", s.value),
        Expression::FString(f) => f.source(),
        Expression::Path(p) => p.text.clone(),
        Expression::Identifier(i) => i.text.clone(),
    }
}
