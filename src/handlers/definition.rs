// Definition handler - provides go-to-definition functionality

use crate::analysis::modules;
use crate::analysis::project::Project;
use crate::analysis::source::ProjectSource;
use crate::util::position_to_offset;
use lsp_types::{GotoDefinitionResponse, Location, Position, Range, Url};

/// Find the definition of a symbol at a position, considering only this file.
pub fn find_definition(
    source: &str,
    uri: &Url,
    position: Position,
) -> Option<GotoDefinitionResponse> {
    find_definition_with_project::<(Url, String)>(source, uri, position, &[])
}

/// Find the definition of a symbol at a position, also searching
/// `other_files` (every other file in the project, as `(uri, source)`
/// pairs) when it isn't declared in this file. See [`Project::resolve`]
/// for the lookup order (local, then `use`-scoped, then a flat fallback) -
/// shared with find-references and rename, so the three always agree.
///
/// A path segment that names a module rather than a declaration (`std` or
/// `validators` in `use std::validators::StringBounds`) is checked first,
/// jumping to that module's own schema file instead - the same detection
/// hover uses, via [`modules::path_module_at`], so the two always agree on
/// which positions are "a module" versus "a declaration". A dependency's
/// file (std included) comes back with its own URI unchanged
/// (`comline-std:/validators.ids`); the client opens it read-only because
/// nothing it asks the server for can be saved back anywhere, not because
/// of any flag set here.
pub fn find_definition_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    position: Position,
    other_files: &[S],
) -> Option<GotoDefinitionResponse> {
    let offset = position_to_offset(source, position)?;
    let project = Project::with_active(uri, source, other_files);

    if let Some(location) = module_definition(source, uri, offset, &project) {
        return Some(GotoDefinitionResponse::Scalar(location));
    }

    let active = project.index_of(uri)?;
    let target = project.target_at_cursor(active, source, offset)?;

    project
        .declaration(&target)
        .map(GotoDefinitionResponse::Scalar)
}

/// The definition of a module path segment at `offset`: the start of its
/// own schema file, if it has one. `None` for a pure grouping namespace (a
/// directory with no schema of its own, or a dependency's package root) -
/// there's no single file to open for one of those, only a listing (what
/// hover already shows).
fn module_definition(source: &str, uri: &Url, offset: usize, project: &Project) -> Option<Location> {
    let (namespace, _) = modules::path_module_at(source, uri, offset, project)?;
    let doc = project.docs.iter().find(|d| d.namespace == namespace)?;
    Some(Location {
        uri: doc.uri.clone(),
        range: Range::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_type_reference_goes_to_the_declaration_not_a_settings_preset() {
        // Keyed by name, a `Target` could not tell the two apart, so this
        // jumped to whichever the symbol table had kept - the settings
        // block, since it is declared last.
        let source = "struct Test {\n    a: string\n}\n\n\
                      settings Test {\n    validators.allowed = true\n}\n\n\
                      struct Holder {\n    t: Test\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let offset = source.find("t: Test").unwrap() + "t: ".len();
        let position = crate::util::offset_to_position(source, offset);

        let Some(GotoDefinitionResponse::Scalar(location)) =
            find_definition(source, &uri, position)
        else {
            panic!("a type reference should resolve");
        };
        assert_eq!(location.range.start.line, 0, "the struct, on line 0");
    }

    #[test]
    fn test_goto_definition_struct() {
        let source = r#"
struct User {
    name: string
}

struct Request {
    user: User
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();

        // Click on "User" in "user: User" (line 6, around column 11)
        let position = Position::new(6, 11);

        let result = find_definition(source, &uri, position);
        assert!(result.is_some());

        if let Some(GotoDefinitionResponse::Scalar(location)) = result {
            // Should point to the User struct definition on line 1
            assert_eq!(location.range.start.line, 1);
        }
    }

    #[test]
    fn test_goto_definition_enum() {
        let source = r#"
enum Status {
    Active
    Inactive
}

struct Task {
    status: Status
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();

        // Click on "Status" in "status: Status"
        let position = Position::new(7, 13);

        let result = find_definition(source, &uri, position);
        assert!(result.is_some());
    }

    #[test]
    fn test_goto_definition_on_declaration() {
        let source = r#"
struct User {
    name: string
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();

        // Click on "User" in the declaration itself
        let position = Position::new(1, 8);

        let result = find_definition(source, &uri, position);
        assert!(
            result.is_some(),
            "Should return definition even when clicking on declaration itself"
        );
    }

    #[test]
    fn test_goto_definition_not_found() {
        let source = r#"
struct User {
    name: string
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();

        // Click on "string" (primitive type - no definition)
        let position = Position::new(2, 11);

        let result = find_definition(source, &uri, position);
        // Should return None for primitive types
        assert!(result.is_none());
    }

    #[test]
    fn a_word_after_a_character_of_several_bytes_goes_to_its_declaration() {
        // Its start was looked for a byte at a time, into the middle of the
        // `—`, which panicked.
        let source = "// see —User\nstruct User {\n    id: u64\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();

        let location = scalar(find_definition(source, &uri, Position::new(0, 8)));
        assert_eq!(location.range.start, Position::new(1, 7));
    }

    #[test]
    fn a_file_with_crlf_line_ends_has_its_definitions_where_they_are() {
        let source = "struct User {\r\n    id: u64\r\n}\r\n\r\nstruct S {\r\n    u: User\r\n}\r\n";
        let uri = Url::parse("file:///test.ids").unwrap();

        let location = scalar(find_definition(source, &uri, Position::new(5, 8)));
        assert_eq!(location.range.start, Position::new(0, 7));
        assert_eq!(location.range.end, Position::new(0, 11));
    }

    fn scalar(result: Option<GotoDefinitionResponse>) -> lsp_types::Location {
        match result.expect("should resolve a definition") {
            GotoDefinitionResponse::Scalar(location) => location,
            other => panic!("expected a scalar location, got {other:?}"),
        }
    }

    #[test]
    fn test_goto_definition_in_another_file_via_use() {
        let chat_source =
            "use package::types::Message\n\nprotocol Chat {\n    function send() -> Message;\n}\n";
        let types_source = "struct Message {\n    text: string\n}\n";

        let chat_uri = Url::parse("file:///chat.ids").unwrap();
        let types_uri = Url::parse("file:///types.ids").unwrap();

        // "Message" in the return-type position
        let location = scalar(find_definition_with_project(
            chat_source,
            &chat_uri,
            Position::new(3, 24),
            &[(types_uri.clone(), types_source.to_string())],
        ));

        assert_eq!(location.uri, types_uri);
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn test_goto_definition_two_siblings_same_name_picks_the_imported_one() {
        let active_source = "use package::b::Message\n\nprotocol P {\n    function f() -> Message;\n}\n";
        let a_source = "struct Message {\n    from_a: bool\n}\n";
        let b_source = "struct Message {\n    from_b: bool\n}\n";

        let active_uri = Url::parse("file:///active.ids").unwrap();
        let a_uri = Url::parse("file:///a.ids").unwrap();
        let b_uri = Url::parse("file:///b.ids").unwrap();

        // `a.ids` comes first - a flat scan would pick it
        let location = scalar(find_definition_with_project(
            active_source,
            &active_uri,
            Position::new(3, 20),
            &[
                (a_uri, a_source.to_string()),
                (b_uri.clone(), b_source.to_string()),
            ],
        ));

        assert_eq!(location.uri, b_uri);
    }

    #[test]
    fn test_goto_definition_through_an_as_alias() {
        let active_source =
            "use package::types::Message as Msg\n\nprotocol P {\n    function f() -> Msg;\n}\n";
        let types_source =
            "struct Other {\n    x: bool\n}\n\nstruct Message {\n    text: string\n}\n";

        let active_uri = Url::parse("file:///active.ids").unwrap();
        let types_uri = Url::parse("file:///types.ids").unwrap();

        let location = scalar(find_definition_with_project(
            active_source,
            &active_uri,
            Position::new(3, 21),
            &[(types_uri.clone(), types_source.to_string())],
        ));

        assert_eq!(location.uri, types_uri);
        assert_eq!(
            location.range.start.line, 4,
            "should land on `Message`, not `Other`"
        );
    }

    #[test]
    fn test_goto_definition_from_the_use_line_itself() {
        let active_source = "use package::types::Message\n\nstruct S {\n    m: Message\n}\n";
        let types_source = "struct Message {\n    text: string\n}\n";

        let active_uri = Url::parse("file:///active.ids").unwrap();
        let types_uri = Url::parse("file:///types.ids").unwrap();

        // "Message" in `use package::types::Message`
        let location = scalar(find_definition_with_project(
            active_source,
            &active_uri,
            Position::new(0, 22),
            &[(types_uri.clone(), types_source.to_string())],
        ));

        assert_eq!(location.uri, types_uri);
    }

    #[test]
    fn test_goto_definition_does_not_reach_an_unimported_sibling() {
        // No `use` at all: `Message` is unknown here, whatever another file
        // declares - there is nothing to jump to.
        let active_source = "struct S {\n    m: Message\n}\n";
        let types_source = "struct Message {\n    text: string\n}\n";

        let active_uri = Url::parse("file:///active.ids").unwrap();
        let types_uri = Url::parse("file:///types.ids").unwrap();

        let definition = find_definition_with_project(
            active_source,
            &active_uri,
            Position::new(1, 8),
            &[(types_uri, types_source.to_string())],
        );

        assert!(definition.is_none(), "got: {definition:?}");
    }

    #[test]
    fn test_goto_definition_prefers_a_local_declaration() {
        let active_source = "use package::types::Message\n\nstruct Message {\n    local: bool\n}\n\nstruct S {\n    m: Message\n}\n";
        let types_source = "struct Message {\n    text: string\n}\n";

        let active_uri = Url::parse("file:///active.ids").unwrap();
        let types_uri = Url::parse("file:///types.ids").unwrap();

        let location = scalar(find_definition_with_project(
            active_source,
            &active_uri,
            Position::new(7, 8),
            &[(types_uri, types_source.to_string())],
        ));

        assert_eq!(location.uri, active_uri);
    }

    fn package_with_dependency(active_uri: &str) -> Vec<crate::analysis::source::SourceFile> {
        use crate::analysis::source::SourceFile;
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
    fn test_goto_definition_into_a_dependency() {
        let chat = "use shared::models::Thing\n\nstruct S {\n    t: Thing\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = package_with_dependency("file:///pkg/src/chat.ids");

        let location = scalar(find_definition_with_project(
            chat,
            &chat_uri,
            Position::new(3, 8),
            &others,
        ));
        assert_eq!(location.uri.as_str(), "file:///shared/src/models.ids");
        assert_eq!(location.range.start.line, 1);
    }

    // ---- go-to-definition on a module path segment ----

    fn local(path: &str, text: &str) -> crate::analysis::source::SourceFile {
        crate::analysis::source::SourceFile::local(
            Url::parse(&format!("file:///pkg/{path}")).unwrap(),
            text.to_string(),
        )
    }

    /// The files of a multi-schema package, plus std.
    fn documented_package() -> Vec<crate::analysis::source::SourceFile> {
        let mut files = vec![
            local("src/types.ids", "struct User {\n    id: u64\n}\n"),
            local("src/api.ids", "struct Root {\n    id: u64\n}\n"),
            local("src/api/common.ids", "struct Error {\n    code: u32\n}\n"),
        ];
        files.extend(crate::analysis::stdlib::files(
            &crate::analysis::stdlib::root(),
        ));
        files
    }

    /// Go-to-definition at the first `needle` in `source`, written in
    /// `pkg/src/<file>`.
    fn definition_in(file: &str, source: &str, needle: &str) -> Option<Location> {
        let uri = Url::parse(&format!("file:///pkg/src/{file}")).unwrap();
        let offset = source.find(needle).unwrap();
        let position = crate::util::offset_to_position(source, offset);
        match find_definition_with_project(source, &uri, position, &documented_package())? {
            GotoDefinitionResponse::Scalar(location) => Some(location),
            other => panic!("expected a scalar location, got {other:?}"),
        }
    }

    #[test]
    fn a_module_segment_jumps_to_its_own_schema_file() {
        let location =
            definition_in("chat.ids", "use package::types::User\n", "types").expect("module definition");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/types.ids");
        assert_eq!(location.range.start, Position::new(0, 0));
    }

    #[test]
    fn a_std_module_segment_jumps_to_its_virtual_file() {
        let source = "use std::validators::StringBounds\n";
        let location =
            definition_in("chat.ids", source, "validators").expect("std module definition");
        assert_eq!(location.uri.as_str(), "comline-std:/validators.ids");
    }

    #[test]
    fn the_std_package_root_has_no_single_file_to_jump_to() {
        // `std` itself is a pure grouping namespace - only its modules
        // (`std::http`, `std::validators`, ...) have their own schema.
        let source = "use std::validators::StringBounds\n";
        assert!(definition_in("chat.ids", source, "std").is_none());
    }

    #[test]
    fn a_directory_with_its_own_schema_jumps_to_it() {
        // `api` has both a schema (`api.ids`) and a deeper module
        // (`api::common`) - the schema is what a jump lands on.
        let location =
            definition_in("chat.ids", "use package::api::common::Error\n", "api").expect("api.ids exists");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/api.ids");
    }

    #[test]
    fn a_pure_directory_grouping_has_no_single_file_to_jump_to() {
        // `api::v1` here has no schema of its own, only a deeper one
        // (`api::v1::user`) - same shape as `std` itself above, just
        // within the package being edited rather than a dependency.
        let files = vec![local(
            "src/api/v1/user.ids",
            "struct Profile {\n    id: u64\n}\n",
        )];
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let source = "use package::api::v1::user::Profile\n";
        let offset = source.find("v1").unwrap();
        let position = crate::util::offset_to_position(source, offset);
        assert!(find_definition_with_project(source, &uri, position, &files).is_none());
    }

    #[test]
    fn a_last_segment_that_names_a_declaration_still_goes_to_the_declaration() {
        // `Request` here could be mistaken for a module segment (it's the
        // last segment of a `::` path) - it must still resolve as the
        // struct declaration, not as a (nonexistent) module.
        let location = definition_in("chat.ids", "use std::http::Request\n", "Request")
            .expect("declaration, not module");
        assert_eq!(location.uri.as_str(), "comline-std:/http.ids");
        assert_ne!(
            location.range.start,
            Position::new(0, 0),
            "lands on Request's own declaration, not the file start"
        );
    }

    #[test]
    fn a_whole_namespace_import_names_a_module_at_the_end() {
        let location =
            definition_in("chat.ids", "use package::types\n", "types").expect("lone word on a use line");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/types.ids");
    }

    // ---- go-to-definition on error/validator/settings declarations ----
    //
    // These three kinds used to be entirely absent from the symbol table
    // (`analysis::symbols::build_symbol_table` skipped them outright), so a
    // reference to one - a `@validators = [StringBounds(...)]` annotation,
    // a `! NotFound` throws clause - resolved to nothing at all, even
    // though the declaration was right there in the same file.

    #[test]
    fn test_goto_definition_validator() {
        let source = "validator StringBounds for string {\n    min: u32\n    max: u32\n}\n\nstruct S {\n    @validators = [StringBounds(min=3, max=10)]\n    name: string\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let offset = source.rfind("StringBounds").unwrap();
        let position = crate::util::offset_to_position(source, offset);

        let location = scalar(find_definition(source, &uri, position));
        assert_eq!(
            location.range.start.line, 0,
            "jumps to the validator's own declaration"
        );
    }

    #[test]
    fn test_goto_definition_error() {
        let source = "error NotFound {\n    message = \"missing\"\n}\n\nprotocol P {\n    function f() ! NotFound;\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let offset = source.rfind("NotFound").unwrap();
        let position = crate::util::offset_to_position(source, offset);

        let location = scalar(find_definition(source, &uri, position));
        assert_eq!(
            location.range.start.line, 0,
            "jumps to the error's own declaration"
        );
    }

    #[test]
    fn test_goto_definition_settings() {
        let source = "settings AAA {\n    k = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        // The declaration's own name - a settings block has no reference
        // syntax elsewhere yet, so this just confirms the symbol itself is
        // now in the table at all (it used to be entirely absent).
        let offset = source.find("AAA").unwrap();
        let position = crate::util::offset_to_position(source, offset);

        let location = scalar(find_definition(source, &uri, position));
        assert_eq!(location.range.start.line, 0);
    }

    #[test]
    fn a_std_validator_jumps_to_its_virtual_file() {
        // The exact case reported: `use std::validators::StringBounds`,
        // then referencing it in `@validators` - go-to-definition on the
        // *usage* (not the module path in the `use` line, already covered
        // above) did nothing before this fix.
        let source = "use std::validators::StringBounds\n\nstruct S {\n    @validators = [StringBounds(min=3, max=10)]\n    name: string\n}\n";
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let offset = source.rfind("StringBounds").unwrap();
        let position = crate::util::offset_to_position(source, offset);

        let location =
            match find_definition_with_project(source, &uri, position, &documented_package())
                .expect("validator declaration")
            {
                GotoDefinitionResponse::Scalar(location) => location,
                other => panic!("expected a scalar location, got {other:?}"),
            };
        assert_eq!(location.uri.as_str(), "comline-std:/validators.ids");
    }

    // ---- qualified references (ComlineProject/language-server#124, core#290) ----

    /// Go-to-definition at the last `needle` in `source`, written in
    /// `pkg/src/chat.ids`, among the documented package, std and a directory
    /// `billing` with `api`.
    fn qualified_definition(source: &str, needle: &str) -> Option<Location> {
        let mut files = documented_package();
        files.push(local(
            "src/billing/api.ids",
            "struct Invoice {\n    id: u64\n}\n",
        ));
        let uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let offset = source.rfind(needle).unwrap();
        let position = crate::util::offset_to_position(source, offset);
        match find_definition_with_project(source, &uri, position, &files)? {
            GotoDefinitionResponse::Scalar(location) => Some(location),
            other => panic!("expected a scalar location, got {other:?}"),
        }
    }

    #[test]
    fn every_form_of_a_type_goes_to_its_declaration() {
        for source in [
            "use package::billing::api::Invoice\n\nstruct S {\n    i: Invoice\n}\n",
            "use package::billing\n\nstruct S {\n    i: billing::api::Invoice\n}\n",
            "use package::billing::api\n\nstruct S {\n    i: api::Invoice\n}\n",
            "use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n",
            "struct S {\n    i: package::billing::api::Invoice\n}\n",
        ] {
            let location = qualified_definition(source, "Invoice")
                .unwrap_or_else(|| panic!("no definition: {source}"));
            assert_eq!(location.uri.as_str(), "file:///pkg/src/billing/api.ids", "{source}");
            assert_eq!(location.range.start.line, 0, "{source}");
        }
    }

    #[test]
    fn a_namespace_use_and_a_full_path_from_a_root_reach_the_declaration() {
        let location = qualified_definition(
            "use package::types\n\nstruct S {\n    u: types::User\n}\n",
            "User",
        )
        .expect("through the namespace");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/types.ids");

        let location = qualified_definition(
            "struct S {\n    r: std::http::Request\n}\n",
            "Request",
        )
        .expect("a full path into std");
        assert_eq!(location.uri.as_str(), "comline-std:/http.ids");
    }

    #[test]
    fn a_bare_name_after_only_a_whole_namespace_use_goes_nowhere() {
        let source = "use package::types\n\nstruct S {\n    u: User\n}\n";
        assert!(qualified_definition(source, "User").is_none());
    }

    #[test]
    fn a_qualifier_goes_to_the_schema_it_stands_for() {
        let location = qualified_definition(
            "use package::types\n\nstruct S {\n    u: types::User\n}\n",
            "types::User",
        )
        .expect("the schema `types`");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/types.ids");

        let location = qualified_definition(
            "use package::billing::api as b\n\nstruct S {\n    i: b::Invoice\n}\n",
            "b::Invoice",
        )
        .expect("what the alias stands for");
        assert_eq!(location.uri.as_str(), "file:///pkg/src/billing/api.ids");
    }
}
