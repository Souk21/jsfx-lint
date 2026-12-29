use std::rc::Rc;

use cfgrammar::TIdx;
use lrlex::LRNonStreamingLexerDef;
use lrpar::{LexParseError, Lexeme};

use crate::IssueKind;
use crate::grammar;
use crate::issue::IssueTracker;
use crate::iterators::ast_walk_signal::{AstWalkSignal, WalkSignal};
use crate::located_ast::LocatedAst;
use crate::location::{LineCol, Location};
use crate::parser::{ParseError, ParserParam};
use crate::section::{Chunk, get_repair_str};

/// The AST is analyzed recursively, so this protects against stack overflows (which abort the entire process).
/// Low enough for a 2 MiB stack (the default for spawned threads) in debug builds.
const MAX_AST_DEPTH: usize = 500;

/// Returns the first node deeper than `MAX_AST_DEPTH`, if any
fn find_too_deep(root: &LocatedAst) -> Option<&LocatedAst> {
    let mut depth: usize = 0;
    for signal in AstWalkSignal::new(root) {
        match signal {
            WalkSignal::Enter(ast) if depth >= MAX_AST_DEPTH => return Some(ast),
            WalkSignal::Enter(_) => depth += 1,
            WalkSignal::Exit(_) => depth = depth.saturating_sub(1),
        }
    }
    None
}

impl Chunk {
    pub fn parse(
        &mut self,
        lexer_def: &LRNonStreamingLexerDef<lrlex::DefaultLexeme, u32>,
        section_kind: &'static str,
        issues: &mut IssueTracker,
    ) {
        let lexer = lexer_def.lexer(&self.source);
        let params = ParserParam::new(
            self.file.clone(),
            self.line_pos,
            section_kind,
            self.source.clone(),
        );
        // Lex and parse the input
        let (res, errs) = grammar::parse(&lexer, &params);
        for e in errs {
            if let LexParseError::ParseError(er) = &e {
                self.handle_lex_parse_error(er, section_kind, issues);
            }
        }
        match res {
            Some(Ok(root)) => {
                if let Some(too_deep) = find_too_deep(&root) {
                    issues.add(
                        IssueKind::ParseError,
                        &too_deep.location,
                        format!(
                            "Code is nested too deeply to be analyzed (maximum is {MAX_AST_DEPTH})"
                        ),
                    );
                } else {
                    self.ast = Some(root);
                }
            }
            // Errors from eel2.y
            Some(Err(e)) => match &e {
                ParseError::ExpectedWhile(location)
                | ParseError::ExpectedFunModifier(location)
                | ParseError::ExpectedFunction(location) => {
                    issues.add(IssueKind::ParseError, location, e.to_string());
                }
                ParseError::DefaultLexeme(_) => {
                    // Parser sometimes throws this error when it can't recover from a parsing error
                    // (e.g. "{" and "}")
                    // The parser should return errors in `errs`, which will be dealt with in `handle_lex_parse_error`
                    // However this is not always the case, hence the reporting here too.
                    let location = Location {
                        file: self.file.clone(),
                        section: Some(section_kind),
                        line_col: LineCol {
                            start_line: self.line_pos,
                            end_line: self.line_pos,
                            start_column: 1,
                            end_column: 1,
                        },
                    };
                    issues.add(IssueKind::ParseError, &location, e.to_string());
                }
            },
            _ => {
                let location = Location {
                    file: self.file.clone(),
                    section: Some(section_kind),
                    line_col: LineCol {
                        start_line: self.line_pos,
                        end_line: self.line_pos,
                        start_column: 1,
                        end_column: 1,
                    },
                };
                issues.add(
                    IssueKind::ParseError,
                    &location,
                    String::from("Unrecoverable parser error"),
                );
            }
        }
    }

    fn handle_lex_parse_error(
        &self,
        er: &lrpar::ParseError<lrlex::DefaultLexeme, u32>,
        section_kind: &'static str,
        issues: &mut IssueTracker,
    ) {
        let repair_str = get_repair_str(er);
        let lexeme_start = er.lexeme().span().start();
        let (line, offset) = if lexeme_start == self.source.len() {
            // Unexpected end of the section
            self.source
                .lines()
                .enumerate()
                .last()
                .map_or((1, 0), |(idx, line)| (idx + 1, line.len()))
        } else {
            self.source
                .line_pos_at_pos(lexeme_start)
                .unwrap_or_else(|| {
                    unexpected!("Lexeme is not in the source");
                    (1, 0)
                })
        };
        // Columns are in bytes, so don't stop in the middle of a character
        let first_char = self.source.substr(lexeme_start..).chars().next();
        let location = Location {
            file: Rc::clone(&self.file),
            section: Some(section_kind),
            line_col: LineCol {
                start_line: self.line_pos + line,
                end_line: self.line_pos + line,
                start_column: offset + 1,
                end_column: offset + 1 + first_char.map_or(1, char::len_utf8),
            },
        };
        issues.add(
            IssueKind::ParseError,
            &location,
            format!(
                "Unexpected token {:?}. {}",
                grammar::token_epp(TIdx(er.lexeme().tok_id())).unwrap_or(""),
                repair_str
            ),
        );
    }

    pub fn print_ast(&self, indent: usize) {
        let Some(root) = &self.ast else {
            return;
        };
        let mut variable_indent = indent + 3;
        let indent = " ".repeat(indent);
        println!("{indent}Chunk:");
        for ref sig @ WalkSignal::Enter(ast_loc) | ref sig @ WalkSignal::Exit(ast_loc) in
            AstWalkSignal::new(root)
        {
            let indent_plus = " ".repeat(variable_indent);
            if matches!(sig, WalkSignal::Enter(_)) {
                println!("{indent_plus}{ast_loc}");
                variable_indent += 3;
            } else {
                variable_indent -= 3;
            }
        }
    }
}
