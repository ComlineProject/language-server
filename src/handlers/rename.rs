// Rename handler - renames symbols across the project

use crate::analysis::project::{Project, Target};
use crate::analysis::source::ProjectSource;
use crate::util::{byte_range_to_lsp_range, is_identifier, position_to_offset, word_range_at};
use lsp_types::{Position, Range, TextEdit, Url, WorkspaceEdit};
use std::collections::HashMap;

/// Rename the symbol at a position across this file and `other_files`
/// (every other file in the project, as `(uri, source)` pairs): its
/// declaration, every use of it written under its own name, and its name in
/// `use` lines importing it. Uses through an `as` alias keep the alias.
/// Started *on* an alias, this returns `None` rather than silently renaming
/// the aliased declaration out from under every other file - renaming the
/// alias itself is a different operation this doesn't offer yet.
pub fn rename_symbol_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    position: Position,
    new_name: &str,
    other_files: &[S],
) -> Option<WorkspaceEdit> {
    if !is_identifier(new_name) {
        return None;
    }

    let project = Project::with_active(uri, source, other_files);
    let (target, _) = renameable_at(&project, source, uri, position)?;

    let edit = |range| TextEdit {
        range,
        new_text: new_name.to_string(),
    };

    let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
    let declaration = project.declaration(&target)?;
    changes
        .entry(declaration.uri)
        .or_default()
        .push(edit(declaration.range));

    for reference in project.references(&target) {
        if reference.spelled_as_target {
            changes
                .entry(reference.location.uri)
                .or_default()
                .push(edit(reference.location.range));
        }
    }

    Some(WorkspaceEdit::new(changes))
}

/// The range of the word a rename at `position` would start from, or
/// `None` when there's nothing renameable there (no resolvable symbol, or
/// an `as` alias - see [`rename_symbol_with_project`]) - the answer to the
/// client's `textDocument/prepareRename`.
pub fn prepare_rename_with_project<S: ProjectSource>(
    source: &str,
    uri: &Url,
    position: Position,
    other_files: &[S],
) -> Option<Range> {
    let project = Project::with_active(uri, source, other_files);
    renameable_at(&project, source, uri, position).map(|(_, range)| range)
}

/// The declaration a rename at `position` targets, and the cursor word's
/// range - shared by prepare-rename and rename so they always agree.
fn renameable_at(
    project: &Project,
    source: &str,
    uri: &Url,
    position: Position,
) -> Option<(Target, Range)> {
    let offset = position_to_offset(source, position)?;
    let (start, end) = word_range_at(source, offset)?;
    let word = &source[start..end];

    let target = project.target_at_cursor(project.index_of(uri)?, source, offset)?;
    // Declared in a dependency: not this package's to rename.
    if project.docs[target.doc].dependency.is_some() {
        return None;
    }
    // Only the target's own spelling is renameable, never an `as` alias of
    // it - and never a same-named declaration in another namespace, which
    // `target_at_cursor` has already ruled out.
    (project.symbol(&target)?.name == word)
        .then(|| (target, byte_range_to_lsp_range(source, start, end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rename in a file on its own.
    fn rename_symbol(
        source: &str,
        uri: &Url,
        position: Position,
        new_name: &str,
    ) -> Option<WorkspaceEdit> {
        rename_symbol_with_project::<(Url, String)>(source, uri, position, new_name, &[])
    }

    #[test]
    fn renaming_a_struct_leaves_a_same_named_settings_preset_alone() {
        // `renameable_at` resolved by name, so renaming either of these
        // followed whichever symbol the table had kept.
        let source = "struct Test {\n    a: string\n}\n\n\
                      settings Test {\n    validators.allowed = true\n}\n\n\
                      struct Holder {\n    t: Test\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let offset = source.find("struct Test").unwrap() + "struct ".len();
        let position = crate::util::offset_to_position(source, offset);

        let edit = rename_symbol(source, &uri, position, "Renamed").expect("should rename");
        let changes = edit.changes.unwrap();
        let edits = changes.get(&uri).unwrap();

        // The struct's own name and the field that references it - never
        // the settings block's name on line 4.
        let lines: Vec<u32> = edits.iter().map(|e| e.range.start.line).collect();
        assert!(lines.contains(&0), "the declaration: {lines:?}");
        assert!(lines.contains(&9), "the reference: {lines:?}");
        assert!(
            !lines.contains(&4),
            "must not touch `settings Test`: {lines:?}"
        );
    }

    #[test]
    fn test_rename_struct() {
        let source = r#"
struct User {
    name: string
}

struct Request {
    user: User
}
"#;
        let uri = Url::parse("file:///test.ids").unwrap();
        let position = Position::new(1, 8); // On "User"

        let edit = rename_symbol(source, &uri, position, "Person");
        assert!(edit.is_some());

        let edit = edit.unwrap();
        let changes = edit.changes.unwrap();
        let edits = changes.get(&uri).unwrap();

        // Should have at least 2 edits (declaration + 1 reference)
        assert!(edits.len() >= 2);
        assert!(edits.iter().all(|e| e.new_text == "Person"));
    }

    #[test]
    fn test_rename_invalid_identifier() {
        let source = "struct User {}";
        let uri = Url::parse("file:///test.ids").unwrap();
        let position = Position::new(0, 8);

        // Invalid names should return None
        assert!(rename_symbol(source, &uri, position, "123Invalid").is_none());
        assert!(rename_symbol(source, &uri, position, "My-Type").is_none());
        assert!(rename_symbol(source, &uri, position, "").is_none());

        // Valid names should work
        assert!(rename_symbol(source, &uri, position, "ValidName").is_some());
        assert!(rename_symbol(source, &uri, position, "_Private").is_some());
    }

    #[test]
    fn test_identifier_validation() {
        assert!(is_identifier("User"));
        assert!(is_identifier("_private"));
        assert!(is_identifier("Type123"));

        assert!(!is_identifier("123Type"));
        assert!(!is_identifier("My-Type"));
        assert!(!is_identifier(""));
        assert!(!is_identifier("Type Name"));
    }

    /// `files` (name, text) after renaming, and what is reported in them then.
    fn renamed(files: &[(&str, &str)], old: &str, new: &str) -> (Vec<String>, Vec<String>) {
        let mut files: Vec<(Url, String)> = files
            .iter()
            .map(|(name, text)| {
                let uri = Url::parse(&format!("file:///pkg/{name}")).unwrap();
                (uri, text.to_string())
            })
            .collect();
        let (uri, text) = files[0].clone();
        let at = crate::util::offset_to_position(&text, text.find(old).unwrap());
        let edit = rename_symbol_with_project(&text, &uri, at, new, &files[1..]).unwrap();

        for (uri, mut edits) in edit.changes.unwrap() {
            edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
            let (_, text) = files.iter_mut().find(|(other, _)| *other == uri).unwrap();
            for edit in edits {
                *text = crate::test_support::apply_edit(text, &edit);
            }
        }
        let project = Project::new(&files);
        let reported = (0..project.docs.len())
            .flat_map(|doc| crate::test_support::project_diagnostics(&project, doc))
            .map(|d| d.message)
            .collect();
        (files.into_iter().map(|(_, text)| text).collect(), reported)
    }

    /// However a name is brought in, and whatever it is written for.
    #[test]
    fn every_use_of_a_name_is_renamed_with_it() {
        const COMMON: &str = "const LIMIT: u32 = 8\n\nvalidator Max for string {\n    most: u32\n    \
                              validate {\n        assert(value.length <= params.most, \"long\")\n    }\n}\n\n\
                              error Failed {\n    message = \"failed\"\n}\n\nstruct Doc {\n    id: u32\n}\n";
        const MANIFEST: &str = "congregation app\nspecification_version = 1\n";
        for (header, at) in [
            ("use package::common::{LIMIT, Max, Failed, Doc}\n\n", ""),
            ("use package::common::*\n\n", ""),
            ("use package::common\n\n", "common::"),
            ("use package::common as c\n\n", "c::"),
            ("", "package::common::"),
        ] {
            let api = format!(
                "{header}struct Page {{\n    @validators = [{at}Max(most = {at}LIMIT)]\n    \
                 title: char[max {at}LIMIT]\n    size: u32 = {at}LIMIT\n}}\n\n\
                 protocol Api {{\n    function read(doc: {at}Doc) -> {at}Doc ! {at}Failed;\n}}\n"
            );
            for name in ["LIMIT", "Max", "Failed", "Doc"] {
                let files = [
                    ("src/common.ids", COMMON),
                    ("src/api.ids", api.as_str()),
                    ("config.idp", MANIFEST),
                ];
                let (texts, reported) = renamed(&files, name, "Other");
                assert_eq!(reported, Vec::<String>::new(), "{name} in {header:?}");
                assert!(!texts[1].contains(name), "{name} in {}", texts[1]);
            }
        }
    }

    #[test]
    fn renaming_a_settings_preset_renames_its_uses() {
        let source = "settings Test {\n    validators.allowed = true\n}\n\n\
                      struct Test {\n    id: u32\n}\n\n\
                      @settings = Test\nstruct Holder {\n    t: Test\n}\n";
        let (texts, reported) = renamed(&[("src/a.ids", source)], "Test", "Relaxed");
        assert_eq!(reported, Vec::<String>::new());
        assert_eq!(
            texts[0],
            source
                .replace("settings Test", "settings Relaxed")
                .replace("@settings = Test", "@settings = Relaxed")
        );
    }

    #[test]
    fn a_variant_is_not_the_constant_of_its_name() {
        let source = "const Active: u32 = 1\n\nenum Status {\n    Active\n    Gone\n}\n\n\
                      struct S {\n    status: Status = Active\n    count: u32 = Active\n}\n";
        let (texts, _) = renamed(&[("src/a.ids", source)], "Active", "ONE");
        assert_eq!(
            texts[0],
            source
                .replace("const Active", "const ONE")
                .replace("u32 = Active", "u32 = ONE")
        );
    }

    fn edits_by_file(edit: WorkspaceEdit) -> Vec<(String, u32, u32)> {
        let mut out: Vec<_> = edit
            .changes
            .unwrap()
            .into_iter()
            .flat_map(|(uri, edits)| {
                let file = uri.path().rsplit('/').next().unwrap().to_string();
                edits
                    .into_iter()
                    .map(move |e| (file.clone(), e.range.start.line, e.range.start.character))
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn test_rename_edits_the_declaration_not_its_docstring() {
        // The docstring says `struct User` as well, before the declaration
        // does.
        let source =
            "/// A struct User is a person\nstruct User {\n    id: u64\n}\n\nstruct S {\n    u: User\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();

        let edit = rename_symbol(source, &uri, Position::new(6, 8), "Person").unwrap();
        assert_eq!(
            edits_by_file(edit),
            vec![("test.ids".into(), 1, 7), ("test.ids".into(), 6, 7)]
        );
    }

    #[test]
    fn test_rename_edits_each_occurrence_exactly_once() {
        // Previously every reference resolved to the first `User` in the
        // file, so rename produced duplicate edits at the declaration and
        // never touched the uses.
        let source = "struct User {\n    name: string\n}\n\nstruct Request {\n    user: User\n    all: User[]\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();

        let edit = rename_symbol(source, &uri, Position::new(5, 12), "Person").unwrap();
        assert_eq!(
            edits_by_file(edit),
            vec![
                ("test.ids".into(), 0, 7),
                ("test.ids".into(), 5, 10),
                ("test.ids".into(), 6, 9)
            ]
        );
    }

    /// The name of a field, a variant, a function or an argument is its own,
    /// also where a declaration is called the same, and a word in a comment or
    /// a string is no name. A rename there changed the declaration, and left
    /// what the cursor was on as it was.
    #[test]
    fn a_name_that_refers_to_no_declaration_renames_none() {
        let source = "/// A Message.\n\
                      struct Message {\n    id: u32\n}\n\
                      enum Event {\n    Message\n    Join\n}\n\
                      struct Holder {\n    Message: u32\n    last: Message\n}\n\
                      error Lost {\n    message = \"no Message\"\n    Message: u32\n}\n\
                      protocol Chat {\n    function Message(Message: u32) -> Message;\n}\n\
                      settings Strict {\n    annotations.Message.allowed = true\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        // Where the first `Message` from `after` on is.
        let position = |after: &str| {
            let from = source.find(after).unwrap();
            let offset = from + source[from..].find("Message").unwrap();
            crate::util::offset_to_position(source, offset)
        };
        for after in [
            "/// A",
            "Event {",
            "Holder {",
            "\"no",
            "\"\n",
            "function",
            "(Message",
            "annotations",
        ] {
            let at = position(after);
            let range = prepare_rename_with_project::<(Url, String)>(source, &uri, at, &[]);
            assert_eq!(range, None, "after {after:?}");
            let edit = rename_symbol(source, &uri, at, "Renamed");
            assert_eq!(edit, None, "after {after:?}");
        }
        let edits = vec![
            ("test.ids".to_string(), 1, 7),
            ("test.ids".to_string(), 10, 10),
            ("test.ids".to_string(), 17, 38),
        ];
        for after in ["struct Message", "last:", "->"] {
            let edit = rename_symbol(source, &uri, position(after), "Renamed").unwrap();
            assert_eq!(edits_by_file(edit), edits, "after {after:?}");
        }
    }

    #[test]
    fn test_rename_beside_characters_of_several_bytes() {
        // `é` is one character in two bytes, the emoji two in four. A word
        // right after either used to panic, also this one in a comment, where
        // there is nothing to rename.
        let source = "// é😀User\nstruct User {\n    u: /* é😀 */ User\n}\n";
        let uri = Url::parse("file:///test.ids").unwrap();
        let prepare = |at| prepare_rename_with_project::<(Url, String)>(source, &uri, at, &[]);

        assert_eq!(prepare(Position::new(0, 6)), None);
        let range = prepare(Position::new(2, 17)).unwrap();
        assert_eq!((range.start.character, range.end.character), (17, 21));

        let edit = rename_symbol(source, &uri, Position::new(2, 17), "Person").unwrap();
        assert_eq!(
            edits_by_file(edit),
            vec![("test.ids".into(), 1, 7), ("test.ids".into(), 2, 17)]
        );
    }

    #[test]
    fn test_rename_across_files_updates_use_lines_and_keeps_aliases() {
        let types_source = "struct Message {\n    text: string\n}\n";
        let chat_source = "use package::types::Message\n\nstruct S {\n    m: Message\n}\n";
        let aliased_source = "use package::types::Message as Msg\n\nstruct T {\n    m: Msg\n}\n";
        let other_source = "use package::other::Message\n\nstruct U {\n    m: Message\n}\n";
        let other_decl = "struct Message {\n    unrelated: bool\n}\n";

        let types_uri = Url::parse("file:///types.ids").unwrap();
        let project = vec![
            (
                Url::parse("file:///chat.ids").unwrap(),
                chat_source.to_string(),
            ),
            (
                Url::parse("file:///aliased.ids").unwrap(),
                aliased_source.to_string(),
            ),
            (
                Url::parse("file:///uses_other.ids").unwrap(),
                other_source.to_string(),
            ),
            (
                Url::parse("file:///other.ids").unwrap(),
                other_decl.to_string(),
            ),
        ];

        let edit = rename_symbol_with_project(
            types_source,
            &types_uri,
            Position::new(0, 9),
            "Envelope",
            &project,
        )
        .unwrap();
        assert_eq!(
            edits_by_file(edit),
            vec![
                ("aliased.ids".into(), 0, 20),
                ("chat.ids".into(), 0, 20),
                ("chat.ids".into(), 3, 7),
                ("types.ids".into(), 0, 7),
            ],
            "`m: Msg` keeps its alias; `uses_other.ids` imports a different `Message`"
        );
    }

    #[test]
    fn test_rename_started_on_an_alias_is_refused() {
        let types_source = "struct Message {\n    text: string\n}\n";
        let aliased_source = "use package::types::Message as Msg\n\nstruct T {\n    m: Msg\n}\n";
        let aliased_uri = Url::parse("file:///aliased.ids").unwrap();

        let edit = rename_symbol_with_project(
            aliased_source,
            &aliased_uri,
            Position::new(3, 8),
            "Other",
            &[(
                Url::parse("file:///types.ids").unwrap(),
                types_source.to_string(),
            )],
        );
        assert!(edit.is_none());
    }

    #[test]
    fn test_prepare_rename_returns_the_word_range_or_nothing() {
        let types_source = "struct Message {\n    text: string\n}\n";
        let aliased_source =
            "use package::types::Message as Msg\n\nstruct T {\n    m: Msg\n    s: string\n}\n";
        let aliased_uri = Url::parse("file:///aliased.ids").unwrap();
        let project = [(
            Url::parse("file:///types.ids").unwrap(),
            types_source.to_string(),
        )];

        let range = prepare_rename_with_project(
            aliased_source,
            &aliased_uri,
            Position::new(0, 23),
            &project,
        )
        .expect("`Message` in the `use` line is renameable");
        assert_eq!((range.start.character, range.end.character), (20, 27));

        assert!(prepare_rename_with_project(
            aliased_source,
            &aliased_uri,
            Position::new(3, 8),
            &project
        )
        .is_none());
        assert!(prepare_rename_with_project(
            aliased_source,
            &aliased_uri,
            Position::new(4, 8),
            &project
        )
        .is_none());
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
    fn test_rename_of_a_dependency_symbol_is_refused() {
        let chat = "use shared::models::Thing\n\nstruct S {\n    t: Thing\n}\n";
        let chat_uri = Url::parse("file:///pkg/src/chat.ids").unwrap();
        let others = package_with_dependency("file:///pkg/src/chat.ids");

        assert!(
            prepare_rename_with_project(chat, &chat_uri, Position::new(3, 8), &others).is_none()
        );
        assert!(
            rename_symbol_with_project(chat, &chat_uri, Position::new(3, 8), "Other", &others)
                .is_none()
        );
        // ...while the package's own symbols still rename.
        assert!(
            prepare_rename_with_project(chat, &chat_uri, Position::new(2, 8), &others).is_some()
        );
    }
}
