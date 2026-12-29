//! Splits the code of a section into statements, like `NSEEL_code_compile_ex` in the official implementation: they end at each
//! `;` that is outside of `()` and `[]`. This way, an error in a statement has no effect on the next ones.
//!
//! The official implementation stops at the first bracket that is not closed. Here, the code is repaired, by guessing where
//! the bracket should have been closed.

use std::collections::HashSet;
use std::ops::Range;

use lrlex::DefaultLexeme;
use lrpar::Lexeme;

use crate::lexer::{
    T_FUNCTION, T_IDENTIFIER, T_LEFT_BRACKET, T_LEFT_PAREN, T_MODIFIER, T_RIGHT_BRACKET,
    T_RIGHT_PAREN, T_SEMICOLON,
};
use crate::parser::{ParserParam, SyntaxError};

const MODIFIERS: [&str; 5] = ["local", "static", "instance", "global", "globals"];

/// Never empty, and without its `;`
pub type Statement = Vec<DefaultLexeme>;

#[derive(Default)]
pub struct Statements {
    pub statements: Vec<Statement>,
    /// Bytes of the consecutive semicolons that don't end a statement
    pub extra_semicolons: Vec<Range<usize>>,
    pub errors: Vec<SyntaxError>,
    /// Positions of the tokens next to which a bracket is missing, or was removed
    pub repairs: HashSet<usize>,
}

/// Once this returns, the brackets of each statement are balanced
pub fn split(tokens: &[DefaultLexeme], params: &ParserParam) -> Statements {
    let mut all = Statements::default();
    let mut start = 0;
    while start < tokens.len() {
        let mut splitter = Splitter::new(tokens, params, 0);
        let mut end = splitter.run(start, tokens.len());
        if !splitter.open.is_empty() {
            // Start again, now that the number of missing brackets is known
            let missing = splitter.open.len();
            splitter = Splitter::new(tokens, params, missing);
            end = splitter.run(start, end);
            splitter.finish();
        }
        all.statements.extend(splitter.found.statements);
        all.extra_semicolons.extend(splitter.found.extra_semicolons);
        all.errors.extend(splitter.found.errors);
        all.repairs.extend(splitter.found.repairs);
        // Always advances, as a function is only a boundary inside of a bracket
        start = end.max(start + 1);
    }
    for statement in &mut all.statements {
        tag_function(statement, params);
    }
    all
}

/// `function` and the names of the modifiers are only keywords at the start of a statement. Otherwise, they are identifiers.
pub fn tag_function(statement: &mut [DefaultLexeme], params: &ParserParam) {
    let is_function = matches!(statement, [first, name, ..]
        if params.is_word(first, "function") && name.tok_id() == T_IDENTIFIER);
    if !is_function {
        return;
    }
    set_id(statement, 0, T_FUNCTION);
    let mut idx = group_end(statement, 2).unwrap_or(2);
    while let Some(end) = group_end(statement, idx + 1) {
        let is_modifier = statement
            .get(idx)
            .is_some_and(|token| MODIFIERS.iter().any(|name| params.is_word(token, name)));
        if !is_modifier {
            break;
        }
        set_id(statement, idx, T_MODIFIER);
        idx = end;
    }
}

fn set_id(statement: &mut [DefaultLexeme], idx: usize, id: u32) {
    if let Some(token) = statement.get_mut(idx) {
        let span = token.span();
        *token = DefaultLexeme::new(id, span.start(), span.len());
    }
}

/// If there is a `(` at `start`, returns the index of the token after its `)`
pub fn group_end(statement: &[DefaultLexeme], start: usize) -> Option<usize> {
    if statement.get(start)?.tok_id() != T_LEFT_PAREN {
        return None;
    }
    let mut depth = 0_usize;
    for (idx, token) in statement.iter().enumerate().skip(start) {
        match token.tok_id() {
            T_LEFT_PAREN => depth += 1,
            T_RIGHT_PAREN => depth = depth.saturating_sub(1),
            _ => (),
        }
        if depth == 0 {
            return Some(idx + 1);
        }
    }
    None
}

/// Index where the `(` of the body of a function should be, after `tag_function`
pub fn body_start(statement: &[DefaultLexeme]) -> usize {
    // `function foo (body)` is not valid, so the first `(` is always the parameters
    let mut idx = group_end(statement, 2).unwrap_or(2);
    while statement
        .get(idx)
        .is_some_and(|token| token.tok_id() == T_MODIFIER)
    {
        idx = group_end(statement, idx + 1).unwrap_or(idx + 1);
    }
    idx
}

/// Start of a line, in bytes
#[derive(Clone, Copy)]
struct Indent {
    width: usize,
    /// The token is the first one of its line
    is_first: bool,
}

struct Open {
    token: DefaultLexeme,
    /// Indentation of its line
    indent: usize,
    /// The code inside it isn't indented, so its indentation doesn't help to find where it should be closed
    is_flat: bool,
    /// Parameters of a function or of its modifiers, which can't contain a `(`
    is_header: bool,
}

struct Splitter<'a> {
    tokens: &'a [DefaultLexeme],
    params: &'a ParserParam,
    /// Brackets that are not closed yet
    open: Vec<Open>,
    /// Number of brackets that can still be closed because of the indentation. The code is not repaired at all if it's 0 from
    /// the start, and only one statement is read.
    missing: usize,
    is_repairing: bool,
    current: Statement,
    found: Statements,
}

impl<'a> Splitter<'a> {
    fn new(tokens: &'a [DefaultLexeme], params: &'a ParserParam, missing: usize) -> Self {
        Self {
            tokens,
            params,
            open: Vec::new(),
            missing,
            is_repairing: missing > 0,
            current: Vec::new(),
            found: Statements::default(),
        }
    }

    /// Returns the index of the token where it stopped
    fn run(&mut self, start: usize, end: usize) -> usize {
        for idx in start..end {
            let Some(token) = self.tokens.get(idx).copied() else {
                break;
            };
            if self.is_repairing {
                self.close_from_indent(token);
            } else if self.is_next_function(idx) {
                return idx;
            }
            match token.tok_id() {
                T_SEMICOLON if self.open.is_empty() => {
                    if self.current.is_empty() {
                        self.add_extra_semicolon(idx);
                    } else {
                        self.end_statement();
                        if !self.is_repairing {
                            return idx + 1;
                        }
                    }
                }
                T_LEFT_PAREN | T_LEFT_BRACKET => {
                    self.close_header();
                    // Only needed to repair
                    let is_header = self.is_repairing && self.is_in_header();
                    let (indent, is_flat) = if self.is_repairing {
                        let indent = self.indent(token).width;
                        let is_flat = self.tokens.get(idx + 1).is_some_and(|next| {
                            let next = self.indent(*next);
                            next.is_first && next.width <= indent
                        });
                        (indent, is_flat)
                    } else {
                        (0, false)
                    };
                    self.open.push(Open {
                        token,
                        indent,
                        is_flat,
                        is_header,
                    });
                    self.current.push(token);
                }
                T_RIGHT_PAREN | T_RIGHT_BRACKET => self.close(token),
                _ => self.current.push(token),
            }
        }
        if self.open.is_empty() {
            self.end_statement();
        }
        end
    }

    /// Closes the brackets that are still open
    fn finish(&mut self) {
        self.close_missing(0);
        self.end_statement();
    }

    fn end_statement(&mut self) {
        if !self.current.is_empty() {
            let statement = std::mem::take(&mut self.current);
            self.found.statements.push(statement);
        }
    }

    fn add_extra_semicolon(&mut self, idx: usize) {
        let Some(span) = self.tokens.get(idx).map(Lexeme::span) else {
            return;
        };
        let previous_end = idx
            .checked_sub(1)
            .and_then(|previous| self.tokens.get(previous))
            .map(|previous| previous.span().end());
        match self.found.extra_semicolons.last_mut() {
            Some(last) if Some(last.end) == previous_end => last.end = span.end(),
            _ => self.found.extra_semicolons.push(span.start()..span.end()),
        }
    }

    fn close(&mut self, token: DefaultLexeme) {
        let is_same_kind = |open: &Open| closing_id(open) == token.tok_id();
        let Some(mut target) = self.open.iter().rposition(is_same_kind) else {
            let (closing, opening) = match token.tok_id() {
                T_RIGHT_BRACKET => ("]", "["),
                _ => (")", "("),
            };
            self.found.errors.push(SyntaxError {
                token,
                text: format!("This \"{closing}\" doesn't close any \"{opening}\""),
            });
            if token.tok_id() == T_RIGHT_PAREN && self.open_header() {
                self.current.push(token);
            } else if let Some(last) = self.current.last() {
                self.found.repairs.insert(last.span().start());
            }
            return;
        };
        // A `)` at the start of a line should have the same indentation as the line of its `(`
        if self.missing > 0 {
            let indent = self.indent(token);
            let is_aligned = |open: &Open| is_same_kind(open) && open.indent == indent.width;
            if indent.is_first
                && let Some(aligned) = self.open.iter().rposition(is_aligned)
                && self.open.len() - 1 - aligned <= self.missing
            {
                target = aligned;
            }
        }
        self.close_missing(target + 1);
        self.open.pop();
        self.current.push(token);
    }

    /// A statement that isn't more indented than the line of a `(` can't be inside it. `token` is the next one.
    fn close_from_indent(&mut self, token: DefaultLexeme) {
        let is_after_semicolon = self
            .current
            .last()
            .is_some_and(|last| last.tok_id() == T_SEMICOLON);
        if self.missing == 0
            || self.open.is_empty()
            || !is_after_semicolon
            || matches!(token.tok_id(), T_RIGHT_PAREN | T_RIGHT_BRACKET)
        {
            return;
        }
        let indent = self.indent(token);
        if !indent.is_first {
            return;
        }
        let outside = self
            .open
            .iter()
            .rev()
            .take(self.missing)
            .take_while(|open| !open.is_flat && indent.width <= open.indent)
            .count();
        if outside > 0 {
            self.close_missing(self.open.len() - outside);
            if self.open.is_empty() {
                self.end_statement();
            }
        }
    }

    fn is_modifier(&self, token: &DefaultLexeme) -> bool {
        MODIFIERS
            .iter()
            .any(|name| self.params.is_word(token, name))
    }

    /// A `(` after the current tokens would start the parameters of a function, or of one of its modifiers
    fn is_in_header(&self) -> bool {
        if !self.open.is_empty() {
            return false;
        }
        let [function, _, rest @ ..] = self.current.as_slice() else {
            return false;
        };
        if !self.params.is_word(function, "function") {
            return false;
        }
        let Some((last, before)) = rest.split_last() else {
            return true;
        };
        let mut before = [self.current.get(..2).unwrap_or_default(), before].concat();
        tag_function(&mut before, self.params);
        self.is_modifier(last) && body_start(&before) == before.len()
    }

    /// Adds the missing `(` of `function foo a, b)` or `function foo(a) local b)`. Returns false if it's something else.
    fn open_header(&mut self) -> bool {
        let is_function = matches!(self.current.as_slice(), [function, name, ..]
            if self.params.is_word(function, "function") && name.tok_id() == T_IDENTIFIER);
        if !is_function || !self.open.is_empty() {
            return false;
        }
        let mut header = self.current.clone();
        tag_function(&mut header, self.params);
        let end = body_start(&header);
        let is_modifier = header.get(end).is_some_and(|next| self.is_modifier(next));
        let idx = match end {
            _ if is_modifier => end + 1,
            2 if group_end(&header, 2).is_none() => 2,
            _ => return false,
        };
        let position = idx.checked_sub(1).and_then(|idx| header.get(idx));
        let position = position.map_or(0, |previous| previous.span().end());
        self.current
            .insert(idx, DefaultLexeme::new(T_LEFT_PAREN, position, 0));
        true
    }

    /// The next token is a `(`, so the parameters of the function should have been closed
    fn close_header(&mut self) {
        let is_header = matches!(self.open.as_slice(), [open] if open.is_header);
        if self.missing == 0 || !is_header {
            return;
        }
        // `function foo(a local(b)`
        let last = self.current.last().copied();
        let modifier = last.filter(|last| self.is_modifier(last));
        if modifier.is_some() {
            self.current.pop();
        }
        self.close_missing(0);
        self.current.extend(modifier);
    }

    /// Closes the innermost brackets, until there are only `depth` of them
    fn close_missing(&mut self, depth: usize) {
        if self.open.len() <= depth {
            return;
        }
        // `(1 + 2;` was most likely `(1 + 2);`
        let semicolon = self.current.pop_if(|last| last.tok_id() == T_SEMICOLON);
        let position = self.current.last().map_or(0, |last| last.span().end());
        while self.open.len() > depth
            && let Some(open) = self.open.pop()
        {
            self.missing = self.missing.saturating_sub(1);
            self.found.repairs.insert(open.token.span().start());
            let id = closing_id(&open);
            self.current.push(DefaultLexeme::new(id, position, 0));
            let (closing, opening) = match id {
                T_RIGHT_BRACKET => ("]", "["),
                _ => (")", "("),
            };
            self.found.errors.push(SyntaxError {
                token: open.token,
                text: format!("Missing \"{closing}\": this \"{opening}\" is never closed"),
            });
        }
        // Otherwise, it ends the statement, so it's not a part of it
        if !self.open.is_empty() {
            self.current.extend(semicolon);
        }
    }

    /// Functions can't be defined inside of brackets, so one of them was not closed. A function that is more indented is
    /// more likely a nested one, which has its own error.
    fn is_next_function(&self, idx: usize) -> bool {
        let Some(outermost) = self.open.first() else {
            return false;
        };
        let Some([function, name]) = self.tokens.get(idx..idx + 2) else {
            return false;
        };
        if name.tok_id() != T_IDENTIFIER || !self.params.is_word(function, "function") {
            return false;
        }
        let indent = self.indent(*function);
        indent.is_first && indent.width <= self.indent(outermost.token).width
    }

    fn indent(&self, token: DefaultLexeme) -> Indent {
        let start = token.span().start();
        let line_start = self.params.line_start(start);
        let line = self
            .params
            .source
            .get(line_start..start)
            .unwrap_or_default();
        let width = line.len() - line.trim_start().len();
        Indent {
            width,
            is_first: width == line.len(),
        }
    }
}

const fn closing_id_of(id: u32) -> u32 {
    if id == T_LEFT_BRACKET {
        T_RIGHT_BRACKET
    } else {
        T_RIGHT_PAREN
    }
}

fn closing_id(open: &Open) -> u32 {
    closing_id_of(open.token.tok_id())
}
