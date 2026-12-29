use crate::iterators::lines::Lines;
use crate::rcsubstring::floor_char_boundary;

/// Position of each line of a source, to convert between byte indices and lines without scanning the source.
///
/// The source isn't stored, so methods that need it must be called with the one given to `new`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct LineTable {
    /// Byte index of the start of each line, except the first one.
    /// If the source ends with a newline, the last one is the length of the source.
    starts: Vec<usize>,
}

impl LineTable {
    pub fn new(source: &str) -> Self {
        Self {
            starts: source.match_indices('\n').map(|(idx, _)| idx + 1).collect(),
        }
    }

    /// Returns the byte index of the start of a line (0-based), or `None` if there are not enough lines
    pub fn line_start(&self, line_idx: usize) -> Option<usize> {
        line_idx
            .checked_sub(1)
            .map_or(Some(0), |idx| self.starts.get(idx).copied())
    }

    /// Returns the line (0-based) that contains a byte index, and the byte index of the start of that line.
    /// The end of a source that ends with a newline is on a new line.
    pub fn line_at(&self, position: usize) -> (usize, usize) {
        let line_idx = self.starts.partition_point(|start| *start <= position);
        (line_idx, self.line_start(line_idx).unwrap_or(0))
    }

    /// Returns the line (0-based) and column (0-based, in bytes) of a byte index in `source`.
    /// The end of the source is at the end of the last line, before its newline (if any).
    pub fn line_and_col(&self, source: &str, position: usize) -> (usize, usize) {
        if position < source.len() {
            let (line_idx, line_start) = self.line_at(position);
            return (line_idx, position - line_start);
        }
        let (line_idx, line_start) = self.line_at(source.len().saturating_sub(1));
        let last_line = source.get(line_start..).unwrap_or_default();
        let len = Lines::new(last_line)
            .next()
            .map_or(0, |(line, _)| line.len());
        (line_idx, len)
    }

    /// Same as `line_and_col`, with the column in UTF-16 code units. Never after the end of the line.
    pub fn line_and_utf16_col(&self, source: &str, position: usize) -> (usize, usize) {
        let (line_idx, column) = self.line_and_col(source, position);
        let line = self.line(source, line_idx);
        let before = line.get(..floor_char_boundary(line, column));
        (line_idx, before.unwrap_or_default().encode_utf16().count())
    }

    /// Returns a line (0-based) of `source`, without its line ending. Empty if the line doesn't exist.
    pub fn line<'a>(&self, source: &'a str, line_idx: usize) -> &'a str {
        self.line_start(line_idx)
            .and_then(|start| source.get(start..))
            .and_then(|rest| rest.lines().next())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::LineTable;
    use crate::iterators::lines::Lines;

    /// Compares the table with a scan of the entire source
    #[test]
    fn same_as_scanning() {
        for source in [
            "",
            "a",
            "\n",
            "\n\n",
            "ab\ncd",
            "ab\ncd\n",
            "ab\r\n\r\ncd\r\n",
            "\r\r\nab\r",
            "é\n😀é\n\nb",
        ] {
            let table = LineTable::new(source);
            let mut line_start = 0;
            let mut end = (0, 0);
            for (line_idx, (line, line_len)) in Lines::new(source).enumerate() {
                assert_eq!(table.line_start(line_idx), Some(line_start), "{source:?}");
                for col in 0..line_len {
                    assert_eq!(
                        table.line_and_col(source, line_start + col),
                        (line_idx, col),
                        "{source:?}"
                    );
                }
                end = (line_idx, line.len());
                line_start += line_len;
            }
            assert_eq!(table.line_and_col(source, source.len()), end, "{source:?}");
            assert_eq!(table.line_and_col(source, usize::MAX), end, "{source:?}");
            for line_idx in 0..source.len() + 2 {
                assert_eq!(
                    table.line(source, line_idx),
                    source.lines().nth(line_idx).unwrap_or_default(),
                    "{source:?}"
                );
            }
        }
    }

    #[test]
    fn utf16_columns() {
        let source = "\té😀a\r\nb\n";
        let table = LineTable::new(source);
        let position = |pattern| table.line_and_utf16_col(source, source.find(pattern).unwrap());
        assert_eq!(position("é"), (0, 1));
        assert_eq!(position("😀"), (0, 2));
        assert_eq!(position("a"), (0, 4));
        // Line endings are at the end of the line
        assert_eq!(position("\r"), (0, 5));
        assert_eq!(position("\n"), (0, 5));
        assert_eq!(position("b"), (1, 0));
        assert_eq!(table.line_and_utf16_col(source, source.len()), (1, 1));
        assert_eq!(LineTable::new("").line_and_utf16_col("", 0), (0, 0));
    }

    #[test]
    fn end_of_source_after_newline() {
        let table = LineTable::new("ab\n");
        assert_eq!(table.line_at(3), (1, 3));
        assert_eq!(table.line_start(1), Some(3));
        assert_eq!(table.line_start(2), None);
    }
}
