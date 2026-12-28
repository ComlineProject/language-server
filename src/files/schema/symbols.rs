// Symbol provider for LSP document symbols

use crate::analysis::project::Project;
use crate::analysis::symbols;
use crate::parser;
use crate::util::byte_range_to_lsp_range;
use lsp_types::{DocumentSymbol, SymbolInformation, SymbolKind, Url};

/// Get document symbols for outline view
#[allow(deprecated)] // DocumentSymbol uses deprecated fields
pub fn get_document_symbols(source: &str, uri: &Url) -> Vec<DocumentSymbol> {
    let Some(document) = parser::parse_document(source) else {
        return vec![];
    };

    let range = |(start, end)| byte_range_to_lsp_range(source, start, end);

    symbols::build_symbol_table(&document, uri, source)
        .all_symbols()
        .iter()
        .map(|symbol| {
            // What the children of a symbol of this kind are.
            let kind = match symbol.kind {
                SymbolKind::STRUCT => SymbolKind::FIELD,
                SymbolKind::INTERFACE => SymbolKind::METHOD,
                _ => SymbolKind::PROPERTY,
            };
            let children: Vec<DocumentSymbol> = symbol
                .children
                .iter()
                .map(|member| DocumentSymbol {
                    name: member.name.clone(),
                    detail: None,
                    kind,
                    tags: None,
                    deprecated: None,
                    range: range(member.span),
                    selection_range: range(member.name_span),
                    children: None,
                })
                .collect();

            DocumentSymbol {
                name: symbol.name.clone(),
                detail: Some(format_symbol_detail(symbol.kind, children.len())),
                kind: symbol.kind,
                tags: None,
                deprecated: None,
                range: range(symbol.decl_span),
                selection_range: range(symbol.name_span),
                children: (!children.is_empty()).then_some(children),
            }
        })
        .collect()
}

/// Format symbol detail string (e.g., "3 fields", "2 methods")
fn format_symbol_detail(kind: SymbolKind, count: usize) -> String {
    if count == 0 {
        return String::new();
    }

    let (one, many) = match kind {
        SymbolKind::STRUCT => ("field", "fields"),
        SymbolKind::INTERFACE => ("function", "functions"),
        SymbolKind::ENUM => ("variant", "variants"),
        _ => ("items", "items"),
    };

    format!("{count} {}", if count == 1 { one } else { many })
}

/// Workspace symbol search over `files` (`(uri, source)` pairs): every
/// declaration whose name contains `query`'s characters in order, ignoring
/// case (`usrec` finds `UserRecord`), the way editors fuzzy-match. An empty
/// query lists everything. Each result names its schema's namespace
/// (`chat::admin`) as its container.
pub fn get_workspace_symbols(files: &[(Url, String)], query: &str) -> Vec<SymbolInformation> {
    let project = Project::new(files.iter());
    let mut found = Vec::new();

    for doc in &project.docs {
        let container = doc.namespace.join("::");
        for symbol in doc.symbols.all_symbols() {
            if fuzzy_matches(&symbol.name, query) {
                #[allow(deprecated)] // `deprecated` is a required field
                found.push(SymbolInformation {
                    name: symbol.name.clone(),
                    kind: symbol.kind,
                    tags: None,
                    deprecated: None,
                    location: symbol.location.clone(),
                    container_name: Some(container.clone()),
                });
            }
        }
    }

    found
}

/// Whether `query`'s characters all appear in `name`, in order, ignoring case.
fn fuzzy_matches(name: &str, query: &str) -> bool {
    let mut name = name.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|q| name.any(|c| c == q))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Position;

    #[test]
    fn same_named_units_each_get_their_own_outline_entry() {
        // The symbol table kept one entry per name, so these two collapsed
        // into a single item - placed at the struct's position but
        // reported with the settings block's kind.
        let source = "struct Test {\n    a: string\n}\n\n\
                      settings Test {\n    validators.allowed = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();

        let symbols = get_document_symbols(source, &uri);
        let named: Vec<_> = symbols.iter().filter(|s| s.name == "Test").collect();

        assert_eq!(named.len(), 2, "both declarations are listed");
        let kinds: Vec<_> = named.iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&SymbolKind::STRUCT), "{kinds:?}");
        assert!(kinds.contains(&SymbolKind::OBJECT), "{kinds:?}");
    }

    #[test]
    fn test_get_document_symbols() {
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
        let symbols = get_document_symbols(source, &uri);

        assert_eq!(symbols.len(), 2);

        // Check struct
        assert_eq!(symbols[0].name, "User");
        assert_eq!(symbols[0].kind, SymbolKind::STRUCT);
        assert_eq!(symbols[0].detail, Some("2 fields".to_string()));
        assert!(symbols[0].children.is_some());
        assert_eq!(symbols[0].children.as_ref().unwrap().len(), 2);

        // Check enum
        assert_eq!(symbols[1].name, "Role");
        assert_eq!(symbols[1].kind, SymbolKind::ENUM);
    }

    #[test]
    fn an_entry_covers_its_declaration_and_selects_its_name() {
        // `User`'s `name` used to point into `UserId`, the first `User` in the
        // file, and an entry's range was only its name.
        let source = "struct UserId {\n    name: string\n}\n\n\
                      /// 😀 A person\nstruct User {\n    /// Theirs\n    name: string\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let symbols = get_document_symbols(source, &uri);

        let lines = |r: lsp_types::Range| (r.start.line, r.end.line);
        let user = &symbols[1];
        assert_eq!(lines(user.range), (4, 8), "with its docstring, to its `}}`");
        assert_eq!(user.selection_range.start, Position::new(5, 7));
        assert_eq!(user.selection_range.end, Position::new(5, 11));

        let name = &user.children.as_ref().unwrap()[0];
        assert_eq!(lines(name.range), (6, 7));
        assert_eq!(name.selection_range.start, Position::new(7, 4));
        assert_eq!(name.selection_range.end, Position::new(7, 8));
    }

    #[test]
    fn test_document_symbols_with_protocol() {
        let source = r#"
protocol UserService {
    function getUser(i64) -> string;
    function deleteUser(i64) -> bool;
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();
        let symbols = get_document_symbols(source, &uri);

        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "UserService");
        assert_eq!(symbols[0].kind, SymbolKind::INTERFACE);
        assert_eq!(symbols[0].detail, Some("2 functions".to_string()));

        let children = symbols[0].children.as_ref().unwrap();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].kind, SymbolKind::METHOD);
    }

    #[test]
    fn workspace_symbols_search_every_file_fuzzily() {
        let files = vec![
            (
                Url::parse("file:///pkg/src/types.ids").unwrap(),
                "struct UserRecord {\n    x: bool\n}\n\nenum Role {\n    A\n}\n".to_string(),
            ),
            (
                Url::parse("file:///pkg/src/chat/admin.ids").unwrap(),
                "protocol UserService {\n    function f();\n}\n".to_string(),
            ),
        ];

        let found = get_workspace_symbols(&files, "usr");
        let mut names: Vec<_> = found
            .iter()
            .map(|s| (s.name.as_str(), s.container_name.as_deref().unwrap()))
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![("UserRecord", "types"), ("UserService", "chat::admin")]
        );

        assert_eq!(get_workspace_symbols(&files, "").len(), 3);
        assert!(get_workspace_symbols(&files, "zzz").is_empty());
    }

    #[test]
    fn error_validator_and_settings_now_appear_in_the_outline() {
        // These three used to be entirely absent from the symbol table
        // (`analysis::symbols::build_symbol_table` skipped them outright),
        // so they never showed up here either.
        let source = "error NotFound {\n    message = \"missing\"\n}\n\nvalidator StringBounds for string {\n    min: u32\n}\n\nsettings AAA {\n    k = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let symbols = get_document_symbols(source, &uri);

        let names: Vec<(&str, SymbolKind)> =
            symbols.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            vec![
                ("NotFound", SymbolKind::EVENT),
                ("StringBounds", SymbolKind::FUNCTION),
                ("AAA", SymbolKind::OBJECT),
            ]
        );
    }
}
