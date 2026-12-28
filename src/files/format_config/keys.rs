//! The keys of a `format.idf`, and what each means and takes.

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

/// The keys a block takes: the file itself, or a rule. Selectors, in `rules`,
/// aren't a list of keys.
pub fn keys_in(block: &[&str]) -> Option<&'static [Key]> {
    match block {
        [] => Some(KEYS),
        [RULES, _] => Some(RULE_KEYS),
        _ => None,
    }
}

/// `key` as a hover, or a completion's documentation, says it.
pub fn describe(key: &Key) -> String {
    let mut text = format!("**`{}`**\n\n{}", key.name, key.description);
    if !key.values.is_empty() {
        text.push('\n');
    }
    for (value, meaning) in key.values {
        text.push_str(&format!("\n- `{value}` - {meaning}"));
    }
    if let Some((first, last)) = key.range {
        text.push_str(&format!("\n\nFrom {first} to {last}."));
    }
    if let Some(default) = key.default {
        text.push_str(&format!("\n\nDefault: `{default}`"));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use comline_formatter::config::{idf, Config, IDF_FILE};
    use comline_formatter::rules::MAX_SPACES;

    use super::*;
    use crate::files::format_config::diagnostics;

    /// The first thing wrong in `text`.
    fn refused(text: &str) -> Option<String> {
        diagnostics(text, None).into_iter().next().map(|d| d.message)
    }

    fn accepts(line: &str) -> bool {
        diagnostics(line, None).is_empty()
    }

    #[test]
    fn the_keys_are_the_formatters() {
        let unknown = refused("nope = 1").unwrap();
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
            if let Some((_, theirs)) = refused(&format!("{} = nope", key.name))
                .as_deref()
                .and_then(|message| message.split_once("it has "))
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
}
