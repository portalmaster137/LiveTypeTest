//! A minimal multi-line text editor for the "self" box.
//!
//! We render it ourselves (char-based wrapping into rows) rather than using `Paragraph::wrap`,
//! so the rendered rows and the computed caret position always agree. The caret is a byte
//! offset kept on a `char` boundary. Wide (CJK) glyphs are counted as one cell — fine for the
//! short, live-typing buffers this app deals with; can be upgraded to a unicode-width model
//! later.

/// One screen row: a half-open byte range `[start, end)` into the editor's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub start: usize,
    pub end: usize,
}

impl Row {
    fn len(&self) -> usize {
        self.end - self.start
    }
}

#[derive(Debug, Clone)]
pub struct Editor {
    text: String,
    /// Caret as a byte offset into `text`, always on a `char` boundary.
    cursor: usize,
    /// Top screen row currently scrolled into view.
    scroll: usize,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    pub fn new() -> Self {
        Self { text: String::new(), cursor: 0, scroll: 0 }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replace the whole buffer and place the caret at the end.
    pub fn set_text(&mut self, s: &str) {
        self.text.clear();
        self.text.push_str(s);
        self.cursor = self.text.len();
        self.scroll = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    // --- mutation ----------------------------------------------------------

    pub fn input_char(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        // Step back one char.
        let prev = self.text[..self.cursor].chars().last().unwrap();
        let len = prev.len_utf8();
        self.cursor -= len;
        self.text.replace_range(self.cursor..self.cursor + len, "");
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        let next = self.text[self.cursor..].chars().next().unwrap();
        let len = next.len_utf8();
        self.text.replace_range(self.cursor..self.cursor + len, "");
    }

    pub fn enter(&mut self) {
        self.input_char('\n');
    }

    pub fn left(&mut self) {
        if self.cursor > 0 {
            let prev = self.text[..self.cursor].chars().last().unwrap();
            self.cursor -= prev.len_utf8();
        }
    }

    pub fn right(&mut self) {
        if self.cursor < self.text.len() {
            let next = self.text[self.cursor..].chars().next().unwrap();
            self.cursor += next.len_utf8();
        }
    }

    /// Move to the start of the current logical line.
    pub fn home(&mut self) {
        let line_start = self.text[..self.cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
        self.cursor = line_start;
    }

    /// Move to the end of the current logical line.
    pub fn end(&mut self) {
        let line_end = self.text[self.cursor..].find('\n').map(|i| self.cursor + i).unwrap_or(self.text.len());
        self.cursor = line_end;
    }

    /// Move the caret up one screen row, preserving the column.
    pub fn up(&mut self, width: usize) {
        let (row, col) = self.cursor_row_col(width);
        if row == 0 {
            return;
        }
        let rows = self.rows(width);
        let target = &rows[row - 1];
        self.cursor = target.start + col.min(target.len());
    }

    /// Move the caret down one screen row, preserving the column.
    pub fn down(&mut self, width: usize) {
        let rows = self.rows(width);
        let (row, col) = self.cursor_row_col(width);
        if row + 1 >= rows.len() {
            return;
        }
        let target = &rows[row + 1];
        self.cursor = target.start + col.min(target.len());
    }

    // --- layout / caret placement -----------------------------------------

    /// Lay the buffer out into screen rows, each at most `width` chars wide, splitting on
    /// newlines and wrapping long lines.
    pub fn rows(&self, width: usize) -> Vec<Row> {
        if width == 0 {
            return vec![Row { start: 0, end: 0 }];
        }
        let mut rows = Vec::new();
        let mut line_start = 0usize; // byte offset of the current logical line
        for line in self.text.split('\n') {
            let chars: Vec<(usize, char)> = line.char_indices().collect();
            if chars.is_empty() {
                rows.push(Row { start: line_start, end: line_start });
            } else {
                let mut i = 0;
                while i < chars.len() {
                    let chunk_end = (i + width).min(chars.len());
                    let start_byte = line_start + chars[i].0;
                    let end_byte = if chunk_end < chars.len() {
                        line_start + chars[chunk_end].0
                    } else {
                        line_start + line.len()
                    };
                    rows.push(Row { start: start_byte, end: end_byte });
                    i = chunk_end;
                }
            }
            line_start += line.len() + 1; // +1 for the '\n'
        }
        if rows.is_empty() {
            rows.push(Row { start: 0, end: 0 });
        }
        rows
    }

    /// The (row index, column) of the caret at the given wrap width.
    pub fn cursor_row_col(&self, width: usize) -> (usize, usize) {
        let rows = self.rows(width);
        for (i, r) in rows.iter().enumerate() {
            if self.cursor >= r.start && self.cursor <= r.end {
                // Prefer the next row when the caret sits exactly on a wrap boundary (end of a
                // wrapped chunk that continues), so the caret lands at col 0 of the next line.
                if self.cursor == r.end && i + 1 < rows.len() && r.end == rows[i + 1].start && r.end != self.text.len() {
                    continue;
                }
                return (i, self.cursor - r.start);
            }
        }
        (rows.len() - 1, 0)
    }

    /// Adjust `scroll` so the caret's row is visible within `height` screen rows.
    pub fn ensure_visible(&mut self, width: usize, height: usize) {
        let (row, _) = self.cursor_row_col(width);
        if row < self.scroll {
            self.scroll = row;
        } else if row >= self.scroll + height {
            self.scroll = row + 1 - height;
        }
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_and_backspace() {
        let mut e = Editor::new();
        for c in "hello".chars() {
            e.input_char(c);
        }
        assert_eq!(e.text(), "hello");
        assert_eq!(e.cursor, 5);
        e.backspace();
        assert_eq!(e.text(), "hell");
        assert_eq!(e.cursor, 4);
    }

    #[test]
    fn cursor_left_right_boundary() {
        let mut e = Editor::new();
        e.set_text("ab");
        e.left();
        assert_eq!(e.cursor, 1);
        e.left();
        assert_eq!(e.cursor, 0);
        e.left(); // clamped
        assert_eq!(e.cursor, 0);
        e.right();
        assert_eq!(e.cursor, 1);
        e.right();
        assert_eq!(e.cursor, 2);
        e.right(); // clamped
        assert_eq!(e.cursor, 2);
    }

    #[test]
    fn home_end_within_line() {
        let mut e = Editor::new();
        e.set_text("hello\nworld");
        // caret at end (after 'd'); end of first line is index 5.
        e.home();
        assert_eq!(e.cursor, 6, "home from second line -> start of second line");
        e.end();
        assert_eq!(e.cursor, 11);
        e.left();
        e.left();
        e.home();
        assert_eq!(e.cursor, 6, "home stays on second line");
    }

    #[test]
    fn wrap_rows_split_at_width() {
        let mut e = Editor::new();
        e.set_text("abcdefgh"); // 8 chars
        let rows = e.rows(3);
        assert_eq!(rows.len(), 3);
        assert_eq!(&e.text()[rows[0].start..rows[0].end], "abc");
        assert_eq!(&e.text()[rows[1].start..rows[1].end], "def");
        assert_eq!(&e.text()[rows[2].start..rows[2].end], "gh");
    }

    #[test]
    fn wrap_rows_newlines() {
        let mut e = Editor::new();
        e.set_text("ab\ncd");
        let rows = e.rows(10);
        assert_eq!(rows.len(), 2);
        assert_eq!(&e.text()[rows[0].start..rows[0].end], "ab");
        assert_eq!(&e.text()[rows[1].start..rows[1].end], "cd");
    }

    #[test]
    fn cursor_row_col_at_end_of_wrapped_line() {
        let mut e = Editor::new();
        e.set_text("abcdef"); // wraps as abc|def at width 3
        // caret at end of text -> last row, col 3.
        let (row, col) = e.cursor_row_col(3);
        assert_eq!((row, col), (1, 3));
    }

    #[test]
    fn up_down_preserves_column() {
        let mut e = Editor::new();
        e.set_text("abcdefghij"); // width 5 -> rows: abcde | fghij
        e.left(); // caret at end - 1 = col 4 of row 1
        let (r, c) = e.cursor_row_col(5);
        assert_eq!((r, c), (1, 4));
        e.up(5);
        let (r, c) = e.cursor_row_col(5);
        assert_eq!((r, c), (0, 4));
        e.down(5);
        let (r, c) = e.cursor_row_col(5);
        assert_eq!((r, c), (1, 4));
    }

    #[test]
    fn ensure_visible_adjusts_scroll() {
        let mut e = Editor::new();
        e.set_text("aaaa\nbbbb\ncccc\ndddd\neeee"); // 5 logical lines
        // caret at end (last line, row 4). height 2 -> scroll should make row 4 visible.
        e.ensure_visible(80, 2);
        assert_eq!(e.scroll(), 3, "scroll so row 4 is the bottom of a 2-row view");
    }

    #[test]
    fn unicode_boundaries() {
        let mut e = Editor::new();
        e.input_char('h');
        e.input_char('é'); // 2 bytes
        e.input_char('i');
        assert_eq!(e.text(), "héi");
        // h(1) + é(2) + i(1) = 4 bytes
        assert_eq!(e.cursor, 4);
        e.left();
        // 'i' is 1 byte, so one left from the end lands before 'i' (after 'é'): byte 3.
        assert_eq!(e.cursor, 3);
        e.backspace(); // delete 'é' (the char before the caret)
        assert_eq!(e.text(), "hi");
        assert_eq!(e.cursor, 1);
    }
}