//! The JSON Schema of a `comline.toml`: what a key means, holds and takes.

use comline_codegen::config;
use serde_json::Value as Json;

/// The schema of `comline.toml`, derived from the CLI's own types.
pub fn schema() -> &'static Json {
    static SCHEMA: std::sync::OnceLock<Json> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(config::json_schema)
}

/// `node` with `$ref`s and single-branch `allOf`s followed.
pub fn deref(mut node: &Json) -> &Json {
    loop {
        if let Some(reference) = node.get("$ref").and_then(Json::as_str) {
            let name = reference.rsplit('/').next().unwrap_or_default();
            node = &schema()["definitions"][name];
        } else if let Some([only]) = node
            .get("allOf")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
        {
            node = only;
        } else {
            return node;
        }
    }
}

/// `node`, or of a value of several types (`generator`: a path, or `{ name =
/// "acme/go" }`), its table.
fn table_of(node: &Json) -> &Json {
    let node = deref(node);
    node.get("anyOf")
        .or_else(|| node.get("oneOf"))
        .and_then(Json::as_array)
        .and_then(|branches| {
            branches
                .iter()
                .map(deref)
                .find(|b| b.get("type").and_then(Json::as_str) == Some("object"))
        })
        .unwrap_or(node)
}

/// The schema of the value at `path` (keys from the root; `target` is an
/// array, so its element), and of its key's own entry, for its description.
pub fn schema_at(path: &[String]) -> Option<&'static Json> {
    let mut node = schema();
    for key in path {
        let here = table_of(node);
        node = match here.get("properties").and_then(|p| p.get(key.as_str())) {
            Some(property) => property,
            None => match here.get("additionalProperties") {
                Some(additional) if additional.is_object() => additional,
                _ => return None,
            },
        };
        if key == "target" {
            node = deref(node).get("items").unwrap_or(node);
        }
    }
    Some(node)
}

/// The description of the key at `path`: its own, else its type's.
pub fn description(path: &[String]) -> Option<String> {
    let node = schema_at(path)?;
    node.get("description")
        .or_else(|| deref(node).get("description"))
        .and_then(Json::as_str)
        .map(str::to_string)
}

/// The keys a table at `path` has, with their descriptions.
pub fn keys_at(path: &[String]) -> Vec<(String, String)> {
    let Some(node) = schema_at(path) else {
        return vec![];
    };
    let node = table_of(node);
    let node = node.get("items").map(deref).unwrap_or(node);
    node.get("properties")
        .and_then(Json::as_object)
        .map(|properties| {
            properties
                .iter()
                .map(|(k, v)| {
                    let doc = v.get("description").or_else(|| deref(v).get("description"));
                    (
                        k.clone(),
                        doc.and_then(Json::as_str).unwrap_or_default().to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The values the key at `path` takes, when it's an enum or a boolean.
pub fn values_at(path: &[String]) -> Vec<String> {
    let Some(node) = schema_at(path) else {
        return vec![];
    };
    let node = deref(node);
    // Of several types, the named values come from the string branch.
    let node = node
        .get("anyOf")
        .or_else(|| node.get("oneOf"))
        .and_then(Json::as_array)
        .and_then(|branches| branches.iter().map(deref).find(|b| b.get("enum").is_some()))
        .unwrap_or(node);
    if let Some(values) = node.get("enum").and_then(Json::as_array) {
        return values
            .iter()
            .filter_map(Json::as_str)
            .map(|v| format!("\"{v}\""))
            .collect();
    }
    if node.get("type").and_then(Json::as_str) == Some("boolean") {
        return vec!["true".into(), "false".into()];
    }
    vec![]
}

/// Whether `path` is an `wire` key: `generate.wire.<name>` or
/// `generate.target.wire.<name>`.
pub fn is_wire_key(path: &[String]) -> bool {
    matches!(path, [g, e, _] if g == "generate" && e == "wire")
        || matches!(path, [g, t, e, _] if g == "generate" && t == "target" && e == "wire")
}
