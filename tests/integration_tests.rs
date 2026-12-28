// Integration tests for the LSP server

use comline_language_server::server::document::DocumentStore;
use lsp_types::*;

/// Create a simple test document
fn create_test_document() -> (Url, String) {
    let url = Url::parse("file:///test.ids").unwrap();
    let content = r#"struct User {
    name: string
    age: i32
}

enum UserRole {
    Admin
    User
}
"#;
    (url, content.to_string())
}

#[test]
fn test_document_store() {
    let store = DocumentStore::new();
    let (url, content) = create_test_document();

    // Insert document
    store.insert(url.clone(), 1, content.clone());

    // Get document
    let doc = store.get(&url).unwrap();
    assert_eq!(doc.version, 1);
    assert_eq!(doc.text, content);

    // Update document
    let new_content = "struct NewUser { }".to_string();
    store.update(&url, 2, new_content.clone());
    let doc = store.get(&url).unwrap();
    assert_eq!(doc.version, 2);
    assert_eq!(doc.text, new_content);

    // Remove document
    store.remove(&url);
    assert!(store.get(&url).is_none());
}

#[test]
fn test_position_conversion() {
    use comline_language_server::text::{offset_to_position, position_to_offset};

    let text = "line1\nline2\nline3";

    // Test position_to_offset
    assert_eq!(position_to_offset(text, Position::new(0, 0)), Some(0));
    assert_eq!(position_to_offset(text, Position::new(1, 0)), Some(6));
    assert_eq!(position_to_offset(text, Position::new(2, 2)), Some(14));

    // Test offset_to_position
    assert_eq!(offset_to_position(text, 0), Position::new(0, 0));
    assert_eq!(offset_to_position(text, 6), Position::new(1, 0));
    assert_eq!(offset_to_position(text, 14), Position::new(2, 2));
}

#[test]
fn test_parser_basic() {
    use comline_language_server::parser;

    let (_, content) = create_test_document();
    let result = parser::parse(&content);

    assert!(result.unwrap().errors.is_empty());
}

#[test]
fn test_symbol_table() {
    use comline_language_server::project::symbols::{Namespace, SymbolTable};

    let table = SymbolTable::new();

    assert!(table
        .get_in("NonExistent", Namespace::Declaration)
        .is_none());
    assert!(table
        .get_in("NonExistent", Namespace::SettingsPreset)
        .is_none());
    assert!(table.index_at_offset(0).is_none());
    assert!(table.all_symbols().is_empty());
}
