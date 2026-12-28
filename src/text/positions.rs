//! Byte offsets, as spans have them, and positions, as the protocol does.

use lsp_types::{Position, Range};

/// The byte `position` is at in `text`. A character past the end of its line
/// is the end of that line; a line `text` doesn't have is nowhere.
pub fn position_to_offset(text: &str, position: Position) -> Option<usize> {
    let start = match position.line {
        0 => 0,
        line => text.match_indices('\n').nth(line as usize - 1)?.0 + 1,
    };
    // Without its `\n` or `\r\n`. After the last one there is a line too, an
    // empty one.
    let line = text[start..].lines().next().unwrap_or_default();

    let mut units = 0;
    for (i, c) in line.char_indices() {
        if units >= position.character {
            return Some(start + i);
        }
        units += c.len_utf16() as u32;
    }
    Some(start + line.len())
}

/// The position of byte `offset` in `text`, the end of `text` for one past it.
pub fn offset_to_position(text: &str, offset: usize) -> Position {
    let (before, after) = text.split_at(text.floor_char_boundary(offset));
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let mut column = &before[line_start..];
    // Inside a `\r\n` is still the end of the line.
    if after.starts_with('\n') {
        column = column.strip_suffix('\r').unwrap_or(column);
    }
    Position::new(before.matches('\n').count() as u32, utf16_len(column))
}

/// How long `text` is as the protocol counts characters: in UTF-16 units, so
/// an emoji is two.
pub fn utf16_len(text: &str) -> u32 {
    text.chars().map(|c| c.len_utf16() as u32).sum()
}

/// Convert a byte range to an LSP Range
pub fn byte_range_to_lsp_range(text: &str, start: usize, end: usize) -> Range {
    Range {
        start: offset_to_position(text, start),
        end: offset_to_position(text, end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_position_to_offset() {
        let text = "line1\nline2\nline3";
        assert_eq!(position_to_offset(text, Position::new(0, 0)), Some(0));
        assert_eq!(position_to_offset(text, Position::new(0, 3)), Some(3));
        assert_eq!(position_to_offset(text, Position::new(1, 0)), Some(6));
        assert_eq!(position_to_offset(text, Position::new(2, 2)), Some(14));
    }

    #[test]
    fn test_offset_to_position() {
        let text = "line1\nline2\nline3";
        assert_eq!(offset_to_position(text, 0), Position::new(0, 0));
        assert_eq!(offset_to_position(text, 3), Position::new(0, 3));
        assert_eq!(offset_to_position(text, 6), Position::new(1, 0));
        assert_eq!(offset_to_position(text, 14), Position::new(2, 2));
    }

    #[test]
    fn a_position_counts_utf16_units() {
        // An `é` is one unit in two bytes, an emoji two units in four.
        let text = "é😀x";
        assert_eq!(offset_to_position(text, 6), Position::new(0, 3));
        assert_eq!(position_to_offset(text, Position::new(0, 3)), Some(6));
        // Nowhere a client or a span should point, but no reason to panic.
        assert_eq!(position_to_offset(text, Position::new(0, 2)), Some(6));
        assert_eq!(offset_to_position(text, 4), Position::new(0, 1));
        assert_eq!(offset_to_position(text, 99), Position::new(0, 4));
    }

    #[test]
    fn a_position_past_its_line_is_the_lines_end() {
        let text = "ab\ncd";
        assert_eq!(position_to_offset(text, Position::new(0, 9)), Some(2));
        assert_eq!(position_to_offset(text, Position::new(1, 9)), Some(5));
        assert_eq!(position_to_offset(text, Position::new(2, 0)), None);
    }

    #[test]
    fn the_empty_last_line_is_a_line() {
        assert_eq!(position_to_offset("", Position::new(0, 0)), Some(0));
        assert_eq!(position_to_offset("a\n", Position::new(1, 0)), Some(2));
        assert_eq!(offset_to_position("a\n", 2), Position::new(1, 0));
    }

    #[test]
    fn a_crlf_ends_a_line_and_is_no_part_of_it() {
        let text = "ab\r\ncd\r\n";
        assert_eq!(position_to_offset(text, Position::new(0, 9)), Some(2));
        assert_eq!(position_to_offset(text, Position::new(1, 1)), Some(5));
        assert_eq!(position_to_offset(text, Position::new(2, 0)), Some(8));
        assert_eq!(offset_to_position(text, 3), Position::new(0, 2));
        assert_eq!(offset_to_position(text, 5), Position::new(1, 1));
    }
}
