//! Explains the syntax errors, and repairs the code so that the rest of it can still be analyzed

use std::ops::Range;

use cfgrammar::TIdx;
use lrlex::DefaultLexeme;
use lrpar::Lexeme;

use crate::grammar;
use crate::lexer::*;
use crate::parser::{ParserParam, SyntaxError};
use crate::section::statements::{Statement, body_start, group_end, tag_function};

/// Longer tokens are truncated in the messages
const MAX_TOKEN_LEN: usize = 30;

/// Replaces the tokens that are never valid
pub fn replace_invalid_tokens(
    tokens: Vec<DefaultLexeme>,
    params: &ParserParam,
) -> (Vec<DefaultLexeme>, Vec<SyntaxError>) {
    if tokens.iter().all(|token| token.tok_id() != T_UNMATCHED) {
        return (tokens, Vec::new());
    }
    let mut valid: Vec<DefaultLexeme> = Vec::with_capacity(tokens.len());
    let mut errors = Vec::new();
    for token in tokens {
        if token.tok_id() != T_UNMATCHED {
            valid.push(token);
            continue;
        }
        let span = token.span();
        let source = params.text(&token);
        let text = shorten(source);
        let is_after_number = valid.last().is_some_and(|last| {
            matches!(last.tok_id(), T_NUMBER | T_HEX | T_MASK) && last.span().end() == span.start()
        });
        let message = match source.as_bytes().first() {
            Some(b'"' | b'\'') => {
                push_unclosed_string(token, source, &mut valid);
                "This string is never closed".to_string()
            }
            Some(b'{') => {
                valid.push(DefaultLexeme::new(T_LEFT_PAREN, span.start(), span.len()));
                "Unexpected \"{\": blocks are between \"(\" and \")\"".to_string()
            }
            Some(b'}') => {
                valid.push(DefaultLexeme::new(T_RIGHT_PAREN, span.start(), span.len()));
                "Unexpected \"}\": blocks are between \"(\" and \")\"".to_string()
            }
            _ if is_after_number => format!("Unexpected \"{text}\" after a number"),
            Some(b'$' | b'0') => {
                valid.push(DefaultLexeme::new(T_NUMBER, span.start(), span.len()));
                format!("Invalid number \"{text}\"")
            }
            _ => format!("Unexpected \"{text}\""),
        };
        errors.push(SyntaxError {
            token,
            text: message,
        });
    }
    (valid, errors)
}

/// The string ends with its line, so it most likely contains the end of the statement, e.g. `");` in `foo("bar);`
fn push_unclosed_string(token: DefaultLexeme, text: &str, valid: &mut Vec<DefaultLexeme>) {
    let id = if text.starts_with('"') {
        T_STRING_LITERAL
    } else {
        T_CHAR_LITERAL
    };
    let start = token.span().start();
    let is_end = |c: char| matches!(c, ')' | ']' | ';') || c.is_ascii_whitespace();
    let string = text.trim_end_matches(is_end);
    valid.push(DefaultLexeme::new(id, start, string.len()));
    for (idx, byte) in text.bytes().enumerate().skip(string.len()) {
        let id = match byte {
            b')' => T_RIGHT_PAREN,
            b']' => T_RIGHT_BRACKET,
            b';' => T_SEMICOLON,
            _ => continue,
        };
        valid.push(DefaultLexeme::new(id, start + idx, 1));
    }
}

enum Repair {
    /// Adds a value before the unexpected token
    InsertValue,
    /// Adds the body of a function before the unexpected token
    InsertBody,
    /// Ends the statement before the unexpected token
    EndStatement,
    Remove(Range<usize>),
    Replace(u32),
    /// A nested function becomes a statement, before this one
    Extract(Range<usize>),
}

/// Explains why the token at `idx` is not expected (the end of the statement if it doesn't exist).
/// Returns the statements that replace this one.
pub fn repair(
    mut statement: Statement,
    idx: usize,
    params: &ParserParam,
) -> (SyntaxError, Vec<Statement>) {
    let (error, repair) = Diagnosis::new(&statement, idx, params).explain();
    let position = idx
        .checked_sub(1)
        .and_then(|previous| statement.get(previous))
        .map_or(0, |previous| previous.span().end());
    let added = |id| DefaultLexeme::new(id, position, 0);
    let len = statement.len();
    let idx = idx.min(len);
    let mut before = None;
    let mut after = None;
    match repair {
        Repair::InsertValue => statement.insert(idx, added(T_NUMBER)),
        Repair::InsertBody => {
            let body = [T_LEFT_PAREN, T_NUMBER, T_RIGHT_PAREN];
            statement.splice(idx..idx, body.map(added));
        }
        Repair::EndStatement if is_inside_brackets(&statement, idx) => {
            statement.insert(idx, added(T_SEMICOLON));
        }
        Repair::EndStatement => after = Some(statement.split_off(idx)),
        Repair::Remove(range) => {
            statement.drain(range.start.min(len)..range.end.min(len));
        }
        Repair::Replace(id) => {
            if let Some(token) = statement.get_mut(idx) {
                let span = token.span();
                *token = DefaultLexeme::new(id, span.start(), span.len());
            }
        }
        Repair::Extract(range) => {
            let range = range.start.min(len)..range.end.min(len);
            let mut extracted: Statement = statement.drain(range).collect();
            extracted.pop_if(|last| last.tok_id() == T_SEMICOLON);
            before = Some(extracted);
        }
    }
    let mut statements: Vec<Statement> = [before, Some(statement), after]
        .into_iter()
        .flatten()
        .filter(|statement| !statement.is_empty())
        .collect();
    for statement in &mut statements {
        tag_function(statement, params);
    }
    (error, statements)
}

fn is_inside_brackets(statement: &[DefaultLexeme], idx: usize) -> bool {
    let mut depth = 0_usize;
    for token in statement.iter().take(idx) {
        match token.tok_id() {
            T_LEFT_PAREN | T_LEFT_BRACKET => depth += 1,
            T_RIGHT_PAREN | T_RIGHT_BRACKET => depth = depth.saturating_sub(1),
            _ => (),
        }
    }
    depth > 0
}

struct Diagnosis<'a> {
    statement: &'a [DefaultLexeme],
    /// Index of the unexpected token
    idx: usize,
    token: Option<DefaultLexeme>,
    previous: Option<DefaultLexeme>,
    params: &'a ParserParam,
}

impl<'a> Diagnosis<'a> {
    fn new(statement: &'a [DefaultLexeme], idx: usize, params: &'a ParserParam) -> Self {
        let previous = idx.checked_sub(1).and_then(|idx| statement.get(idx));
        Self {
            statement,
            idx,
            token: statement.get(idx).copied(),
            previous: previous.copied(),
            params,
        }
    }

    fn explain(&self) -> (SyntaxError, Repair) {
        if let Some(found) = self.explain_function() {
            return found;
        }
        let id = self.token.map(|token| token.tok_id());
        let Some(previous) = self.previous else {
            return self.unexpected("");
        };
        if !ends_value(previous.tok_id()) {
            return self.explain_missing_value(previous);
        }
        match id {
            Some(T_COLON) => self.unexpected(": there is no \"?\" before it"),
            Some(id) if is_assignment(id) => (
                self.error_at(
                    self.previous,
                    format!(
                        "{} can't be modified with {}",
                        self.quote(self.previous),
                        self.quote(self.token)
                    ),
                ),
                Repair::Replace(T_PLUS),
            ),
            Some(id) if starts_value(id) => {
                let is_nested_function = id == T_IDENTIFIER
                    && self.idx > 1
                    && self.params.is_word(&previous, "function");
                if is_nested_function {
                    return self.explain_nested_function();
                }
                self.explain_missing_semicolon()
            }
            _ => self.unexpected(""),
        }
    }

    /// Errors in the definition of a function, before its body
    fn explain_function(&self) -> Option<(SyntaxError, Repair)> {
        let [function, name, ..] = self.statement else {
            return None;
        };
        if function.tok_id() != T_FUNCTION {
            // `function` is only a definition if it's followed by a name
            let is_unnamed = self.params.is_word(function, "function")
                && name.tok_id() == T_LEFT_PAREN
                && self
                    .token
                    .is_some_and(|token| token.tok_id() == T_LEFT_PAREN)
                && group_end(self.statement, 1) == Some(self.idx);
            return is_unnamed.then(|| {
                let text = "Missing name of the function".to_string();
                (
                    self.error_at(Some(*function), text),
                    Repair::Remove(0..self.statement.len()),
                )
            });
        }
        let body = body_start(self.statement);
        if self.idx < body {
            return Some(self.unexpected(" in the definition of a function"));
        }
        if self.idx > body {
            return None;
        }
        let name = self.quote(Some(*name));
        // A modifier that doesn't exist
        if let Some(token) = self.token
            && token.tok_id() == T_IDENTIFIER
            && let Some(end) = group_end(self.statement, self.idx + 1)
            && self
                .statement
                .get(end)
                .is_some_and(|next| matches!(next.tok_id(), T_LEFT_PAREN | T_IDENTIFIER))
        {
            let (error, _) = self.unexpected(
                ": the modifiers of a function are \"local\", \"static\", \"instance\", \"global\" and \"globals\"",
            );
            return Some((error, Repair::Remove(self.idx..end)));
        }
        let text = format!("Missing body of the function {name}, between \"(\" and \")\"");
        Some((self.error_at(self.previous, text), Repair::InsertBody))
    }

    fn explain_nested_function(&self) -> (SyntaxError, Repair) {
        let start = self.idx.saturating_sub(1);
        let definition = self.statement.get(start..).unwrap_or_default();
        let mut definition = definition.to_vec();
        tag_function(&mut definition, self.params);
        let body = body_start(&definition);
        let end = group_end(&definition, body).unwrap_or(body);
        // With its `;`
        let has_semicolon = definition
            .get(end)
            .is_some_and(|next| next.tok_id() == T_SEMICOLON);
        let end = start + end + usize::from(has_semicolon);
        let text = "Functions can't be defined inside of other code".to_string();
        (
            self.error_at(self.previous, text),
            Repair::Extract(start..end),
        )
    }

    fn explain_missing_semicolon(&self) -> (SyntaxError, Repair) {
        let lines = [self.previous, self.token]
            .map(|token| token.map_or(0, |token| self.params.line_start(token.span().start())));
        let [previous_line, line] = lines;
        let error = if previous_line == line {
            let text = format!(
                "Missing operator or \";\" between {} and {}",
                self.quote(self.previous),
                self.quote(self.token)
            );
            self.error_at(self.token, text)
        } else {
            let text = format!("Missing \";\" after {}", self.quote(self.previous));
            self.error_at(self.previous, text)
        };
        (error, Repair::EndStatement)
    }

    /// The previous token must be followed by a value
    fn explain_missing_value(&self, previous: DefaultLexeme) -> (SyntaxError, Repair) {
        let id = self.token.map(|token| token.tok_id());
        let is_end = matches!(
            id,
            None | Some(T_RIGHT_PAREN | T_RIGHT_BRACKET | T_SEMICOLON | T_COMMA | T_COLON)
        );
        let text = match previous.tok_id() {
            T_LEFT_PAREN if id == Some(T_RIGHT_PAREN) => {
                "Missing expression between \"(\" and \")\"".to_string()
            }
            T_LEFT_PAREN | T_LEFT_BRACKET | T_SEMICOLON => return self.unexpected(""),
            _ if is_end => format!("Missing value after {}", self.quote(self.previous)),
            _ => {
                let after = format!(" after {}", self.quote(self.previous));
                return self.unexpected(&after);
            }
        };
        (self.error_at(self.previous, text), Repair::InsertValue)
    }

    fn unexpected(&self, details: &str) -> (SyntaxError, Repair) {
        let text = match self.token {
            Some(_) => format!("Unexpected {}{details}", self.quote(self.token)),
            None => "Unexpected end of the statement".to_string(),
        };
        let error = self.error_at(self.token.or(self.previous), text);
        (error, Repair::Remove(self.idx..self.idx + 1))
    }

    fn error_at(&self, token: Option<DefaultLexeme>, text: String) -> SyntaxError {
        SyntaxError {
            token: token.unwrap_or_else(|| {
                unexpected!("No token for `{text}`");
                DefaultLexeme::new(T_UNMATCHED, 0, 0)
            }),
            text,
        }
    }

    /// Text of the token, to show to the user
    fn quote(&self, token: Option<DefaultLexeme>) -> String {
        let Some(token) = token else {
            return String::new();
        };
        let text = match self.params.text(&token) {
            // Added by a repair
            "" => grammar::token_epp(TIdx(token.tok_id())).unwrap_or_default(),
            text => text,
        };
        if text.starts_with('"') {
            shorten(text)
        } else {
            format!("\"{}\"", shorten(text))
        }
    }
}

/// Only the first line, without its end if it's too long
fn shorten(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.len() == text.len() && line.chars().count() <= MAX_TOKEN_LEN {
        return line.to_string();
    }
    let start: String = line.chars().take(MAX_TOKEN_LEN).collect();
    format!("{start}...")
}

const fn is_assignment(id: u32) -> bool {
    matches!(
        id,
        T_EQUAL
            | T_TOKEN_ADD_OP
            | T_TOKEN_SUB_OP
            | T_TOKEN_MOD_OP
            | T_TOKEN_OR_OP
            | T_TOKEN_AND_OP
            | T_TOKEN_XOR_OP
            | T_TOKEN_DIV_OP
            | T_TOKEN_MUL_OP
            | T_TOKEN_POW_OP
    )
}

const fn is_literal_or_name(id: u32) -> bool {
    matches!(
        id,
        T_IDENTIFIER
            | T_FUNCTION
            | T_MODIFIER
            | T_NUMBER
            | T_HEX
            | T_MASK
            | T_CHAR
            | T_CHAR_LITERAL
            | T_STRING_LITERAL
            | T_STRING_IDENTIFIER
    )
}

const fn starts_value(id: u32) -> bool {
    is_literal_or_name(id) || matches!(id, T_LEFT_PAREN | T_EXCLAMATION)
}

const fn ends_value(id: u32) -> bool {
    is_literal_or_name(id) || matches!(id, T_RIGHT_PAREN | T_RIGHT_BRACKET)
}
