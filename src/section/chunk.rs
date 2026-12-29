use std::collections::{HashSet, VecDeque};

use lrpar::{LexParseError, Lexeme, Span};

use crate::IssueKind;
use crate::ast::Ast;
use crate::grammar;
use crate::issue::IssueTracker;
use crate::iterators::ast_walk_signal::{AstWalkSignal, WalkSignal};
use crate::lexer;
use crate::located_ast::LocatedAst;
use crate::location::{LineCol, Location};
use crate::parser::{ParseError, ParserParam, SyntaxError};
use crate::section::Chunk;
use crate::section::diagnosis::{repair, replace_invalid_tokens};
use crate::section::statements::{Statement, Statements, split};
use crate::section::{strings, uncertain_calls};

/// The AST is analyzed recursively, so this protects against stack overflows (which abort the entire process).
/// Low enough for a 2 MiB stack (the default for spawned threads) in debug builds.
const MAX_AST_DEPTH: usize = 500;

/// A statement with more errors than this is ignored
const MAX_REPAIRS: usize = 20;
/// The rest of the section is ignored after this number of errors, as each one takes some time (e.g. if it's not code)
const MAX_SECTION_REPAIRS: usize = 300;

/// Returns the first node deeper than `MAX_AST_DEPTH`, if any
fn find_too_deep(statement: &LocatedAst) -> Option<&LocatedAst> {
    // It's inside of `Ast::Program` and `Ast::Compound`
    let mut depth: usize = 2;
    for signal in AstWalkSignal::new(statement) {
        match signal {
            WalkSignal::Enter(ast) if depth >= MAX_AST_DEPTH => return Some(ast),
            WalkSignal::Enter(_) => depth += 1,
            WalkSignal::Exit(_) => depth = depth.saturating_sub(1),
        }
    }
    None
}

/// Statement and token that couldn't be parsed. The token doesn't exist if it's the end of the statement.
struct Failure {
    statement: usize,
    token: usize,
}

fn parse_statements<'a>(
    statements: impl Iterator<Item = &'a Statement> + Clone,
    params: &ParserParam,
) -> Result<Vec<LocatedAst>, Failure> {
    // They are different from each other, and from the tokens of the statements. The position of the first one must be 0:
    // `lrpar` needs the program to start before it ends, but the statements may not be in the order of the source.
    let separator = |idx| lexer::DefaultLexeme::new_faulty(lexer::T_SEMICOLON, idx, 0);
    let tokens = statements.clone().enumerate().flat_map(|(idx, statement)| {
        std::iter::once(separator(idx)).chain(statement.iter().copied())
    });
    if tokens.clone().next().is_none() {
        return Ok(Vec::new());
    }
    let (parsed, errors) = grammar::parse(&lexer::to_lexer(&params.source, tokens), params);
    let is_failure: Box<dyn Fn(&lexer::DefaultLexeme) -> bool> = match (parsed, errors.first()) {
        (Some(Ok(parsed)), None) => return Ok(parsed),
        (_, Some(LexParseError::ParseError(error))) => {
            let failure = *error.lexeme();
            Box::new(move |token| *token == failure)
        }
        (Some(Err(ParseError::NotCallable(position))), _) => Box::new(move |token| {
            token.span().start() == position && token.tok_id() == lexer::T_LEFT_PAREN
        }),
        (parsed, error) => {
            unexpected!("Unexpected result of the parser: {parsed:?} {error:?}");
            Box::new(|_| false)
        }
    };
    let mut last = Failure {
        statement: 0,
        token: 0,
    };
    for (idx, statement) in statements.enumerate() {
        // The separator before it was not expected
        if is_failure(&separator(idx)) {
            return Err(last);
        }
        if let Some(token) = statement.iter().position(&is_failure) {
            return Err(Failure {
                statement: idx,
                token,
            });
        }
        last = Failure {
            statement: idx,
            token: statement.len(),
        };
    }
    // The end of the last one was not expected
    Err(last)
}

/// Adds the syntax errors to the issues. There is only one error between two `;`, as the next ones are most likely caused by
/// the first one.
struct Reporter<'a> {
    params: &'a ParserParam,
    issues: &'a mut IssueTracker,
    semicolons: Vec<usize>,
    /// Number of semicolons before each error
    reported: HashSet<usize>,
}

impl Reporter<'_> {
    fn report(&mut self, error: SyntaxError) {
        let span = error.token.span();
        let semicolons = self
            .semicolons
            .partition_point(|position| *position < span.start());
        if self.reported.insert(semicolons) {
            let location = self.params.location(span);
            self.issues
                .add(IssueKind::ParseError, &location, error.text);
        }
    }
}

impl Chunk {
    pub fn parse(&mut self, section_kind: &'static str, issues: &mut IssueTracker) {
        let mut params = ParserParam::new(
            self.file.clone(),
            self.line_pos,
            section_kind,
            self.source.clone(),
        );
        let tokens = strings::lex(&self.source);
        let semicolons = tokens
            .iter()
            .filter(|token| token.tok_id() == lexer::T_SEMICOLON)
            .map(|token| token.span().start())
            .collect();
        let mut repairs = HashSet::new();
        let (tokens, token_errors) = replace_invalid_tokens(tokens, &params, &mut repairs);
        let Statements {
            statements,
            extra_semicolons,
            errors,
            repairs: bracket_repairs,
        } = split(&tokens, &params);
        repairs.extend(bracket_repairs);
        params.uncertain_calls = uncertain_calls::find(&statements, &repairs);

        let mut reporter = Reporter {
            params: &params,
            issues,
            semicolons,
            reported: HashSet::new(),
        };
        for error in token_errors.into_iter().chain(errors) {
            reporter.report(error);
        }
        let mut parsed = parse_with_repairs(statements, &mut reporter);
        parsed.retain(|statement| {
            let Some(too_deep) = find_too_deep(statement) else {
                return true;
            };
            reporter.issues.add(
                IssueKind::ParseError,
                &too_deep.location,
                format!("Code is nested too deeply to be analyzed (maximum is {MAX_AST_DEPTH})"),
            );
            false
        });
        let extra_semicolons = extra_semicolons
            .into_iter()
            .map(|range| params.location(Span::new(range.start, range.end)))
            .collect();
        self.ast = Some(to_program(parsed, extra_semicolons, &params));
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

/// All the statements are parsed at once, as the parser is slow to start. After an error, it starts again with the statement
/// that has one, then with more and more of the next ones.
fn parse_with_repairs(statements: Vec<Statement>, reporter: &mut Reporter) -> Vec<LocatedAst> {
    let params = reporter.params;
    // With the number of times they were repaired
    let mut remaining: VecDeque<(Statement, usize)> = statements
        .into_iter()
        .map(|statement| (statement, 0))
        .collect();
    let mut parsed = Vec::new();
    let mut batch = remaining.len();
    let mut section_repairs = 0;
    while !remaining.is_empty() && section_repairs < MAX_SECTION_REPAIRS {
        batch = batch.clamp(1, remaining.len());
        let tokens = remaining.iter().take(batch).map(|(tokens, _)| tokens);
        let mut failure = match parse_statements(tokens, params) {
            Ok(statements) => {
                parsed.extend(statements);
                remaining.drain(..batch);
                batch *= 2;
                continue;
            }
            Err(failure) => failure,
        };
        // `ParseError::NotCallable` is only found if there is no other error, so there may be one in the previous statements
        loop {
            let previous = remaining.iter().take(failure.statement);
            match parse_statements(previous.map(|(tokens, _)| tokens), params) {
                Ok(statements) => {
                    parsed.extend(statements);
                    break;
                }
                Err(earlier) if earlier.statement < failure.statement => failure = earlier,
                Err(_) => {
                    unexpected!("The error is not in the statements that were parsed");
                    break;
                }
            }
        }
        remaining.drain(..failure.statement.min(remaining.len()));
        let Some((statement, repairs)) = remaining.pop_front() else {
            break;
        };
        let (error, repaired) = repair(statement, failure.token, params);
        reporter.report(error);
        if repairs < MAX_REPAIRS {
            for statement in repaired.into_iter().rev() {
                remaining.push_front((statement, repairs + 1));
            }
        }
        section_repairs += 1;
        batch = 1;
    }
    parsed
}

fn to_program(
    expressions: Vec<LocatedAst>,
    extra_semicolons: Vec<Location>,
    params: &ParserParam,
) -> LocatedAst {
    let line_col = match (expressions.first(), expressions.last()) {
        (Some(first), Some(last)) => LineCol {
            start_line: first.location.line_col.start_line,
            end_line: last.location.line_col.end_line,
            start_column: first.location.line_col.start_column,
            end_column: last.location.line_col.end_column,
        },
        _ => params.location(Span::new(0, 0)).line_col,
    };
    let location = Location {
        file: params.file.clone(),
        section: Some(params.section_kind),
        line_col,
    };
    LocatedAst {
        location: location.clone(),
        ast: Ast::Program(Box::new(LocatedAst {
            location,
            ast: Ast::Compound {
                expressions,
                extra_semicolons,
            },
        })),
    }
}
