//! Hover in a `config.idp`: on its keys and what they name ([`keys`]), and with
//! more to say on `settings`, on the languages declared in `code_generation` and
//! on the sets in `connections`.
//!
//! All of it works against the raw parsed text, the same way a schema's hover
//! does, never touching `FrozenUnit`/IR: a manifest a build refuses still has
//! its hovers.

use comline_core::package::config::idl::grammar::{Assignment, Key, Value};
use comline_core::package::config::manifest::cursor::{self, Subject};
use comline_core::settings::catalog;
use lsp_types::{Hover, MarkedString, Position};
use rust_sitter::Spanned;

use crate::files::package_config::keys;
use crate::markup::{self, code, recognized_keys};
use crate::parser;
use crate::project::connections::{self, declared_table, set_hover, Set};
use crate::project::source::ProjectSource;
use crate::project::Project;
use crate::text::{in_comment_or_string, position_to_offset};

/// Hover in `text`, a `config.idp`. `files` is the package's, as the editor sees
/// it: only asked for where the text alone doesn't answer.
pub fn hover<S: ProjectSource>(
    text: &str,
    position: Position,
    files: impl FnOnce() -> Vec<S>,
) -> Option<Hover> {
    let offset = position_to_offset(text, position)?;
    let subject = cursor::subject(text, offset).map(|(_, subject)| subject);

    let special = match &subject {
        Some(Subject::Key(path, _)) => {
            match path.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["code_generation", "languages", target] => language_hover(target),
                ["connections", _] => connections_hover(text, position, &files()),
                _ => None,
            }
        }
        _ => None,
    };
    special
        .or_else(|| settings_hover(text, offset))
        .or_else(|| subject.as_ref().map(keys::hover))
}

/// Hover on a `settings` block.
fn settings_hover(source: &str, offset: usize) -> Option<Hover> {
    if in_comment_or_string(source, offset) {
        return None;
    }

    let congregation = parser::parse_congregation(source)?;

    let top = congregation.assignments.iter().find(|a| {
        matches!(&a.value.key, Key::Identifier(id) if id.value == "settings")
            && offset >= a.span.0
            && offset < a.span.1
    })?;

    let mut path = vec!["settings".to_string()];
    let mut current = &top.value;
    while let Some(child) = dictionary(current).and_then(|d| containing(d, offset)) {
        path.push(child.key.text());
        current = child;
    }

    Some(match dictionary(current) {
        Some(_) => group_hover(&path),
        None => entry_hover(&path, &current.value),
    })
}

/// Cursor on an entry of `code_generation.languages` (`rust#1.85.0 = {...}`):
/// what that language's generator supports, from its own `SUPPORT` table.
/// `None` for a language this build has no generator for.
fn language_hover(target: &str) -> Option<Hover> {
    let (language, version) = target.split_once('#')?;
    let summary = crate::project::generation::summary(language, version)?;
    Some(markup::hover(vec![MarkedString::from_markdown(summary)]))
}

/// The assignment in `assignments` the cursor is in.
fn containing(assignments: &[Spanned<Assignment>], offset: usize) -> Option<&Assignment> {
    assignments
        .iter()
        .find(|a| offset >= a.span.0 && offset < a.span.1)
        .map(|a| &a.value)
}

/// The entries of `assignment`'s value, when it's a `{ ... }`.
fn dictionary(assignment: &Assignment) -> Option<&[Spanned<Assignment>]> {
    match &assignment.value {
        Value::Dictionary(d) => Some(&d.assignments),
        _ => None,
    }
}

/// A rendering of a `Value`, whatever it is: this runs on every keystroke,
/// including malformed/mid-edit text.
fn render_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.value.clone(),
        Value::Number(n) => n.value.clone(),
        Value::Boolean(b) => b.as_text().to_string(),
        Value::Identifier(id) => id.value.clone(),
        Value::Namespaced(ns) => ns.value.clone(),
        Value::Hop(hop) => hop.value.clone(),
        Value::Variable(v) => v.value.clone(),
        Value::List(_) => "[...]".to_string(),
        Value::Dictionary(_) => "{...}".to_string(),
    }
}

/// Cursor on a leaf `key = value` — catalog doc (if this path matches a
/// recognized shape) plus the raw value. No separate "effective" line:
/// `.idp`'s own settings dict is the base/root layer with nothing above
/// it to merge today, so "raw" and "effective" would always print
/// identically — revisit once a package-level default-policy dict (the
/// deferred decision) actually layers underneath this.
fn entry_hover(path: &[String], value: &Value) -> Hover {
    let key = path.join(".");
    let mut contents = vec![code(format!("{key} = {}", render_value(value)))];

    // `path`'s leading `settings` is synthetic - it names the `.idp`
    // assignment this dict hangs off, and exists for the signature line
    // above. The registry's keys are relative to the inside of a settings
    // block, and its matcher is anchored at the front, so that segment has
    // to come off before lookup. Leaving it on silently lost the doc for
    // every key here: a three-segment path like
    // `settings.validators.allowed` no longer looked like `<group>.<leaf>`
    // to the matcher, and `diagnostics."<code>".level` never had a chance
    // at four.
    let segments: Vec<&str> = path.iter().skip(1).map(String::as_str).collect();
    if let Some(m) = catalog::match_path(&segments) {
        contents.push(MarkedString::from_markdown(
            catalog::doc_for(&m).description.to_string(),
        ));
    }

    markup::hover(contents)
}

/// Cursor on `settings` itself or on any intermediate group key (e.g.
/// `validators`) — not a specific leaf. Shows the recognized-shapes
/// catalog, the same listing `.ids`'s block-level settings hover shows.
fn group_hover(path: &[String]) -> Hover {
    markup::hover(vec![code(path.join(".")), recognized_keys()])
}

/// Hover on a set's entry in `config.idp`'s `connections` (`manifest` is its
/// text, `files` the package's, as the editor sees it).
fn connections_hover<S: ProjectSource>(
    manifest: &str,
    position: Position,
    files: &[S],
) -> Option<Hover> {
    let offset = position_to_offset(manifest, position)?;
    if in_comment_or_string(manifest, offset) {
        return None;
    }
    let entry = declared_table(manifest)
        .into_iter()
        .find(|entry| entry.span.0 <= offset && offset <= entry.span.1)?;
    let mut sets = connections::sets_of(None, files);
    // The text in the buffer, whatever `files` hold of the manifest.
    let table = declared_table(manifest);
    for set in &mut sets {
        set.entry = table.iter().find(|e| e.name == set.name).cloned();
    }
    let set = sets
        .into_iter()
        .find(|set| set.name == entry.name)
        .unwrap_or(Set {
            name: entry.name.clone(),
            members: vec![],
            entry: Some(entry),
        });
    let wire = connections::wire_of(&Project::new(files.iter()));
    Some(set_hover(&set, wire.as_ref()))
}

#[cfg(test)]
mod tests {
    use lsp_types::HoverContents;

    use super::*;
    use crate::test_support::connections::{package, MANIFEST};
    use crate::test_support::hover_text;
    use crate::text::offset_to_position;

    /// Hover on what the text says without the package's schemas.
    fn text_hover(source: &str, position: Position) -> Option<Hover> {
        hover(
            source,
            position,
            Vec::<crate::project::source::SourceFile>::new,
        )
    }

    #[test]
    fn hovering_a_declared_language_shows_what_its_generator_supports() {
        let source = "congregation app\nspecification_version = 1\n\ncode_generation = {\n    languages = {\n        rust#1.85.0 = {}\n    }\n}\n";
        let hover = text_hover(source, Position::new(5, 10)).expect("a hover on `rust#1.85.0`");
        let HoverContents::Array(parts) = hover.contents else {
            panic!("an array")
        };
        let MarkedString::String(text) = &parts[0] else {
            panic!("markdown")
        };
        assert!(text.contains("**`rust#1.85.0`** supports"), "{text}");
        assert!(text.contains("- unions: "), "{text}");

        // A language this build can't generate: what an entry is.
        let other = source.replace("rust#1.85.0", "python#3.11.0");
        let text = hover_text(text_hover(&other, Position::new(5, 10)).unwrap());
        assert!(text.contains("oldest version of it"), "{text}");
    }

    #[test]
    fn hover_on_the_settings_keyword_shows_the_group_catalog() {
        let source = "congregation acme\nsettings = {\n    validators = {\n        allowed = false\n    }\n}\n";
        let offset = source.find("settings").unwrap();
        let position = offset_to_position(source, offset);

        let hover = text_hover(source, position).expect("hover should resolve");
        let text = hover_text(hover);
        assert!(text.contains("recognized keys"), "got: {text}");
    }

    #[test]
    fn hover_on_a_nested_group_key_shows_the_group_catalog() {
        let source = "congregation acme\nsettings = {\n    validators = {\n        allowed = false\n    }\n}\n";
        let offset = source.find("validators").unwrap();
        let position = offset_to_position(source, offset);

        let hover = text_hover(source, position).expect("hover should resolve");
        let text = hover_text(hover);
        assert!(text.contains("settings.validators"), "got: {text}");
        assert!(text.contains("recognized keys"), "got: {text}");
    }

    #[test]
    fn hover_on_a_leaf_entry_shows_the_catalog_doc_and_raw_value() {
        let source = "congregation acme\nsettings = {\n    validators = {\n        allowed = false\n    }\n}\n";
        let offset = source.find("allowed").unwrap();
        let position = offset_to_position(source, offset);

        let hover = text_hover(source, position).expect("hover should resolve");
        let text = hover_text(hover);
        assert!(
            text.contains("settings.validators.allowed = false"),
            "got: {text}"
        );
        assert!(text.contains("permitted"), "got: {text}");
    }

    #[test]
    fn hover_on_any_other_key_is_cores_docs() {
        let source = "congregation acme\ndependencies = {\n    foo = { path = \"../foo\" }\n}\n";
        let at = |word: &str| {
            let position = offset_to_position(source, source.find(word).unwrap());
            text_hover(source, position).map(hover_text)
        };

        assert!(at("dependencies")
            .unwrap()
            .contains("This package's dependencies"));
        assert!(at("foo").unwrap().contains("dependencies.foo"));
        assert!(at("path").unwrap().contains("makes this a path dependency"));
        // What the user wrote for it says nothing more.
        assert_eq!(at("../foo"), None);
    }

    #[test]
    fn a_key_in_mid_edit_text_still_has_its_docs() {
        let source = "congregation acme\nsettings = {";
        let offset = source.find("settings").unwrap();
        let position = offset_to_position(source, offset);

        let text = hover_text(text_hover(source, position).unwrap());
        assert!(text.contains("Authoring policy"), "{text}");
    }

    #[test]
    fn a_comment_containing_the_word_settings_returns_none() {
        let source = "congregation acme\n// settings = { allowed = false }\n";
        let offset = source.find("settings").unwrap();
        let position = offset_to_position(source, offset);

        assert!(text_hover(source, position).is_none());
    }

    #[test]
    fn hovering_a_tables_entry_shows_its_set() {
        let manifest = format!(
            "{MANIFEST}connections = {{\n    admin = {{ wire = {{ envelope = \"comline.call@3\" }} }}\n}}\n"
        );
        let files = package(&manifest);
        let line = manifest.lines().position(|l| l.contains("admin")).unwrap() as u32;
        let hover = connections_hover(&manifest, Position::new(line, 6), &files).expect("a hover");
        let text = hover_text(hover);
        assert!(text.contains("@connection = admin"), "{text}");
        assert!(text.contains("`Ops`, `Health`"), "{text}");
        // Off the key, the client's.
        assert!(connections_hover(&manifest, Position::new(line, 25), &files).is_none());
    }
}
