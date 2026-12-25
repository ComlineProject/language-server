use comline_core::package::config::idl::grammar::{self as idp_grammar, Congregation};
use comline_core::schema::idl::grammar::{self, Document};
use rust_sitter::errors::ParseError;

/// Parse result containing AST or errors
pub struct ParseResult {
    /// Parsed AST document (if successful)
    pub document: Option<Document>,
    /// Parse errors (if any)
    pub errors: Vec<ParseError>,
}

/// Parse Comline schema source code
pub fn parse(source: &str) -> anyhow::Result<ParseResult> {
    tracing::debug!("Parsing {} byte(s) of source", source.len());

    match grammar::parse(source) {
        Ok(document) => {
            tracing::debug!("Parse successful, {} declarations", document.0.len());
            Ok(ParseResult {
                document: Some(document),
                errors: vec![],
            })
        }
        Err(errors) => {
            tracing::debug!("Parse errors: {} error(s)", errors.len());
            Ok(ParseResult {
                document: None,
                errors,
            })
        }
    }
}

/// Parse `.idp` package/congregation config source code.
pub fn parse_idp(source: &str) -> Result<Congregation, Vec<ParseError>> {
    let parsed = idp_grammar::parse(source);
    match &parsed {
        Ok(congregation) => {
            tracing::debug!("Parsed .idp: congregation '{}'", congregation.name.value)
        }
        Err(errors) => tracing::debug!(".idp parse errors: {} error(s)", errors.len()),
    }
    parsed
}

/// The document `source` parses to - `None` while it has errors.
pub fn parse_document(source: &str) -> Option<Document> {
    parse(source).ok()?.document
}

/// The congregation `.idp` `source` parses to - `None` while it has errors.
pub fn parse_congregation(source: &str) -> Option<Congregation> {
    parse_idp(source).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_struct() {
        let source = r#"
struct User {
    name: string
    age: i32
}
"#;
        let result = parse(source).unwrap();
        assert!(result.errors.is_empty());
        let doc = result.document.unwrap();
        assert_eq!(doc.0.len(), 1);
    }

    #[test]
    fn test_parse_enum() {
        let source = r#"
enum Status {
    Active
    Inactive
}
"#;
        let result = parse(source).unwrap();
        assert!(result.errors.is_empty());
        let doc = result.document.unwrap();
        assert_eq!(doc.0.len(), 1);
    }

    #[test]
    fn test_parse_protocol() {
        let source = r#"
protocol UserService {
    function getUser(i64) -> string;
}
"#;
        let result = parse(source).unwrap();
        assert!(result.errors.is_empty());
        let doc = result.document.unwrap();
        assert_eq!(doc.0.len(), 1);
    }

    #[test]
    fn test_parse_error() {
        let source = r#"
struct User {
    name string  // Missing colon
}
"#;
        let result = parse(source).unwrap();
        assert!(!result.errors.is_empty());
        assert!(result.document.is_none());
    }

    #[test]
    fn test_parse_multiple_declarations() {
        let source = r#"
struct User {
    name: string
}

enum Role {
    Admin
    User
}

protocol Service {
    function test() -> bool;
}
"#;
        let result = parse(source).unwrap();
        assert!(result.errors.is_empty());
        let doc = result.document.unwrap();
        assert_eq!(doc.0.len(), 3);
    }

    #[test]
    fn test_parse_idp() {
        let source = "congregation test\nspecification_version = 1\n";
        assert_eq!(parse_idp(source).unwrap().name.value, "test");
    }

    #[test]
    fn test_parse_idp_error() {
        let source = "congregation test\nspecification_version =\n";
        assert!(!parse_idp(source).unwrap_err().is_empty());
    }
}
