//! Named connection sets (ComlineProject/language-server#128, core#300): core's
//! `connection::*` findings, each in the file it is about and at the name it
//! is about, and the `connections` table's in `config.idp`.

use super::*;
use crate::project::source::SourceFile;
use crate::test_support::project_diagnostics;
use lsp_types::NumberOrString;

const HEADER: &str = "congregation app\nspecification_version = 1\n";

fn manifest(extra: &str) -> SourceFile {
    SourceFile::local(
        Url::parse("file:///pkg/config.idp").unwrap(),
        format!("{HEADER}{extra}"),
    )
}

fn schema(name: &str, text: &str) -> SourceFile {
    SourceFile::local(
        Url::parse(&format!("file:///pkg/src/{name}.ids")).unwrap(),
        text.to_string(),
    )
}

const OPS: &str = "@connection = admin\nprotocol Ops {\n    function restart();\n}\n";
const HEALTH: &str =
    "@connection = [admin, public]\nprotocol Health {\n    function ping();\n}\n";

/// What `file` of the package says: each diagnostic's code, its message
/// and where it starts and ends (line, character).
fn said(
    files: &[SourceFile],
    file: &str,
) -> Vec<(String, String, (u32, u32), (u32, u32))> {
    let project = Project::new(files);
    let uri = Url::parse(&format!("file:///pkg/src/{file}.ids")).unwrap();
    let doc = project.index_of(&uri).expect("the file parses");
    project_diagnostics(&project, doc)
        .into_iter()
        .filter_map(|d| match d.code {
            Some(NumberOrString::String(code)) => Some((
                code,
                d.message,
                (d.range.start.line, d.range.start.character),
                (d.range.end.line, d.range.end.character),
            )),
            _ => None,
        })
        .collect()
}

/// Only the connection-set findings of [`said`], and the annotation-value
/// error, which is the one `@connection` shares with every annotation.
fn sets_said(
    files: &[SourceFile],
    file: &str,
) -> Vec<(String, String, (u32, u32), (u32, u32))> {
    said(files, file)
        .into_iter()
        .filter(|(code, ..)| {
            // The ones core's set checks give, not the generation
            // check's (`connection::serve`) beside them.
            const SET_CODES: [&str; 10] = [
                "connection::unassigned",
                "connection::not-on-a-connection",
                "connection::bad-set-name",
                "connection::name-taken",
                "connection::unsupported-wire",
                "connection::wire-mismatch",
                "connection::unknown-set",
                "connection::duplicate-set",
                "connection::empty-list",
                "validation::annotation-value-mismatch",
            ];
            SET_CODES.contains(&code.as_str())
        })
        .collect()
}

#[test]
fn a_package_whose_sets_are_sound_has_nothing_to_say() {
    let files = [
        manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
        schema("ops", OPS),
        schema("health", HEALTH),
    ];
    assert_eq!(sets_said(&files, "ops"), vec![]);
    assert_eq!(sets_said(&files, "health"), vec![]);
}

#[test]
fn a_package_that_never_writes_one_is_as_before() {
    let files = [
        manifest(""),
        schema("ops", "protocol Ops {\n    function restart();\n}\n"),
    ];
    assert_eq!(sets_said(&files, "ops"), vec![]);
}

#[test]
fn a_protocol_left_out_is_at_its_name_and_only_in_its_own_file() {
    let left = "protocol Left {\n    function out();\n}\n";
    let files = [
        manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
        schema("ops", OPS),
        schema("left", left),
    ];
    let found = sets_said(&files, "left");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::unassigned");
    assert_eq!((found[0].2, found[0].3), ((0, 9), (0, 13)), "on `Left`");
    assert_eq!(sets_said(&files, "ops"), vec![]);
}

#[test]
fn a_name_that_is_not_snake_case_is_underlined_where_it_is_written() {
    let ops = "@connection = Admin\nprotocol Ops {\n    function restart();\n}\n";
    let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", ops)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::bad-set-name");
    assert_eq!((found[0].2, found[0].3), ((0, 14), (0, 19)), "on `Admin`");
}

#[test]
fn a_name_in_a_list_is_underlined_at_the_name() {
    let ops = "@connection = [admin, Public]\nprotocol Ops {\n    function restart();\n}\n";
    let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", ops)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::bad-set-name");
    assert_eq!((found[0].2, found[0].3), ((0, 22), (0, 28)), "on `Public`");
}

#[test]
fn an_empty_list_and_a_repeated_name_are_each_reported() {
    let empty = "@connection = []\nprotocol Ops {\n    function restart();\n}\n";
    let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", empty)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::empty-list");

    let twice = "@connection = [admin, admin]\nprotocol Ops {\n    function restart();\n}\n";
    let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", twice)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::duplicate-set");
}

#[test]
fn a_quoted_name_is_the_annotation_value_error_and_says_to_drop_the_quotes() {
    let quoted = "@connection = \"admin\"\nprotocol Ops {\n    function restart();\n}\n";
    let files = [manifest("wire = { handshake = \"comline.handshake@2\" }\n"), schema("ops", quoted)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "validation::annotation-value-mismatch");
    assert!(found[0].1.contains("drop the quotes"), "{found:?}");
    assert_eq!((found[0].2).0, 0, "on the annotation's line");
}

#[test]
fn a_handshake_that_cannot_have_sets_is_said_with_the_part_that_is_wrong() {
    let files = [manifest("wire = { handshake = \"comline.handshake@1\" }\n"), schema("ops", OPS)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::unsupported-wire");
    assert!(found[0].1.contains("handshake `comline.handshake@1`"), "{found:?}");
    assert!(found[0].1.contains("whole_schema"), "{found:?}");
    // At the set's name.
    assert_eq!((found[0].2, found[0].3), ((0, 14), (0, 19)), "on `admin`");
}

#[test]
fn a_protocol_on_no_connection_cannot_be_in_a_set() {
    let ops = "@connection = admin\n@envelope = \"comline.call@1\"\nprotocol Ops {\n    function restart();\n}\n";
    let files = [
        manifest(
            "wire = { handshake = \"comline.handshake@2\" }\nsettings = { annotations = { envelope = { allowed = true } } }\n",
        ),
        schema("ops", ops),
    ];
    let found = sets_said(&files, "ops");
    let codes: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
    assert!(codes.contains(&"connection::not-on-a-connection"), "{found:?}");
    let on_none = found
        .iter()
        .find(|f| f.0 == "connection::not-on-a-connection")
        .unwrap();
    assert_eq!((on_none.2, on_none.3), ((2, 9), (2, 12)), "on `Ops`");
}

#[test]
fn a_set_named_like_a_schema_of_the_package_is_name_taken() {
    let files = [
        manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
        schema("ops", "@connection = shop\nprotocol Ops {\n    function restart();\n}\n"),
        schema("shop_connection", "struct Item {\n    id: u32\n}\n"),
    ];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::name-taken");
    assert!(found[0].1.contains("the schema `shop_connection`"), "{found:?}");
}

#[test]
fn a_member_that_disagrees_with_its_sets_handshake_is_a_mismatch_at_the_protocol() {
    // `exchange` is on the wire, so both ends must agree on it.
    let ops = "@connection = admin\n\
               @handshake = { name = \"comline.handshake@2\", exchange = \"symmetric\" }\n\
               protocol Ops {\n    function restart();\n}\n";
    let config = "wire = { handshake = { name = \"comline.handshake@2\" exchange = \"offer\" } }\n";
    let files = [manifest(config), schema("ops", ops)];
    let found = sets_said(&files, "ops");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::wire-mismatch");
    assert_eq!((found[0].2, found[0].3), ((2, 9), (2, 12)), "on `Ops`");
}

#[test]
fn a_file_that_does_not_parse_silences_the_package_not_the_others() {
    // `ops` is mid-edit, so what it holds of `@connection` is unknown: no
    // finding about the sets may be made on what the others show.
    let broken = "@connection = admin\nprotocol Ops {\n    function restart(\n";
    let files = [
        manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
        schema("ops", broken),
        schema("left", "protocol Left {\n    function out();\n}\n"),
    ];
    assert_eq!(sets_said(&files, "left"), vec![]);
}

#[test]
fn a_dependency_is_not_judged_by_this_packages_sets() {
    let dependency = SourceFile::of_dependency(
        Url::parse("file:///shared/src/models.ids").unwrap(),
        "protocol Shared {\n    function ping();\n}\n".to_string(),
        "shared",
        vec!["shared".to_string(), "models".to_string()],
    );
    let files = [
        manifest("wire = { handshake = \"comline.handshake@2\" }\n"),
        schema("ops", OPS),
        dependency,
    ];
    let project = Project::new(&files);
    let doc = project
        .docs
        .iter()
        .position(|d| d.dependency.is_some())
        .expect("the dependency parses");
    assert_eq!(
        project_diagnostics(&project, doc)
            .into_iter()
            .filter(|d| matches!(&d.code, Some(NumberOrString::String(c)) if c.starts_with("connection::") && c != "connection::serve"))
            .count(),
        0
    );
}

#[test]
fn a_forbidden_annotation_is_the_settings_error() {
    let config = "wire = { handshake = \"comline.handshake@2\" }\n\
                  settings = { annotations = { connection = { allowed = false } } }\n";
    let files = [manifest(config), schema("ops", OPS)];
    let found = said(&files, "ops");
    assert!(
        found
            .iter()
            .any(|(code, message, ..)| code == "settings::forbidden" && message.contains("connection")),
        "{found:?}"
    );
}

/// The findings about `config.idp`: an entry of the table for a set that
/// no protocol is in, at its name.
#[test]
fn a_table_entry_for_a_set_nobody_is_in_is_reported_in_the_manifest() {
    let config = "wire = { handshake = \"comline.handshake@2\" }\nconnections = {\n    reports = { wire = { envelope = \"comline.call@3\" } }\n}\n";
    let files = [manifest(config), schema("ops", OPS)];
    let project = Project::new(&files);
    let text = format!("{HEADER}{config}");
    let found = manifest_diagnostics_of(&project, &text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "connection::unknown-set");
    let at = text.find("reports").unwrap();
    assert_eq!(
        found[0].1,
        crate::text::byte_range_to_lsp_range(&text, at, at + "reports".len()),
        "on the entry's name"
    );
}

#[test]
fn a_table_entry_for_a_set_that_is_used_is_fine() {
    let config = "wire = { handshake = \"comline.handshake@2\" }\nconnections = {\n    admin = { wire = { envelope = \"comline.call@3\" } }\n}\n";
    let files = [manifest(config), schema("ops", OPS)];
    let project = Project::new(&files);
    let text = format!("{HEADER}{config}");
    assert_eq!(manifest_diagnostics_of(&project, &text), vec![]);
    assert_eq!(sets_said(&files, "ops"), vec![]);
}

fn manifest_diagnostics_of(
    project: &Project,
    text: &str,
) -> Vec<(String, lsp_types::Range)> {
    crate::project::connections::manifest_diagnostics(project, text)
        .into_iter()
        .filter_map(|d| match d.code {
            Some(NumberOrString::String(code)) => Some((code, d.range)),
            _ => None,
        })
        .collect()
}
