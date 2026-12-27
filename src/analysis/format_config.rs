//! `format.idf`, how a package's files are formatted: what's wrong in one,
//! and what its keys mean.
//!
//! The formatter reads it here too ([`comline_formatter::config`]), so what's
//! an error is what `comline fmt` refuses, in its words. It stops at the first
//! mistake; the editor shows every one.

use std::ops::Range;
use std::path::{Path, PathBuf};

use comline_formatter::config::{idf, Config, ConfigError, Entry, Value, IDF_FILE, KDL_FILE};
use lsp_types::{self as lsp, Diagnostic, DiagnosticSeverity, Url};

use crate::analysis::diagnostics::generate_diagnostics;
use crate::parser;
use crate::util::{byte_range_to_lsp_range, comments_and_strings, comline_diagnostic, is_ident_char};

/// The `code` of a setting the formatter refuses.
pub const INVALID: &str = "format-config::invalid";
/// The `code` of an `extends` that leads to no config.
pub const EXTENDS: &str = "format-config::extends";
/// The `code` of a `format.idf` next to a `comline-format.kdl`.
pub const TWO_FILES: &str = "format-config::two-files";

/// What the formatter puts in front of the file, so that the grammar of a
/// `config.idp` reads it: a line of its own.
const HEADER: &str = "congregation format\n";

/// Whether `uri` is a formatter config: `format.idf`, or one by another name
/// that it `extends`.
pub fn is_format_config(uri: &Url) -> bool {
    uri.path().ends_with(".idf")
}

/// A key of the file.
pub struct Key {
    pub name: &'static str,
    pub description: &'static str,
    /// The names it takes, with what each means. Empty for a number, a path
    /// and `rules`.
    pub values: &'static [(&'static str, &'static str)],
    /// The numbers it takes, first to last.
    pub range: Option<(i64, i64)>,
    /// What it is when no file sets it.
    pub default: Option<&'static str>,
}

/// Every key, in the order completion offers them. The formatter keeps its own
/// tables private: the tests hold this one to them.
pub const KEYS: &[Key] = &[
    Key {
        name: "style_edition",
        description: "The edition of the style. It fixes what the defaults and the presets mean, \
                      so a newer formatter doesn't format the same files differently.",
        values: &[("1", "The first edition.")],
        range: None,
        default: Some("1"),
    },
    Key {
        name: "extends",
        description: "Another config file to start from, `.idf` or `.kdl`: a path from this file's \
                      directory. What this file sets goes over it.",
        values: &[],
        range: None,
        default: None,
    },
    Key {
        name: "indent",
        description: "What a level of indentation is made of.",
        values: &[
            ("spaces", "`indent_width` spaces a level."),
            ("tabs", "One tab a level."),
        ],
        range: None,
        default: Some("spaces"),
    },
    Key {
        name: "indent_width",
        description: "How many spaces a level of indentation is, with `indent = spaces`.",
        values: &[],
        range: Some((1, 16)),
        default: Some("4"),
    },
    Key {
        name: "tab_width",
        description: "How wide a tab counts as when a line is measured against `max_width`.",
        values: &[],
        range: Some((1, 16)),
        default: Some("4"),
    },
    Key {
        name: "max_width",
        description: "The widest a line should be. One goes past it only when nothing in it is \
                      left to break.",
        values: &[],
        range: Some((20, 1000)),
        default: Some("100"),
    },
    Key {
        name: "newline",
        description: "The line break written between lines.",
        values: &[("lf", "`\\n`, as on Linux and macOS."), ("crlf", "`\\r\\n`, as on Windows.")],
        range: None,
        default: Some("lf"),
    },
    Key {
        name: "blank_lines",
        description: "What happens to the blank lines between items. `max_blank_lines` sets a \
                      number instead, and wins over this.",
        values: &[
            ("keep", "One is kept where there are any."),
            ("collapse", "None is kept."),
        ],
        range: None,
        default: Some("keep"),
    },
    Key {
        name: "max_blank_lines",
        description: "The most blank lines kept in a row.",
        values: &[],
        range: Some((0, 10)),
        default: Some("1"),
    },
    Key {
        name: "empty_blocks",
        description: "How a block with nothing in it is written.",
        values: &[
            ("closed", "`struct A {}`"),
            ("open", "`struct A {`, and `}` on the next line."),
        ],
        range: None,
        default: Some("closed"),
    },
    Key {
        name: "braces",
        description: "Where the `{` of a block goes. Schemas only.",
        values: &[
            ("same_line", "`struct A {`"),
            ("next_line", "`struct A`, and `{` on the next line."),
        ],
        range: None,
        default: Some("same_line"),
    },
    Key {
        name: "fields",
        description: "How the fields of a struct, an error or a validator line up.",
        values: &[
            ("plain", "`name: type`, one space after the colon."),
            ("aligned", "Their types in one column, where every line still fits in `max_width`."),
        ],
        range: None,
        default: Some("plain"),
    },
    Key {
        name: "annotations",
        description: "The spaces around an annotation's `=`.",
        values: &[
            ("spaced", "`@id = 3`, `Range(min = 1)`"),
            ("tight", "`@id=3`, `Range(min=1)`"),
        ],
        range: None,
        default: Some("spaced"),
    },
    Key {
        name: "colons",
        description: "The spaces around a `:`.",
        values: &[("after", "`name: u8`"), ("around", "`name : u8`")],
        range: None,
        default: Some("after"),
    },
    Key {
        name: RULES,
        description: "Spaces before and after one part of a construct, over what the style puts \
                      there:\n\n\
                      ```comline-format\n\
                      rules = {\n    struct::name = { space_before = 3 }\n    colon = { space_after = 2 }\n}\n\
                      ```\n\n\
                      `struct::name` is the name of a struct, `colon` every colon. The more \
                      specific rule wins.",
        values: &[],
        range: None,
        default: None,
    },
];

/// The key of the table of rules.
pub const RULES: &str = "rules";

/// What a rule sets.
pub const RULE_KEYS: &[Key] = &[
    Key {
        name: "space_before",
        description: "How many spaces go before it, where the style keeps it on one line with \
                      what's before.",
        values: &[],
        range: Some((0, 8)),
        default: None,
    },
    Key {
        name: "space_after",
        description: "How many spaces go after it, where the style keeps it on one line with \
                      what's after.",
        values: &[],
        range: Some((0, 8)),
        default: None,
    },
];

/// Everything wrong with `text`, the config file at `path`. Without a path
/// (there is no file system in a browser) what it extends isn't read.
pub fn diagnostics(text: &str, path: Option<&Path>) -> Vec<Diagnostic> {
    // By the server's own parser first, which refuses what is nested too deep
    // for the formatter's.
    let congregation = format!("{HEADER}{text}");
    if let Err(errors) = parser::parse_idp(&congregation) {
        return generate_diagnostics(&congregation, &errors)
            .into_iter()
            .map(|error| Diagnostic {
                range: lsp::Range::new(below_header(error.range.start), below_header(error.range.end)),
                // A fix has places of its own, which are off by the header.
                data: None,
                ..error
            })
            .collect();
    }

    let mut found = vec![];
    let mut report = |span: Option<Range<usize>>, code: &str, message: String| {
        let span = span.unwrap_or(0..text.lines().next().map_or(0, str::len));
        found.push(comline_diagnostic(
            byte_range_to_lsp_range(text, span.start, span.end),
            DiagnosticSeverity::ERROR,
            Some(code),
            message,
        ));
    };

    if path.is_some_and(|path| path.ends_with(IDF_FILE) && path.with_file_name(KDL_FILE).is_file()) {
        let message = format!("this directory has a {KDL_FILE} too, and the formatter takes neither: keep one");
        report(None, TWO_FILES, message);
    }

    let file = path.unwrap_or(Path::new(IDF_FILE));
    let mut entries = match idf::entries(file, text) {
        Ok(entries) => entries,
        Err(error) => {
            report(error.span, INVALID, error.message);
            return found;
        }
    };
    let extends = entries.iter().find(|entry| entry.key == "extends");
    let base = extends.and_then(|entry| {
        extended(&entry.value, path).unwrap_or_else(|message| {
            report(Some(entry.span.clone()), EXTENDS, message);
            None
        })
    });
    // It stops at the first mistake: that one is taken out, and the rest read
    // again.
    while let Err(ConfigError { span, message, .. }) = Config::resolve(file, text, &entries, base.clone()) {
        let more = span.as_ref().is_some_and(|span| take_out(&mut entries, span));
        report(span.filter(|_| more), INVALID, message);
        if !more {
            break;
        }
    }
    found
}

/// Where `position`, in the text with [`HEADER`] before it, is in the file.
fn below_header(position: lsp::Position) -> lsp::Position {
    match position.line {
        0 => lsp::Position::new(0, 0),
        line => lsp::Position::new(line - 1, position.character),
    }
}

/// The config that `extends`, in the file at `path`, names, as it is on disk.
/// Or why it can't be read.
fn extended(extends: &Value, path: Option<&Path>) -> Result<Option<(PathBuf, Config)>, String> {
    let Value::Name(relative) = extends else {
        return Err(format!("`extends` is a path to a config file, not {extends}"));
    };
    let Some(path) = path else {
        return Ok(None);
    };
    let base = path.parent().unwrap_or(Path::new(".")).join(relative);
    let canonical = base
        .canonicalize()
        .map_err(|e| format!("can't read `{relative}`: {e}"))?;
    if path.canonicalize().is_ok_and(|path| path == canonical) {
        return Err(format!("`{relative}` is this file"));
    }
    match Config::load(&base) {
        // Its rules were checked as it loaded. Left in, the formatter compares
        // them again, by places in the other file that this one may not have.
        Ok(config) => Ok(Some((base, Config { rules: vec![], ..config }))),
        Err(ConfigError { message, at, .. }) => {
            let at = at.map_or(String::new(), |(line, column)| format!(":{line}:{column}"));
            Err(format!("`{relative}`{at}: {message}"))
        }
    }
}

/// Takes the entry or the rule at `span` out of `entries`. Whether there was one.
fn take_out(entries: &mut Vec<Entry>, span: &Range<usize>) -> bool {
    if let Some(i) = entries.iter().position(|entry| entry.span == *span) {
        entries.remove(i);
        return true;
    }
    entries.iter_mut().any(|entry| {
        let Value::Rules(rules) = &mut entry.value else {
            return false;
        };
        let at = rules.iter().position(|rule| rule.span == *span);
        at.map(|i| rules.remove(i)).is_some()
    })
}

/// A `key = value` as far as it's written, in a file that needn't parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    /// The keys of the blocks around it, outermost first.
    pub block: Vec<String>,
    /// Where its key is.
    pub key: (usize, usize),
    /// Where its value is: a word or a string. `None` for a block, and while
    /// there is none.
    pub value: Option<(usize, usize)>,
}

/// What can follow the end of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Key,
    /// A key is there, its `=` isn't.
    Equals,
    /// The value of this key.
    Value(String),
}

/// A file read word by word, so that it says something while it's typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    pub assignments: Vec<Assignment>,
    /// The keys of the blocks still open at the end.
    pub block: Vec<String>,
    pub next: Next,
}

/// Whether `c` can be in a word: a key, a selector (`struct::name`), a name or
/// a number.
pub fn is_word_char(c: char) -> bool {
    is_ident_char(c) || c == ':'
}

pub fn outline(text: &str) -> Outline {
    let mut outline = Outline {
        assignments: vec![],
        block: vec![],
        next: Next::Key,
    };
    // The last word that can be a key.
    let mut key = None;
    let mut skipped = comments_and_strings(text).peekable();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let mut word = None;
        if let Some(found) = skipped.next_if(|found| found.start == at) {
            word = found.is_string.then_some((at, found.end));
            at = found.end;
        } else if is_word_char(c) {
            let end = text.len() - text[at..].trim_start_matches(is_word_char).len();
            word = Some((at, end));
            at = end;
        } else {
            match c {
                '=' => {
                    if let Some(key) = key.take() {
                        outline.assignments.push(Assignment {
                            block: outline.block.clone(),
                            key,
                            value: None,
                        });
                        outline.next = Next::Value(text[key.0..key.1].to_string());
                    }
                }
                '{' => {
                    let key = match std::mem::replace(&mut outline.next, Next::Key) {
                        Next::Value(key) => key,
                        // No key: a block all the same, of nothing known.
                        _ => String::new(),
                    };
                    outline.block.push(key);
                }
                '}' => {
                    outline.block.pop();
                    outline.next = Next::Key;
                    key = None;
                }
                _ => {}
            }
            at += c.len_utf8();
        }
        if let Some(word) = word {
            if let Next::Value(_) = outline.next {
                if let Some(assignment) = outline.assignments.last_mut() {
                    assignment.value = Some(word);
                }
                outline.next = Next::Key;
            } else {
                key = Some(word);
                outline.next = Next::Equals;
            }
        }
    }
    outline
}

#[cfg(test)]
mod tests {
    use super::*;
    use comline_formatter::rules::MAX_SPACES;
    use lsp_types::Position;

    /// The messages of `text`'s diagnostics, each with the text it's at.
    fn found(text: &str, path: Option<&Path>) -> Vec<(String, String)> {
        diagnostics(text, path)
            .into_iter()
            .map(|d| {
                let at = |p| crate::util::position_to_offset(text, p).unwrap();
                (text[at(d.range.start)..at(d.range.end)].to_string(), d.message)
            })
            .collect()
    }

    /// `files` in a directory that only the test called `name` uses.
    fn dir(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("comline-format-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn accepts(line: &str) -> bool {
        diagnostics(line, None).is_empty()
    }

    #[test]
    fn the_keys_are_the_formatters() {
        let unknown = &found("nope = 1", None)[0].1;
        let known = unknown.split_once("known: ").unwrap().1;
        let mut theirs: Vec<&str> = known.split(", ").map(|key| key.trim_matches('`')).collect();
        let mut ours: Vec<&str> = KEYS.iter().map(|key| key.name).collect();
        theirs.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn the_values_are_the_formatters() {
        for key in KEYS {
            for (value, _) in key.values {
                assert!(accepts(&format!("{} = {value}", key.name)), "{} = {value}", key.name);
            }
            // A preset's error names every one it has.
            if let Some((_, theirs)) = found(&format!("{} = nope", key.name), None)[..]
                .first()
                .and_then(|(_, message)| message.split_once("it has "))
            {
                let ours: Vec<String> = key.values.iter().map(|(name, _)| format!("`{name}`")).collect();
                assert_eq!(ours.join(", "), theirs, "{}", key.name);
            }
        }
    }

    #[test]
    fn the_ranges_are_the_formatters() {
        assert!(RULE_KEYS.iter().all(|key| key.range == Some((0, MAX_SPACES as i64))));
        for key in KEYS {
            let Some((first, last)) = key.range else { continue };
            for (n, taken) in [(first, true), (last, true), (last + 1, false)] {
                assert_eq!(accepts(&format!("{} = {n}", key.name)), taken, "{} = {n}", key.name);
            }
            if first > 0 {
                assert!(!accepts(&format!("{} = {}", key.name, first - 1)), "{}", key.name);
            }
        }
    }

    #[test]
    fn the_defaults_are_the_formatters() {
        let described = Config::default().describe();
        for line in described.lines() {
            let (name, value) = line.split("//").next().unwrap().split_once(" = ").unwrap();
            let key = KEYS.iter().find(|key| key.name == name).unwrap();
            assert_eq!(key.default, Some(value.trim()), "{name}");
        }
        // The presets that aren't a value of their own: naming the default one
        // changes nothing.
        for name in ["blank_lines", "annotations", "colons"] {
            let default = KEYS.iter().find(|key| key.name == name).unwrap().default.unwrap();
            let text = format!("{name} = {default}");
            let entries = idf::entries(Path::new(IDF_FILE), &text).unwrap();
            let config = Config::resolve(Path::new(IDF_FILE), &text, &entries, None).unwrap();
            assert_eq!(config.settings(), Config::default().settings(), "{text}");
        }
    }

    #[test]
    fn a_whole_config_is_fine() {
        let text = "// Ours.\nstyle_edition = 1\nindent = tabs\nmax_width = 120\nnewline = \"crlf\"\n\n\
                    rules = {\n    struct::name = { space_before = 3 }\n    colon = { space_before = 0 space_after = 2 }\n}\n";
        assert_eq!(diagnostics(text, None), vec![]);
        assert_eq!(diagnostics("", None), vec![]);
        assert_eq!(diagnostics("// Nothing yet.\n", None), vec![]);
    }

    #[test]
    fn every_mistake_is_shown_where_it_is() {
        let text = "indent = tab\nmax_width = 5\nwidth = 80\nfields = plain\nfields = aligned\n\
                    rules = {\n    struct::nam = { space_before = 3 }\n    colon = { space_after = 99 }\n}\n";
        let found = found(text, None);
        let expect = [
            ("fields = aligned", "`fields` is set twice; first on line 4"),
            ("indent = tab", "`indent` has no preset `tab`"),
            ("max_width = 5", "`max_width` is from 20 to 1000, not 5"),
            ("width = 80", "unknown setting `width`"),
            ("struct::nam = { space_before = 3 }", "no slot is called `nam`; did you mean"),
            ("colon = { space_after = 99 }", "`space_after` is a number of spaces from 0 to 8, not 99"),
        ];
        assert_eq!(found.len(), expect.len(), "{found:#?}");
        for ((at, message), (expected_at, start)) in found.iter().zip(expect) {
            assert_eq!(at, expected_at);
            assert!(message.starts_with(start), "{message}");
        }
    }

    #[test]
    fn a_syntax_error_is_on_its_own_line() {
        let found = diagnostics("indent = tabs\nmax_width = = 3\n", None);
        assert!(!found.is_empty());
        assert!(found.iter().all(|d| d.range.start.line == 1), "{found:#?}");

        let unclosed = diagnostics("rules = {\n", None);
        assert_eq!(unclosed[0].range.start, Position::new(0, 8), "{unclosed:#?}");
    }

    #[test]
    fn what_nests_too_deep_is_an_error_not_a_crash() {
        let text = format!("rules = {}1{}", "{ a = ".repeat(10_000), " }".repeat(10_000));
        assert_eq!(diagnostics(&text, None).len(), 1);
    }

    #[test]
    fn what_it_extends_is_read_from_disk() {
        let dir = dir(
            "extends",
            &[
                ("shared/format.idf", "max_width = 120\n"),
                ("shared/broken.idf", "indent = tabs\nmax_width = 5\n"),
                ("app/format.idf", ""),
                ("app/back.idf", "extends = \"format.idf\"\n"),
            ],
        );
        let app = dir.join("app/format.idf");
        let messages = |text: &str| -> Vec<String> {
            found(text, Some(&app)).into_iter().map(|(_, message)| message).collect()
        };
        assert_eq!(messages("extends = \"../shared/format.idf\"\n"), Vec::<String>::new());
        assert_eq!(messages("extends = \"back.idf\"\n"), Vec::<String>::new(), "it doesn't on disk yet");
        assert!(messages("extends = \"nowhere.idf\"\n")[0].starts_with("can't read `nowhere.idf`"));
        assert_eq!(messages("extends = \"format.idf\"\n"), ["`format.idf` is this file"]);
        assert_eq!(messages("extends = 3\n"), ["`extends` is a path to a config file, not 3"]);
        // The other file's mistake, and this one's own.
        assert_eq!(
            messages("extends = \"../shared/broken.idf\"\nmax_width = 7\n"),
            [
                "`../shared/broken.idf`:2:1: `max_width` is from 20 to 1000, not 5",
                "`max_width` is from 20 to 1000, not 7",
            ]
        );

        // A preset of its and a rule of its over it, which is fine there.
        let text = "// \u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\ncolons = around\nrules = {\n    colon = { space_after = 2 }\n}\n";
        std::fs::write(dir.join("shared/rules.idf"), text).unwrap();
        let text = "extends = \"../shared/rules.idf\"\n// \u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\n";
        assert_eq!(messages(text), Vec::<String>::new());

        std::fs::write(&app, "extends = \"back.idf\"\n").unwrap();
        assert!(messages("extends = \"back.idf\"\n")[0].contains("a cycle"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn two_configs_in_one_directory_are_an_error() {
        let dir = dir("both", &[("comline-format.kdl", "indent tabs\n")]);
        let text = "indent = tabs\n";
        let messages = found(text, Some(&dir.join("format.idf")));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].1.contains("comline-format.kdl too"), "{messages:?}");
        // Only the name that's searched for: any other is there to be extended.
        assert_eq!(found(text, Some(&dir.join("shared.idf"))), vec![]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_outline_says_what_comes_next() {
        let next = |text: &str| {
            let outline = outline(text);
            (outline.block, outline.next)
        };
        let block = |keys: &[&str]| keys.iter().map(|key| key.to_string()).collect::<Vec<_>>();
        assert_eq!(next(""), (block(&[]), Next::Key));
        assert_eq!(next("indent"), (block(&[]), Next::Equals));
        assert_eq!(next("indent ="), (block(&[]), Next::Value("indent".into())));
        assert_eq!(next("newline = \"lf\"\n"), (block(&[]), Next::Key));
        assert_eq!(next("indent = // {\n"), (block(&[]), Next::Value("indent".into())));
        assert_eq!(next("rules = {\n"), (block(&["rules"]), Next::Key));
        assert_eq!(
            next("rules = { struct::name = { space_before = 3 "),
            (block(&["rules", "struct::name"]), Next::Key)
        );
        assert_eq!(next("rules = { colon = { } }\n"), (block(&[]), Next::Key));
    }
}
