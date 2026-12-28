//! Qualified references follow the Rust model (ComlineProject/language-server#124,
//! core#290): a name in scope is a declaration, what a `use` brings in or a
//! root; a whole-namespace `use` brings in only its own name; a full path from
//! a root needs no `use`. What the rule refuses is core's own error, with core's
//! fix, which `fix_actions` offers as a quick fix.

use super::*;
use crate::core_diagnostics::FIX_DATA;
use crate::project::source::SourceFile;
use crate::test_support::project_diagnostics;
use lsp_types::{NumberOrString, TextEdit};

const MANIFEST: &str = "congregation pkg\nspecification_version = 1\n\n\
    dependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n";

fn local(path: &str, text: &str) -> SourceFile {
    SourceFile::local(
        Url::parse(&format!("file:///pkg/{path}")).unwrap(),
        text.to_string(),
    )
}

/// The package: manifest, `types` (`User`, `Kind`), the directory
/// `billing` (`api` with `Invoice`), `presets` (the `settings` `Quiet`), a
/// `shared` dependency, and the file under test, `src/chat.ids`, first after
/// the manifest.
fn package(chat: &str) -> Vec<SourceFile> {
    vec![
        local("config.idp", MANIFEST),
        local("src/chat.ids", chat),
        local(
            "src/types.ids",
            "struct User {\n    id: u64\n}\n\nenum Kind {\n    A\n}\n",
        ),
        local(
            "src/presets.ids",
            "settings Quiet {\n    validators.allowed = true\n}\n",
        ),
        local(
            "src/billing/api.ids",
            "struct Invoice {\n    id: u64\n}\n",
        ),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "struct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ]
}

fn of_chat(chat: &str) -> Vec<Diagnostic> {
    let files = package(chat);
    let project = Project::new(&files);
    let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
    project_diagnostics(&project, doc)
}

fn codes(found: &[Diagnostic]) -> Vec<String> {
    found
        .iter()
        .filter_map(|d| match &d.code {
            Some(NumberOrString::String(code)) => Some(code.clone()),
            _ => None,
        })
        .collect()
}

/// `source` with the diagnostic's quick fix applied.
fn fixed(source: &str, d: &Diagnostic) -> String {
    let fix = &d.data.as_ref().expect("a fix")[FIX_DATA];
    let mut edits: Vec<TextEdit> = serde_json::from_value(fix["edits"].clone()).unwrap();
    edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
    edits.iter().fold(source.to_string(), |text, edit| {
        crate::test_support::apply_edit(&text, edit)
    })
}

fn title(d: &Diagnostic) -> String {
    d.data.as_ref().expect("a fix")[FIX_DATA]["title"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Every kind of name a schema can write of another, each as `q` and the
/// name.
fn using(q: &str) -> String {
    format!(
        "const N: u32 = {q}LIMIT\n\n\
         type Mine = {q}User\n\n\
         struct S {{\n    \
             @validators = [{q}Short(min = 1)]\n    \
             name: char[max {q}LIMIT]\n    \
             @validators = [std::validators::StringBounds(min_chars = {q}LIMIT)]\n    \
             title: {q}Title\n    \
             count: {q}Count = 5\n    \
             kind: {q}Kind = First\n    \
             users: {q}User[max {q}LIMIT]\n\
         }}\n\n\
         protocol P {{\n    function get({q}User) -> {q}User ! {q}Failed;\n}}\n"
    )
}

/// A schema that doesn't parse right now, or whose dependency isn't
/// fetched, may declare any name: nothing is wrong with one it is asked
/// for, however a `use` brings it in.
#[test]
fn names_of_a_schema_that_can_t_be_read_get_the_benefit_of_the_doubt() {
    const READABLE: &str = "struct User {\n    id: u64\n}\n\nconst LIMIT: u32 = 20\n\n\
        error Failed {\n    message = \"no\"\n}\n\n\
        validator Short for string {\n    min: u32\n    validate {\n        \
        assert(value.length >= params.min, \"x\")\n    }\n}\n\n\
        type Title = char[max 40]\ntype Count = u32\n\nenum Kind {\n    First\n}\n";
    const NAMES: [&str; 7] = ["User", "LIMIT", "Failed", "Short", "Title", "Count", "Kind"];

    let shown = |path: &str, other: Option<&str>, chat: &str| {
        let mut files = vec![
            local(
                "config.idp",
                "congregation pkg\nspecification_version = 1\n\n\
                 dependencies = {\n    far = {\n        version = \"1.0.0\"\n        \
                 uri = \"https://example.test/far\"\n        commit = \"abc\"\n    }\n}\n",
            ),
            local("src/chat.ids", chat),
        ];
        files.extend(other.map(|text| local("src/other.ids", text)));
        files.extend(crate::project::stdlib::files(
            &crate::project::stdlib::root(),
        ));
        let project = Project::new(&files);
        let doc = project.index_of(&files[1].uri).expect("chat.ids parses");
        let mut found = project_diagnostics(&project, doc);
        // That it isn't fetched is said of the `use`.
        found.retain(|d| d.severity != Some(DiagnosticSeverity::INFORMATION));
        assert!(found.is_empty(), "{path}, {other:?}\n{chat}\n{found:?}");
    };
    for (path, other) in [
        ("package::other", Some(READABLE)),
        (
            "package::other",
            Some("struct User {\n    id: u64\n\nconst LIMIT: u32 =\n"),
        ),
        ("far::other", None),
    ] {
        let each = |alias: &dyn Fn(&str) -> String| -> String {
            let lines = NAMES.map(|name| format!("use {path}::{name}{}\n", alias(name)));
            lines.concat()
        };
        let list = NAMES.join(", ");
        for (uses, q) in [
            (format!("use {path}\n"), "other::"),
            (format!("use {path} as o\n"), "o::"),
            (format!("use {path}::*\n"), ""),
            (format!("use {path}::{{{list}}}\n"), ""),
            (each(&|_| String::new()), ""),
            (each(&|name| format!(" as My{name}")), "My"),
            (String::new(), &*format!("{path}::")),
        ] {
            shown(path, other, &format!("{uses}\n{}", using(q)));
        }
    }
}

/// The scope rule says what is wrong with a name that isn't in scope, and
/// validation what is wrong with one that is: never both.
#[test]
fn a_throw_of_what_is_no_error_is_reported_once() {
    for (uses, thrown, code) in [
        ("", "Nope", "reference::not-in-scope"),
        ("", "nope::Failed", "reference::qualifier-not-in-scope"),
        ("use package::types\n\n", "types::Nope", "reference::not-in-scope"),
        ("use package::types\n\n", "types::User", "validation::throw-not-an-error"),
        ("use package::presets::Quiet\n\n", "Quiet", "validation::unresolved-throw"),
    ] {
        let found = of_chat(&format!(
            "{uses}protocol P {{\n    function get() -> u64 ! {thrown};\n}}\n"
        ));
        assert_eq!(codes(&found), vec![code], "{thrown}: {found:?}");
    }
}

#[test]
fn the_codes_are_the_ones_core_exports() {
    use comline_core::schema::ir::compiler::references::{
        DEFINED_TWICE, NOT_IN_SCOPE, QUALIFIER_NOT_IN_SCOPE,
    };
    assert_eq!(NOT_IN_SCOPE.id, "reference::not-in-scope");
    assert_eq!(QUALIFIER_NOT_IN_SCOPE.id, "reference::qualifier-not-in-scope");
    assert_eq!(DEFINED_TWICE.id, "reference::defined-twice");
}

#[test]
fn a_full_path_from_a_root_needs_no_use() {
    for chat in [
        "struct S {\n    u: package::types::User\n}\n",
        "struct S {\n    i: package::billing::api::Invoice\n}\n",
        "struct S {\n    t: shared::models::Thing\n}\n",
    ] {
        let found = of_chat(chat);
        assert!(found.is_empty(), "{chat}: {found:#?}");
    }
}

#[test]
fn a_full_path_into_std_needs_no_use() {
    let mut files = package("struct S {\n    r: std::http::Request\n}\n");
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));
    let project = Project::new(&files);
    let found = project_diagnostics(&project, project.index_of(&files[1].uri).unwrap());
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn a_path_goes_down_from_a_name_in_scope_and_through_an_alias() {
    for chat in [
        "use package::types\n\nstruct S {\n    u: types::User\n}\n",
        "use package::billing\n\nstruct S {\n    i: billing::api::Invoice\n}\n",
        "use package::billing::api\n\nstruct S {\n    i: api::Invoice\n}\n",
        "use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n",
        "use package::types::User\n\nstruct S {\n    u: User\n}\n",
        "use package::types::*\n\nstruct S {\n    u: User\n    k: Kind\n}\n",
        "use shared\n\nstruct S {\n    t: shared::models::Thing\n}\n",
    ] {
        let found = of_chat(chat);
        assert!(found.is_empty(), "{chat}: {found:#?}");
    }
}

#[test]
fn a_bare_name_after_only_a_whole_namespace_use_is_not_in_scope() {
    let chat = "use package::types\n\nstruct S {\n    u: User\n}\n";
    let found = of_chat(chat);
    assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
    assert_eq!(
        found[0].message,
        "'User' is not in scope — 'User' is declared in `package::types`: add \
         `use package::types::User`, or write `types::User`"
    );
    assert_eq!(title(&found[0]), "Add `use package::types::User`");
}

#[test]
fn a_qualified_name_after_an_item_use_is_refused_and_the_fix_writes_the_bare_name() {
    let chat = "use package::types::User\n\nstruct S {\n    u: types::User\n}\n";
    let found = of_chat(chat);
    assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
    assert_eq!(found[0].severity, Some(DiagnosticSeverity::ERROR));
    assert!(found[0].message.starts_with("'types' is not in scope, in `types::User`"));
    assert_eq!(title(&found[0]), "Write `User`");
    let repaired = fixed(chat, &found[0]);
    assert_eq!(
        repaired,
        "use package::types::User\n\nstruct S {\n    u: User\n}\n"
    );
    assert!(of_chat(&repaired).is_empty());
}

#[test]
fn after_an_alias_the_namespace_s_own_name_is_refused() {
    let chat = "use package::types as t\n\nstruct S {\n    u: types::User\n    v: t::User\n}\n";
    let found = of_chat(chat);
    assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
    assert_eq!(title(&found[0]), "Write `t::User`");
    let repaired = fixed(chat, &found[0]);
    assert!(of_chat(&repaired).is_empty(), "{repaired}");
}

#[test]
fn a_qualifier_that_matches_nothing_is_refused_without_a_fix() {
    let found = of_chat("struct S {\n    u: nothing::User\n}\n");
    assert_eq!(codes(&found), ["reference::qualifier-not-in-scope"], "{found:#?}");
    assert!(found[0].data.is_none(), "nothing declares it: {found:#?}");
}

#[test]
fn a_name_declared_nowhere_is_not_in_scope_and_not_also_an_unknown_type() {
    let found = of_chat("struct S {\n    u: Nope\n}\n");
    assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
    assert!(found[0].message.starts_with("'Nope' is not in scope"), "{found:#?}");
    assert!(found[0].data.is_none(), "no fix where nothing declares it");
}

#[test]
fn a_namespace_is_no_type() {
    let found = of_chat("use package::types\n\nstruct S {\n    u: types\n}\n");
    assert_eq!(codes(&found), ["reference::not-in-scope"], "{found:#?}");
    assert!(
        found[0].message.starts_with("'types' is a namespace, not a type"),
        "{found:#?}"
    );
}

#[test]
fn a_name_defined_twice_is_refused_and_the_fix_imports_it_under_an_alias() {
    let chat = "use package::types::User\n\nstruct User {\n    id: u64\n}\n";
    let found = of_chat(chat);
    assert_eq!(codes(&found), ["reference::defined-twice"], "{found:#?}");
    assert_eq!(title(&found[0]), "Import `User` as `TypesUser`");
    let repaired = fixed(chat, &found[0]);
    assert_eq!(
        repaired,
        "use package::types::User as TypesUser\n\nstruct User {\n    id: u64\n}\n"
    );
    assert!(of_chat(&repaired).is_empty(), "{repaired}");

    // Two `use`s that bring in the same name.
    let found = of_chat("use package::types::User\nuse shared::models::Thing as User\n");
    assert_eq!(codes(&found), ["reference::defined-twice"], "{found:#?}");
}

#[test]
fn a_full_path_is_judged_like_a_written_name() {
    // A path into a schema that doesn't declare the name is unknown, as
    // any other name nothing declares.
    let found = of_chat("struct S {\n    u: package::types::Nope\n}\n");
    assert_eq!(codes(&found).len(), 1, "{found:#?}");
}
