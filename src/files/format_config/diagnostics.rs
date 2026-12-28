//! What's wrong in a `format.idf`. The formatter stops at the first mistake; the
//! editor shows every one.

use std::ops::Range;
use std::path::{Path, PathBuf};

use comline_formatter::config::{idf, Config, ConfigError, Entry, Value, IDF_FILE, KDL_FILE};
use lsp_types::{self as lsp, Diagnostic, DiagnosticSeverity};

use crate::analysis::diagnostics::generate_diagnostics;
use crate::parser;
use crate::util::{byte_range_to_lsp_range, comline_diagnostic};

/// The `code` of a setting the formatter refuses.
pub const INVALID: &str = "format-config::invalid";
/// The `code` of an `extends` that leads to no config.
pub const EXTENDS: &str = "format-config::extends";
/// The `code` of a `format.idf` next to a `comline-format.kdl`.
pub const TWO_FILES: &str = "format-config::two-files";

/// What the formatter puts in front of the file, so that the grammar of a
/// `config.idp` reads it: a line of its own.
const HEADER: &str = "congregation format\n";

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

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;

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
}
