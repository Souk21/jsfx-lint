use crate::{file::File, location::Location, rcsubstring::RcSubString};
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
    /// Byte index of the start of each line, except the first one
    line_starts: Vec<usize>,
}

impl ParserParam {
    pub fn new(
        file: Rc<File>,
        section_line_pos: usize,
        section_kind: &'static str,
        source: RcSubString,
    ) -> Self {
        let line_starts = source.match_indices('\n').map(|(idx, _)| idx + 1).collect();
        Self {
            file,
            section_line_pos,
            section_kind,
            source,
            line_starts,
        }
    }

    /// Returns the line and column (both 1-based) of a byte index in `source`. Columns are counted in chars.
    ///
    /// Not using `line_col` from `lrlex`, because it returns wrong positions, or panics, after a lexeme that
    /// has a multi-byte character followed by a newline (e.g. a multi-line comment with an accent).
    pub fn line_col(&self, position: usize) -> (usize, usize) {
        let line_idx = self.line_starts.partition_point(|start| *start <= position);
        let line_start = line_idx
            .checked_sub(1)
            .and_then(|idx| self.line_starts.get(idx))
            .copied()
            .unwrap_or(0);
        let column = self.source.substr(line_start..position).chars().count();
        (line_idx + 1, column + 1)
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
    use crate::{IssueKind, file::File};

    #[test]
    fn position_after_multi_line_comment_with_accents() {
        let source = "@init\n/* é\n😀é */ foo();";
        let (_, mut issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnknownFunction));
        let mut report = Vec::new();
        issues.write_report(&mut report).unwrap();
        let report = String::from_utf8(report).unwrap();
        assert!(report.contains(":3:7"), "{report}");
    }
}
