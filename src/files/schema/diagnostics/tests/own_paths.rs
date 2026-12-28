//! A `use` that reaches one of the package's own schemas by a bare path is
//! core's error `import::bare-own-schema-path` (ComlineProject/language-server#122,
//! core#282), with core's fix: `package::` written in front of the path.

use super::*;
use crate::core_diagnostics::FIX_DATA;
use crate::project::source::SourceFile;
use crate::test_support::{fix_of, project_diagnostics};
use crate::text::position_to_offset;
use comline_core::schema::ir::compiler::import_resolver::BARE_OWN_SCHEMA_PATH;
use lsp_types::{NumberOrString, TextEdit};

const MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\n\
    dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

fn local(path: &str, text: &str) -> SourceFile {
    SourceFile::local(
        Url::parse(&format!("file:///pkg/{path}")).unwrap(),
        text.to_string(),
    )
}

/// The package: manifest, `types`, `api::common`, a `shared` dependency,
/// and the file under test, `src/chat.ids`.
fn package(chat: &str) -> Vec<SourceFile> {
    vec![
        local("config.idp", MANIFEST),
        local("src/chat.ids", chat),
        local(
            "src/types.ids",
            "struct Message {\n    text: string\n}\n\nenum Kind {\n    A\n}\n",
        ),
        local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ]
}

fn diagnostics_of(files: &[SourceFile]) -> Vec<Diagnostic> {
    let project = Project::new(files);
    let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
    project_diagnostics(&project, doc)
}

fn is_bare(d: &Diagnostic) -> bool {
    d.code == Some(NumberOrString::String(BARE_OWN_SCHEMA_PATH.id.to_string()))
}

/// `source` with the diagnostic's quick fix applied.
fn fixed(source: &str, d: &Diagnostic) -> String {
    let edits: Vec<TextEdit> =
        serde_json::from_value(d.data.as_ref().unwrap()[FIX_DATA]["edits"].clone()).unwrap();
    assert_eq!(edits.len(), 1, "{edits:?}");
    let at = position_to_offset(source, edits[0].range.start).unwrap();
    assert_eq!(edits[0].range.start, edits[0].range.end, "an insertion");
    format!("{}{}{}", &source[..at], edits[0].new_text, &source[at..])
}

#[test]
fn the_code_is_the_one_core_exports() {
    assert_eq!(BARE_OWN_SCHEMA_PATH.id, "import::bare-own-schema-path");
}

#[test]
fn a_bare_path_to_an_own_schema_is_core_s_error_worded_as_core_words_it() {
    let chat = "use types::Message\n\nstruct S {\n    id: u64\n}\n";
    let found = diagnostics_of(&package(chat));
    assert_eq!(found.len(), 1, "{found:#?}");
    let d = &found[0];
    assert!(is_bare(d), "{d:?}");
    assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
    assert_eq!(
        d.message,
        "'types::Message' is one of this package's own schemas, reached by a bare path \
         — write `package::types::Message`: a package's own schemas are reached as \
         `package::...`, `parent::...` or `self::...`"
    );
    assert_eq!(
        (d.range.start.line, d.range.start.character, d.range.end.line),
        (0, 0, 0),
        "the `use` declaration"
    );
    assert_eq!(fix_of(d)["title"], "Write `package::types::Message`");
}

/// Every form of a `use`: the error, and the fix makes it go away.
#[test]
fn every_form_is_an_error_and_its_fix_clears_it() {
    for header in [
        "use types::Message",
        "use types::Message as M",
        "use types",
        "use types::*",
        "use types::{Message, Kind}",
        "use api::common::Error",
    ] {
        let chat = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
        let found = diagnostics_of(&package(&chat));
        let bare: Vec<_> = found.iter().filter(|d| is_bare(d)).collect();
        assert_eq!(bare.len(), 1, "`{header}`: {found:#?}");
        assert_eq!(found.len(), 1, "nothing else is said of `{header}`: {found:#?}");

        let repaired = fixed(&chat, bare[0]);
        assert_eq!(repaired, chat.replacen("use ", "use package::", 1), "`{header}`");
        let after = diagnostics_of(&package(&repaired));
        assert!(after.is_empty(), "`{header}` fixed: {after:#?}");
    }
}

#[test]
fn a_bare_path_into_a_nested_directory_gets_the_fix_too() {
    let chat = "use api::common::Error\n\nstruct S {\n    e: Error\n}\n";
    let found = diagnostics_of(&package(chat));
    assert_eq!(fix_of(&found[0])["title"], "Write `package::api::common::Error`");
}

#[test]
fn a_bare_path_is_an_error_without_a_manifest_too() {
    let files = vec![
        local("src/chat.ids", "use types::Message\n\nstruct S {\n    m: Message\n}\n"),
        local("src/types.ids", "struct Message {\n    text: string\n}\n"),
    ];
    let project = Project::new(&files);
    let found = project_diagnostics(&project, 0);
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(is_bare(&found[0]), "{found:#?}");
}

/// Core stops at the bare path: a name the schema doesn't declare is said
/// once the path is written right.
#[test]
fn a_bare_path_to_a_missing_item_is_only_the_bare_error() {
    let chat = "use types::Nope\n\nstruct S {\n    id: u64\n}\n";
    let found = diagnostics_of(&package(chat));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(is_bare(&found[0]), "{found:#?}");

    let after = diagnostics_of(&package(&fixed(chat, &found[0])));
    assert_eq!(after.len(), 1, "{after:#?}");
    assert_eq!(
        after[0].code,
        Some(NumberOrString::String(UNRESOLVED_IMPORT.to_string()))
    );
}

#[test]
fn the_prefixes_a_dependency_and_std_are_not_bare() {
    for header in [
        "use package::types::Message",
        "use package::types::*",
        "use shared::models::Thing",
        "use std::http::Request",
    ] {
        let chat = format!("{header}\n\nstruct S {{\n    id: u64\n}}\n");
        let mut files = package(&chat);
        files.extend(crate::project::stdlib::files(&crate::project::stdlib::root()));
        let found = diagnostics_of(&files);
        assert!(
            !found.iter().any(is_bare),
            "`{header}` is not a bare path to an own schema: {found:#?}"
        );
    }
}

#[test]
fn a_relative_path_is_not_bare() {
    let files = vec![
        local("config.idp", MANIFEST),
        local(
            "src/api/chat.ids",
            "use parent::common::Error\nuse self::inner::Deep\n\nstruct S {\n    e: Error\n    d: Deep\n}\n",
        ),
        local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
        local("src/api/chat/inner.ids", "struct Deep {\n    n: u8\n}\n"),
    ];
    let project = Project::new(&files);
    let found = project_diagnostics(&project, 0);
    assert!(!found.iter().any(is_bare), "{found:#?}");
}

/// A typo reaches nothing: `import::unresolved`, with its "did you mean".
#[test]
fn a_path_that_reaches_nothing_is_unresolved_not_bare() {
    let chat = "use typse::Message\n\nstruct S {\n    id: u64\n}\n";
    let found = diagnostics_of(&package(chat));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(
        found[0].code,
        Some(NumberOrString::String(UNRESOLVED_IMPORT.to_string()))
    );
}

/// A dependency's own schemas are written against their own package: a
/// bare path there is not this package's to report.
#[test]
fn a_dependencys_own_files_are_not_checked() {
    let mut files = package("struct S {\n    id: u64\n}\n");
    files.push(SourceFile::of_dependency(
        Url::parse("file:///shared/src/other.ids").unwrap(),
        "use models::Thing\n\nstruct Holder {\n    t: Thing\n}\n".to_string(),
        "shared",
        vec!["shared".to_string(), "other".to_string()],
    ));
    let project = Project::new(&files);
    let doc = project.docs.len() - 1;
    let found = project_diagnostics(&project, doc);
    assert!(!found.iter().any(is_bare), "{found:#?}");
}
