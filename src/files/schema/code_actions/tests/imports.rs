//! Quick fixes for a name with no `use`, and for a `use` that doesn't resolve.

use super::*;
use lsp_types::{CodeActionContext, Position, TextDocumentIdentifier};

fn params(uri: &Url, range: Range) -> CodeActionParams {
    CodeActionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        range,
        context: CodeActionContext {
            diagnostics: vec![],
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    }
}

fn titles_and_edits(actions: Vec<CodeActionOrCommand>) -> Vec<(String, String, u32)> {
    actions
        .into_iter()
        .map(|a| match a {
            CodeActionOrCommand::CodeAction(a) => {
                let edit = a
                    .edit
                    .unwrap()
                    .changes
                    .unwrap()
                    .into_values()
                    .next()
                    .unwrap()
                    .remove(0);
                (a.title, edit.new_text, edit.range.start.line)
            }
            other => panic!("expected a code action, got {other:?}"),
        })
        .collect()
}

#[test]
fn nothing_to_fix_in_a_file_on_its_own() {
    let source = "struct User {}";
    let uri = Url::parse("file:///test.ids").unwrap();
    let params = params(&uri, Range::default());
    let actions = get_code_actions_with_project::<(Url, String)>(source, &uri, &params, &[]);
    assert!(actions.is_empty());
}

#[test]
fn a_missing_import_gets_an_add_use_fix() {
    let chat = "use package::other::Thing\n\nstruct S {\n    m: Message\n}\n";
    let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [(
        Url::parse("file:///pkg/src/types.ids").unwrap(),
        "struct Message {\n    t: string\n}\n".to_string(),
    )];

    let cursor = Range::new(Position::new(3, 9), Position::new(3, 9));
    let actions =
        get_code_actions_with_project(chat, &chat_uri, &params(&chat_uri, cursor), &others);
    assert_eq!(
        titles_and_edits(actions),
        vec![(
            "Add `use package::types::Message`".to_string(),
            "use package::types::Message\n".to_string(),
            1
        )]
    );
}

#[test]
fn a_missing_validator_import_gets_an_add_use_fix() {
    let api = "@validators = [StringBounds()]\ntype FixedNum = string\n";
    let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
    let mut files = vec![crate::project::source::SourceFile::local(
        api_uri.clone(),
        api.to_string(),
    )];
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));

    let cursor = Range::new(Position::new(0, 18), Position::new(0, 18));
    let actions =
        get_code_actions_with_project(api, &api_uri, &params(&api_uri, cursor), &files);
    assert_eq!(
        titles_and_edits(actions),
        vec![(
            "Add `use std::validators::StringBounds`".to_string(),
            "use std::validators::StringBounds\n\n".to_string(),
            0
        )]
    );
}

#[test]
fn a_bare_validator_name_gets_the_same_fix() {
    let api = "@validators = [StringBounds]\ntype FixedNum = string\n";
    let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
    let mut files = vec![crate::project::source::SourceFile::local(
        api_uri.clone(),
        api.to_string(),
    )];
    files.extend(crate::project::stdlib::files(
        &crate::project::stdlib::root(),
    ));

    let cursor = Range::new(Position::new(0, 18), Position::new(0, 18));
    let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
        api,
        &api_uri,
        &params(&api_uri, cursor),
        &files,
    ))
    .into_iter()
    .map(|(t, _, _)| t)
    .collect();
    assert_eq!(titles, ["Add `use std::validators::StringBounds`"]);
}

/// Since core#298 a validator can be written by its path too, so a `use` of
/// its schema leaves two ways to reach it, as for a type.
#[test]
fn a_validator_can_be_written_through_the_namespace_a_use_brought_in() {
    let api = "use package::rules\n\n@validators = [Short()]\ntype Name = string\n";
    let api_uri = Url::parse("file:///pkg/src/api.ids").unwrap();
    let others = [(
        Url::parse("file:///pkg/src/rules.ids").unwrap(),
        "validator Short for string {\n    validate {\n        \
         assert(value.length < 9, f\"{value.name}\")\n    }\n}\n"
            .to_string(),
    )];

    let cursor = Range::new(Position::new(2, 17), Position::new(2, 17));
    let actions =
        get_code_actions_with_project(api, &api_uri, &params(&api_uri, cursor), &others);
    assert_eq!(
        titles_and_edits(actions),
        vec![
            (
                "Add `use package::rules::Short`".to_string(),
                "use package::rules::Short\n".to_string(),
                1
            ),
            (
                "Write `rules::Short`".to_string(),
                "rules::Short".to_string(),
                2
            ),
        ]
    );
}

/// Core's error carries a fix where one schema declares the name; with
/// several, there is one for each.
#[test]
fn every_kind_of_name_gets_a_fix_for_each_schema_that_declares_it() {
    let declared = "struct User {\n    id: u64\n}\n\nconst LIMIT: u32 = 4\n\n\
                    error Failed {\n    message = \"no\"\n}\n\n\
                    validator Short for string {\n    validate {\n        \
                    assert(value.length < 9, \"x\")\n    }\n}\n\nconst First: u32 = 1\n";
    let others = ["a", "b"].map(|file| {
        let uri = Url::parse(&format!("file:///pkg/src/{file}.ids")).unwrap();
        (uri, declared.to_string())
    });
    let uri = Url::parse("file:///pkg/src/api.ids").unwrap();
    for (name, source) in [
        ("User", "struct S {\n    u: User\n}\n"),
        ("LIMIT", "const MINE: u32 = LIMIT\n"),
        ("LIMIT", "struct S {\n    name: char[max LIMIT]\n}\n"),
        (
            "Failed",
            "protocol P {\n    function get() -> u64 ! Failed;\n}\n",
        ),
        ("Short", "@validators = [Short()]\ntype Name = string\n"),
    ] {
        let at = crate::text::byte_range_to_lsp_range(
            source,
            source.find(name).unwrap(),
            source.find(name).unwrap(),
        );
        let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
            source,
            &uri,
            &params(&uri, at),
            &others,
        ))
        .into_iter()
        .map(|(title, _, _)| title)
        .collect();
        assert_eq!(
            titles,
            ["a", "b"].map(|file| format!("Add `use package::{file}::{name}`")),
            "{source}"
        );
    }

    // An enum's variant is no constant's name, whatever is called that.
    let source = "enum Kind {\n    First\n}\n\nstruct S {\n    kind: Kind = First\n}\n";
    let at = source.rfind("First").unwrap();
    let at = crate::text::byte_range_to_lsp_range(source, at, at);
    let actions = get_code_actions_with_project(source, &uri, &params(&uri, at), &others);
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn no_fix_away_from_the_missing_name() {
    let chat = "struct S {\n    m: Message\n    n: bool\n}\n";
    let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [(
        Url::parse("file:///pkg/src/types.ids").unwrap(),
        "struct Message {\n    t: string\n}\n".to_string(),
    )];

    let elsewhere = Range::new(Position::new(2, 4), Position::new(2, 5));
    assert!(get_code_actions_with_project(
        chat,
        &chat_uri,
        &params(&chat_uri, elsewhere),
        &others
    )
    .is_empty());
}

#[test]
fn one_fix_per_file_declaring_the_name() {
    let chat = "struct S {\n    m: Message\n}\n";
    let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = [
        (
            Url::parse("file:///pkg/src/types.ids").unwrap(),
            "struct Message {\n    t: string\n}\n".to_string(),
        ),
        (
            Url::parse("file:///pkg/src/legacy.ids").unwrap(),
            "struct Message {\n    o: bool\n}\n".to_string(),
        ),
    ];

    let cursor = Range::new(Position::new(1, 8), Position::new(1, 8));
    let titles: Vec<String> = titles_and_edits(get_code_actions_with_project(
        chat,
        &chat_uri,
        &params(&chat_uri, cursor),
        &others,
    ))
    .into_iter()
    .map(|(t, _, _)| t)
    .collect();
    assert_eq!(
        titles,
        vec!["Add `use package::types::Message`", "Add `use package::legacy::Message`"]
    );
}

fn package_with_dependency(active_uri: &str) -> Vec<crate::project::source::SourceFile> {
    use crate::project::source::SourceFile;
    let _ = active_uri;
    vec![
        SourceFile::local(
            Url::parse("file:///pkg/config.idp").unwrap(),
            "congregation app\nspecification_version = 1\n\ndependencies = {\n    shared = {\n        path = \"../shared\"\n    }\n}\n".to_string(),
        ),
        SourceFile::local(Url::parse("file:///pkg/src/types.ids").unwrap(), "struct User {\n    id: u64\n}\n".to_string()),
        SourceFile::of_dependency(
            Url::parse("file:///shared/src/models.ids").unwrap(),
            "/// A shared thing\nstruct Thing {\n    id: u64\n}\n".to_string(),
            "shared",
            vec!["shared".to_string(), "models".to_string()],
        ),
    ]
}

#[test]
fn an_unresolved_import_with_a_suggestion_gets_a_change_fix() {
    let chat = "use typse::User\n\nstruct S {\n    u: User\n}\n";
    let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
    let others = package_with_dependency("file:///pkg/src/chat.ids");

    let cursor = Range::new(Position::new(0, 6), Position::new(0, 6));
    let actions =
        get_code_actions_with_project(chat, &chat_uri, &params(&chat_uri, cursor), &others);
    assert_eq!(
        titles_and_edits(actions),
        vec![(
            "Change `typse` to `package::types`".to_string(),
            "package::types".to_string(),
            0
        )]
    );
}
