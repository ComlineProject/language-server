//! A `comline.toml` read against its schema: every key, where it is, and what's
//! wrong with the file whatever the package.

use comline_codegen::config;
use comline_components::{Installed, Kind};
use comline_core::schema::idl::annotations;
use lsp_types::DiagnosticSeverity;
use serde_json::{json, Value as Json};
use toml_edit::{ImDocument, Item, TableLike, Value};

use super::codes::{
    BAD_VALUE, COMPONENT, FIX_REPLACE, INVALID, MOVED_KEY, SYNTAX, UNKNOWN_KEY, UNTRUSTED,
    WRONG_TYPE,
};
use super::schema::{deref, schema};
use super::suggest::{closest, quoted_closest};
use crate::analysis::components::{self, Unusable};

/// The package a `comline.toml` names (`package = "../api"`, or
/// `package = { path = "../api" }`), as written: relative to the file's
/// directory. `None` when it names none, and the package is the one in its
/// own directory (docs#217).
pub fn package_path(text: &str) -> Option<String> {
    package_entry(&analyse(text)).and_then(|e| e.text.clone())
}

/// The entry holding the `package` path, in either form.
pub fn package_entry(analysis: &Analysis) -> Option<&Entry> {
    analysis
        .entries
        .iter()
        .find(|e| (e.path == ["package"] || e.path == ["package", "path"]) && e.text.is_some())
}

/// One key (or array element) of the file, where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Keys from the root; an array's elements share their key's path.
    pub path: Vec<String>,
    /// The `[[generate.target]]` block it's in, by index.
    pub target: Option<usize>,
    pub key: (usize, usize),
    pub value: Option<(usize, usize)>,
    /// The value, when it's a string.
    pub text: Option<String>,
}

/// A `[[generate.target]]` block.
#[derive(Debug, Clone, Default)]
pub struct Block {
    pub header: (usize, usize),
}

/// The file read: every key, and what's wrong with its shape.
pub struct Analysis {
    pub entries: Vec<Entry>,
    pub blocks: Vec<Block>,
    pub generate_header: Option<(usize, usize)>,
    pub problems: Vec<Problem>,
    pub parsed: bool,
}

pub struct Problem {
    pub span: (usize, usize),
    pub code: &'static str,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub data: Option<Json>,
}

impl Problem {
    /// An error with no fix data; anything else is set on top with `..`.
    pub fn error(span: (usize, usize), code: &'static str, message: String) -> Self {
        Problem {
            span,
            code,
            severity: DiagnosticSeverity::ERROR,
            message,
            data: None,
        }
    }

    /// `component`, used at `span`, isn't trusted yet. Nothing's wrong with the
    /// file, and the CLI asks.
    pub fn untrusted(span: (usize, usize), component: &Installed) -> Option<Self> {
        let why = components::untrusted(component)?;
        Some(Problem {
            severity: DiagnosticSeverity::WARNING,
            ..Problem::error(span, UNTRUSTED, why)
        })
    }
}

impl Analysis {
    /// The entry whose key or value is at `offset`, innermost first.
    pub fn entry_at(&self, offset: usize) -> Option<&Entry> {
        let within = |s: (usize, usize)| s.0 <= offset && offset <= s.1;
        self.entries
            .iter()
            .filter(|e| within(e.key) || e.value.is_some_and(within))
            .min_by_key(|e| {
                e.value
                    .map_or(e.key.1 - e.key.0, |v| v.1.max(e.key.1) - e.key.0)
            })
    }

    /// The string value of `key` in target block `target`.
    pub fn target_value(&self, target: usize, key: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.target == Some(target) && e.path.len() == 3 && e.path[2] == key)
    }

    /// The installed component that `key` names, `{ name = "acme/go" }`, at
    /// `path` in the target block `target`, and where it's named. The error is at
    /// the part that's wrong. `None` when it names none, or no store is known.
    pub fn component(
        &self,
        kind: Kind,
        target: Option<usize>,
        path: &[&str],
    ) -> Option<Result<(Installed, (usize, usize)), Problem>> {
        let part = |key: &str| {
            self.entries.iter().find(|e| {
                e.target == target
                    && e.path.split_last().is_some_and(|(k, p)| k == key && p == path)
            })
        };
        let name = part("name")?;
        let version = part("version");
        let at = |e: &Entry| e.value.unwrap_or(e.key);
        let error = |e: &Entry, code, message| Problem::error(at(e), code, message);
        // One that isn't a string was reported already.
        let written = match version {
            Some(version) => Some((version, version.text.as_deref()?)),
            None => None,
        };
        let found = components::named(kind, name.text.as_deref()?, written.map(|(_, v)| v))?;
        Some(found.map(|component| (component, at(name))).map_err(|e| match e {
            Unusable::Name(why) => error(name, BAD_VALUE, why),
            Unusable::Version(why) => error(version.unwrap_or(name), BAD_VALUE, why),
            Unusable::MissingVersion(why) => error(version.unwrap_or(name), COMPONENT, why),
            Unusable::Missing(why) | Unusable::Component(why) => error(name, COMPONENT, why),
        }))
    }

    /// [`Analysis::component`] for the `generator` of target block `target`.
    pub fn target_component(
        &self,
        target: usize,
    ) -> Option<Result<(Installed, (usize, usize)), Problem>> {
        self.component(
            Kind::Generator,
            Some(target),
            &["generate", "target", "generator"],
        )
    }
}

/// Read `text`, collecting every key and every shape problem.
pub fn analyse(text: &str) -> Analysis {
    let mut analysis = Analysis {
        entries: vec![],
        blocks: vec![],
        generate_header: None,
        problems: vec![],
        parsed: false,
    };
    let document = match ImDocument::parse(text) {
        Ok(document) => document,
        Err(e) => {
            let span = e.span().map_or((0, 0), |r| (r.start, r.end.max(r.start)));
            analysis.problems.push(Problem::error(span, SYNTAX, e.message().trim().to_string()));
            return analysis;
        }
    };
    analysis.parsed = true;
    let root = document.as_table();
    let mut walk = Walk {
        analysis: &mut analysis,
        text,
    };
    walk.table(
        root,
        root.span().map(range).unwrap_or((0, 0)),
        schema(),
        &[],
        None,
    );
    analysis
}

pub fn range(r: std::ops::Range<usize>) -> (usize, usize) {
    (r.start, r.end)
}

/// The TOML value walked, whatever holds it.
enum Node<'a> {
    Table(&'a dyn TableLike),
    Array(Vec<(Node<'a>, (usize, usize))>),
    Str(&'a str),
    Int(i64),
    Float,
    Bool,
    Datetime,
}

impl Node<'_> {
    fn type_name(&self) -> &'static str {
        match self {
            Node::Table(_) => "object",
            Node::Array(_) => "array",
            Node::Str(_) => "string",
            Node::Int(_) => "integer",
            Node::Float => "number",
            Node::Bool => "boolean",
            Node::Datetime => "datetime",
        }
    }

    fn shown(&self) -> &'static str {
        match self {
            Node::Table(_) => "a table",
            Node::Array(_) => "an array",
            Node::Str(_) => "a string",
            Node::Int(_) => "an integer",
            Node::Float => "a float",
            Node::Bool => "a boolean",
            Node::Datetime => "a date-time",
        }
    }
}

fn shown_type(schema_type: &str) -> &'static str {
    match schema_type {
        "object" => "a table",
        "array" => "an array",
        "string" => "a string",
        "integer" => "an integer",
        "number" => "a number",
        "boolean" => "a boolean (`true` or `false`)",
        _ => "something else",
    }
}

fn node_of(item: &Item) -> Option<(Node<'_>, Option<(usize, usize)>)> {
    Some(match item {
        Item::None => return None,
        Item::Table(t) => (Node::Table(t), t.span().map(range)),
        Item::ArrayOfTables(a) => (
            Node::Array(
                a.iter()
                    .map(|t| (Node::Table(t), t.span().map(range).unwrap_or((0, 0))))
                    .collect(),
            ),
            a.span().map(range),
        ),
        Item::Value(v) => (value_node(v), v.span().map(range)),
    })
}

fn value_node(value: &Value) -> Node<'_> {
    match value {
        Value::String(s) => Node::Str(s.value()),
        Value::Integer(i) => Node::Int(*i.value()),
        Value::Float(_) => Node::Float,
        Value::Boolean(_) => Node::Bool,
        Value::Datetime(_) => Node::Datetime,
        Value::Array(a) => Node::Array(
            a.iter()
                .map(|v| (value_node(v), v.span().map(range).unwrap_or((0, 0))))
                .collect(),
        ),
        Value::InlineTable(t) => Node::Table(t),
    }
}

struct Walk<'a, 'b> {
    analysis: &'a mut Analysis,
    text: &'b str,
}

impl Walk<'_, '_> {
    fn problem(
        &mut self,
        span: (usize, usize),
        code: &'static str,
        message: String,
        data: Option<Json>,
    ) {
        self.analysis.problems.push(Problem {
            data,
            ..Problem::error(span, code, message)
        });
    }

    fn table(
        &mut self,
        table: &dyn TableLike,
        span: (usize, usize),
        node: &Json,
        path: &[String],
        target: Option<usize>,
    ) {
        let node = deref(node);
        let properties = node.get("properties").and_then(Json::as_object);
        let additional = node.get("additionalProperties").filter(|a| a.is_object());
        for (key, item) in table.iter() {
            let Some((key_ref, _)) = table.get_key_value(key) else {
                continue;
            };
            let key_span = key_ref.span().map(range).unwrap_or(span);
            let mut here = path.to_vec();
            here.push(key.to_string());
            let child = properties.and_then(|p| p.get(key)).or(additional);
            let Some(child) = child else {
                self.unknown(key, key_span, &here, properties, item, target);
                continue;
            };
            let Some((value, value_span)) = node_of(item) else {
                continue;
            };
            let text = match &value {
                Node::Str(s) => Some(s.to_string()),
                _ => None,
            };
            self.analysis.entries.push(Entry {
                path: here.clone(),
                target,
                key: key_span,
                value: value_span
                    .filter(|_| !matches!(item, Item::Table(_) | Item::ArrayOfTables(_))),
                text,
            });
            if here == ["generate"] {
                self.analysis.generate_header = Some(value_span.unwrap_or(key_span));
            }
            self.value(value, value_span.unwrap_or(key_span), child, &here, target);
        }
        if let Some(required) = node.get("required").and_then(Json::as_array) {
            for name in required.iter().filter_map(Json::as_str) {
                if !table.contains_key(name) {
                    self.problem(span, INVALID, format!("this needs `{name}`"), None);
                }
            }
        }
    }

    fn unknown(
        &mut self,
        key: &str,
        span: (usize, usize),
        path: &[String],
        properties: Option<&serde_json::Map<String, Json>>,
        item: &Item,
        target: Option<usize>,
    ) {
        let parent = &path[..path.len() - 1];
        if key == "default_envelope" && (parent == ["generate"] || target.is_some()) {
            let written = item.as_str().unwrap_or(annotations::DEFAULT_ENVELOPE);
            let envelope = annotations::canonical_value("envelope", written).unwrap_or(written);
            let span = item.span().map(|v| (span.0, v.end)).unwrap_or(span);
            self.problem(
                span,
                MOVED_KEY,
                format!(
                    "`default_envelope` moved from {} to config.idp\n  help: drop it here, and declare the \
                     package's envelope in config.idp:\n      wire = {{ envelope = \"{envelope}\" }}\n  Protocols \
                     with no `@envelope` default to `{}` without it.",
                    config::FILE_NAME,
                    annotations::DEFAULT_ENVELOPE
                ),
                Some(json!({ "fix": FIX_REPLACE, "candidates": [], "remove_line": true })),
            );
            return;
        }
        let names: Vec<&str> = properties
            .map(|p| p.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let candidates = closest(key, &names);
        let place = if parent.is_empty() {
            "at the top level".to_string()
        } else if let (Some(_), Some(within @ [_, ..])) = (target, parent.get(2..)) {
            format!("in the target's `{}`", within.join("."))
        } else if target.is_some() {
            "in `[[generate.target]]`".to_string()
        } else {
            format!("in `[{}]`", parent.join("."))
        };
        let mut message = format!("unknown key `{key}` {place}");
        match candidates.first() {
            Some(best) => message.push_str(&format!(" - did you mean `{best}`?")),
            None if !names.is_empty() => message.push_str(&format!(
                " - expected one of {}",
                names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            None => {}
        }
        self.problem(
            span,
            UNKNOWN_KEY,
            message,
            Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
        );
    }

    fn value(
        &mut self,
        value: Node<'_>,
        span: (usize, usize),
        node: &Json,
        path: &[String],
        target: Option<usize>,
    ) {
        let node = deref(node);
        let key = path.last().map(String::as_str).unwrap_or_default();
        // A value of one of several types (`validate_on_decode`: a mode, or
        // `{ off = "why" }`): checked against the branch of its type.
        if let Some(branches) = node
            .get("anyOf")
            .or_else(|| node.get("oneOf"))
            .and_then(Json::as_array)
        {
            let matching = branches
                .iter()
                .find(|b| deref(b).get("type").and_then(Json::as_str) == Some(value.type_name()));
            match matching {
                Some(branch) => self.value(value, span, branch, path, target),
                None => {
                    let expected: Vec<&str> = branches
                        .iter()
                        .filter_map(|b| deref(b).get("type").and_then(Json::as_str))
                        .map(shown_type)
                        .collect();
                    self.problem(
                        span,
                        WRONG_TYPE,
                        format!(
                            "`{key}` should be {}, not {}",
                            expected.join(" or "),
                            value.shown()
                        ),
                        None,
                    );
                }
            }
            return;
        }
        if let Some(expected) = node.get("type").and_then(Json::as_str) {
            if expected != value.type_name() {
                self.problem(
                    span,
                    WRONG_TYPE,
                    format!(
                        "`{key}` should be {}, not {}",
                        shown_type(expected),
                        value.shown()
                    ),
                    None,
                );
                return;
            }
        }
        match value {
            Node::Str(s) if key == "validate_on_decode" && s == "off" => {
                // Not running validators is a give-up, and says why (core#98).
                self.problem(
                    span,
                    BAD_VALUE,
                    "`validate_on_decode = \"off\"` - not running validators is a give-up and \
                     needs its reason: `validate_on_decode = { off = \"why\" }`"
                        .to_string(),
                    Some(json!({ "fix": FIX_REPLACE, "candidates": ["{ off = \"why\" }"] })),
                );
            }
            Node::Str(s) => {
                if let Some(allowed) = node.get("enum").and_then(Json::as_array) {
                    let allowed: Vec<&str> = allowed.iter().filter_map(Json::as_str).collect();
                    if !allowed.contains(&s) {
                        let candidates = quoted_closest(s, &allowed);
                        self.problem(
                            span,
                            BAD_VALUE,
                            format!(
                                "`{key} = \"{s}\"` - expected one of {}",
                                allowed
                                    .iter()
                                    .map(|a| format!("`{a}`"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                            Some(json!({ "fix": FIX_REPLACE, "candidates": candidates })),
                        );
                    }
                }
            }
            Node::Int(i) => {
                if let Some(min) = node.get("minimum").and_then(Json::as_i64) {
                    if i < min {
                        let message = if key == "timeout" {
                            format!("`timeout = {i}` - it's in seconds, and must be at least {min}")
                        } else {
                            format!("`{key}` must be at least {min}")
                        };
                        self.problem(span, BAD_VALUE, message, None);
                    }
                }
            }
            Node::Table(table) => self.table(table, span, node, path, target),
            Node::Array(items) => {
                let item_schema = node.get("items").cloned().unwrap_or(Json::Null);
                for (index, (item, item_span)) in items.into_iter().enumerate() {
                    let target = if path == ["generate", "target"] {
                        self.analysis.blocks.push(Block {
                            header: header_span(self.text, item_span),
                        });
                        Some(index)
                    } else {
                        target
                    };
                    if let Node::Str(s) = &item {
                        self.analysis.entries.push(Entry {
                            path: path.to_vec(),
                            target,
                            key: item_span,
                            value: Some(item_span),
                            text: Some(s.to_string()),
                        });
                    }
                    self.value(item, item_span, &item_schema, path, target);
                }
            }
            Node::Float | Node::Bool | Node::Datetime => {}
        }
    }
}

/// A `[[generate.target]]` table's header line, from the table's span.
fn header_span(text: &str, span: (usize, usize)) -> (usize, usize) {
    let start = span.0.min(text.len());
    let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
    (start, end.min(span.1.max(start)).max(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_path_reads_either_form() {
        assert_eq!(package_path("package = \"../api\"\n").as_deref(), Some("../api"));
        assert_eq!(
            package_path("package = { path = \"../api\" }\n").as_deref(),
            Some("../api")
        );
        assert_eq!(package_path("[generate]\nout = \"x\"\n"), None);
    }
}
