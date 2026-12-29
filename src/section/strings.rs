//! Finds the strings that are not closed.
//!
//! Strings can have several lines, so one that is not closed ends at the start of the next one, whose content is then seen as
//! code, and so on. This is only noticed when something can't be next to a string (e.g. `b` in `foo("a); bar("b");`), so the
//! string that was not closed, and where it should have been, are guessed. Code without such an error is never changed.

use std::cmp::Reverse;

use lrlex::DefaultLexeme;
use lrpar::Lexeme;

use crate::lexer::{
    Lexer, T_LEFT_BRACKET, T_LEFT_PAREN, T_RIGHT_BRACKET, T_RIGHT_PAREN, T_UNMATCHED,
};
use crate::section::diagnosis::{ends_value, starts_value};

/// Number of tokens before an error where the string that caused it can be
const MAX_DISTANCE: usize = 200;
/// Number of bytes that can be read to compare the possible repairs of a section. Then, the strings end with their line.
const MAX_COMPARED_BYTES: usize = 4_000_000;

/// The strings that are not closed are `T_UNMATCHED`, and end where they should have been closed
pub fn lex(source: &str) -> Vec<DefaultLexeme> {
    let mut code = Code {
        source,
        budget: MAX_COMPARED_BYTES,
    };
    let mut lexer = Lexer::new(source, 0);
    let mut tokens: Vec<DefaultLexeme> = Vec::new();
    // Start of the last string that was repaired. The next one is always after it, so that this ends.
    let mut last_repaired = None;
    while let Some(token) = lexer.next() {
        let is_error = code.is_unclosed(&token)
            || tokens
                .last()
                .is_some_and(|previous| code.is_misplaced(previous, &token));
        tokens.push(token);
        if !is_error {
            continue;
        }
        // The string may be after the error, on the same line
        let line_end = code.line_end(token.span().start());
        let mut next = lexer;
        while let Some(token) = next.next()
            && token.span().start() < line_end
        {
            tokens.push(token);
            lexer = next;
        }
        let Some(inverted) = code.find_inverted(&tokens, last_repaired) else {
            continue;
        };
        if let Some(repair) = code.find_repair(&tokens, inverted, last_repaired) {
            tokens.truncate(repair.idx);
            let len = repair.end - repair.start;
            tokens.push(DefaultLexeme::new(T_UNMATCHED, repair.start, len));
            lexer = Lexer::new(source, repair.end);
            last_repaired = Some(repair.start);
        }
    }
    tokens
}

struct Repair {
    /// Index of the string
    idx: usize,
    start: usize,
    end: usize,
}

struct Code<'a> {
    source: &'a str,
    /// Number of bytes that can still be read to compare repairs
    budget: usize,
}

impl Code<'_> {
    fn text(&self, start: usize, end: usize) -> &str {
        self.source.get(start..end).unwrap_or_default()
    }

    /// `None` if it's not a string
    fn quote(&self, token: &DefaultLexeme) -> Option<u8> {
        let first = self.source.as_bytes().get(token.span().start()).copied();
        first.filter(|byte| matches!(byte, b'"' | b'\''))
    }

    fn is_unclosed(&self, token: &DefaultLexeme) -> bool {
        token.tok_id() == T_UNMATCHED && self.quote(token).is_some()
    }

    /// Whether one of them is a string that can't be next to the other one
    fn is_misplaced(&self, previous: &DefaultLexeme, next: &DefaultLexeme) -> bool {
        match (self.quote(previous), self.quote(next)) {
            (None, None) | (Some(b'"'), Some(b'"')) => false,
            (Some(_), Some(_)) => true,
            (Some(_), None) => starts_value(next.tok_id()) || next.tok_id() == T_UNMATCHED,
            (None, Some(_)) => ends_value(previous.tok_id()) || previous.tok_id() == T_UNMATCHED,
        }
    }

    fn line_start(&self, position: usize) -> usize {
        self.text(0, position)
            .rfind(['\n', '\r'])
            .map_or(0, |newline| newline + 1)
    }

    fn line_end(&self, position: usize) -> usize {
        let rest = self.text(position, self.source.len());
        position + rest.find(['\n', '\r']).unwrap_or(rest.len())
    }

    /// Whether the string is not closed, or looks like the code between two strings
    fn is_inverted(&self, token: &DefaultLexeme) -> bool {
        if self.quote(token).is_none() {
            return false;
        }
        if self.is_unclosed(token) {
            return true;
        }
        let span = token.span();
        let text = self.text(span.start() + 1, span.end().saturating_sub(1));
        let Some(newline) = text.rfind(['\n', '\r']) else {
            return false;
        };
        // What is before the start of a string
        let is_before_string = |c: char| "(,;=+?:[&|<>!".contains(c);
        let last_line = text.get(newline..).unwrap_or_default();
        text.contains(['(', ')', ';', '='])
            && (text.trim_end().ends_with(is_before_string)
                || last_line.contains("//")
                || last_line.contains("/*"))
    }

    /// Returns the index of the first inverted string that could have caused an error at the end of the tokens. It starts on
    /// the line of the one that is not closed.
    fn find_inverted(&self, tokens: &[DefaultLexeme], after: Option<usize>) -> Option<usize> {
        let mut inverted = tokens
            .iter()
            .enumerate()
            .rev()
            .take(MAX_DISTANCE)
            .take_while(|(_, token)| Some(token.span().start()) > after)
            .filter(|(_, token)| self.is_inverted(token));
        let (mut first, mut token) = inverted.next()?;
        // Each one is caused by the previous one, which ends on the same line
        for (idx, previous) in inverted {
            let between = self.text(previous.span().end(), token.span().start());
            if between.contains(['\n', '\r']) {
                break;
            }
            (first, token) = (idx, previous);
        }
        Some(first)
    }

    /// Any string of the line can be the one that is not closed. The best repair is the one after which the rest of the line
    /// is the most likely to be valid.
    fn find_repair(
        &mut self,
        tokens: &[DefaultLexeme],
        inverted: usize,
        after: Option<usize>,
    ) -> Option<Repair> {
        let inverted_start = tokens.get(inverted)?.span().start();
        let line_start = self.line_start(inverted_start);
        let line_end = self.line_end(inverted_start);
        let first = tokens.partition_point(|token| token.span().end() <= line_start);
        let mut best = None;
        for (idx, token) in tokens.iter().enumerate().take(inverted + 1).skip(first) {
            let start = token.span().start();
            if self.quote(token).is_none() || start < line_start || Some(start) <= after {
                continue;
            }
            let before = tokens.get(first..idx).unwrap_or_default();
            let (ends, last_end) = self.possible_ends(start, line_end);
            for end in ends.into_iter().chain([last_end]) {
                let cost = line_end - line_start;
                if self.budget < cost {
                    break;
                }
                self.budget -= cost;
                let text = self.text(start + 1, end);
                let is_last_resort = end == last_end
                    && (text.is_empty()
                        || text.ends_with([',', ';', '?', '('])
                        || self.text(end, line_end).contains(['"', '\'']));
                let (misplaced, unbalanced) = self.count_errors(before, token, end, line_end);
                let score = (
                    misplaced,
                    unbalanced,
                    is_last_resort,
                    text.matches(';').count(),
                    idx,
                    Reverse(text.len()),
                );
                if best.as_ref().is_none_or(|(lowest, _)| score < *lowest) {
                    best = Some((score, Repair { idx, start, end }));
                }
            }
        }
        best.map(|(_, repair)| repair).or_else(|| {
            let line = self.text(inverted_start, line_end);
            Some(Repair {
                idx: inverted,
                start: inverted_start,
                end: inverted_start + line.trim_end().len(),
            })
        })
    }

    /// Where the string at `start` could end: before what can follow a string, or else (second value) before the next quote or
    /// the end of the line
    fn possible_ends(&self, start: usize, line_end: usize) -> (Vec<usize>, usize) {
        let line = self.text(start, line_end);
        let mut bytes = line.bytes().enumerate();
        let quote = bytes.next().map(|(_, quote)| quote);
        let mut ends = Vec::new();
        let mut len = line.len();
        while let Some((idx, byte)) = bytes.next() {
            match byte {
                b'\\' => {
                    bytes.next();
                }
                b')' | b']' | b';' | b',' | b'?' | b':' => ends.push(start + idx),
                _ if Some(byte) == quote => {
                    len = idx;
                    break;
                }
                _ => (),
            }
        }
        let text = line.get(..len).unwrap_or_default();
        (ends, start + text.trim_end().len())
    }

    /// Number of tokens that can't be next to a string, and of brackets without the other one, if `string` ends at `end`
    fn count_errors(
        &self,
        before: &[DefaultLexeme],
        string: &DefaultLexeme,
        end: usize,
        line_end: usize,
    ) -> (usize, usize) {
        let after = Lexer::new(self.source.get(..line_end).unwrap_or_default(), end);
        let mut misplaced = 0;
        let mut open = 0_usize;
        let mut extra = 0;
        let mut previous: Option<DefaultLexeme> = None;
        for token in before.iter().copied().chain([*string]).chain(after) {
            let is_repaired = token.span().start() == string.span().start();
            misplaced += usize::from(!is_repaired && self.is_unclosed(&token));
            misplaced +=
                usize::from(previous.is_some_and(|previous| self.is_misplaced(&previous, &token)));
            match token.tok_id() {
                T_LEFT_PAREN | T_LEFT_BRACKET => open += 1,
                T_RIGHT_PAREN | T_RIGHT_BRACKET if open == 0 => extra += 1,
                T_RIGHT_PAREN | T_RIGHT_BRACKET => open -= 1,
                _ => (),
            }
            previous = Some(token);
        }
        // It's normal if the last one is closed on another line
        let is_block = previous.is_some_and(|last| last.tok_id() == T_LEFT_PAREN);
        (misplaced, open - usize::from(is_block) + extra)
    }
}
