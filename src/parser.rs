use crate::{file::File, line_table::LineTable, location::Location, rcsubstring::RcSubString};
use std::error::Error;
use std::rc::Rc;

#[derive(Debug)]
pub enum ParseError {
    ExpectedWhile(Location),
    ExpectedFunModifier(Location),
    ExpectedFunction(Location),
    /// Third-party lexer error
    DefaultLexeme(lrlex::DefaultLexeme),
}

pub struct ParserParam {
    pub file: Rc<File>,
    pub section_line_pos: usize,
    pub section_kind: &'static str,
    pub source: RcSubString,
    /// Lines of `source`
    lines: LineTable,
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
        }
    }

    /// Returns the line and column (both 1-based) of a byte index in `source`. Columns are counted in bytes.
    ///
    /// Not using `line_col` from `lrlex`, because it returns wrong positions, or panics, after a lexeme that
    /// has a multi-byte character followed by a newline (e.g. a multi-line comment with an accent).
    pub fn line_col(&self, position: usize) -> (usize, usize) {
        let (line_idx, line_start) = self.lines.line_at(position);
        (line_idx + 1, position.saturating_sub(line_start) + 1)
    }
}

impl From<lrlex::DefaultLexeme> for ParseError {
    fn from(lexeme: lrlex::DefaultLexeme) -> Self {
        Self::DefaultLexeme(lexeme)
    }
}

impl Error for ParseError {}
impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::ExpectedWhile(_) => write!(f, "Expected 'while' keyword"),
            Self::ExpectedFunModifier(_) => {
                write!(
                    f,
                    "Expected 'global', 'globals', 'local', 'static' or 'instance' keyword"
                )
            }
            Self::ExpectedFunction(_) => {
                write!(f, "Expected 'function' keyword")
            }
            Self::DefaultLexeme(lexeme) => write!(f, "Unexpected lexeme: {lexeme}"),
        }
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
