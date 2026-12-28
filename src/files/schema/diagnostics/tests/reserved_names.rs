//! Core refuses a schema whose own filename is an IDL keyword or a name a
//! target language's module system has spoken for. That check lives on the
//! build path, which this server doesn't run, so it is mirrored here -
//! otherwise the editor stays quiet about a file that cannot build at all.

use super::*;
use crate::project::source::SourceFile;
use crate::test_support::project_diagnostics;
use lsp_types::NumberOrString;

fn diagnostics_for(path: &str) -> Vec<Diagnostic> {
    let uri = Url::parse(path).unwrap();
    let manifest = SourceFile::local(
        Url::parse("file:///pkg/config.idp").unwrap(),
        "congregation pkg\nspecification_version = 1\n\
         dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n"
            .to_string(),
    );
    let others = [manifest];
    let project = Project::with_active(&uri, "struct Thing {\n    id: u64\n}\n", &others);
    let doc = project.index_of(&uri).unwrap();
    project_diagnostics(&project, doc)
}

fn reserved(path: &str) -> Option<Diagnostic> {
    diagnostics_for(path)
        .into_iter()
        .find(|d| d.code == Some(NumberOrString::String(RESERVED_SCHEMA_NAME.to_string())))
}

#[test]
fn a_target_module_name_is_flagged_at_the_top_of_the_file() {
    let d = reserved("file:///pkg/src/main.ids").expect("main.ids is reserved");
    assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        d.range,
        Range::default(),
        "the file's own name is what's wrong"
    );
    assert!(d.message.contains("'main'"), "{}", d.message);
    assert!(
        d.message.contains("module name in generated code"),
        "{}",
        d.message
    );
}

#[test]
fn a_keyword_gets_the_other_explanation() {
    let d = reserved("file:///pkg/src/self.ids").expect("self.ids is reserved");
    assert!(
        d.message.contains("keyword of the schema language"),
        "{}",
        d.message
    );
}

/// A directory segment is as much a module name as the filename is.
#[test]
fn a_reserved_directory_segment_is_flagged() {
    assert!(reserved("file:///pkg/src/main/foo.ids").is_some());
}

/// It would pass for that package's, whose schemas a build reads as given.
#[test]
fn a_name_of_another_package_is_flagged() {
    for (path, owner) in [
        ("std", "the standard library"),
        ("shared", "the dependency 'shared'"),
        ("shared/users", "the dependency 'shared'"),
    ] {
        let d = reserved(&format!("file:///pkg/src/{path}.ids")).expect(path);
        assert!(
            d.message.contains(&format!("named like {owner}")),
            "{}",
            d.message
        );
    }
}

#[test]
fn an_ordinary_name_is_not_flagged() {
    assert!(reserved("file:///pkg/src/greeting.ids").is_none());
    assert!(reserved("file:///pkg/src/users/shared.ids").is_none());
}
