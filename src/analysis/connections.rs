//! Named connection sets (core#300): `@connection = admin` puts a protocol in
//! a set that runs on a connection of its own, and `config.idp`'s
//! `connections` table gives a set a wire of its own.
//!
//! Two halves:
//!
//! - What a hover or a completion needs. They run while the file is being
//!   typed, when it rarely parses, so `@connection` is read from the text,
//!   protocol by protocol ([`written`]), the way a `use` or a validator is.
//! - What the build says of the sets. Core's own checks
//!   (`schema::ir::compiler::connection_sets`), run over the package the
//!   project holds, each finding in the file it is about ([`diagnostics`]) -
//!   or in `config.idp`, for the `connections` table ([`manifest_diagnostics`]).
//!
//! Set membership is read from source. The frozen IR records it only from
//! IR format 4 (core#302, core#319), so a dependency's sets - which are read
//! from its stored IR, not its source - aren't known here.

use std::collections::HashMap;

use comline_core::package::config::idl::grammar::Value;
use comline_core::package::config::ir::interpreter::freezing::{connections_table, SetWire};
use comline_core::schema::idl::grammar::Declaration;
use comline_core::schema::ir::compiler::connection_sets as core_sets;
use comline_core::schema::ir::compiler::interpreter::incremental::IncrementalInterpreter;
use comline_core::schema::ir::compiler::Compile;
use comline_core::schema::ir::frozen::unit::{ConfigValue, FrozenUnit};
use comline_core::schema::ir::frozen::unit_items;
use comline_core::schema::ir::package_wire::PackageWire;
use lsp_types::{Diagnostic, Hover, MarkedString};

use crate::analysis::manifest::key_span;
use crate::analysis::project::Project;
use crate::analysis::source::{is_manifest, own_manifest, ProjectSource};
use crate::analysis::symbols::Namespace;
use crate::analysis::wire::package_wire;
use crate::core_diagnostics::from_core;
use crate::markup::{code, hover};
use crate::parser;
use crate::util::{code_only, is_declaration_keyword};

/// The annotation's key, as core spells it.
pub use comline_core::schema::idl::annotations::CONNECTION;

/// A set's name as written in a `@connection`, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetRef {
    pub name: String,
    pub span: (usize, usize),
}

/// One `@connection` as a file writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// From the `@` to the end of its value.
    pub annotation: (usize, usize),
    /// The protocol it is on. `None` where it isn't on one (it isn't valid
    /// there, and core says so), or the protocol is still being typed.
    pub protocol: Option<String>,
    /// The sets it names, in the order written.
    pub sets: Vec<SetRef>,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_space(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn skip_space_and_commas(bytes: &[u8], mut i: usize) -> usize {
    while bytes
        .get(i)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b',')
    {
        i += 1;
    }
    i
}

/// The identifier starting at `i` and where it ends.
fn word_at(text: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let first = *bytes.get(i)?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = i;
    while bytes.get(end).is_some_and(|b| is_ident_byte(*b)) {
        end += 1;
    }
    Some((&text[i..end], end))
}

/// The protocol the annotations ending at `from` are on: the first
/// declaration word after them, if it is `protocol`.
fn protocol_after(text: &str, from: usize) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        let starts_word = (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_')
            && (i == 0 || !is_ident_byte(bytes[i - 1]));
        let Some((word, next)) = word_at(text, i).filter(|_| starts_word) else {
            i += 1;
            continue;
        };
        // What an annotation attaches to.
        if is_declaration_keyword(word) {
            if word != "protocol" {
                return None;
            }
            let name_at = skip_space(bytes, next);
            return word_at(text, name_at).map(|(name, _)| name.to_string());
        }
        i = next;
    }
    None
}

/// Every `@connection` in `source`, as written: complete or not.
pub fn written(source: &str) -> Vec<Written> {
    let text = code_only(source);
    let bytes = text.as_bytes();
    let mut found = vec![];
    for (at, _) in text.match_indices("@connection") {
        let mut end = at + "@connection".len();
        if bytes.get(end).is_some_and(|b| is_ident_byte(*b)) {
            continue;
        }
        let mut sets = vec![];
        let mut i = skip_space(bytes, end);
        if bytes.get(i) == Some(&b'=') {
            i = skip_space(bytes, i + 1);
            if bytes.get(i) == Some(&b'[') {
                i += 1;
                loop {
                    i = skip_space_and_commas(bytes, i);
                    let Some((word, next)) = word_at(&text, i) else {
                        break;
                    };
                    // Where a list that wasn't closed ends.
                    if is_declaration_keyword(word) {
                        break;
                    }
                    sets.push(SetRef {
                        name: word.to_string(),
                        span: (i, next),
                    });
                    i = next;
                }
                if bytes.get(i) == Some(&b']') {
                    i += 1;
                }
                end = i;
            } else if let Some((word, next)) = word_at(&text, i) {
                if !is_declaration_keyword(word) {
                    sets.push(SetRef {
                        name: word.to_string(),
                        span: (i, next),
                    });
                    end = next;
                }
            }
        }
        found.push(Written {
            annotation: (at, end),
            protocol: protocol_after(&text, end),
            sets,
        });
    }
    found
}

/// The set named at `offset` in `source`, if one is.
pub fn set_at(source: &str, offset: usize) -> Option<SetRef> {
    written(source)
        .into_iter()
        .flat_map(|w| w.sets)
        .find(|set| set.span.0 <= offset && offset <= set.span.1)
}

/// The protocols of `source` that write a `@connection`.
pub fn annotated_protocols(source: &str) -> Vec<String> {
    written(source)
        .into_iter()
        .filter_map(|w| w.protocol)
        .collect()
}

/// A set `config.idp`'s `connections` states a wire for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableEntry {
    pub name: String,
    /// Its key in `config.idp`.
    pub span: (usize, usize),
    pub wire: SetWire,
}

/// The entries of the `connections` table `manifest` writes, as far as the
/// text parses. Their wire is what core reads; an entry core can't
/// read (the build says why) is there without any.
pub fn declared_table(manifest: &str) -> Vec<TableEntry> {
    let Some(congregation) = parser::parse_congregation(manifest) else {
        return vec![];
    };
    let Some(assignment) = congregation
        .assignments
        .iter()
        .find(|a| a.value.key.text() == "connections")
    else {
        return vec![];
    };
    let Value::Dictionary(items) = &assignment.value.value else {
        return vec![];
    };
    let stated = connections_table(&items.assignments).unwrap_or_default();
    items
        .assignments
        .iter()
        .map(|entry| {
            let name = entry.value.key.text();
            let start = entry.span.0;
            let quoted = manifest
                .get(start..)
                .is_some_and(|rest| rest.starts_with('"'));
            let end = start + name.len() + if quoted { 2 } else { 0 };
            let wire = stated
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, wire)| wire.clone())
                .unwrap_or_default();
            TableEntry {
                name,
                span: (start, end),
                wire,
            }
        })
        .collect()
}

/// The package's own `connections` table, from its manifest among `files`.
pub fn table_of<S: ProjectSource>(files: &[S]) -> Vec<TableEntry> {
    own_manifest(files)
        .map(|manifest| declared_table(manifest.text()))
        .unwrap_or_default()
}

/// The package's own schemas among `files`, as text.
pub fn own_sources<S: ProjectSource>(files: &[S]) -> impl Iterator<Item = &str> {
    files
        .iter()
        .filter(|file| !is_manifest(file.uri()) && file.dependency().is_none())
        .map(|file| file.text())
}

/// A set of the package: named by a protocol's `@connection`, or by a
/// `connections` entry, or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub name: String,
    /// The protocols that name it, in the order they were found.
    pub members: Vec<String>,
    /// Its entry in `config.idp`'s `connections`, if it has one.
    pub entry: Option<TableEntry>,
}

/// The sets `written` names (the members of each) and `table` states, the
/// ones a protocol names first, in the order found.
pub fn package_sets(written: impl IntoIterator<Item = Written>, table: &[TableEntry]) -> Vec<Set> {
    let mut sets: Vec<Set> = vec![];
    for annotation in written {
        for set in &annotation.sets {
            let at = match sets.iter().position(|known| known.name == set.name) {
                Some(at) => at,
                None => {
                    sets.push(Set {
                        name: set.name.clone(),
                        members: vec![],
                        entry: None,
                    });
                    sets.len() - 1
                }
            };
            if let Some(protocol) = &annotation.protocol {
                if !sets[at].members.contains(protocol) {
                    sets[at].members.push(protocol.clone());
                }
            }
        }
    }
    for entry in table {
        match sets.iter_mut().find(|known| known.name == entry.name) {
            Some(known) => known.entry = Some(entry.clone()),
            None => sets.push(Set {
                name: entry.name.clone(),
                members: vec![],
                entry: Some(entry.clone()),
            }),
        }
    }
    sets
}

/// The sets of the package `files` are, with `active` (the file being edited,
/// which `files` leave out) written from `source`, less the `@connection`
/// the cursor is in: what is being typed isn't a set yet.
pub fn sets_of<S: ProjectSource>(active: Option<(&str, Option<usize>)>, files: &[S]) -> Vec<Set> {
    let mut all: Vec<Written> = vec![];
    if let Some((source, cursor)) = active {
        all.extend(written(source).into_iter().filter(|w| match cursor {
            Some(at) => !(w.annotation.0 <= at && at <= w.annotation.1),
            None => true,
        }));
    }
    for source in own_sources(files) {
        all.extend(written(source));
    }
    package_sets(all, &table_of(files))
}

/// What a set runs on: where each part comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// `wire.format`, only where the set states it.
    pub format: Option<String>,
    pub envelope: String,
    pub envelope_own: bool,
    /// The handshake, with the parameters written with it.
    pub handshake: String,
    pub handshake_own: bool,
}

/// The wire `set` runs on: its own, in `connections`, else the
/// package's `wire`.
pub fn effective(set: &Set, wire: &PackageWire) -> Effective {
    let stated = set.entry.as_ref().map(|entry| &entry.wire);
    let (envelope, envelope_own) = match stated.and_then(|s| s.envelope.clone()) {
        Some(envelope) => (envelope, true),
        None => (wire.envelope.clone(), false),
    };
    let (name, params, handshake_own) = match stated.and_then(|s| s.handshake.as_ref()) {
        Some((name, params)) => (name.clone(), params.clone(), true),
        None => (wire.handshake.clone(), wire.handshake_params.clone(), false),
    };
    let handshake = if params.is_empty() {
        name
    } else {
        let params: Vec<String> = params.iter().map(|(k, v)| format!("{k} = {v}")).collect();
        format!("{name} ({})", params.join(", "))
    };
    Effective {
        format: stated.and_then(|s| s.format.clone()),
        envelope,
        envelope_own,
        handshake,
        handshake_own,
    }
}

/// The package's envelope and handshake, as `config.idp` and its protocols
/// settle them. `None` with no manifest core can read.
pub fn wire_of(project: &Project) -> Option<PackageWire> {
    project
        .config
        .as_deref()
        .map(|config| package_wire(project, config))
}

/// `` `A`, `B` `` for the protocols that name a set.
pub(crate) fn protocol_list(members: &[String]) -> String {
    members
        .iter()
        .map(|m| format!("`{m}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a set is and what it runs on, as a hover shows it. `wire` is the
/// package's `wire`, where the manifest could be read.
pub fn set_hover(set: &Set, wire: Option<&PackageWire>) -> Hover {
    let mut contents = vec![
        code(format!("@connection = {}", set.name)),
        MarkedString::from_markdown(format!(
            "A set of protocols that runs on a connection of its own. Generated code names \
             it `{}_connection` (`{}Connection`), with its own `Services`, `connect` and \
             `serve`, and its Hello lists only its members.",
            set.name,
            pascal_case(&set.name)
        )),
    ];

    let mut lines = vec![match set.members.as_slice() {
        [] => "- **members:** none yet: no protocol names it".to_string(),
        [one] => format!("- **members:** {}", protocol_list(&[one.clone()])),
        many => format!(
            "- **members:** {} ({} protocols)",
            protocol_list(many),
            many.len()
        ),
    }];
    if let Some(wire) = wire {
        let effective = effective(set, wire);
        let whose = |own: bool| {
            if own {
                "the set's own, in `connections`"
            } else {
                "the package's"
            }
        };
        if let Some(format) = &effective.format {
            lines.push(format!(
                "- **format:** `{format}` (the set's own, in `connections`)"
            ));
        }
        lines.push(format!(
            "- **envelope:** `{}` ({})",
            effective.envelope,
            whose(effective.envelope_own)
        ));
        lines.push(format!(
            "- **handshake:** `{}` ({})",
            effective.handshake,
            whose(effective.handshake_own)
        ));
    }
    contents.push(MarkedString::from_markdown(lines.join("\n")));
    hover(contents)
}

/// `snake_case` as `PascalCase`, as generated code writes a set's type:
/// `public_api` is `PublicApi`.
pub fn pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or(String::new(), |first| {
                first.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

/// Whether `offset` in `manifest` is where an entry of `connections` could
/// start: directly inside the table, before a key (or in the middle of one),
/// and not inside a set's own braces.
pub fn in_table_key_position(manifest: &str, offset: usize) -> bool {
    let text = code_only(manifest);
    let bytes = text.as_bytes();
    if offset > bytes.len() {
        return false;
    }
    let mut depth = 0i32;
    let mut table_depth: Option<i32> = None;
    let mut table_open: Option<usize> = None;
    let mut i = 0;
    while i < offset {
        match bytes[i] {
            b'{' => {
                depth += 1;
                if table_open == Some(i) {
                    table_depth = Some(depth);
                }
            }
            b'}' => {
                depth -= 1;
                if table_depth.is_some_and(|d| depth < d) {
                    table_depth = None;
                }
            }
            first
                if (first.is_ascii_alphabetic() || first == b'_')
                    && (i == 0 || !is_ident_byte(bytes[i - 1])) =>
            {
                if let Some((word, next)) = word_at(&text, i) {
                    if depth == 0 && word == "connections" {
                        let equals = skip_space(bytes, next);
                        if bytes.get(equals) == Some(&b'=') {
                            let open = skip_space(bytes, equals + 1);
                            if bytes.get(open) == Some(&b'{') {
                                table_open = Some(open);
                            }
                        }
                    }
                    i = next;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if table_depth != Some(depth) {
        return false;
    }
    let mut at = offset;
    while at > 0 && is_ident_byte(bytes[at - 1]) {
        at -= 1;
    }
    while at > 0 && bytes[at - 1].is_ascii_whitespace() {
        at -= 1;
    }
    at > 0 && matches!(bytes[at - 1], b'{' | b'}')
}

/// `@connection` marked on the units of `source`'s protocols that write one,
/// for the settings gate (`annotations.connection.allowed`) and nothing else:
/// core freezes no `@connection`, so its permission is read from here.
pub fn mark_for_gate(source: &str, units: &mut [FrozenUnit]) {
    let annotated = annotated_protocols(source);
    if annotated.is_empty() {
        return;
    }
    for unit in units {
        if let FrozenUnit::Protocol(unit_items::Protocol {
            name, parameters, ..
        }) = unit
        {
            if annotated.contains(name) {
                parameters.push(FrozenUnit::Property {
                    name: CONNECTION.to_string(),
                    value: ConfigValue::Marker,
                });
            }
        }
    }
}

/// What core's checks say of the package, and what they were asked of.
struct Run {
    /// The indexes into `project.docs` of the package's own schemas: a
    /// finding's `schema` is a position in this.
    own: Vec<usize>,
    protocols: Vec<core_sets::Protocol>,
    findings: Vec<core_sets::Finding>,
}

/// Core's checks over the package `project` holds. `None` where the view
/// can't be judged whole - no manifest core can read, a schema that doesn't
/// parse (it might hold the `@connection` a finding is about), a package
/// setting that didn't resolve - or where the package has no sets and no
/// `connections` table, so there is nothing to say.
fn run(project: &Project) -> Option<Run> {
    let own: Vec<usize> = (0..project.docs.len())
        .filter(|&i| project.docs[i].dependency.is_none())
        .collect();
    if own.is_empty() || !project.unparsed.is_empty() || project.settings_error.is_some() {
        return None;
    }
    let config = project.config.as_deref()?;
    let written_anywhere = own
        .iter()
        .any(|&i| project.docs[i].source.contains("@connection"));
    if !written_anywhere && project.connections.is_empty() {
        return None;
    }

    let mut protocols = vec![];
    for (schema, &index) in own.iter().enumerate() {
        let doc = &project.docs[index];
        let mut parameters: HashMap<String, Vec<FrozenUnit>> =
            IncrementalInterpreter::from_declarations(doc.document.0.clone())
                .into_iter()
                .filter_map(|unit| match unit {
                    FrozenUnit::Protocol(unit_items::Protocol {
                        name, parameters, ..
                    }) => Some((name, parameters)),
                    _ => None,
                })
                .collect();
        for declaration in &doc.document.0 {
            if let Declaration::Protocol(protocol) = &declaration.value {
                let name = protocol.name();
                protocols.push(core_sets::Protocol::read(
                    schema,
                    &name,
                    declaration.span,
                    &protocol.annotations(),
                    parameters.remove(&name).unwrap_or_default(),
                ));
            }
        }
    }

    let wire = package_wire(project, config);
    let schemas: Vec<Vec<String>> = own
        .iter()
        .map(|&i| project.docs[i].namespace.clone())
        .collect();
    let table = project.connection_table();
    let wire_entries = project.wire_entries_for(own[0]);
    let findings = core_sets::check(
        &protocols,
        &core_sets::Package {
            wire: &wire,
            table: &table,
            schemas: &schemas,
            wire_entries: &wire_entries,
        },
    );
    Some(Run {
        own,
        protocols,
        findings,
    })
}

/// The protocol a finding is about, from its context (`protocol 'Ops'`).
fn protocol_of(context: &str) -> Option<&str> {
    context.strip_prefix("protocol '")?.strip_suffix('\'')
}

/// Where in `project.docs[doc]` a finding goes. Core spans a single set name
/// as the whole protocol, having no span for the name itself, so the editor
/// narrows it: to the protocol's name where the protocol is what is wrong,
/// to the set's where a set is, and to the annotation otherwise.
fn narrowed(
    finding: &comline_core::diagnostics::Diagnostic,
    protocol: &core_sets::Protocol,
    here: &crate::analysis::project::ProjectDoc,
) -> Option<(usize, usize)> {
    let span = finding.span?;
    if span != protocol.span {
        // A name in a list: core has its own span.
        return Some(span);
    }
    let name_span = here
        .symbols
        .get_in(&protocol.name, Namespace::Declaration)
        .map(|symbol| symbol.name_span)
        .unwrap_or(span);
    let annotation = written(here.source)
        .into_iter()
        .find(|w| w.protocol.as_deref() == Some(protocol.name.as_str()));
    let on_annotation = annotation.as_ref().map(|w| w.annotation);
    Some(match finding.code.id {
        "connection::empty-list" | "validation::annotation-value-mismatch" => {
            on_annotation.unwrap_or(name_span)
        }
        "connection::bad-set-name"
        | "connection::name-taken"
        | "connection::unsupported-wire"
            if finding.message.starts_with("set `") =>
        {
            // The set the message is about: "set `admin` ...".
            let named = finding.message["set `".len()..]
                .split('`')
                .next()
                .unwrap_or_default();
            annotation
                .as_ref()
                .and_then(|w| w.sets.iter().find(|s| s.name == named))
                .map(|s| s.span)
                .or(on_annotation)
                .unwrap_or(name_span)
        }
        "connection::bad-set-name" | "connection::name-taken" => {
            // "`Admin` can't name a set: ...", "set `x` would generate ...".
            let named = finding.message.split('`').nth(1).unwrap_or_default();
            annotation
                .as_ref()
                .and_then(|w| w.sets.iter().find(|s| s.name == named))
                .map(|s| s.span)
                .or(on_annotation)
                .unwrap_or(name_span)
        }
        _ => name_span,
    })
}

/// Core's connection-set findings for `project.docs[doc]`: the `connection::*`
/// codes, with the annotation-value error for a set that isn't a bare name.
/// Each with its fix when core has one (it has none today).
pub fn diagnostics(project: &Project, doc: usize) -> Vec<Diagnostic> {
    let here = &project.docs[doc];
    if here.dependency.is_some() {
        return vec![];
    }
    let Some(run) = run(project) else {
        return vec![];
    };
    let Some(schema) = run.own.iter().position(|&i| i == doc) else {
        return vec![];
    };
    run.findings
        .iter()
        .filter(|f| f.schema == Some(schema))
        .map(|f| {
            let mut diagnostic = f.diagnostic.clone();
            let protocol = protocol_of(&diagnostic.context).and_then(|name| {
                run.protocols
                    .iter()
                    .find(|p| p.schema == schema && p.name == name)
            });
            if let Some(protocol) = protocol {
                diagnostic.span = narrowed(&diagnostic, protocol, here);
            }
            from_core(here.source, &diagnostic)
        })
        .collect()
}

/// Core's findings about `config.idp`'s `connections` table, in `manifest`
/// (its text): an entry for a set no protocol is in. At the entry's name.
pub fn manifest_diagnostics(project: &Project, manifest: &str) -> Vec<Diagnostic> {
    let Some(run) = run(project) else {
        return vec![];
    };
    run.findings
        .iter()
        .filter(|f| f.schema.is_none())
        .map(|f| {
            let mut diagnostic = f.diagnostic.clone();
            diagnostic.span = project
                .connections
                .iter()
                .find(|entry| {
                    diagnostic
                        .message
                        .contains(&format!("entry for `{}`", entry.name))
                })
                .map(|entry| entry.span)
                .or_else(|| Some(key_span(manifest, "connections")));
            from_core(manifest, &diagnostic)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(found: &[Written]) -> Vec<Vec<&str>> {
        found
            .iter()
            .map(|w| w.sets.iter().map(|s| s.name.as_str()).collect())
            .collect()
    }

    #[test]
    fn a_bare_name_and_a_list_are_read_with_the_protocol_they_are_on() {
        let source = "@connection = admin\nprotocol Ops {\n    function a();\n}\n\n\
                      @connection = [admin, public]\n@timeout_ms = 5\nprotocol Health {\n    function b();\n}\n";
        let found = written(source);
        assert_eq!(names(&found), [vec!["admin"], vec!["admin", "public"]]);
        assert_eq!(found[0].protocol.as_deref(), Some("Ops"));
        assert_eq!(found[1].protocol.as_deref(), Some("Health"));
        // Spans are of the names themselves.
        let at = source.find("public").unwrap();
        assert_eq!(found[1].sets[1].span, (at, at + "public".len()));
        assert_eq!(
            &source[found[1].annotation.0..found[1].annotation.1],
            "@connection = [admin, public]"
        );
    }

    #[test]
    fn a_name_in_a_comment_or_a_string_is_not_one() {
        let source = "// @connection = ghost\n@connection = \"quoted\"\nprotocol Ops {\n    function a();\n}\n";
        let found = written(source);
        assert!(found.iter().all(|w| w.sets.is_empty()), "{found:?}");
    }

    #[test]
    fn an_annotation_on_something_other_than_a_protocol_has_no_protocol() {
        let source = "@connection = admin\nstruct S {\n    a: u8\n}\n";
        assert_eq!(written(source)[0].protocol, None);
    }

    #[test]
    fn a_list_being_typed_stops_at_the_next_declaration() {
        let source = "@connection = [admin, \nprotocol Ops {\n    function a();\n}\n";
        let found = written(source);
        assert_eq!(names(&found), [vec!["admin"]]);
        assert_eq!(found[0].protocol.as_deref(), Some("Ops"));
    }

    #[test]
    fn a_longer_key_is_not_connection() {
        assert!(
            written("@connection_pool = admin\nprotocol P {\n    function a();\n}\n").is_empty()
        );
    }

    #[test]
    fn non_ascii_text_keeps_the_offsets() {
        let source = "// é docstring\n@connection = admin\nprotocol Ops {\n    function a();\n}\n";
        let found = written(source);
        let at = source.find("admin").unwrap();
        assert_eq!(found[0].sets[0].span, (at, at + 5));
    }

    #[test]
    fn the_set_under_the_cursor_is_found_in_a_list() {
        let source = "@connection = [admin, public]\nprotocol Ops {\n    function a();\n}\n";
        let at = source.find("public").unwrap();
        assert_eq!(
            set_at(source, at + 2).map(|s| s.name),
            Some("public".into())
        );
        assert_eq!(set_at(source, 0), None);
    }

    #[test]
    fn sets_are_the_names_protocols_write_and_the_table_states() {
        let a = "@connection = admin\nprotocol Ops {\n    function a();\n}\n\n\
                 @connection = [admin, public]\nprotocol Health {\n    function b();\n}\n";
        let table = declared_table(
            "congregation app\nspecification_version = 1\n\
             connections = { reports = { wire = { envelope = \"comline.call@3\" } } }\n",
        );
        let sets = package_sets(written(a), &table);
        let summary: Vec<(&str, Vec<&str>, bool)> = sets
            .iter()
            .map(|s| {
                (
                    s.name.as_str(),
                    s.members.iter().map(String::as_str).collect(),
                    s.entry.is_some(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("admin", vec!["Ops", "Health"], false),
                ("public", vec!["Health"], false),
                ("reports", vec![], true),
            ]
        );
        assert_eq!(
            sets[2].entry.as_ref().unwrap().wire.envelope.as_deref(),
            Some("comline.call@3")
        );
    }

    #[test]
    fn a_table_entry_is_found_at_its_key() {
        let manifest = "congregation app\nspecification_version = 1\n\
                        connections = {\n    admin = { wire = { handshake = { name = \"comline.handshake@2\" } } }\n}\n";
        let table = declared_table(manifest);
        assert_eq!(table.len(), 1);
        assert_eq!(&manifest[table[0].span.0..table[0].span.1], "admin");
        assert_eq!(
            table[0]
                .wire
                .handshake
                .as_ref()
                .map(|(n, _)| n.as_str()),
            Some("comline.handshake@2")
        );
    }
}
