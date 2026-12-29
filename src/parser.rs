use crate::location::{LineCol, Location};
use crate::{file::File, line_table::LineTable, rcsubstring::RcSubString};
use lrlex::DefaultLexeme;
use lrpar::{Lexeme, Span};
use std::collections::HashSet;
use std::rc::Rc;

/// Errors that are found by the actions of `eel2.y`
#[derive(Debug)]
pub enum ParseError {
    /// `foo(1)(2)`: only `while` can be followed by two groups. Contains the position of the second `(`.
    NotCallable(usize),
    /// Only for the tokens added by the recovery of `lrpar`, which is not used
    Faulty,
}

/// A syntax error, to show to the user
#[derive(Debug)]
pub struct SyntaxError {
    /// Where it's shown. It may not be the token that is not expected.
    pub token: DefaultLexeme,
    pub text: String,
}

pub struct ParserParam {
    pub file: Rc<File>,
    pub section_line_pos: usize,
    pub section_kind: &'static str,
    pub source: RcSubString,
    /// Lines of `source`
    lines: LineTable,
    /// Positions of the `(` of the calls that may not have the right number of parameters, because of a syntax error
    pub uncertain_calls: HashSet<usize>,
}

impl ParserParam {
    pub fn new(
        file: Rc<File>,
        section_line_pos: usize,
        section_kind: &'static str,
        source: RcSubString,
    ) -> Self {
        let lines = LineTable::new(&source);
        Self {
            file,
            section_line_pos,
            section_kind,
            source,
            lines,
            uncertain_calls: HashSet::new(),
        }
    }

    /// Returns the line and column (both 1-based) of a byte index in `source`. Columns are counted in bytes.
    pub fn line_col(&self, position: usize) -> (usize, usize) {
        let (line_idx, line_start) = self.lines.line_at(position);
        (line_idx + 1, position.saturating_sub(line_start) + 1)
    }

    pub fn location(&self, span: Span) -> Location {
        let (start_line, start_column) = self.line_col(span.start());
        let (end_line, end_column) = self.line_col(span.end());
        Location {
            file: self.file.clone(),
            line_col: LineCol {
                start_line: self.section_line_pos + start_line,
                end_line: self.section_line_pos + end_line,
                start_column,
                end_column,
            },
            section: Some(self.section_kind),
        }
    }

    /// Returns the byte index of the start of the line that contains a byte index
    pub fn line_start(&self, position: usize) -> usize {
        self.lines.line_at(position).1
    }

    pub fn text(&self, token: &DefaultLexeme) -> &str {
        let span = token.span();
        let text = self.source.get(span.start()..span.end());
        text.unwrap_or_default()
    }

    /// Ignores the case
    pub fn is_word(&self, token: &DefaultLexeme, word: &str) -> bool {
        self.text(token).eq_ignore_ascii_case(word)
    }
}

impl From<DefaultLexeme> for ParseError {
    fn from(_: DefaultLexeme) -> Self {
        Self::Faulty
    }
}

#[cfg(test)]
mod tests {
    use crate::{IssueKind, file::File, issue::write_report};

    #[test]
    fn position_after_multi_line_comment_with_accents() {
        let source = "@init\n/* é\n😀é */ foo();";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnknownFunction));
        let mut report = Vec::new();
        write_report(&issues.into_issues(), &mut report).unwrap();
        let report = String::from_utf8(report).unwrap();
        assert!(report.contains(":3:7"), "{report}");
    }
}
