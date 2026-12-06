// Formatting handler - formats Comline code with `comline-formatter`

use comline_formatter::{Language, Settings};
use lsp_types::{Position, Range, TextEdit};

/// Format a whole `.ids` or `.idp` document with `settings` (the server finds
/// them from the document's config file; the analysis library has no file
/// system and passes the defaults). One edit replacing the document, or
/// none when it's already formatted. A document that doesn't parse, or where
/// two of the config's rules disagree, is left alone: the error says why.
pub fn format_document(source: &str, language: Language, settings: &Settings) -> Result<Vec<TextEdit>, comline_formatter::Error> {
    let formatted = comline_formatter::format(source, language, settings)?;
    if formatted == source {
        return Ok(vec![]);
    }
    Ok(vec![TextEdit {
        range: Range {
            start: Position::new(0, 0),
            end: Position::new(u32::MAX, u32::MAX), // End of document
        },
        new_text: formatted,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(source: &str, language: Language) -> String {
        let edits = format_document(source, language, &Settings::default()).unwrap();
        edits.first().map_or(source.to_string(), |edit| edit.new_text.clone())
    }

    #[test]
    fn a_schema_gets_the_default_style() {
        assert_eq!(
            format("struct   User {\nname :string\n        age: u8 }", Language::Schema),
            "struct User {\n    name: string\n    age: u8\n}\n"
        );
    }

    #[test]
    fn braces_in_comments_and_docs_are_text() {
        // A doc example with a `{` at the end of a line used to indent
        // everything after it, since its `}` never closed anything.
        let source = "//! Example:\n//!\n//!     struct A {\n//!         id: u64\n//!     }\n\n/// See `{`\nstruct B {\nid: u64\n}\n";
        assert_eq!(
            format(source, Language::Schema),
            "//! Example:\n//!\n//!     struct A {\n//!         id: u64\n//!     }\n\n/// See `{`\nstruct B {\n    id: u64\n}\n"
        );
    }

    #[test]
    fn a_package_config_gets_its_own_style() {
        assert_eq!(
            format("congregation test\ncode_generation = {\nlanguages = {\nrust#1.85.0 = {}\n}\n}", Language::Package),
            "congregation test\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n"
        );
    }

    #[test]
    fn a_formatted_document_needs_no_edit() {
        let schema = "struct User {\n    name: string\n}\n";
        assert!(format_document(schema, Language::Schema, &Settings::default()).unwrap().is_empty());
        let package = "congregation test\nspecification_version = 1\n\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n";
        assert!(format_document(package, Language::Package, &Settings::default()).unwrap().is_empty());
    }

    #[test]
    fn a_document_that_doesnt_parse_is_left_alone() {
        let error = format_document("struct A {\n    b u8\n}\n", Language::Schema, &Settings::default()).unwrap_err();
        assert!(matches!(error, comline_formatter::Error::Syntax(_)), "{error:?}");
    }
}
