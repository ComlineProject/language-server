//! A schema or a `config.idp`, read by core's own functions: what they refuse
//! before the text becomes a tree (nested deep enough, it would overflow the
//! stack and take the server down) is an error here as in a build.

use comline_core::diagnostics::{self, Diagnostic};
use comline_core::package::config::idl::grammar::{self as idp_grammar, Congregation};
use comline_core::package::config::idl::parse::parse_config;
use comline_core::schema::idl::grammar::{self, Document};
use comline_core::schema::idl::parse::parse_schema;
use rust_sitter::errors::ParseError;

/// Parse result containing AST or errors
pub struct ParseResult {
    /// Parsed AST document (if successful)
    pub document: Option<Document>,
    /// What is wrong with the source (if anything), in its order
    pub errors: Vec<Diagnostic>,
}

/// Parse Comline schema source code
pub fn parse(source: &str) -> anyhow::Result<ParseResult> {
    tracing::debug!("Parsing {} byte(s) of source", source.len());

    let (document, errors) = match parse_schema(source) {
        Ok(document) => (Some(document), vec![]),
        Err(refused) => (None, every_error(source, refused, grammar::parse)),
    };
    tracing::debug!("Parsed with {} error(s)", errors.len());
    Ok(ParseResult { document, errors })
}

/// Parse `.idp` package/congregation config source code.
pub fn parse_idp(source: &str) -> Result<Congregation, Vec<Diagnostic>> {
    parse_config(source).map_err(|refused| {
        let errors = every_error(source, refused, idp_grammar::parse);
        tracing::debug!(".idp parse errors: {} error(s)", errors.len());
        errors
    })
}

/// What core `refused` `source` with. Of the syntax errors in a file that is the
/// one that says most, all a build shows. An editor shows the others too, each
/// where it is: those `parse` finds in another place.
fn every_error<T>(
    source: &str,
    refused: Vec<Diagnostic>,
    parse: fn(&str) -> Result<T, Vec<ParseError>>,
) -> Vec<Diagnostic> {
    // After any other error there is nothing to add (an unclosed bracket makes
    // the rest noise), and `parse` isn't safe (core checks the depth first).
    const SYNTAX: [&str; 4] = [
        "parse::missing-return-type",
        "parse::missing-token",
        "parse::syntax-error",
        "parse::unexpected-token",
    ];
    if refused.iter().any(|error| !SYNTAX.contains(&error.code.id)) {
        return refused;
    }

    let errors = parse(source).err().unwrap_or_default();
    let others = diagnostics::find_missing_return_types(source)
        .into_iter()
        .chain(
            errors
                .iter()
                .map(|error| diagnostics::from_parse_errors(std::slice::from_ref(error))),
        );
    let mut found = refused;
    for other in others {
        let same_place = |known: &Diagnostic| match (known.span, other.span) {
            (Some(known), Some(other)) => known.0 <= other.1 && other.0 <= known.1,
            _ => true,
        };
        if !found.iter().any(same_place) {
            found.push(other);
        }
    }
    found.sort_by_key(|error| error.span);
    found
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

    /// What a build refuses before it builds a tree, which these overflow the
    /// stack without.
    #[test]
    fn what_nests_too_deep_is_an_error_not_a_crash() {
        let arrays = format!("struct A {{\n    a: u8{}\n}}\n", "[2]".repeat(5000));
        let key = format!("settings {{\n    a{} = 1\n}}\n", ".a".repeat(5000));
        let tables = format!(
            "congregation a\ns = {}1{}\n",
            "{ a = ".repeat(5000),
            " }".repeat(5000)
        );
        for (errors, code) in [
            (parse(&arrays).unwrap().errors, "parse::nesting-too-deep"),
            (parse(&key).unwrap().errors, "parse::value-too-deep"),
            (parse_idp(&tables).unwrap_err(), "parse::value-too-deep"),
        ] {
            assert_eq!(Vec::from_iter(errors.iter().map(|e| e.code.id)), [code]);
        }
    }

    /// Each mistake once, in the order of the file, whichever core leads with.
    #[test]
    fn every_mistake_is_an_error_at_its_place() {
        let source = "struct A {\n    a u8\n}\n\nprotocol P {\n    function f() ->;\n    \
                      function g() -> !;\n}\n\nstruct B {\n    b u8\n}\n";
        let found = parse(source).unwrap().errors;
        let at = |error: &Diagnostic| {
            let start = error.span.unwrap().0;
            (error.code.id, source[..start].matches('\n').count())
        };
        assert_eq!(
            Vec::from_iter(found.iter().map(at)),
            [
                ("parse::missing-token", 1),
                ("parse::missing-return-type", 5),
                ("parse::missing-return-type", 6),
                ("parse::missing-token", 10),
            ]
        );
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
