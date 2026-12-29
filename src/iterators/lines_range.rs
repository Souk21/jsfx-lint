use std::{ops::Range, str::CharIndices};

/// Iterates over lines in a string, returning each line and its full length (including line endings).
/// The line content excludes the line ending, but the length includes it.
pub struct LineRanges<'a> {
    string: &'a str,
    byte_pos: usize,
    char_indices: CharIndices<'a>,
}

impl<'a> LineRanges<'a> {
    pub fn new(string: &'a str) -> Self {
        Self {
            string,
            byte_pos: 0,
            char_indices: string.char_indices(),
        }
    }
}

impl Iterator for LineRanges<'_> {
    type Item = (Range<usize>, usize);
    fn next(&mut self) -> Option<Self::Item> {
        if self.byte_pos >= self.string.len() {
            return None;
        }
        for (idx, char) in self.char_indices.by_ref() {
            if char == '\n' {
                let start = self.byte_pos;
                let line = self.string.get(start..idx).unwrap_or_default();
                // Only a '\r' directly before the '\n' is part of the line ending
                let range = start..start + line.trim_end_matches('\r').len();
                self.byte_pos = idx + 1;
                return Some((range, self.byte_pos - start));
            }
        }
        let range = self.byte_pos..self.string.len();
        let len = range.len();
        self.byte_pos = self.string.len();
        Some((range, len))
    }
}
