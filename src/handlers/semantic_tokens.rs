//! Semantic tokens — the single source of truth for Comline syntax
//! highlighting, consumed by the LSP (`comline-lsp`) and, via WASM, by the
//! playground's editor.
//!
//! A small lexer over the text: enough to colour keywords, primitive / user
//! types, namespace segments, strings (an f-string's `{placeholders}` apart),
//! comments, `@annotations` and numbers without a full AST walk.

use comline_core::schema::idl::vocabulary;
use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokens, SemanticTokensResult, Url};

use crate::util::{comments_and_strings, is_ident_char, utf16_len, word_start};

/// What the server tells the client a token's type means: the constants below
/// are indices into it.
pub const LEGEND: [SemanticTokenType; 8] = [
    SemanticTokenType::KEYWORD,
    SemanticTokenType::TYPE,
    SemanticTokenType::STRING,
    SemanticTokenType::COMMENT,
    SemanticTokenType::NUMBER,
    SemanticTokenType::DECORATOR,
    SemanticTokenType::NAMESPACE,
    SemanticTokenType::VARIABLE,
];

const KEYWORD: u32 = 0;
const TYPE: u32 = 1;
const STRING: u32 = 2;
const COMMENT: u32 = 3;
const NUMBER: u32 = 4;
const DECORATOR: u32 = 5;
const NAMESPACE: u32 = 6;
const VARIABLE: u32 = 7;

/// A token as `(start, end, type)`, in bytes. Never over a line break.
type Token = (usize, usize, u32);

pub fn get_semantic_tokens(source: &str, _uri: &Url) -> Option<SemanticTokensResult> {
    // Each token is placed relative to the one before it.
    let mut previous = 0;
    let data = lex(source)
        .into_iter()
        .map(|(start, end, token_type)| {
            let between = &source[previous..start];
            previous = start;
            SemanticToken {
                delta_line: between.matches('\n').count() as u32,
                delta_start: utf16_len(between.rsplit('\n').next().unwrap_or_default()),
                length: utf16_len(&source[start..end]),
                token_type,
                token_modifiers_bitset: 0,
            }
        })
        .collect();

    Some(SemanticTokensResult::Tokens(SemanticTokens {
        result_id: None,
        data,
    }))
}

/// Every token of `source`, in order.
fn lex(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut from = 0;
    for found in comments_and_strings(source) {
        // The `f` of an `f"..."` is part of the string.
        let is_f_string =
            found.is_string && &source[word_start(source, found.start)..found.start] == "f";
        let start = found.start - usize::from(is_f_string);
        lex_code(source, from, start, &mut tokens);
        if is_f_string {
            lex_f_string(source, start, found.end, &mut tokens);
        } else if found.is_string {
            tokens.push((start, found.end, STRING));
        } else {
            // A block comment is a token on each of its lines.
            let mut at = start;
            for line in source[start..found.end].split('\n') {
                let text = line.strip_suffix('\r').unwrap_or(line);
                if !text.is_empty() {
                    tokens.push((at, at + text.len(), COMMENT));
                }
                at += line.len() + 1;
            }
        }
        from = found.end;
    }
    lex_code(source, from, source.len(), &mut tokens);
    tokens
}

/// The tokens of `source[from..to]`, which has no comment or string in it.
fn lex_code(source: &str, from: usize, to: usize, tokens: &mut Vec<Token>) {
    let code = &source[..to];
    let end_of =
        |start: usize, part: fn(char) -> bool| to - code[start..].trim_start_matches(part).len();
    let starts_word = |c: char| c.is_alphabetic() || c == '_';

    let mut i = from;
    while let Some(c) = code[i..].chars().next() {
        let end = if c == '@' && code[i + 1..].starts_with(starts_word) {
            let end = end_of(i + 1, is_ident_char);
            tokens.push((i, end, DECORATOR));
            end
        } else if c.is_ascii_digit() {
            let end = end_of(i, |c| is_ident_char(c) || c == '.');
            tokens.push((i, end, NUMBER));
            end
        } else if starts_word(c) {
            let end = end_of(i, is_ident_char);
            if let Some(token_type) = word_type(&source[i..end], &source[end..]) {
                tokens.push((i, end, token_type));
            }
            end
        } else {
            i + c.len_utf8()
        };
        i = end;
    }
}

/// What `word` is, given the text `after` it; `None` for a plain identifier,
/// which gets no token.
fn word_type(word: &str, after: &str) -> Option<u32> {
    if let Some(info) = vocabulary::keyword(word) {
        // `message` is a keyword only in `error { message = ... }` — a field
        // named `message` is a plain identifier. Gate on the next
        // non-whitespace char on this line being `=`, same rule as the
        // `pygments-comline` lexer.
        let line = after.lines().next().unwrap_or_default();
        return (!info.contextual || line.trim_start().starts_with('=')).then_some(KEYWORD);
    }
    // Any segment immediately followed by `::` (except a path-prefix keyword,
    // caught above) names a package or a module - `std`/`validators` in
    // `std::validators::StringBounds`, `types` in `types::User`. Purely
    // positional: Comline's grammar never allows whitespace around `::`, and
    // every non-final segment of a `::`-path is structurally a namespace
    // reference, whether or not it happens to resolve to anything real right
    // now.
    if after.starts_with("::") {
        return Some(NAMESPACE);
    }
    (vocabulary::primitive(word).is_some() || word.starts_with(char::is_uppercase)).then_some(TYPE)
}

/// An f-string, from its `f` at `start` to `end`: the text as `STRING` (the
/// `f` included, `{{`/`}}` escapes too), each `{path}` as a `VARIABLE` between
/// uncoloured braces.
fn lex_f_string(source: &str, start: usize, end: usize, tokens: &mut Vec<Token>) {
    let bytes = &source.as_bytes()[..end];
    let mut text_from = start;
    let mut i = start + 2;
    while i < end {
        match bytes[i] {
            b'\\' => i += 2,
            brace @ (b'{' | b'}') if bytes.get(i + 1) == Some(&brace) => i += 2,
            b'{' => {
                if i > text_from {
                    tokens.push((text_from, i, STRING));
                }
                let path = i + 1;
                let close = source[path..end]
                    .find(['}', '"'])
                    .map_or(end, |length| path + length);
                if close > path {
                    tokens.push((path, close, VARIABLE));
                }
                i = close + usize::from(bytes.get(close) == Some(&b'}'));
                text_from = i;
            }
            _ => i += 1,
        }
    }
    if end > text_from {
        tokens.push((text_from, end, STRING));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tokens of `src`, a file on its own.
    fn semantic(src: &str) -> SemanticTokens {
        let r = get_semantic_tokens(src, &Url::parse("file:///t.ids").unwrap()).unwrap();
        let SemanticTokensResult::Tokens(t) = r else {
            panic!()
        };
        t
    }

    fn types_on(src: &str) -> Vec<u32> {
        semantic(src).data.iter().map(|x| x.token_type).collect()
    }

    /// The tokens of one line of ASCII, as `(start, length, type)`.
    fn tokens_on(line: &str) -> Vec<(u32, u32, u32)> {
        lex(line)
            .into_iter()
            .map(|(start, end, ty)| (start as u32, (end - start) as u32, ty))
            .collect()
    }

    #[test]
    fn an_f_string_is_a_string_with_its_placeholders_apart() {
        // f"{value.name} is {{empty}}" — the `f` belongs to the string.
        let line = r#"assert(x, f"{value.name} is {{empty}}")"#;
        let at = |s: &str| line.find(s).unwrap() as u32;
        let toks: Vec<_> = tokens_on(line)
            .into_iter()
            .filter(|t| t.0 >= at("f\""))
            .collect();
        assert_eq!(
            toks,
            vec![
                (at("f\""), 2, STRING),
                (at("value"), 10, VARIABLE),
                (at(" is"), 14, STRING),
            ]
        );
    }

    #[test]
    fn a_plain_string_has_no_placeholders() {
        assert_eq!(tokens_on(r#""{value.name}""#), vec![(0, 14, STRING)]);
    }

    #[test]
    fn an_identifier_ending_in_f_is_not_an_f_string() {
        assert_eq!(tokens_on(r#"elf"x""#), vec![(3, 3, STRING)]);
    }

    #[test]
    fn colours_keywords_types_strings_comments_annotations() {
        let src = "@envelope = \"jsonrpc\"\nstruct Msg {\n    body: string // a note\n}\n";
        let ty = types_on(src);
        assert!(ty.contains(&DECORATOR)); // @envelope
        assert!(ty.contains(&STRING)); // "jsonrpc"
        assert!(ty.contains(&KEYWORD)); // struct
        assert!(ty.contains(&TYPE)); // Msg, string
        assert!(ty.contains(&COMMENT)); // // a note
    }

    #[test]
    fn type_alias_keyword_classifies_as_keyword_not_type() {
        let src = "type UserId = u64\n";
        let t = semantic(src);
        // First token on the line is `type` itself - must classify as
        // KEYWORD (it's in the declaration-keyword list), not TYPE (which
        // `UserId`/`u64` later on the same line correctly do get).
        assert_eq!(t.data[0].token_type, KEYWORD);
    }

    #[test]
    fn empty_source_yields_no_tokens() {
        let t = semantic("");
        assert!(t.data.is_empty());
    }

    #[test]
    fn use_path_prefix_keywords_highlight() {
        let src = "use parent::common\n";
        let t = semantic(src);
        // `use` (Declaration) and `parent` (PathPrefix) both colour as
        // KEYWORD; `common` is a lowercase identifier, so it gets no token
        // at all (not every word on the line is one of the three tokens).
        assert_eq!(t.data.len(), 2);
        assert!(t.data.iter().all(|x| x.token_type == KEYWORD));
    }

    #[test]
    fn package_and_module_segments_highlight_as_namespace() {
        let ty = types_on("use std::validators::StringBounds\n");
        // `use` KEYWORD, `std` NAMESPACE, `validators` NAMESPACE,
        // `StringBounds` TYPE (the leaf - not followed by `::`, so it keeps
        // the ordinary uppercase-identifier treatment).
        assert_eq!(ty, vec![KEYWORD, NAMESPACE, NAMESPACE, TYPE]);
    }

    #[test]
    fn a_relative_prefix_keyword_stays_keyword_even_before_a_namespace_segment() {
        let ty = types_on("use parent::common::Error\n");
        // `parent` is a path-prefix keyword (checked first, see
        // `use_path_prefix_keywords_highlight` above) - it must stay
        // KEYWORD, not get reclassified as NAMESPACE just because it's
        // also immediately followed by `::`.
        assert_eq!(ty, vec![KEYWORD, KEYWORD, NAMESPACE, TYPE]);
    }

    #[test]
    fn a_qualified_type_reference_highlights_its_namespace_segments_too() {
        // Not just `use` lines - `std`/`http` here are a field's type, and
        // every non-final `::`-segment is structurally a namespace
        // reference regardless of position.
        let ty = types_on("struct S {\n    r: std::http::Request\n}\n");
        assert_eq!(ty, vec![KEYWORD, TYPE, NAMESPACE, NAMESPACE, TYPE]);
    }

    #[test]
    fn a_single_segment_name_is_unaffected() {
        // No `::` anywhere - `types` here is a lone module reference
        // (`use types` imports the whole module), not followed by
        // anything, so it keeps getting no token at all, same as any other
        // lowercase identifier with no further information about it.
        let ty = types_on("use types\n");
        assert_eq!(ty, vec![KEYWORD]);
    }

    #[test]
    fn a_block_comment_on_one_line_highlights_as_a_single_comment_token() {
        let t = semantic("/* note */ struct S {}\n");
        // The comment token covers exactly `/* note */` (0..10), then
        // `struct`/`S` highlight normally afterward.
        assert_eq!(t.data[0].token_type, COMMENT);
        assert_eq!(t.data[0].delta_start, 0);
        assert_eq!(t.data[0].length, 10);
        assert_eq!(t.data[1].token_type, KEYWORD); // struct
        assert_eq!(t.data[2].token_type, TYPE); // S
    }

    #[test]
    fn a_block_comment_spanning_lines_highlights_every_line_it_covers() {
        // What a commented-out `error Test { ... }` declaration looks like
        // once the editor actually understands block comments - every line
        // from the opener through the closer must come back as COMMENT,
        // never as real `error`/`message` keyword tokens.
        let src = "/*\nerror Test {\n    message = \"\"\n}\n*/\nstruct S {}\n";
        let t = semantic(src);
        // Every token through the closing `*/` line is COMMENT; the last
        // two (struct, S) are the real code after it.
        assert_eq!(t.data.len(), 7, "{t:?}");
        for tok in &t.data[..5] {
            assert_eq!(tok.token_type, COMMENT, "{t:?}");
        }
        assert_eq!(t.data[5].token_type, KEYWORD); // struct
        assert_eq!(t.data[6].token_type, TYPE); // S
    }

    #[test]
    fn field_named_message_does_not_highlight_as_keyword() {
        let src = "struct S {\n    message: string\n}\n";
        let ty = types_on(src);
        // `struct` (KEYWORD), `S` (TYPE), `str` (TYPE) — three tokens, none
        // of them `message` itself: it's a field name here (followed by
        // `:`, not `=`), so it must get no token at all, never KEYWORD.
        assert_eq!(ty, vec![KEYWORD, TYPE, TYPE]);
    }

    #[test]
    fn message_before_equals_highlights_as_keyword() {
        let src = "error E {\n    message = \"x\"\n}\n";
        let t = semantic(src);
        assert!(t
            .data
            .iter()
            .any(|x| x.token_type == KEYWORD && x.length == 7));
    }

    #[test]
    fn signed_primitive_highlights_but_i32_does_not() {
        let s32 = types_on("struct S {\n    f: s32\n}\n");
        assert!(s32.contains(&TYPE));

        let i32_src = "struct S {\n    f: i32\n}\n";
        let t = semantic(i32_src);
        // Only `struct` and `S` get tokens — `f` and `i32` are untouched
        // since `i32` isn't a real Comline primitive (lowercase, no token).
        assert_eq!(t.data.len(), 2);
    }

    #[test]
    fn positions_count_utf16_units_and_stop_before_a_line_end() {
        let t = semantic("/* 😀\r\né */ error E { message = f\"é{a}\" }\r\n");
        let placed: Vec<_> = t
            .data
            .iter()
            .map(|x| (x.delta_line, x.delta_start, x.length, x.token_type))
            .collect();
        assert_eq!(
            placed,
            [
                (0, 0, 5, COMMENT),
                (1, 0, 4, COMMENT),
                (0, 5, 5, KEYWORD), // error
                (0, 6, 1, TYPE),    // E
                (0, 4, 7, KEYWORD), // message
                (0, 10, 3, STRING),
                (0, 4, 1, VARIABLE),
                (0, 2, 1, STRING),
            ]
        );
    }

    #[test]
    fn deltas_are_relative() {
        let t = semantic("struct A {}\nstruct B {}\n");
        let second = t
            .data
            .iter()
            .rev()
            .find(|x| x.token_type == KEYWORD)
            .unwrap();
        assert_eq!(second.delta_line, 1);
        assert_eq!(second.delta_start, 0);
    }
}
