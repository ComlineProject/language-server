//! What a file's text says by itself, whether or not it parses.

mod positions;
mod scan;

pub use positions::{byte_range_to_lsp_range, offset_to_position, position_to_offset, utf16_len};
pub use scan::{
    clamped, code_only, comments_and_strings, follows_keyword, in_comment_or_string,
    is_declaration_keyword, is_ident_char, is_identifier, is_partial_identifier, matching_brace,
    path_at, segments_before, word_occurrences, word_range_at, word_start, CommentOrString, PathAt,
};
