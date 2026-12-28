use super::*;
use comline_core::schema::ir::compiler::references::NOT_IN_SCOPE;
use lsp_types::Url;

fn project(files: &[(&str, &str)]) -> Vec<(Url, String)> {
    files
        .iter()
        .map(|(u, s)| (Url::parse(u).unwrap(), s.to_string()))
        .collect()
}

fn missing_names(files: &[(Url, String)], doc: usize) -> Vec<(String, Vec<String>)> {
    let project = Project::new(files.iter());
    let doc = project.index_of(&files[doc].0).unwrap();
    check(&project, doc)
        .missing
        .into_iter()
        .map(|m| {
            let paths = m.candidates.iter().map(|c| c.use_path(&m.name)).collect();
            (m.name, paths)
        })
        .collect()
}

const TYPES: (&str, &str) = (
    "file:///pkg/src/types.ids",
    "struct Message {\n    text: string\n}\n\nenum Kind {\n    A\n}\n",
);

#[test]
fn a_type_from_another_file_without_a_use_is_missing() {
    let files = project(&[
        (
            "file:///pkg/src/chat.ids",
            "struct S {\n    m: Message\n}\n",
        ),
        TYPES,
    ]);
    assert_eq!(
        missing_names(&files, 0),
        vec![("Message".into(), vec!["package::types::Message".into()])]
    );
}

#[test]
fn every_use_form_that_imports_the_name_counts() {
    for header in [
        "use package::types::Message",
        "use package::types::*",
        "use package::types::{Message, Kind}",
    ] {
        let source = format!("{header}\n\nstruct S {{\n    m: Message\n}}\n");
        let files = project(&[("file:///pkg/src/chat.ids", &source), TYPES]);
        assert_eq!(
            missing_names(&files, 0),
            vec![],
            "`{header}` imports `Message`"
        );
    }
}

#[test]
fn a_bare_prefix_before_a_glob_or_list_imports_the_name() {
    // From `types/inner.ids`, `parent::` is `types`.
    for header in ["use parent::*", "use parent::{Message, Kind}"] {
        let source = format!("{header}\n\nstruct S {{\n    m: Message\n}}\n");
        let files = project(&[("file:///pkg/src/types/inner.ids", &source), TYPES]);
        assert_eq!(
            missing_names(&files, 0),
            vec![],
            "`{header}` imports `Message`"
        );
    }

    let source = "use parent::{Kind}\n\nstruct S {\n    m: Message\n}\n";
    let files = project(&[("file:///pkg/src/types/inner.ids", source), TYPES]);
    let missing = missing_names(&files, 0);
    assert_eq!(
        missing.len(),
        1,
        "a list that leaves `Message` out doesn't import it: {missing:?}"
    );
    assert_eq!(missing[0].0, "Message");
}

#[test]
fn an_alias_binds_only_the_alias() {
    let aliased = "use package::types::Message as Msg\n\nstruct S {\n    a: Msg\n    b: Message\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", aliased), TYPES]);
    let project = Project::new(files.iter());

    let missing = check(&project, 0).missing;
    assert_eq!(missing.len(), 1, "`Msg` is fine; `Message` isn't bound");
    assert_eq!(missing[0].name, "Message");
    assert_eq!(missing[0].imported_as.as_deref(), Some("Msg"));
}

#[test]
fn a_use_of_something_else_from_the_same_file_does_not_count() {
    for header in ["use package::types::Kind", "use package::types::{Kind}"] {
        let source = format!("{header}\n\nstruct S {{\n    m: Message\n}}\n");
        let files = project(&[("file:///pkg/src/chat.ids", &source), TYPES]);
        assert_eq!(
            missing_names(&files, 0).len(),
            1,
            "`{header}` doesn't import `Message`"
        );
    }
}

#[test]
fn a_glob_of_a_file_outside_the_project_gets_the_benefit_of_the_doubt() {
    let source = "use package::other::*\n\nstruct S {\n    m: Message\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", source), TYPES]);
    assert_eq!(
        missing_names(&files, 0),
        vec![],
        "`Message` may come from the glob"
    );
}

/// A whole-namespace `use` brings in its own name and nothing in it
/// (core#290), whether or not the schema is among the files.
#[test]
fn a_whole_namespace_use_brings_in_only_its_name() {
    for header in ["use package::types", "use package::other"] {
        let source = format!("{header}\n\nstruct S {{\n    m: Message\n}}\n");
        let files = project(&[("file:///pkg/src/chat.ids", &source), TYPES]);
        assert_eq!(
            missing_names(&files, 0),
            vec![("Message".into(), vec!["package::types::Message".into()])],
            "`{header}` doesn't import `Message`"
        );
    }
}

#[test]
fn a_missing_name_can_be_written_through_the_namespace_a_use_brought_in() {
    let source = "use package::types\n\nstruct S {\n    m: Message\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", source), TYPES]);
    let view = Project::new(files.iter());
    let missing = check(&view, 0).missing;
    assert_eq!(missing.len(), 1);
    let candidate = &missing[0].candidates[0];
    assert_eq!(candidate.use_path("Message"), "package::types::Message");
    assert_eq!(candidate.qualified("Message").as_deref(), Some("types::Message"));

    // Through an alias, and a directory: the name it brought in, then the
    // rest of the path.
    let source = "use package::types as t\n\nstruct S {\n    m: Message\n}\n";
    let files = project_files(source);
    let view = Project::new(files.iter());
    let missing = check(&view, 0).missing;
    assert_eq!(
        missing[0].candidates[0].qualified("Message").as_deref(),
        Some("t::Message")
    );
    let source = "use package::legacy\n\nstruct S {\n    m: Message\n}\n";
    let files = project_files(source);
    let view = Project::new(files.iter());
    let missing = check(&view, 0).missing;
    let qualified: Vec<_> = missing[0]
        .candidates
        .iter()
        .map(|c| c.qualified("Message"))
        .collect();
    assert_eq!(qualified, vec![None, Some("legacy::types::Message".to_string())]);
}

/// `chat.ids` with `source`, `types.ids` and `legacy/types.ids`.
fn project_files(source: &str) -> Vec<(Url, String)> {
    project(&[
        ("file:///pkg/src/chat.ids", source),
        TYPES,
        (
            "file:///pkg/src/legacy/types.ids",
            "struct Message {\n    old: bool\n}\n",
        ),
    ])
}

#[test]
fn what_core_refuses_is_reported_with_its_fix_and_not_twice() {
    use comline_core::schema::ir::compiler::references::DEFINED_TWICE;

    // A bare name after only a whole-namespace `use`: core's
    // `reference::not-in-scope`, which `missing` holds the candidates of.
    let source = "use package::types\n\nstruct S {\n    m: Message\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", source), TYPES]);
    let view = Project::new(files.iter());
    let found = check(&view, 0);
    assert_eq!(found.missing.len(), 1);
    assert_eq!(found.references.len(), 1, "{:?}", found.references);
    assert_eq!(found.references[0].code, NOT_IN_SCOPE);
    assert!(found.stand_ins.contains_key("Message"));

    // A name declared nowhere: core's own error, and no unknown type.
    let source = "struct S {\n    m: Nope\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", source), TYPES]);
    let view = Project::new(files.iter());
    let found = check(&view, 0);
    assert!(found.missing.is_empty());
    assert_eq!(found.references.len(), 1);
    assert_eq!(found.references[0].code, NOT_IN_SCOPE);
    assert!(found.stand_ins.contains_key("Nope"));

    // A qualifier that matches nothing, and a name defined twice.
    let source = "use package::types::Message\n\nstruct Message {\n    x: bool\n}\n\nstruct S {\n    m: typse::Message\n}\n";
    let files = project(&[("file:///pkg/src/chat.ids", source), TYPES]);
    let view = Project::new(files.iter());
    let found = check(&view, 0);
    let codes: Vec<_> = found.references.iter().map(|d| d.code).collect();
    assert!(codes.contains(&DEFINED_TWICE), "{codes:?}");
    assert!(
        !codes.contains(&QUALIFIER_NOT_IN_SCOPE),
        "without a manifest the qualifier may be a dependency's name: {codes:?}"
    );
}

#[test]
fn a_glob_of_a_project_file_that_doesnt_declare_the_name_does_not_count() {
    let files = project(&[
        (
            "file:///pkg/src/chat.ids",
            "use package::other::*\n\nstruct S {\n    m: Message\n}\n",
        ),
        (
            "file:///pkg/src/other.ids",
            "struct Unrelated {\n    x: bool\n}\n",
        ),
        TYPES,
    ]);
    assert_eq!(
        missing_names(&files, 0),
        vec![("Message".into(), vec!["package::types::Message".into()])]
    );
}

#[test]
fn a_local_declaration_needs_no_import() {
    let files = project(&[
        (
            "file:///pkg/src/chat.ids",
            "struct Message {\n    x: bool\n}\n\nstruct S {\n    m: Message\n}\n",
        ),
        TYPES,
    ]);
    assert_eq!(missing_names(&files, 0), vec![]);
}

#[test]
fn every_open_file_declaring_the_name_is_a_candidate() {
    let files = project(&[
        (
            "file:///pkg/src/chat.ids",
            "struct S {\n    m: Message\n    list: Message[]\n}\n",
        ),
        TYPES,
        (
            "file:///pkg/src/legacy/types.ids",
            "struct Message {\n    old: bool\n}\n",
        ),
    ]);
    let found = missing_names(&files, 0);
    assert_eq!(found.len(), 2, "one per occurrence: {found:?}");
    assert_eq!(
        found[0].1,
        vec![
            "package::types::Message".to_string(),
            "package::legacy::types::Message".to_string()
        ]
    );
}

#[test]
fn a_protocol_or_const_is_not_offered_as_a_type() {
    let files = project(&[
        (
            "file:///pkg/src/chat.ids",
            "struct S {\n    m: Service\n}\n",
        ),
        (
            "file:///pkg/src/api.ids",
            "protocol Service {\n    function f();\n}\n",
        ),
    ]);
    assert_eq!(missing_names(&files, 0), vec![]);
}

// --- Resolution, with the package's manifest in the view ---

use crate::project::source::SourceFile;

const MANIFEST: &str = "congregation app\nspecification_version = 1\n\n\
    dependencies = {\n    \
        shared = {\n        path = \"../shared\"\n    }\n    \
        net = {\n        version = \"1.0.0\"\n        uri = \"https://example.test/net\"\n        commit = \"abc\"\n    }\n\
    }\n";

/// `chat.ids` (the file checked) with `body`, plus `types.ids`, the
/// manifest, and the `shared` dependency's `models.ids`.
/// (underlined text, detail, suggestion) per unresolved import.
type Found = Vec<(String, String, Option<String>)>;

fn resolution_of(body: &str) -> (Found, Vec<String>) {
    let mut files = vec![
        SourceFile::local(
            Url::parse("file:///pkg/src/chat.ids").unwrap(),
            body.to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/types.ids").unwrap(),
            "struct User {\n    id: u64\n}\n\nerror Gone {\n    message = \"gone\"\n}\n"
                .to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/src/broken.ids").unwrap(),
            "struct {".to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            MANIFEST.to_string(),
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ];
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));
    let project = Project::new(files.iter());
    let check = check(&project, 0);
    let unresolved = check
        .unresolved
        .iter()
        .map(|u| {
            (
                body[u.range.0..u.range.1].to_string(),
                u.detail.clone(),
                u.suggestion.clone(),
            )
        })
        .collect();
    (
        unresolved,
        check.unverified.iter().map(|u| u.reason.clone()).collect(),
    )
}

#[test]
fn a_typo_in_the_namespace_is_unresolved_with_a_suggestion() {
    let (unresolved, _) = resolution_of("use typse::User\n\nstruct S {\n    u: User\n}\n");
    assert_eq!(
        unresolved,
        vec![(
            "typse".to_string(),
            "no schema in this package or its dependencies matches 'typse::User'".to_string(),
            // One of the package's own schemas is reached as `package::`,
            // as core suggests it (core#286).
            Some("package::types".to_string())
        )]
    );

    // Written `package::`, the typo is of the next segment alone.
    let (unresolved, _) =
        resolution_of("use package::typse::User\n\nstruct S {\n    u: User\n}\n");
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_eq!(unresolved[0].0, "typse");
    assert_eq!(unresolved[0].2.as_deref(), Some("types"));
}

#[test]
fn an_item_the_schema_does_not_declare_is_unresolved() {
    let (unresolved, _) =
        resolution_of("use package::types::{User, Usr}\n\nstruct S {\n    u: User\n}\n");
    assert_eq!(
        unresolved,
        vec![(
            "Usr".to_string(),
            "schema 'types' doesn't declare 'Usr'".to_string(),
            Some("User".to_string())
        )]
    );
}

#[test]
fn imports_that_resolve_or_cannot_be_checked_are_not_unresolved() {
    for body in [
        "use package::types::User\n\nstruct S {\n    u: User\n}\n",
        "use package::types::Gone\n\nstruct S {\n    id: u64\n}\n",
        "use std::http::{Request, Response}\n\nstruct S {\n    r: Request\n}\n",
        "use std::validators::StringBounds\n\nstruct S {\n    id: u64\n}\n",
        "use package::broken::Anything\n\nstruct S {\n    id: u64\n}\n",
        "use shared::models::Thing\n\nstruct S {\n    t: Thing\n}\n",
        // A dependency's name and `std` on their own are names to qualify with.
        "use shared\n\nstruct S {\n    t: shared::models::Thing\n}\n",
        "use std\n\nstruct S {\n    r: std::http::Request\n}\n",
        "use package::types\n\nstruct S {\n    u: types::User\n}\n",
    ] {
        let (unresolved, unverified) = resolution_of(body);
        assert!(
            unresolved.is_empty() && unverified.is_empty(),
            "{body}: {unresolved:?} {unverified:?}"
        );
    }
}

#[test]
fn std_is_checked_like_the_build_checks_it() {
    let (unresolved, _) =
        resolution_of("use std::htp::Request\n\nstruct S {\n    id: u64\n}\n");
    assert_eq!(
        unresolved,
        vec![(
            "std::htp".to_string(),
            "std has no schema matching 'std::htp::Request'".to_string(),
            Some("std::http".to_string())
        )]
    );

    let (unresolved, _) =
        resolution_of("use std::http::Reqest\n\nstruct S {\n    id: u64\n}\n");
    assert_eq!(
        unresolved,
        vec![(
            "Reqest".to_string(),
            "schema 'std::http' doesn't declare 'Reqest'".to_string(),
            Some("Request".to_string())
        )]
    );
}

#[test]
fn a_dependency_with_files_is_checked_like_the_package() {
    let (unresolved, _) =
        resolution_of("use shared::models::Thign\n\nstruct S {\n    id: u64\n}\n");
    assert_eq!(
        unresolved,
        vec![(
            "Thign".to_string(),
            "schema 'shared::models' doesn't declare 'Thign'".to_string(),
            Some("Thing".to_string())
        )]
    );

    let (unresolved, _) =
        resolution_of("use shared::nothing::X\n\nstruct S {\n    id: u64\n}\n");
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_eq!(
        unresolved[0].1,
        "no schema in this package or its dependencies matches 'shared::nothing::X'"
    );
}

#[test]
fn a_dependency_without_files_is_not_checked_and_says_why() {
    let (unresolved, unverified) =
        resolution_of("use net::wire::Frame\n\nstruct S {\n    id: u64\n}\n");
    assert!(unresolved.is_empty(), "{unresolved:?}");
    assert_eq!(
        unverified,
        vec![
            "dependency `net` isn't fetched yet — run `comline package check` to fetch it".to_string()
        ]
    );
}

#[test]
fn without_the_manifest_nothing_is_called_unresolved() {
    let files = project(&[(
        "file:///pkg/src/chat.ids",
        "use typse::User\n\nstruct S {\n    id: u64\n}\n",
    )]);
    let project = Project::new(files.iter());
    assert!(check(&project, 0).unresolved.is_empty());
}

#[test]
fn a_type_from_a_dependency_is_a_missing_import_candidate() {
    let files = [
        SourceFile::local(
            Url::parse("file:///pkg/src/chat.ids").unwrap(),
            "struct S {\n    t: Thing\n}\n".to_string(),
        ),
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            MANIFEST.to_string(),
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ];
    let project = Project::new(files.iter());
    let missing = check(&project, 0).missing;
    assert_eq!(missing.len(), 1);
    assert_eq!(
        missing[0].candidates[0].use_path("Thing"),
        "shared::models::Thing"
    );
}
