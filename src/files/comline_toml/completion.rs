//! Completion in a `comline.toml`.

use comline_components::Kind;
use lsp_types::{CompletionItem, CompletionItemKind, InsertTextFormat, Position};

use super::context::{describe_wire_entry, Context, KnownWireEntry};
use super::schema;
use crate::analysis::components;
use crate::handlers::markdown;
use crate::util::position_to_offset;

/// The table the line at `line` is in, as a schema path, from the nearest
/// header above it: `[generate]` -> `generate`, `[[generate.target]]` ->
/// `generate.target`, the top level -> empty.
fn table_path(lines: &[&str], line: usize) -> Vec<String> {
    for l in lines[..line].iter().rev() {
        let t = l.trim();
        if t.starts_with('[') {
            let name = t
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or_default();
            return name
                .split('.')
                .map(|s| s.trim().trim_matches('"').to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    vec![]
}

/// The `language = "..."` of the `[[generate.target]]` block `line` is in.
fn block_language(lines: &[&str], line: usize) -> Option<String> {
    let start = (0..=line.min(lines.len().saturating_sub(1)))
        .rev()
        .find(|i| lines[*i].trim().starts_with('['))?;
    lines[start]
        .trim()
        .starts_with("[[generate.target")
        .then(|| {
            lines[start + 1..]
                .iter()
                .take_while(|l| !l.trim().starts_with('['))
                .find_map(|l| {
                    let (k, v) = l.split_once('=')?;
                    (k.trim() == "language").then(|| v.trim().trim_matches('"').to_string())
                })
        })
        .flatten()
}

/// Completion at `position`: keys at each level (with their descriptions),
/// enum values, `language` from config.idp, and `wire` keys from the
/// declarations in view.
pub fn completion(text: &str, position: Position, context: &Context) -> Vec<CompletionItem> {
    let Some(offset) = position_to_offset(text, position) else {
        return vec![];
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let line_index = position.line as usize;
    let line_start = text[..offset].rfind('\n').map_or(0, |i| i + 1);
    let trimmed = text[line_start..offset].trim_start();

    if trimmed.starts_with('[') {
        let tables = ["generate", "generate.target", "generate.wire"].map(|name| (name.to_string(), None));
        // How a target links each dependency: a package that's there, or a
        // file configuring it.
        let dependencies = context.dependencies.iter().map(|dependency| {
            (
                format!("generate.target.dependency.{dependency}"),
                Some("a dependency in config.idp".to_string()),
            )
        });
        return tables
            .into_iter()
            .chain(dependencies)
            .map(|(name, detail)| CompletionItem {
                label: name,
                kind: Some(CompletionItemKind::MODULE),
                detail,
                ..Default::default()
            })
            .collect();
    }

    let mut path = table_path(&lines, line_index);
    let language = block_language(&lines, line_index)
        .or_else(|| context.languages.first().map(|d| d.language.clone()));

    // Inside `wire = { ... }` on this line: its keys.
    if let Some((key, rest)) = trimmed.split_once('=') {
        let key = key.trim();
        if key == "wire" && rest.contains('{') {
            let tail = rest.rsplit(['{', ',']).next().unwrap_or_default();
            if !tail.contains('=') {
                return wire_items(context, language.as_deref(), true);
            }
            return vec![];
        }
        // A value.
        path.push(key.to_string());
        // Inside `{ ... }` on this line: the table's keys, and which
        // installed component.
        if let Some((_, inside)) = rest.rsplit_once('{').filter(|(_, r)| !r.contains('}')) {
            let tail = inside.rsplit(',').next().unwrap_or_default();
            return match tail.split_once('=') {
                Some((key, value)) => component_items(&path, key.trim(), value, inside),
                None => key_items(schema::keys_at(&path)),
            };
        }
        if key == "language" || (path.len() == 2 && key == "only") {
            return context
                .languages
                .iter()
                .map(|d| CompletionItem {
                    label: d.language.clone(),
                    kind: Some(CompletionItemKind::ENUM_MEMBER),
                    detail: Some(format!(
                        "{}#{} - declared in config.idp",
                        d.language, d.version
                    )),
                    insert_text: Some(if rest.contains('"') {
                        d.language.clone()
                    } else {
                        format!("\"{}\"", d.language)
                    }),
                    ..Default::default()
                })
                .collect();
        }
        let quoted = rest.contains('"');
        return schema::values_at(&path)
            .into_iter()
            .map(|v| CompletionItem {
                insert_text: Some(if quoted {
                    v.trim_matches('"').to_string()
                } else {
                    v.clone()
                }),
                label: v.trim_matches('"').to_string(),
                kind: Some(CompletionItemKind::ENUM_MEMBER),
                ..Default::default()
            })
            .collect();
    }

    // A key.
    if matches!(path.last().map(String::as_str), Some("wire")) {
        return wire_items(context, language.as_deref(), false);
    }
    let mut keys = schema::keys_at(&path);
    keys.retain(|(k, _)| !path.is_empty() || k == "generate");
    key_items(keys)
}

/// The installed components to name in a `generator` or `[doc] renderer` at
/// `path`, or the versions of the one that `inside`, its braces' content, names.
fn component_items(path: &[String], key: &str, value: &str, inside: &str) -> Vec<CompletionItem> {
    let kind = match path.last().map(String::as_str) {
        Some("generator") => Kind::Generator,
        Some("renderer") => Kind::Renderer,
        _ => return vec![],
    };
    let found = match key {
        "name" => components::installed_names(kind),
        "version" => inside
            .split(',')
            .filter_map(|part| part.split_once('='))
            .find(|(key, _)| key.trim() == "name")
            .map(|(_, name)| components::installed_versions(name.trim().trim_matches('"')))
            .unwrap_or_default(),
        _ => vec![],
    };
    let quoted = value.contains('"');
    found
        .into_iter()
        .map(|found| CompletionItem {
            insert_text: Some(if quoted {
                found.clone()
            } else {
                format!("\"{found}\"")
            }),
            label: found,
            kind: Some(CompletionItemKind::MODULE),
            detail: Some("installed".into()),
            ..Default::default()
        })
        .collect()
}

/// One item per key, with its description.
fn key_items(keys: Vec<(String, String)>) -> Vec<CompletionItem> {
    keys.into_iter()
        .map(|(key, doc)| CompletionItem {
            label: key.clone(),
            kind: Some(CompletionItemKind::PROPERTY),
            documentation: (!doc.is_empty()).then(|| markdown(doc)),
            insert_text: Some(format!("{key} = ")),
            ..Default::default()
        })
        .collect()
}

/// One item per wire entry in view, its value the declaring package's
/// suggested mapping for `language` as a snippet.
fn wire_items(context: &Context, language: Option<&str>, inline: bool) -> Vec<CompletionItem> {
    context
        .all_wire_entries()
        .into_iter()
        .map(|entry: KnownWireEntry| {
            let suggested = language.and_then(|l| entry.map.get(l));
            let value = match suggested {
                Some(m) => match (&m.package, &m.version) {
                    (Some(p), Some(v)) => format!(
                        "{{ type = \"${{1:{}}}\", package = \"{p}\", version = \"{v}\" }}",
                        m.ty
                    ),
                    (Some(p), None) => {
                        format!("{{ type = \"${{1:{}}}\", package = \"{p}\" }}", m.ty)
                    }
                    _ => format!("\"${{1:{}}}\"", m.ty),
                },
                None => "\"${1:type}\"".to_string(),
            };
            let separator = if inline { " " } else { "" };
            CompletionItem {
                label: entry.name.clone(),
                kind: Some(CompletionItemKind::FIELD),
                detail: Some(format!("{:?} - {}", entry.kind, entry.package).to_lowercase()),
                documentation: Some(markdown(describe_wire_entry(&entry))),
                insert_text: Some(format!("\"{}\" = {value}{separator}", entry.name)),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use lsp_types::Documentation;

    use super::super::test_support::{hover_text, rust_package};
    use super::*;
    use crate::analysis::components::tests::TestStore;

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn keys_complete_at_each_level_with_their_descriptions() {
        let items = completion("[generate]\n", Position::new(1, 0), &rust_package());
        assert!(
            labels(&items).contains(&"mode") && labels(&items).contains(&"wire"),
            "{:?}",
            labels(&items)
        );
        assert!(!labels(&items).contains(&"language"));
        let mode = items.iter().find(|i| i.label == "mode").unwrap();
        assert!(
            matches!(&mode.documentation, Some(Documentation::MarkupContent(m)) if m.value.contains("Emit form"))
        );
        let items = completion("[[generate.target]]\n", Position::new(1, 0), &rust_package());
        assert!(labels(&items).contains(&"language") && labels(&items).contains(&"flatten"));
        let items = completion("", Position::new(0, 0), &rust_package());
        assert_eq!(labels(&items), ["generate"]);
    }

    /// Each dependency's `[generate.target.dependency.<name>]` table, and
    /// `config` among its keys.
    #[test]
    fn a_dependency_table_completes_with_its_keys() {
        let mut context = rust_package();
        context.dependencies = vec!["shapes".into()];

        let items = completion("[", Position::new(0, 1), &context);
        assert!(labels(&items).contains(&"generate.target.dependency.shapes"), "{:?}", labels(&items));
        assert!(!labels(&items).contains(&"generate.variants"));
        let items = completion(
            "[[generate.target]]\nlanguage = \"rust\"\n\n[generate.target.dependency.shapes]\n",
            Position::new(4, 0),
            &context,
        );
        assert!(labels(&items).contains(&"config"), "{:?}", labels(&items));
        assert!(labels(&items).contains(&"path"), "{:?}", labels(&items));
    }

    #[test]
    fn enum_values_complete() {
        let items = completion("[generate]\nmode = ", Position::new(1, 7), &rust_package());
        assert_eq!(labels(&items), ["code", "lib"]);
        assert_eq!(items[0].insert_text.as_deref(), Some("\"code\""));
        let items = completion(
            "[[generate.target]]\nvalidate_on_decode = \"",
            Position::new(1, 22),
            &rust_package(),
        );
        assert_eq!(labels(&items), ["collect", "first"]);
        assert_eq!(items[0].insert_text.as_deref(), Some("collect"));
    }

    #[test]
    fn an_installed_generator_completes_and_hovers() {
        let at = |generator: &str| {
            let text = format!("[[generate.target]]\ngenerator = {generator}");
            let end = Position::new(1, 12 + generator.len() as u32);
            completion(&text, end, &rust_package())
        };
        assert_eq!(labels(&at("{ ")), ["name", "version"]);
        assert_eq!(labels(&at("{ name = \"acme/go\", ")), ["name", "version"]);
        assert!(at("{ name = \"").is_empty());
        let store = TestStore::new("completion");
        store.generator("acme/go", "1.0.0", "go", "1.20");
        store.generator("acme/go", "1.1.0", "go", "1.20");
        store.renderer("acme/pages", "0.1.0");
        assert_eq!(labels(&at("{ name = \"")), ["acme/go"]);
        assert_eq!(at("{ name = ")[0].insert_text.as_deref(), Some("\"acme/go\""));
        let versions = at("{ name = \"acme/go\", version = \"");
        assert_eq!(labels(&versions), ["1.1.0", "1.0.0"]);
        assert!(at("{ name = \"acme/go\" }").is_empty());

        let text = "[[generate.target]]\ngenerator = { name = \"acme/go\" }\n";
        let name = hover_text(text, Position::new(1, 15));
        assert!(name.contains("installed under"), "{name}");
        let generator = hover_text(text, Position::new(1, 2));
        assert!(generator.contains("installed\ncomponent"), "{generator}");
    }

    #[test]
    fn a_character_of_several_units_does_not_move_the_cursor() {
        // Counted as one character, the emoji put the cursor behind the `=`,
        // where a value goes.
        let items = completion(
            "[generate.wire]\n\"😀\"= 1\n",
            Position::new(1, 4),
            &rust_package(),
        );
        assert!(labels(&items).contains(&"com.acme.lines@1"));
    }

    #[test]
    fn language_completes_from_config_idp() {
        let items = completion(
            "[[generate.target]]\nlanguage = ",
            Position::new(1, 11),
            &rust_package(),
        );
        assert_eq!(labels(&items), ["rust"]);
        assert!(items[0].detail.as_deref().unwrap().contains("rust#1.85.0"));
    }

    #[test]
    fn wire_keys_complete_with_the_suggested_mapping() {
        let text = "[[generate.target]]\nlanguage = \"rust\"\nwire = { ";
        let items = completion(text, Position::new(2, 14), &rust_package());
        let lines = items
            .iter()
            .find(|i| i.label == "com.acme.lines@1")
            .expect("declared wire entry offered");
        assert_eq!(
            lines.insert_text.as_deref(),
            Some("\"com.acme.lines@1\" = { type = \"${1:acme::Lines}\", package = \"acme\", version = \"^1\" } ")
        );
        assert!(
            labels(&items).contains(&"comline.packed@1"),
            "the official ones too: {:?}",
            labels(&items)
        );
        let items = completion("[generate.wire]\n", Position::new(1, 0), &rust_package());
        assert!(labels(&items).contains(&"com.acme.lines@1"));
    }
}
