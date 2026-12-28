//! A `format.idf` read word by word, for completion and hover: it needn't parse.

use crate::text::{comments_and_strings, is_ident_char};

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
