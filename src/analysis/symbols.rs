// Symbol table building from AST

use crate::util::{byte_range_to_lsp_range, clamped, code_only, follows_keyword, word_occurrences};
use comline_core::schema::idl::grammar::{Declaration, Document, Field};
use lsp_types::{Location, SymbolKind, Url};
use std::collections::HashMap;

/// Which namespace a declared name lives in.
///
/// Core keeps one namespace for everything that generates a type or is
/// referenced by name - struct, enum, protocol, const, validator, type
/// alias and error - so a collision among those is a build error. A
/// `settings` block generates nothing and is named only by
/// `@settings = Name`, so it gets its own: `settings Test` beside a
/// `struct Test` is legal, and the editor has to tell the two apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Declaration,
    SettingsPreset,
}

#[derive(Debug, Clone)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Which namespace this name lives in. Two symbols may share a name
    /// across namespaces, so a by-name lookup needs this to pick one.
    pub namespace: Namespace,
    pub location: Location,
    /// Byte range of the declaration's own name - the same span
    /// `location.range` describes, kept so a cursor offset can be tested
    /// directly instead of converting back from line/character.
    pub name_span: (usize, usize),
    /// Byte range of the whole declaration - docstring, annotations, body
    /// and all. What core's own diagnostics span, and what a "delete this
    /// one" quick fix has to remove.
    pub decl_span: (usize, usize),
    /// Its fields, variants, functions or settings.
    pub children: Vec<Member>,
}

/// A named part of a declaration: a field, a variant, a function, a setting.
#[derive(Debug, Clone)]
pub struct Member {
    pub name: String,
    /// All of it, its docstring and annotations too.
    pub span: (usize, usize),
    /// Its own name, somewhere in `span`.
    pub name_span: (usize, usize),
}

/// Every declared name in one document, in declaration order.
///
/// Stored as a list and indexed by name, rather than keyed by name. It was
/// a `HashMap<String, Symbol>` whose `insert` overwrote, so a file
/// declaring `struct Test`, `error Test` and `settings Test` kept only the
/// last: hover on any of the three showed the settings block, and the
/// outline listed a single entry sitting at the first declaration's
/// position while carrying the last one's kind and location.
pub struct SymbolTable {
    symbols: Vec<Symbol>,
    /// Name -> indices into `symbols`, in declaration order.
    by_name: HashMap<String, Vec<usize>>,
}

impl SymbolTable {
    pub fn new() -> Self {
        Self {
            symbols: Vec::new(),
            by_name: HashMap::new(),
        }
    }

    pub fn insert(&mut self, symbol: Symbol) {
        self.by_name
            .entry(symbol.name.clone())
            .or_default()
            .push(self.symbols.len());
        self.symbols.push(symbol);
    }

    /// The declaration whose own name sits under `offset`.
    ///
    /// How a cursor on a declaration resolves: by position, with no name
    /// lookup to be ambiguous about. Correct even for a collision core has
    /// not rejected, and for one it has - the editor still has to describe
    /// a file it is mid-edit on.
    pub fn at_offset(&self, offset: usize) -> Option<&Symbol> {
        self.index_at_offset(offset).map(|i| &self.symbols[i])
    }

    /// As [`SymbolTable::at_offset`], as an index.
    pub fn index_at_offset(&self, offset: usize) -> Option<usize> {
        self.symbols
            .iter()
            .position(|s| offset >= s.name_span.0 && offset <= s.name_span.1)
    }

    /// What `name` refers to in `namespace` - how a *reference* resolves,
    /// the namespace coming from what the reference's position allows.
    pub fn get_in(&self, name: &str, namespace: Namespace) -> Option<&Symbol> {
        self.index_in(name, namespace).map(|i| &self.symbols[i])
    }

    /// As [`SymbolTable::get_in`], as an index - what a cross-document
    /// reference stores, so it names one symbol and not just a string.
    pub fn index_in(&self, name: &str, namespace: Namespace) -> Option<usize> {
        self.by_name
            .get(name)?
            .iter()
            .copied()
            .find(|&i| self.symbols[i].namespace == namespace)
    }

    pub fn by_index(&self, index: usize) -> Option<&Symbol> {
        self.symbols.get(index)
    }

    /// The name range of the declaration core spanned as `decl_span`.
    ///
    /// Core spans a declaration whole - it has no choice, since
    /// `grammar::Identifier` carries no span of its own - which makes a
    /// duplicate-declaration error underline two entire blocks. The editor
    /// does have the name ranges, so it narrows core's span back down to
    /// the thing that is actually wrong.
    pub fn name_span_of_decl(&self, decl_span: (usize, usize)) -> Option<(usize, usize)> {
        self.symbols
            .iter()
            .find(|s| s.decl_span == decl_span)
            .map(|s| s.name_span)
    }

    /// Every group of two or more symbols sharing a name *and* a namespace -
    /// a collision core rejects (or, for two settings presets, one it
    /// reports separately). Declaration order is preserved within a group,
    /// so the first entry is the one that holds the name.
    pub fn duplicate_groups(&self) -> Vec<Vec<usize>> {
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for indices in self.by_name.values() {
            for namespace in [Namespace::Declaration, Namespace::SettingsPreset] {
                let group: Vec<usize> = indices
                    .iter()
                    .copied()
                    .filter(|&i| self.symbols[i].namespace == namespace)
                    .collect();
                if group.len() > 1 {
                    groups.push(group);
                }
            }
        }
        groups.sort();
        groups
    }

    /// Every symbol, declaration order preserved - including same-named
    /// ones, which the outline previously collapsed into one.
    pub fn all_symbols(&self) -> &[Symbol] {
        &self.symbols
    }
}

impl Default for SymbolTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Which namespace a name written at `offset` is a reference in.
///
/// Exactly one form names a settings preset - the value of an `@settings`
/// annotation (`@settings = Strict`). Every other position where a name
/// appears is the declaration namespace: a field's type, a function's
/// argument or return, a `! Name` throws, a `use` line, a validator call.
///
/// Scanned off the source rather than the AST because the grammar's
/// `Identifier` carries only its text, with no span to match an offset
/// against - the same reason `name_in` locates a name within its
/// declaration's span.
pub fn namespace_at(source: &str, offset: usize) -> Namespace {
    let Some((start, _)) = crate::util::word_range_at(source, offset) else {
        return Namespace::Declaration;
    };

    let before = source[..start].trim_end();
    let Some(before) = before.strip_suffix('=') else {
        return Namespace::Declaration;
    };

    let before = before.trim_end();
    if before.ends_with("@settings") {
        Namespace::SettingsPreset
    } else {
        Namespace::Declaration
    }
}

/// Where `source` names its settings preset `name`: in each `@settings = name`.
pub fn preset_uses(source: &str, name: &str) -> Vec<usize> {
    word_occurrences(&code_only(source), name)
        .into_iter()
        .filter(|&offset| namespace_at(source, offset) == Namespace::SettingsPreset)
        .collect()
}

/// Build symbol table from parsed AST
pub fn build_symbol_table(document: &Document, uri: &Url, source: &str) -> SymbolTable {
    let mut table = SymbolTable::new();
    let code = code_only(source);
    let member = |name: String, span, is_it: fn(&str, &str) -> bool| Member {
        name_span: name_in(&code, span, &name, is_it),
        name,
        span,
    };
    let fields = |fields: &[rust_sitter::Spanned<Field>]| -> Vec<Member> {
        fields
            .iter()
            .map(|f| member(f.name(), f.span, before_colon))
            .collect()
    };

    // Walk through all declarations (each is `Spanned<Declaration>` — deref to match)
    for declaration in &document.0 {
        // Per declaration: its keyword (to find its own name in the
        // source), the LSP kind to report, which namespace the name lives
        // in, and its members. Several of the kind choices are stand-ins,
        // noted where they are made.
        let (keyword, name, kind, namespace, children): (_, _, _, _, Vec<Member>) =
            match &**declaration {
                Declaration::Struct(s) => (
                    "struct",
                    s.name(),
                    SymbolKind::STRUCT,
                    Namespace::Declaration,
                    fields(s.fields()),
                ),
                Declaration::Enum(e) => (
                    "enum",
                    e.name(),
                    SymbolKind::ENUM,
                    Namespace::Declaration,
                    e.variants()
                        .iter()
                        .map(|v| Member {
                            name: v.identifier().text.clone(),
                            span: v.span,
                            name_span: v.span,
                        })
                        .collect(),
                ),
                Declaration::Protocol(p) => (
                    "protocol",
                    p.name(),
                    SymbolKind::INTERFACE,
                    Namespace::Declaration,
                    p.functions()
                        .iter()
                        .map(|f| {
                            member(f.name(), f.span, |before, _| {
                                follows_keyword(before, "function")
                            })
                        })
                        .collect(),
                ),
                Declaration::Const(c) => (
                    "const",
                    c.name(),
                    SymbolKind::CONSTANT,
                    Namespace::Declaration,
                    vec![],
                ),
                // `TYPE_PARAMETER` is the closest LSP-standard fit for a
                // transparent type alias - LSP 3.17's `SymbolKind` has no
                // dedicated "type alias" entry, and other LSPs (e.g.
                // rust-analyzer, for Rust's own `type`) use this same kind.
                Declaration::TypeAlias(t) => (
                    "type",
                    t.name(),
                    SymbolKind::TYPE_PARAMETER,
                    Namespace::Declaration,
                    vec![],
                ),
                // `EVENT` is the closest LSP-standard fit: a named, raised/
                // caught thing, same spirit as `TYPE_PARAMETER` standing in
                // for a type alias above - LSP 3.17 has no dedicated
                // "error"/"exception" kind.
                Declaration::Error(e) => (
                    "error",
                    e.name(),
                    SymbolKind::EVENT,
                    Namespace::Declaration,
                    fields(e.fields()),
                ),
                // `FUNCTION`: a validator is referenced like one is called
                // (`StringBounds(min=3, max=10)`), parameters and all.
                Declaration::Validator(v) => (
                    "validator",
                    v.name(),
                    SymbolKind::FUNCTION,
                    Namespace::Declaration,
                    v.properties()
                        .iter()
                        .map(|p| member(p.name(), p.span, before_colon))
                        .collect(),
                ),
                Declaration::Settings(s) => {
                    // An unnamed settings block applies implicitly to its
                    // own file - not a named symbol for the outline/
                    // go-to-symbol.
                    let Some(name) = s.name() else { continue };
                    // `OBJECT`: a named object of key/value entries. Its own
                    // namespace - a settings preset generates no type, so it
                    // may share a name with any declaration.
                    (
                        "settings",
                        name,
                        SymbolKind::OBJECT,
                        Namespace::SettingsPreset,
                        s.entries()
                            .iter()
                            .map(|e| Member {
                                name: e.key(),
                                span: e.span,
                                name_span: key_span(source, &code, e.span),
                            })
                            .collect(),
                    )
                }
                Declaration::Use(_) => {
                    // Not a declaration that can be referred to by name.
                    continue;
                }
            };

        let name_span = name_in(&code, declaration.span, &name, |before, _| {
            follows_keyword(before, keyword)
        });
        table.insert(Symbol {
            name,
            kind,
            namespace,
            location: Location {
                uri: uri.clone(),
                range: byte_range_to_lsp_range(source, name_span.0, name_span.1),
            },
            name_span,
            decl_span: declaration.span,
            children,
        });
    }

    table
}

/// The byte range of the name of what `span` spans: the first whole word
/// `name` in it that `is_it`, given what's before and after that word. Rename
/// edits this range and a cursor is matched against it, so it has to be exact:
/// not the `User` in a `UserProfile`, nor one in a docstring, which is why
/// `code` is the file's [`code_only`].
fn name_in(
    code: &str,
    span: (usize, usize),
    name: &str,
    is_it: impl Fn(&str, &str) -> bool,
) -> (usize, usize) {
    let (start, text) = clamped(code, span);
    word_occurrences(text, name)
        .into_iter()
        .find(|&i| is_it(&text[..i], &text[i + name.len()..]))
        .map_or((start, start), |i| (start + i, start + i + name.len()))
}

/// A field's name, or a validator property's, is the word its `:` follows.
fn before_colon(_: &str, after: &str) -> bool {
    let after = after.trim_start();
    after.starts_with(':') && !after.starts_with("::")
}

/// The key of the setting at `span`: all up to its `=`. A quoted segment of it
/// may have an `=` too, so that's looked for in `code`.
fn key_span(source: &str, code: &str, span: (usize, usize)) -> (usize, usize) {
    let (start, setting) = clamped(code, span);
    let end = start + setting.find('=').unwrap_or(setting.len());
    (start, start + source[start..end].trim_end().len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    #[test]
    fn test_build_symbol_table() {
        let source = r#"
struct User {
    name: string
    age: i32
}

enum Role {
    Admin
    User
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();
        assert!(result.errors.is_empty());

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        assert_eq!(table.all_symbols().len(), 2);
        assert!(table.get_in("User", Namespace::Declaration).is_some());
        assert!(table.get_in("Role", Namespace::Declaration).is_some());

        let user_symbol = table.get_in("User", Namespace::Declaration).unwrap();
        assert_eq!(user_symbol.kind, SymbolKind::STRUCT);
        assert_eq!(user_symbol.children.len(), 2);
        assert_eq!(user_symbol.children[0].name, "name");
        assert_eq!(user_symbol.children[1].name, "age");

        let role_symbol = table.get_in("Role", Namespace::Declaration).unwrap();
        assert_eq!(role_symbol.kind, SymbolKind::ENUM);
        assert_eq!(role_symbol.children.len(), 2);
    }

    #[test]
    fn test_symbol_table_with_type_alias() {
        let source = "type UserId = u64\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        assert_eq!(table.all_symbols().len(), 1);
        let alias = table.get_in("UserId", Namespace::Declaration).unwrap();
        assert_eq!(alias.kind, SymbolKind::TYPE_PARAMETER);
        assert!(alias.children.is_empty());
    }

    #[test]
    fn test_symbol_table_with_protocol() {
        let source = r#"
protocol UserService {
    function getUser(i64) -> string;
    function createUser(string) -> i64;
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        assert_eq!(table.all_symbols().len(), 1);
        let protocol = table.get_in("UserService", Namespace::Declaration).unwrap();
        assert_eq!(protocol.kind, SymbolKind::INTERFACE);
        assert_eq!(protocol.children.len(), 2);
    }

    #[test]
    fn same_named_units_in_different_namespaces_are_all_kept() {
        // The bug this table was rewritten for: keyed by name, these three
        // collapsed to whichever came last, so hover on the struct showed
        // the settings block and the outline listed one entry.
        let source = "struct Test {\n    a: string\n}\n\n\
                      settings Test {\n    validators.allowed = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        assert_eq!(table.all_symbols().len(), 2, "both declarations are kept");
        assert_eq!(
            table.get_in("Test", Namespace::Declaration).unwrap().kind,
            SymbolKind::STRUCT
        );
        assert_eq!(
            table
                .get_in("Test", Namespace::SettingsPreset)
                .unwrap()
                .kind,
            SymbolKind::OBJECT
        );
    }

    #[test]
    fn a_cursor_on_a_declarations_name_resolves_to_that_declaration() {
        let source = "struct Test {\n    a: string\n}\n\n\
                      settings Test {\n    validators.allowed = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();
        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        // Each `Test` resolves to the declaration it is part of, by
        // position - no name lookup to be ambiguous about.
        let struct_name = source.find("struct Test").unwrap() + "struct ".len();
        assert_eq!(
            table.at_offset(struct_name).unwrap().kind,
            SymbolKind::STRUCT
        );

        let settings_name = source.find("settings Test").unwrap() + "settings ".len();
        assert_eq!(
            table.at_offset(settings_name).unwrap().kind,
            SymbolKind::OBJECT
        );

        // Inside the struct body is not any declaration's own name.
        let body = source.find("a: string").unwrap();
        assert!(table.at_offset(body).is_none());
    }

    #[test]
    fn only_a_settings_annotation_value_is_a_settings_preset_reference() {
        let cases = [
            ("@settings = Test", Namespace::SettingsPreset),
            // Every other position a name appears in.
            ("f: Test", Namespace::Declaration),
            ("function f() ! Test;", Namespace::Declaration),
            ("use package::types::Test", Namespace::Declaration),
            ("@deprecated = Test", Namespace::Declaration),
        ];
        for (source, expected) in cases {
            let offset = source.rfind("Test").unwrap();
            assert_eq!(namespace_at(source, offset), expected, "{source}");
        }
    }

    #[test]
    fn declaration_range_is_the_declared_name_not_an_earlier_substring() {
        // `User` appears first inside `UserProfile`, then in the `use`
        // line, then in a docstring - none of them are the declaration.
        let source = "use package::types::User\n\nstruct UserProfile {\n    id: u64\n}\n\n/// The User record\nstruct User {\n    name: string\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);
        let range = table
            .get_in("User", Namespace::Declaration)
            .unwrap()
            .location
            .range;

        assert_eq!(range.start, lsp_types::Position::new(7, 7));
        assert_eq!(range.end, lsp_types::Position::new(7, 11));
    }

    #[test]
    fn a_docstring_saying_the_declaration_is_not_it() {
        let source = "/// A struct User is a person\nstruct User {\n    name: string\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();

        let table = build_symbol_table(&result.document.unwrap(), &uri, source);
        let user = table.get_in("User", Namespace::Declaration).unwrap();
        assert_eq!(user.name_span.0, source.rfind("User").unwrap());
    }

    #[test]
    fn every_member_is_placed_at_its_own_name() {
        let source = r#"struct UserId {
    id: u64
}

struct User {
    /// The name: what a User is called
    @validators = [Bounds(name = 1)]
    name: string
    id : UserId
}

enum Role {
    User
}

protocol P {
    /// The function get
    function get(get: u64) -> User;
}

validator V for string {
    max: u32 = 3
}

settings S {
    a."x=y::z" = true
    b.c = "b.c"
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();
        let result = parser::parse(source).unwrap();
        let table = build_symbol_table(&result.document.unwrap(), &uri, source);

        // Each member's name, the text before it on its line, and its span's
        // first word.
        let members: Vec<(&str, &str, &str, &str)> = table
            .all_symbols()
            .iter()
            .flat_map(|symbol| &symbol.children)
            .map(|m| {
                let (start, end) = m.name_span;
                let line = source[..start].rfind('\n').unwrap() + 1;
                let whole = &source[m.span.0..m.span.1];
                assert!(m.span.0 <= start && end <= m.span.1, "{m:?}");
                (
                    m.name.as_str(),
                    &source[start..end],
                    source[line..start].trim_start(),
                    whole.split_whitespace().next().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            members,
            [
                ("id", "id", "", "id:"),
                ("name", "name", "", "///"),
                ("id", "id", "", "id"),
                ("User", "User", "", "User"),
                ("get", "get", "function ", "///"),
                ("max", "max", "", "max:"),
                ("a.x=y::z", "a.\"x=y::z\"", "", "a.\"x=y::z\""),
                ("b.c", "b.c", "", "b.c"),
            ]
        );
    }
}
