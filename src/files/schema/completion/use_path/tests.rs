use super::*;
use lsp_types::Documentation;
use crate::files::schema::completion::get_completions_with_project;
use crate::project::source::SourceFile;
use crate::text::offset_to_position;

fn path(
    segments: &[&str],
    listed: Option<&[&str]>,
    partial_start: usize,
) -> Option<UseContext> {
    Some(UseContext::Path(UsePrefix {
        segments: segments.iter().map(|s| s.to_string()).collect(),
        listed: listed.map(|l| l.iter().map(|s| s.to_string()).collect()),
        partial_start,
    }))
}

fn at_end(source: &str) -> Option<UseContext> {
    context_at(source, source.len())
}

#[test]
fn reads_the_path_typed_so_far() {
    assert_eq!(at_end("use "), path(&[], None, 4));
    assert_eq!(at_end("use sh"), path(&[], None, 4));
    assert_eq!(at_end("use shared::"), path(&["shared"], None, 12));
    assert_eq!(
        at_end("use shared::models::Th"),
        path(&["shared", "models"], None, 20)
    );
    assert_eq!(
        at_end("struct A {}\n\nuse parent::c"),
        path(&["parent"], None, 25)
    );
}

#[test]
fn reads_a_brace_list_on_one_line_or_several() {
    assert_eq!(
        at_end("use a::b::{X, Y"),
        path(&["a", "b"], Some(&["X"]), 14)
    );
    assert_eq!(at_end("use a::b::{"), path(&["a", "b"], Some(&[]), 11));
    let source = "use a::b::{ // pick\n    X,\n    Y, // why\n    Z";
    assert_eq!(
        at_end(source),
        path(&["a", "b"], Some(&["X", "Y"]), source.len() - 1)
    );
}

#[test]
fn nothing_to_offer_after_the_path_or_mid_separator() {
    for source in [
        "use a::B ",
        "use a::B as ",
        "use a::B as Al",
        "use a:",
        "use a::{B} ",
        "use a::{B C",
        "use {",
    ] {
        assert_eq!(at_end(source), Some(UseContext::Nothing), "{source:?}");
    }
}

#[test]
fn not_a_use_statement() {
    for source in [
        "use",
        "struct A {\n    na",
        "use a::B\n\nst",
        "use a::{\n    B\n}\nst",
        "struct S {\n    user: u32\n    use",
        "protocol P {\n    function f",
        "import types::",
    ] {
        assert_eq!(at_end(source), None, "{source:?}");
    }
}

const MANIFEST: &str = "congregation app\nspecification_version = 1\n\ndependencies = {\n    \
    shared = {\n        path = \"../shared\"\n    }\n    \
    net = {\n        version = \"1.0.0\"\n        uri = \"https://example.test/net\"\n        commit = \"abc\"\n    }\n}\n";

/// A package with `types`, `api/common`, `api/v1/user`, a fetched `shared`
/// dependency and an unfetched `net` one, seen from `api/b.ids`.
fn package() -> Vec<SourceFile> {
    let file = |path: &str| Url::parse(&format!("file:///pkg/{path}")).unwrap();
    vec![
        SourceFile::local(file("config.idp"), MANIFEST.to_string()),
        SourceFile::local(
            file("src/types.ids"),
            "struct User {\n    id: u64\n}\n\nenum Kind {\n    A\n}\n\nerror NotFound {\n    message = \"gone\"\n}\n"
                .to_string(),
        ),
        SourceFile::local(
            file("src/api/common.ids"),
            "struct Error {\n    code: u32\n}\n\nstruct Other {\n    code: u32\n}\n".to_string(),
        ),
        SourceFile::local(file("src/api/v1/user.ids"), "struct Profile {\n    id: u64\n}\n".to_string()),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n\nstruct Gadget {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ]
}

/// `(label, detail, inserted text)` for completions at the end of `source`
/// in `pkg/src/api/b.ids`, in the order the client would show them.
fn complete(source: &str) -> Vec<(String, String, String)> {
    complete_in(&package(), "file:///pkg/src/api/b.ids", source)
}

/// Like [`complete`], for any package and any file in it.
fn complete_in(files: &[SourceFile], uri: &str, source: &str) -> Vec<(String, String, String)> {
    let uri = Url::parse(uri).unwrap();
    let mut items = get_completions_with_project(
        source,
        &uri,
        offset_to_position(source, source.len()),
        files,
    );
    items.sort_by(|a, b| {
        a.sort_text
            .as_ref()
            .unwrap_or(&a.label)
            .cmp(b.sort_text.as_ref().unwrap_or(&b.label))
    });
    items
        .into_iter()
        .map(|c| {
            let Some(CompletionTextEdit::Edit(edit)) = c.text_edit else {
                panic!("no edit on {}", c.label)
            };
            (c.label, c.detail.unwrap_or_default(), edit.new_text)
        })
        .collect()
}

fn labels(items: &[(String, String, String)]) -> Vec<&str> {
    items.iter().map(|(label, _, _)| label.as_str()).collect()
}

#[test]
fn a_path_starts_with_the_dependencies_and_the_prefixes_not_the_packages_own_schemas() {
    let items = complete("use ");
    assert_eq!(
        labels(&items),
        ["net", "shared", "package", "parent", "self", "std"],
        "the package's own schemas are reached through `package::`, not offered bare"
    );

    let find = |label: &str| items.iter().find(|(l, _, _)| l == label).unwrap();
    assert_eq!(find("shared").1, "dependency, path `../shared`");
    assert_eq!(find("net").1, "dependency, git — not fetched yet");
    assert_eq!(find("parent").1, "In a `use` path, one namespace level up.");
}

#[test]
fn the_packages_own_schemas_are_offered_under_package() {
    let items = complete("use package::");
    let find = |label: &str| items.iter().find(|(l, _, _)| l == label).unwrap();
    assert_eq!(labels(&items), ["api", "types"]);
    assert_eq!(
        find("api"),
        &("api".into(), "`api/`".into(), "api::".into()),
        "a directory goes on"
    );
    assert_eq!(
        find("types"),
        &("types".into(), "`types.ids`".into(), "types".into()),
        "a schema can end a path"
    );
}

#[test]
fn nothing_is_offered_along_a_bare_path_to_an_own_schema() {
    for source in ["use api::", "use types::", "use types::{", "use api::common::"] {
        assert!(
            complete(source).is_empty(),
            "`{source}` is `import::bare-own-schema-path`: {:?}",
            complete(source)
        );
    }
    // The same paths, written the way they're reached, are offered.
    assert!(!complete("use package::api::").is_empty());
    assert!(!complete("use package::types::").is_empty());
}

#[test]
fn a_namespace_offers_whats_under_it() {
    let items = complete("use package::api::");
    assert_eq!(
        items,
        [
            ("common".into(), "`common.ids`".into(), "common".into()),
            ("v1".into(), "`v1/`".into(), "v1::".into()),
        ]
    );
}

#[test]
fn a_schema_offers_its_declarations_then_glob_and_list() {
    let items = complete("use package::types::");
    assert_eq!(labels(&items), ["Kind", "NotFound", "User", "*", "{…}"]);
    assert_eq!(items[1].1, "error", "errors are importable too");
    assert_eq!(items[4].2, "{$0}");
}

#[test]
fn relative_paths_resolve_like_the_build_and_stay_in_the_package() {
    // From `api/b.ids`, `parent::` is `api`.
    assert_eq!(
        labels(&complete("use parent::")),
        ["common", "v1"],
        "`api` has no schema of its own to glob"
    );
    assert_eq!(
        labels(&complete("use parent::common::")),
        ["Error", "Other", "*", "{…}"]
    );
    assert_eq!(
        labels(&complete("use package::")),
        ["api", "types"],
        "not the dependencies"
    );
    assert_eq!(
        labels(&complete("use self::")),
        Vec::<&str>::new(),
        "`api::b` has nothing under it"
    );
}

/// `use parent::*` and `use parent::{A}` parse, so a bare prefix that lands
/// on a schema offers them like any other path.
#[test]
fn a_bare_prefix_on_a_schema_offers_glob_and_list() {
    let file = |path: &str| Url::parse(&format!("file:///pkg/{path}")).unwrap();
    let files = vec![
        SourceFile::local(
            file("config.idp"),
            "congregation app\nspecification_version = 1\n".to_string(),
        ),
        SourceFile::local(
            file("src/api.ids"),
            "struct Shared {\n    id: u64\n}\n".to_string(),
        ),
        SourceFile::local(
            file("src/api/child.ids"),
            "struct Child {\n    id: u64\n}\n".to_string(),
        ),
    ];
    let complete_child =
        |source: &str| complete_in(&files, "file:///pkg/src/api/other.ids", source);

    assert_eq!(
        labels(&complete_child("use parent::")),
        ["Shared", "child", "*", "{…}"]
    );
    assert_eq!(labels(&complete_child("use parent::{")), ["Shared"]);
}

#[test]
fn a_dependency_offers_its_schemas() {
    assert_eq!(
        complete("use shared::"),
        [(
            "models".into(),
            "`models.ids` (dependency `shared`)".into(),
            "models".into()
        )]
    );
    assert_eq!(
        labels(&complete("use shared::models::")),
        ["Gadget", "Thing", "*", "{…}"]
    );
    assert!(
        complete("use net::").is_empty(),
        "not fetched: nothing to list"
    );
}

#[test]
fn a_brace_list_offers_what_isnt_listed_yet() {
    assert_eq!(
        labels(&complete("use shared::models::{Thing, ")),
        ["Gadget"]
    );
    assert_eq!(
        labels(&complete("use parent::common::{\n    Other,\n    E")),
        ["Error"]
    );
}

#[test]
fn an_unknown_path_offers_nothing() {
    assert!(complete("use typse::").is_empty());
    assert!(
        complete("use parent::parent::parent::").is_empty(),
        "above the package root"
    );
}

#[test]
fn the_typed_segment_is_what_gets_replaced() {
    let source = "use shared::mo";
    let uri = Url::parse("file:///pkg/src/api/b.ids").unwrap();
    let items = get_completions_with_project(
        source,
        &uri,
        offset_to_position(source, source.len()),
        &package(),
    );
    let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit else {
        panic!()
    };
    assert_eq!(
        (edit.range.start.character, edit.range.end.character),
        (12, 14)
    );
    assert_eq!(
        items[0].command.as_ref().map(|c| c.command.as_str()),
        None,
        "`models` can end the path"
    );
}

#[test]
fn std_completes_like_a_dependency() {
    let uri = Url::parse("file:///pkg/src/api/b.ids").unwrap();
    let mut files = package();
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));
    let at = |source: &str| {
        let mut items = get_completions_with_project(
            source,
            &uri,
            offset_to_position(source, source.len()),
            &files,
        );
        items.sort_by(|a, b| {
            a.sort_text
                .as_ref()
                .unwrap_or(&a.label)
                .cmp(b.sort_text.as_ref().unwrap_or(&b.label))
        });
        items
            .into_iter()
            .map(|c| (c.label, c.detail.unwrap_or_default()))
            .collect::<Vec<_>>()
    };

    assert!(at("use ").contains(&("std".to_string(), "the standard library".to_string())));
    assert_eq!(
        at("use std::"),
        [
            ("http".to_string(), "`http.ids` (std)".to_string()),
            (
                "validators".to_string(),
                "`validators.ids` (std)".to_string()
            )
        ]
    );
    let http: Vec<String> = at("use std::http::")
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(http, ["HttpMethod", "Request", "Response", "*", "{…}"]);
}

/// A package whose modules, a dependency and its package, and std all
/// document themselves.
fn documented_package() -> Vec<SourceFile> {
    let file = |path: &str| Url::parse(&format!("file:///pkg/{path}")).unwrap();
    let mut files = vec![
        SourceFile::local(file("config.idp"), MANIFEST.to_string()),
        SourceFile::local(
            file("src/types.ids"),
            "//! The package's types.\n\n/// Someone.\nstruct User {\n    id: u64\n}\n"
                .to_string(),
        ),
        SourceFile::local(
            file("src/api/common.ids"),
            "//! Things every API schema needs.\n\nstruct Error {\n    code: u32\n}\n"
                .to_string(),
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/config.idp").unwrap(),
            "//! A shared package.\ncongregation shared\nspecification_version = 1\n"
                .to_string(),
            "shared",
            vec!["shared".to_string()],
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "//! Shared models.\n\n/// A thing.\nstruct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ];
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));
    files
}

/// `(label, documentation)` of the completions at the end of `source`.
fn documented(source: &str) -> Vec<(String, Option<String>)> {
    let uri = Url::parse("file:///pkg/src/api/b.ids").unwrap();
    let at = offset_to_position(source, source.len());
    get_completions_with_project(source, &uri, at, &documented_package())
        .into_iter()
        .map(|c| {
            let docs = c.documentation.map(|d| match d {
                Documentation::MarkupContent(m) => m.value,
                Documentation::String(s) => s,
            });
            (c.label, docs)
        })
        .collect()
}

fn docs_for(items: &[(String, Option<String>)], label: &str) -> Option<String> {
    items
        .iter()
        .find(|(l, _)| l == label)
        .unwrap_or_else(|| panic!("no {label} in {items:?}"))
        .1
        .clone()
}

#[test]
fn a_path_start_carries_each_modules_and_packages_docs() {
    let items = documented("use package::");
    assert_eq!(
        docs_for(&items, "types").as_deref(),
        Some("The package's types.")
    );
    assert_eq!(
        docs_for(&items, "api"),
        None,
        "a directory with no schema of its own"
    );
    let items = documented("use ");
    assert_eq!(
        docs_for(&items, "shared").as_deref(),
        Some("A shared package."),
        "the dependency's config.idp"
    );
    let std = docs_for(&items, "std").unwrap();
    assert!(std.starts_with("The Comline standard library."), "{std}");
}

#[test]
fn a_namespace_carries_the_docs_of_each_module_below_it() {
    let items = documented("use std::");
    assert_eq!(
        docs_for(&items, "http").as_deref(),
        Some("Types for talking HTTP: request methods, requests and responses.\n\nPlain data types: use them as fields and arguments in your own schemas.")
    );
    assert!(docs_for(&items, "validators")
        .unwrap()
        .starts_with("Validators to attach to fields"));
    assert_eq!(
        docs_for(&documented("use package::api::"), "common").as_deref(),
        Some("Things every API schema needs.")
    );
    assert_eq!(
        docs_for(&documented("use shared::"), "models").as_deref(),
        Some("Shared models.")
    );
}

#[test]
fn declarations_carry_their_docstrings() {
    let validators = documented("use std::validators::");
    let bounds = docs_for(&validators, "StringBounds").unwrap();
    assert!(
        bounds.starts_with("Checks a string's length is within a minimum and a maximum."),
        "{bounds}"
    );
    assert_eq!(
        docs_for(&documented("use shared::models::"), "Thing").as_deref(),
        Some("A thing.")
    );
    assert_eq!(
        docs_for(&documented("use package::types::{"), "User").as_deref(),
        Some("Someone."),
        "in a brace list"
    );
    assert_eq!(
        docs_for(&documented("use std::http::"), "*"),
        None,
        "glob and list have none"
    );
}
