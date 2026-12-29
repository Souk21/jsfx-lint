//! Moves the selected expression to a new variable, which is local, instance or global.
//!
//! It's declared before the statement that contains the expression. If this could change the behavior of the effect (e.g. the
//! expression is only evaluated under some condition, and calls a function), the user can choose to declare it in place
//! instead: `(new_var = foo())`. `occurrences.rs` also replaces the same expression elsewhere.

use std::mem::{Discriminant, discriminant};
use std::ops::Range;
use std::rc::Rc;

use super::{Edit, Fix, declare, parse_modifiers};
use crate::ast::Ast;
use crate::functions::Fun;
use crate::issue::IssueTracker;
use crate::iterators::ast_walk_signal::{AstWalkSignal, WalkSignal};
use crate::located_ast::LocatedAst;
use crate::lsp::code::{Function, ListKind, Name, Token, TokenKind, tokenize};
use crate::lsp::symbol::{Document, OccurrenceKind, params_of};
use crate::names::{Resolution, resolve_variable};
use crate::preprocessor::collect_preprocessor_ranges;
use crate::rcsubstring::RcSubString;
use crate::section::Chunk;
use crate::{File, IssueKind};

mod occurrences;

/// The user is expected to rename it
const NEW_NAME: &str = "new_var";

pub(super) struct Extraction {
    pub fix: Fix,
    /// Where the new variable is declared, in `new_source`
    pub name_start: usize,
    pub new_source: String,
}

/// What evaluating some code does, to know whether it can be evaluated earlier
#[derive(Default)]
struct Effects {
    /// Calls something that can change any variable, except the locals of the function that contains the code
    calls: bool,
    writes: bool,
    reads: bool,
    /// Reads something that a function can change
    reads_shared: bool,
}

impl Effects {
    fn of(root: &LocatedAst, document: &Document, function: Option<&Function>) -> Self {
        let mut walker = EffectWalker::new(document, function);
        for signal in AstWalkSignal::new(root) {
            match signal {
                WalkSignal::Enter(node) => walker.enter(node),
                WalkSignal::Exit(node) => walker.exit(node),
            }
        }
        // `AstWalkSignal` doesn't exit the root
        walker.exit(root);
        walker.effects
    }

    const fn is_active(&self) -> bool {
        self.calls || self.writes
    }

    const fn can_change(&self, other: &Self) -> bool {
        (self.calls && other.reads_shared) || (self.writes && other.reads)
    }

    /// Whether the result can depend on which one is evaluated first
    const fn depends_on_order(&self, other: &Self) -> bool {
        (self.is_active() && other.is_active()) || self.can_change(other) || other.can_change(self)
    }
}

struct EffectWalker<'a> {
    document: &'a Document<'a>,
    function: Option<&'a Function>,
    effects: Effects,
    /// Names of functions, and targets of assignments, which are only read once the right side is evaluated
    not_read: Vec<&'a LocatedAst>,
}

impl<'a> EffectWalker<'a> {
    fn new(document: &'a Document<'a>, function: Option<&'a Function>) -> Self {
        Self {
            document,
            function,
            effects: Effects::default(),
            not_read: Vec::new(),
        }
    }

    /// Variables are read when they are entered
    fn enter(&mut self, node: &'a LocatedAst) {
        match &node.ast {
            Ast::Assignment { lhs, .. } => self.not_read.push(unwrap_parens(lhs)),
            Ast::FunCall { name, .. } => self.not_read.push(name),
            Ast::Identifier { value, .. } if !self.is_not_read(node) => {
                self.effects.reads = true;
                let is_own = matches!(
                    resolve_variable(value, self.function),
                    Resolution::Own { .. }
                );
                self.effects.reads_shared |= !is_own;
            }
            Ast::StringIdentifier { .. } | Ast::MemoryAccess { .. } if !self.is_not_read(node) => {
                self.effects.reads = true;
                self.effects.reads_shared = true;
            }
            _ => (),
        }
    }

    /// Calls and assignments are done once their operands are evaluated
    fn exit(&mut self, node: &LocatedAst) {
        match &node.ast {
            Ast::Assignment { .. } => self.effects.writes = true,
            Ast::FunCall { name, .. } => {
                let name = name.ast.identifier().map_or("", RcSubString::as_str);
                if is_math(self.document, name) {
                    // Only depends on its parameters
                } else if is_pure(self.document, name) {
                    // It can still read the state of something else, such as a string or a file
                    self.effects.reads = true;
                    self.effects.reads_shared = true;
                } else {
                    self.effects.calls = true;
                    // Even locals can be changed this way
                    self.effects.writes |= written_params(self.document, node).next().is_some();
                }
            }
            _ => (),
        }
    }

    fn is_not_read(&self, node: &LocatedAst) -> bool {
        self.not_read.iter().any(|other| std::ptr::eq(*other, node))
    }
}

/// `true` for the builtins without side effects
fn is_pure(document: &Document, called: &str) -> bool {
    let mut builtins = document.builtin_functions(called).peekable();
    builtins.peek().is_some()
        && builtins.all(|fun: &Fun| !fun.has_side_effects)
        // The next numbers would be different
        && !called.eq_ignore_ascii_case("rand")
        && functions_named(document, called).next().is_none()
}

/// `true` for the builtins whose result only depends on the value of their parameters
fn is_math(document: &Document, called: &str) -> bool {
    const NAMES: [&str; 20] = [
        "abs", "acos", "asin", "atan", "atan2", "ceil", "cos", "exp", "floor", "invsqrt", "log",
        "log10", "max", "min", "pow", "sign", "sin", "sqr", "sqrt", "tan",
    ];
    let mut names = NAMES.iter();
    names.any(|name| name.eq_ignore_ascii_case(called)) && is_pure(document, called)
}

/// The variables that a call can change because they are its parameters
fn written_params<'a>(
    document: &'a Document,
    call: &'a LocatedAst,
) -> impl Iterator<Item = &'a LocatedAst> {
    let (called, params) = match &call.ast {
        Ast::FunCall { name, params, .. } => (
            name.ast.identifier().map_or("", RcSubString::as_str),
            params.as_deref().unwrap_or_default(),
        ),
        _ => ("", &[][..]),
    };
    params
        .iter()
        .enumerate()
        .filter(move |(idx, param)| needs_variable(document, called, *idx, param))
        .flat_map(|(_, param)| param.get_return_values())
        .filter(|value| is_variable(value))
}

/// Functions of the effect that a call could refer to
fn functions_named<'a>(
    document: &'a Document,
    called: &'a str,
) -> impl Iterator<Item = &'a Function> {
    document
        .occurrences()
        .filter(move |occurrence| {
            matches!(occurrence.kind, OccurrenceKind::Definition)
                && ends_with_name(called, occurrence.name)
        })
        .filter_map(|occurrence| occurrence.function)
}

/// `foo.bar()` can call `bar`
fn ends_with_name(called: &str, name: &Name) -> bool {
    let start = called.len().checked_sub(name.text.len());
    let end = start.and_then(|start| called.split_at_checked(start));
    end.is_some_and(|(before, end)| {
        end.eq_ignore_ascii_case(&name.text) && (before.is_empty() || before.ends_with('.'))
    })
}

/// Parentheses are blocks of one expression in the AST
fn unwrap_parens(mut node: &LocatedAst) -> &LocatedAst {
    while let Ast::Compound { expressions, .. } = &node.ast
        && let [inner] = expressions.as_slice()
    {
        node = inner;
    }
    node
}

/// Same for two expressions that only have different parentheses, if they are parsed in the same way. `None` is the end of a
/// node.
fn shape(root: &LocatedAst) -> Vec<Option<Discriminant<Ast>>> {
    let is_parens = |node: &LocatedAst| matches!(&node.ast, Ast::Compound { expressions, .. } if expressions.len() == 1);
    // `AstWalkSignal` doesn't exit the root
    AstWalkSignal::new(unwrap_parens(root))
        .filter_map(|signal| match signal {
            WalkSignal::Enter(node) => (!is_parens(node)).then(|| Some(discriminant(&node.ast))),
            WalkSignal::Exit(node) => (!is_parens(node)).then_some(None),
        })
        .collect()
}

/// Parses all the statements at once, as the parser is slow to start. `None` if there is any error.
fn parse(statements: &[&str]) -> Option<Vec<LocatedAst>> {
    // Statements can end with a comment
    let code = statements.join("\n;");
    let mut chunk = Chunk {
        line_pos: 0,
        source: RcSubString::from_str(&code),
        file: Rc::new(File::from_str("").ok()?),
        params: None,
        ast: None,
    };
    let mut issues = IssueTracker::new();
    chunk.parse("init", &mut issues);
    if issues.has(&IssueKind::ParseError) {
        return None;
    }
    let Ast::Program(program) = chunk.ast?.ast else {
        return None;
    };
    let Ast::Compound { expressions, .. } = program.ast else {
        return None;
    };
    (expressions.len() == statements.len()).then_some(expressions)
}

/// The code of a section or of a function, without its comments
struct Body<'a> {
    source: &'a str,
    tokens: Vec<Token<'a>>,
}

const fn is_open(token: &Token) -> bool {
    matches!(token.kind, TokenKind::Punctuation(b'(' | b'['))
}

const fn is_close(token: &Token) -> bool {
    matches!(token.kind, TokenKind::Punctuation(b')' | b']'))
}

impl<'a> Body<'a> {
    fn get(&self, idx: usize) -> Option<&Token<'a>> {
        self.tokens.get(idx)
    }

    fn before(&self, idx: usize) -> Option<&Token<'a>> {
        self.get(idx.checked_sub(1)?)
    }

    /// Range in the source. `tokens` are indices, and must not be empty.
    fn range_of(&self, tokens: &Range<usize>) -> Option<Range<usize>> {
        Some(self.get(tokens.start)?.start..self.before(tokens.end)?.end())
    }

    /// Tokens between two positions. `None` if there is none, or if one of them is only partly in this range.
    fn select(&self, range: &Range<usize>) -> Option<Range<usize>> {
        let start = self
            .tokens
            .partition_point(|token| token.end() <= range.start);
        let end = self.tokens.partition_point(|token| token.start < range.end);
        let found = self.range_of(&(start..end)).filter(|_| start < end)?;
        (range.start <= found.start && found.end <= range.end).then_some(start..end)
    }

    /// Index of the first token from `start` that is outside of the brackets opened after it, and that matches
    fn find_from(&self, start: usize, matches: impl Fn(&Token) -> bool) -> Option<usize> {
        let mut depth = 0_usize;
        for (idx, token) in self.tokens.iter().enumerate().skip(start) {
            if depth == 0 && matches(token) {
                return Some(idx);
            }
            if is_open(token) {
                depth += 1;
            } else if is_close(token) {
                depth = depth.checked_sub(1)?;
            }
        }
        None
    }

    /// Index of the bracket that contains the token at `idx`
    fn open_before(&self, idx: usize) -> Option<usize> {
        let mut depth = 0_usize;
        for (idx, token) in self.tokens.iter().enumerate().take(idx).rev() {
            if is_close(token) {
                depth += 1;
            } else if is_open(token) {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
        }
        None
    }

    fn close_of(&self, open: usize) -> Option<usize> {
        self.find_from(open + 1, is_close)
    }

    /// Whether the brackets are balanced, without any `;` or `,` outside of them
    fn is_single(&self, tokens: &Range<usize>) -> bool {
        let is_end = |token: &Token| is_close(token) || token.is(b';') || token.is(b',');
        let end = self.find_from(tokens.start, is_end);
        end.is_none_or(|end| end >= tokens.end)
            && self.tokens.get(tokens.clone()).is_some_and(|tokens| {
                let count = |matches: fn(&Token) -> bool| {
                    tokens.iter().filter(|token| matches(token)).count()
                };
                count(is_open) == count(is_close)
            })
    }

    /// Whether there is nothing between two consecutive tokens, not even a comment
    fn is_blank_after(&self, idx: usize) -> bool {
        let text = || {
            let start = self.get(idx)?.end();
            self.source.get(start..self.get(idx + 1)?.start)
        };
        text().is_some_and(|text| text.trim().is_empty())
    }

    /// Whether the parenthesis at `open` contains statements, and not a part of an expression
    fn is_block(&self, open: usize) -> bool {
        let Some(before) = self.before(open) else {
            return false;
        };
        if before.kind == TokenKind::Identifier {
            // The condition is evaluated each time. Anything else is a call.
            return before.is_word("while");
        }
        // After the condition of a `while`, or in a branch
        before.is(b')')
            || before.is(b'?')
            || before.is(b':')
            || self
                .find_from(open + 1, |token| token.is(b';') || is_close(token))
                .and_then(|idx| self.get(idx))
                .is_some_and(|token| token.is(b';'))
    }

    /// Tokens of the innermost statement that contains the one at `idx`
    fn statement_at(&self, idx: usize) -> Option<Range<usize>> {
        let mut start = idx;
        while let Some(before) = self.before(start) {
            if before.is(b';') {
                break;
            }
            if is_close(before) {
                start = self.open_before(start - 1)?;
            } else if before.is(b',') {
                let comma = start - 1;
                let open = self.open_before(comma)?;
                let is_loop = self
                    .before(open)
                    .is_some_and(|called| called.is_word("loop"))
                    && self.is_single(&(open + 1..comma));
                if is_loop {
                    break;
                }
                start = open;
            } else if before.is(b'(') && self.is_block(start - 1) {
                break;
            } else {
                start -= 1;
            }
        }
        let is_end = |token: &Token| is_close(token) || token.is(b';') || token.is(b',');
        let end = self.find_from(start, is_end);
        Some(start..end.unwrap_or(self.tokens.len()))
    }

    /// Adds the parentheses that are not needed around a name
    fn with_parens(&self, tokens: &Range<usize>) -> Range<usize> {
        let mut found = tokens.clone();
        while let Some(open) = found.start.checked_sub(1)
            && self.get(open).is_some_and(|token| token.is(b'('))
            && self.get(found.end).is_some_and(|token| token.is(b')'))
            && !self
                .before(open)
                .is_some_and(|token| token.kind == TokenKind::Identifier)
            && !self.is_block(open)
            && self.is_blank_after(open)
            && self.is_blank_after(found.end - 1)
        {
            found = open..found.end + 1;
        }
        found
    }

    /// Removes the parentheses that are not needed in an assignment
    fn without_parens(&self, tokens: &Range<usize>) -> Range<usize> {
        let mut found = tokens.clone();
        while self.get(found.start).is_some_and(|token| token.is(b'('))
            && self.close_of(found.start) == found.end.checked_sub(1)
            && found.len() > 2
            && self.is_single(&(found.start + 1..found.end - 1))
            && self.is_blank_after(found.start)
            && self.is_blank_after(found.end - 2)
        {
            found = found.start + 1..found.end - 1;
        }
        found
    }
}

/// The code that contains the selection, and the function it's in
fn find_body<'a>(
    document: &'a Document,
    range: &Range<usize>,
) -> Option<(Body<'a>, Option<&'a Function>)> {
    let source = document.source;
    let (section, code) = document
        .sections
        .iter()
        .zip(&document.codes)
        .find(|(section, _)| section.range.contains(&range.start))?;
    section.kind?;
    let function = code.function_containing(range.start);
    let body = match function {
        // Inside of its parentheses
        Some(function) => function.header_end + 1..function.end,
        None => section.range.clone(),
    };
    if range.start < body.start || range.end > body.end || body.end > source.len() {
        return None;
    }
    // The code that is generated by the preprocessor is unknown
    let blocks = collect_preprocessor_ranges(source);
    let has_blocks = |range: &Range<usize>| {
        let mut blocks = blocks.iter();
        blocks.any(|block| block.start < range.end && range.start < block.end)
    };
    if has_blocks(function.map_or(range, |_| &body)) {
        return None;
    }
    let all_tokens = tokenize(source, body);
    let is_comment = |token: &Token| {
        matches!(token.kind, TokenKind::CommentOrString { .. }) && token.text.starts_with('/')
    };
    let is_cut = |position: usize| {
        let mut tokens = all_tokens.iter();
        tokens.any(|token| token.start < position && position < token.end())
    };
    if is_cut(range.start) || is_cut(range.end) {
        return None;
    }
    let tokens = all_tokens
        .into_iter()
        .filter(|token| !is_comment(token))
        .collect();
    let body = Body { source, tokens };
    Some((body, function))
}

/// Finds a name that is not in any variable, object or function of the program
fn new_name(document: &Document) -> Option<String> {
    let is_used = |name: &str| {
        !document.is_plain_global(name)
            || document.occurrences().any(|occurrence| {
                let mut parts = occurrence.name.text.trim_start_matches('#').split('.');
                parts.any(|part| part.eq_ignore_ascii_case(name))
            })
    };
    std::iter::once(NEW_NAME.to_string())
        .chain((2..1000).map(|idx| format!("{NEW_NAME}{idx}")))
        .find(|name| !is_used(name))
}

/// What happens to the value of the expression, where it is
struct Usage {
    /// What is evaluated before it in the statement
    before: Effects,
    is_conditional: bool,
}

impl Usage {
    /// `statement` has a variable named `name` instead of `expression`. Returns `None` if the variable itself is needed, and not
    /// only its value.
    fn find(
        statement: &LocatedAst,
        expression: &LocatedAst,
        name: &str,
        document: &Document,
        function: Option<&Function>,
    ) -> Option<Self> {
        let mut walker = EffectWalker::new(document, function);
        let mut parents: Vec<&LocatedAst> = Vec::new();
        let mut found = None;
        for signal in AstWalkSignal::new(statement) {
            match signal {
                WalkSignal::Enter(node) => {
                    if matches!(&node.ast, Ast::Identifier { value, .. } if value.as_str() == name)
                    {
                        found = Some(node);
                        break;
                    }
                    walker.enter(node);
                    parents.push(node);
                }
                WalkSignal::Exit(node) => {
                    walker.exit(node);
                    parents.pop();
                }
            }
        }
        let found = found?;
        if user_of_variable(&parents, found, document, expression).is_some() {
            return None;
        }
        let mut is_conditional = false;
        let children = parents.iter().skip(1).chain([&found]);
        for (parent, child) in parents.iter().zip(children) {
            match &parent.ast {
                Ast::If { condition, .. } => {
                    is_conditional |= !std::ptr::eq(&raw const **condition, *child);
                }
                Ast::LogicalAndOr { rhs, .. } => {
                    is_conditional |= std::ptr::eq(&raw const **rhs, *child);
                }
                _ => (),
            }
        }
        Some(Self {
            before: walker.effects,
            is_conditional,
        })
    }
}

/// Finds the assignment or the call that needs `found` to be the variable that `expression` is, and not only its value.
/// `parents` are the nodes that contain `found`.
fn user_of_variable<'a>(
    parents: &[&'a LocatedAst],
    found: &LocatedAst,
    document: &Document,
    expression: &LocatedAst,
) -> Option<&'a LocatedAst> {
    let returns_it = |node: &LocatedAst| {
        let values = node.get_return_values();
        values.iter().any(|value| std::ptr::eq(*value, found))
    };
    let mut parents = parents.iter().copied();
    parents.find(|parent| match &parent.ast {
        Ast::Assignment { lhs, .. } => returns_it(lhs),
        Ast::FunCall {
            name,
            params: Some(params),
            ..
        } => {
            let called = name.ast.identifier().map_or("", RcSubString::as_str);
            let idx = params.iter().position(returns_it);
            idx.is_some_and(|idx| needs_variable(document, called, idx, expression))
        }
        _ => false,
    })
}

/// `slider(1)` is also a variable
const fn is_variable(value: &LocatedAst) -> bool {
    matches!(
        value.ast,
        Ast::Identifier { .. }
            | Ast::StringIdentifier { .. }
            | Ast::MemoryAccess { .. }
            | Ast::FunCall { .. }
    )
}

/// Whether a function can use the variable that is given as a parameter, instead of its value
fn needs_variable(
    document: &Document,
    called: &str,
    param_idx: usize,
    expression: &LocatedAst,
) -> bool {
    let is_namespace = functions_named(document, called).any(|function| {
        let param = params_of(function).get(param_idx);
        param.is_some_and(|(_, is_ref)| *is_ref)
    });
    let mut builtins = document.builtin_functions(called);
    is_namespace
        || (expression.get_return_values().into_iter().any(is_variable)
            && builtins.any(|fun| {
                let rest = fun.args.last().filter(|arg| arg.name.as_str() == "...");
                fun.args
                    .get(param_idx)
                    .or(rest)
                    .is_some_and(|arg| arg.is_ref)
            }))
}

/// One of the ways to declare the variable, and to use it
struct Variant {
    /// What to add to the title
    detail: String,
    edits: Vec<Edit>,
    /// Position of the declaration in the new text of the first edit
    name_offset: usize,
}

/// Declares the variable before the statement that starts at `start`
fn declare_before(document: &Document, start: usize, name: &str, value: &str) -> Option<Edit> {
    let (line, line_range) = document.line_at(start);
    let indent = line.get(..start.checked_sub(line_range.start)?)?;
    let separator = if indent.trim().is_empty() {
        let before = document.source.get(..line_range.start);
        let is_crlf = before.is_some_and(|before| before.ends_with("\r\n"));
        format!("{}{indent}", if is_crlf { "\r\n" } else { "\n" })
    } else {
        " ".to_string()
    };
    Some((start..start, format!("{name} = {value};{separator}")))
}

/// The best variants are first
fn find_variants(
    document: &Document,
    body: &Body,
    function: Option<&Function>,
    selected: &Range<usize>,
    name: &str,
) -> Option<Vec<Variant>> {
    let source = document.source;
    let statement = body.statement_at(selected.start)?;
    if selected.end > statement.end {
        return None;
    }
    let statement_range = body.range_of(&statement)?;
    let selected_range = body.range_of(selected)?;
    let text = source.get(statement_range.clone())?;
    let selected_text = source.get(selected_range.clone())?;
    let is_preprocessed = text.contains("<?") || text.contains("?>");
    let is_unclosed = body
        .tokens
        .get(statement.clone())?
        .iter()
        .any(|token| matches!(token.kind, TokenKind::CommentOrString { is_open: true }));
    if is_preprocessed || is_unclosed {
        return None;
    }
    let before = source.get(statement_range.start..selected_range.start)?;
    let after = source.get(selected_range.end..statement_range.end)?;
    let parsed = parse(&[
        text,
        &format!("{before}({selected_text}){after}"),
        &format!("{before}{name}{after}"),
        selected_text,
    ])?;
    let [original, with_parens, with_name, expression] = parsed.as_slice() else {
        return None;
    };
    // `b + c` is not an expression in `a * b + c`
    if shape(original) != shape(with_parens) {
        return None;
    }
    let is_name = matches!(
        unwrap_parens(expression).ast,
        Ast::Identifier { .. } | Ast::StringIdentifier { .. }
    );
    let has_loop = expression
        .get_return_values()
        .iter()
        .any(|value| matches!(value.ast, Ast::Loop { .. } | Ast::While { .. }));
    if is_name || has_loop {
        return None;
    }
    let usage = Usage::find(with_name, expression, name, document, function)?;

    let replaced = body.with_parens(selected);
    let replaced_range = body.range_of(&replaced)?;
    let core = body.without_parens(selected);
    let value = source.get(body.range_of(&core)?)?;
    let effects = Effects::of(expression, document, function);
    let start = statement_range.start;
    let variant = |detail: &str, edits, name_offset| Variant {
        detail: detail.to_string(),
        edits,
        name_offset,
    };
    let before_statement = |detail| {
        let declaration = declare_before(document, start, name, value)?;
        let edits = vec![declaration, (replaced_range.clone(), name.to_string())];
        Some(variant(detail, edits, 0))
    };
    let mut variants = Vec::new();
    if replaced == statement {
        // Its value may be the one of the block
        variants.push(variant("", vec![(start..start, format!("{name} = "))], 0));
    } else if usage.before.depends_on_order(&effects)
        || (usage.is_conditional && effects.is_active())
    {
        let starts = |token: &Token| is_open(token) || token.is(b',');
        let ends = |token: &Token| is_close(token) || token.is(b',');
        let is_alone = body.before(replaced.start).is_some_and(starts)
            && body.get(replaced.end).is_some_and(ends);
        let (new_text, name_offset) = if is_alone {
            (format!("{name} = {value}"), 0)
        } else {
            (format!("({name} = {value})"), "(".len())
        };
        let edits = vec![(replaced_range.clone(), new_text)];
        variants.push(variant(" (in place)", edits, name_offset));
        variants.push(before_statement(" (may change behavior)")?);
    } else {
        variants.push(before_statement("")?);
    }
    if !effects.is_active()
        && let Some((edits, count)) =
            occurrences::replace_all(document, body, function, &core, expression, name)
    {
        let detail = format!(" (replace {count} occurrences)");
        variants.push(variant(&detail, edits, 0));
    }
    Some(variants)
}

/// `range` is the selection of the editor
pub(super) fn find(document: &Document, range: &Range<usize>) -> Vec<Extraction> {
    find_all(document, range).unwrap_or_default()
}

fn find_all(document: &Document, range: &Range<usize>) -> Option<Vec<Extraction>> {
    if range.is_empty() {
        return None;
    }
    let (body, function) = find_body(document, range)?;
    let mut selected = body.select(range)?;
    if body.before(selected.end)?.is(b';') {
        selected.end -= 1;
    }
    let is_word = |token: &Token| token.kind == TokenKind::Identifier;
    if selected.is_empty()
        || !body.is_single(&selected)
        // Most selections are a name that was double-clicked
        || (selected.len() == 1 && body.get(selected.start).is_some_and(is_word))
    {
        return None;
    }
    let name = new_name(document)?;
    let variants = find_variants(document, &body, function, &selected, &name)?;
    let kinds: &[ListKind] = match function {
        Some(_) => &[ListKind::Local, ListKind::Instance, ListKind::Global],
        None => &[ListKind::Global],
    };
    let mut extractions = Vec::new();
    for kind in kinds {
        let declaration = match function {
            Some(function) if *kind != ListKind::Global || restricts_globals(function) => {
                let declaration =
                    parse_modifiers(document.source, function).and_then(|modifiers| {
                        declare(document.source, function, &modifiers, *kind, &name)
                    });
                if declaration.is_none() {
                    continue;
                }
                declaration
            }
            _ => None,
        };
        extractions.extend(variants.iter().filter_map(|variant| {
            let title = format!("Extract to {} variable{}", kind.detail(), variant.detail);
            Extraction::new(document.source, title, declaration.clone(), variant)
        }));
    }
    Some(extractions)
}

fn restricts_globals(function: &Function) -> bool {
    let mut lists = function.lists.iter();
    lists.any(|list| list.kind == ListKind::Global)
}

impl Extraction {
    /// `declaration` is in the modifiers, so it's before the other edits
    fn new(
        source: &str,
        title: String,
        declaration: Option<Edit>,
        variant: &Variant,
    ) -> Option<Self> {
        let mut name_start = variant.edits.first()?.0.start + variant.name_offset;
        if let Some((range, new_text)) = &declaration {
            name_start = (name_start + new_text.len()).checked_sub(range.len())?;
        }
        let edits: Vec<_> = declaration
            .into_iter()
            .chain(variant.edits.iter().cloned())
            .collect();
        let mut new_source = source.to_string();
        for (range, new_text) in edits.iter().rev() {
            new_source.get(range.clone())?;
            new_source.replace_range(range.clone(), new_text);
        }
        Some(Self {
            fix: Fix::new(title, edits),
            name_start,
            new_source,
        })
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::Url;

    use super::super::{extractions, tests::apply};
    use crate::line_table::LineTable;
    use crate::lsp::position;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::rename::rename;
    use crate::lsp::symbol::{Builtins, Document};
    use crate::{File, IssueKind};

    const PREFIX: &str = "desc:é\n@init\n/* é😀 */ ";
    const LOCAL: &str = "Extract to local variable";
    const INSTANCE: &str = "Extract to instance variable";
    const GLOBAL: &str = "Extract to global variable";

    /// Title and result of each change for the code between `«` and `»`. The code is in @init. The `|` in the result is where
    /// the new variable can be renamed.
    fn extract(marked: &str) -> Vec<(String, String)> {
        let marked = format!("{PREFIX}{marked}\n");
        let start = marked.find('«').unwrap();
        let end = marked.find('»').unwrap() - '«'.len_utf8();
        let source = marked.replace(['«', '»'], "");
        let lines = LineTable::new(&source);
        let to_position = |idx| {
            let (line, column) = lines.line_and_utf16_col(&source, idx);
            position(line, column)
        };
        let range = lsp_types::Range::new(to_position(start), to_position(end));
        let builtins = Builtins::new();
        let linked = Linked::default();
        let document = Document::new(&source, &linked, &builtins);
        let uri = Url::parse("untitled:a").unwrap();
        extractions(&document, &uri, range, true)
            .into_iter()
            .map(|action| {
                let title = action.title.clone();
                let command = action.command.clone().unwrap();
                assert_eq!(command.command, "jsfx-lint.rename");
                let arguments = command.arguments.unwrap();
                let name_position = serde_json::from_value(arguments[1].clone()).unwrap();
                let mut changed = apply(&source, action, &uri);
                let (_, issues) = File::lint_with_default_config(&changed);
                assert!(!issues.has(&IssueKind::ParseError), "{changed}");
                assert!(!issues.has(&IssueKind::InaccessibleGlobal), "{changed}");
                // The next thing that the user does
                let document = Document::new(&changed, &linked, &builtins);
                assert!(
                    rename(&document, name_position, "renamed").is_ok(),
                    "{changed}"
                );
                let name_start = super::super::find_position(&changed, name_position)
                    .unwrap()
                    .1;
                changed.insert(name_start, '|');
                let changed = changed.strip_prefix(PREFIX).unwrap();
                (title, changed.trim_end().to_string())
            })
            .collect()
    }

    #[track_caller]
    fn check(marked: &str, expected: &[(&str, &str)]) {
        let found = extract(marked);
        let found: Vec<_> = found
            .iter()
            .map(|(title, code)| (title.as_str(), code.as_str()))
            .collect();
        assert_eq!(found, expected, "{marked}");
    }

    /// At the top level
    #[track_caller]
    fn check_global(marked: &str, expected: &str) {
        check(marked, &[(GLOBAL, expected)]);
    }

    /// At the top level, when it matters where the variable is declared
    #[track_caller]
    fn check_order(marked: &str, in_place: &str, before: &str) {
        let titles = [" (in place)", " (may change behavior)"].map(|end| format!("{GLOBAL}{end}"));
        check(marked, &[(&titles[0], in_place), (&titles[1], before)]);
    }

    /// At the top level. `expected` is `None` if no other occurrence can be replaced.
    #[track_caller]
    fn check_occurrences(marked: &str, expected: Option<(usize, &str)>) {
        let found = extract(marked);
        assert!(!found.is_empty(), "{marked}");
        let found: Vec<_> = found
            .iter()
            .filter(|(title, _)| title.contains("occurrences"))
            .map(|(title, code)| (title.clone(), code.as_str()))
            .collect();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(count, code)| (format!("{GLOBAL} (replace {count} occurrences)"), code))
            .collect();
        assert_eq!(found, expected, "{marked}");
    }

    /// Same, with the number of occurrences for a local. 1 if there is no other one.
    #[track_caller]
    fn check_local_count(function: &str, expected: usize) {
        let found = extract(function);
        assert!(!found.is_empty(), "{function}");
        let title = format!("{LOCAL} (replace {expected} occurrences)");
        let titles: Vec<_> = found.iter().map(|(title, _)| title.as_str()).collect();
        let is_expected = if expected == 1 {
            !titles.iter().any(|title| title.contains("occurrences"))
        } else {
            titles.contains(&title.as_str())
        };
        assert!(is_expected, "{function}: {titles:?}");
    }

    /// In a function, as a local
    #[track_caller]
    fn check_local(marked: &str, expected: &str) {
        let found = extract(&format!("function f(x, y) ({marked});"));
        let (title, code) = found.first().expect(marked);
        assert_eq!(title, LOCAL);
        let expected = format!("function f(x, y) local(new_var) ({expected});");
        assert_eq!(*code, expected, "{marked}");
    }

    #[test]
    fn in_function() {
        check(
            "function f(x)\n(\n  a = «x * 2» + 1;\n);",
            &[
                (
                    LOCAL,
                    "function f(x) local(new_var)\n(\n  |new_var = x * 2;\n  a = new_var + 1;\n);",
                ),
                (
                    INSTANCE,
                    "function f(x) instance(new_var)\n(\n  |new_var = x * 2;\n  a = new_var + 1;\n);",
                ),
                (
                    GLOBAL,
                    "function f(x)\n(\n  |new_var = x * 2;\n  a = new_var + 1;\n);",
                ),
            ],
        );
        check(
            "function f(x) local(a) global(b) (a = b + «x * 2»);",
            &[
                (
                    LOCAL,
                    "function f(x) local(a, new_var) global(b) (|new_var = x * 2; a = b + new_var);",
                ),
                (
                    INSTANCE,
                    "function f(x) local(a) global(b) instance(new_var) (|new_var = x * 2; a = b + new_var);",
                ),
                (
                    GLOBAL,
                    "function f(x) local(a) global(b, new_var) (|new_var = x * 2; a = b + new_var);",
                ),
            ],
        );
    }

    #[test]
    fn at_top_level() {
        check_global("a = «b * 2» + 1;", "|new_var = b * 2; a = new_var + 1;");
        check_global(
            "a = 1; // a\n\t// b\n\tb = «0.5»;",
            "a = 1; // a\n\t// b\n\t|new_var = 0.5;\n\tb = new_var;",
        );
        check_global(
            "a = 1;\r\nb = « a * 2 /* a */»;",
            "a = 1;\r\n|new_var = a * 2;\r\nb =  new_var /* a */;",
        );
        // Several lines
        check_global(
            "a = max(«b +\n  // c\n  c», 1);",
            "|new_var = b +\n  // c\n  c; a = max(new_var, 1);",
        );
    }

    #[test]
    fn name_already_used() {
        check_global(
            "o.New_Var = 1; #new_var2 = \"\"; a = «b * 2»;",
            "o.New_Var = 1; #new_var2 = \"\"; |new_var3 = b * 2; a = new_var3;",
        );
    }

    #[test]
    fn parentheses() {
        check_global("a = («b + c») * d;", "|new_var = b + c; a = new_var * d;");
        check_global("a = «(b + c)» * d;", "|new_var = b + c; a = new_var * d;");
        check_global("a = («(b + c)») * d;", "|new_var = b + c; a = new_var * d;");
        check_global(
            "a = max(«b + c», d);",
            "|new_var = b + c; a = max(new_var, d);",
        );
        check_global("a = abs(«b + c»);", "|new_var = b + c; a = abs(new_var);");
        check_global("a = «(b) + (c)»;", "|new_var = (b) + (c); a = new_var;");
    }

    #[test]
    fn whole_statement() {
        check_global("«max(a, b)»;", "|new_var = max(a, b);");
        check_global("«max(a, b);»", "|new_var = max(a, b);");
        check_local("x += 1; «x * 2»", "x += 1; |new_var = x * 2");
        check_global("while(«a -= 1») (b);", "while(|new_var = a -= 1) (b);");
        check_global("a ? («b * 2») : c;", "a ? (|new_var = b * 2) : c;");
    }

    #[test]
    fn blocks() {
        check_global(
            "a ? (\n  b = «c * 2»;\n  d = 1;\n);",
            "a ? (\n  |new_var = c * 2;\n  b = new_var;\n  d = 1;\n);",
        );
        check_global(
            "a ? (b = «c * 2» + 1);",
            "a ? (|new_var = c * 2; b = new_var + 1);",
        );
        check_global(
            "a && (b = «c * 2»; d = 1);",
            "a && (|new_var = c * 2; b = new_var; d = 1);",
        );
        // Evaluated each time
        check_global(
            "loop(8, a = «b * 2» + 1; b += 1);",
            "loop(8, |new_var = b * 2; a = new_var + 1; b += 1);",
        );
        check_global(
            "loop(«b * 2», a += 1);",
            "|new_var = b * 2; loop(new_var, a += 1);",
        );
        check_global(
            "while(a < «b * 2») (a += 1);",
            "while(|new_var = b * 2; a < new_var) (a += 1);",
        );
        check_global(
            "while(a < b) (a += «c * 2»);",
            "while(a < b) (|new_var = c * 2; a += new_var);",
        );
    }

    /// The variable is declared in place if the value could be different earlier
    #[test]
    fn evaluation_order() {
        let f = "function f(x) (b += x);";
        let check_after_f = |marked: &str, expected: &str| {
            check_global(&format!("{f} {marked}"), &format!("{f} {expected}"));
        };
        let check_order_after_f = |marked: &str, in_place: &str, before: &str| {
            check_order(
                &format!("{f} {marked}"),
                &format!("{f} {in_place}"),
                &format!("{f} {before}"),
            );
        };
        check_after_f("a = «f(1)» + b;", "|new_var = f(1); a = new_var + b;");
        check_order_after_f(
            "a = b + «f(1)»;",
            "a = b + (|new_var = f(1));",
            "|new_var = f(1); a = b + new_var;",
        );
        check_order_after_f(
            "a = f(1) + «b * 2»;",
            "a = f(1) + (|new_var = b * 2);",
            "|new_var = b * 2; a = f(1) + new_var;",
        );
        check_after_f("a = f(1) + «0.5»;", "|new_var = 0.5; a = f(1) + new_var;");
        check_order_after_f(
            "a = max(b, «f(1)»);",
            "a = max(b, |new_var = f(1));",
            "|new_var = f(1); a = max(b, new_var);",
        );
        check_after_f("b += «f(1)»;", "|new_var = f(1); b += new_var;");
        // Conditions
        check_order_after_f(
            "a = c ? «f(1)» : 2;",
            "a = c ? (|new_var = f(1)) : 2;",
            "|new_var = f(1); a = c ? new_var : 2;",
        );
        check_order_after_f(
            "a = c && «f(1)» > 2;",
            "a = c && (|new_var = f(1)) > 2;",
            "|new_var = f(1); a = c && new_var > 2;",
        );
        check_after_f("a = «f(1)» && c;", "|new_var = f(1); a = new_var && c;");
        check_after_f(
            "a = c ? «b * 2» : 2;",
            "|new_var = b * 2; a = c ? new_var : 2;",
        );
        check_order(
            "a = c ? «rand(1)» : 2;",
            "a = c ? (|new_var = rand(1)) : 2;",
            "|new_var = rand(1); a = c ? new_var : 2;",
        );
        check_order(
            "a = (b = 1) + «b * 2»;",
            "a = (b = 1) + (|new_var = b * 2);",
            "|new_var = b * 2; a = (b = 1) + new_var;",
        );
        // Functions can't change the parameters of the other ones
        check_local(
            "a = x + «gfx_line(1, 2, 3, 4)»",
            "|new_var = gfx_line(1, 2, 3, 4); a = x + new_var",
        );
    }

    #[test]
    fn all_occurrences() {
        let check = |marked: &str, count: usize, expected: &str| {
            check_occurrences(marked, Some((count, expected)));
        };
        check(
            "x = 1;\na = «b * 2»;\nc = 1 + (B*2);\nd = b * 3;",
            2,
            "x = 1;\n|new_var = b * 2;\na = new_var;\nc = 1 + new_var;\nd = b * 3;",
        );
        // The first one is not the selected one
        check(
            "a = b * 2; c = «b * 2»;",
            2,
            "|new_var = b * 2; a = new_var; c = new_var;",
        );
        check("b * 2; c = «b * 2»;", 2, "|new_var = b * 2; c = new_var;");
        check(
            "a = «(b + c)» * (b + c);",
            2,
            "|new_var = b + c; a = new_var * new_var;",
        );
        // Blocks
        check(
            "x = 1;\na ? (\n  c = «b * 2»;\n) : (\n  d = b * 2;\n);\ne = b * 2;",
            3,
            "x = 1;\n|new_var = b * 2;\na ? (\n  c = new_var;\n) : (\n  d = new_var;\n);\ne = new_var;",
        );
        check(
            "a ? (c = «b * 2»; d = b * 2); b = 1; e = b * 2;",
            2,
            "a ? (|new_var = b * 2; c = new_var; d = new_var); b = 1; e = b * 2;",
        );
        // Functions have their own variables
        check(
            "a = «b * 2»; function f(b) (b = b * 2); c = b * 2;",
            2,
            "|new_var = b * 2; a = new_var; function f(b) (b = b * 2); c = new_var;",
        );
        // Precedence
        check(
            "a = «b + c»; d = 2 * b + c; e = 2 * (b + c);",
            2,
            "|new_var = b + c; a = new_var; d = 2 * b + c; e = 2 * new_var;",
        );
        check(
            "a = «0.5»; b = 0.5; c = 10.5; d = $'5';",
            2,
            "|new_var = 0.5; a = new_var; b = new_var; c = 10.5; d = $'5';",
        );
        // Comments are kept
        check_occurrences("a = «b * 2»; c = b /* c */ * 2;", None);
    }

    /// Only the occurrences that have the same value are replaced
    #[test]
    fn changed_occurrences() {
        let check = |marked: &str, count: usize, expected: &str| {
            check_occurrences(marked, Some((count, expected)));
        };
        check(
            "a = b * 2; b = «b * 2»; c = b * 2;",
            2,
            "|new_var = b * 2; a = new_var; b = new_var; c = b * 2;",
        );
        check(
            "a = b * 2; b = 1; c = «b * 2»; d = b * 2;",
            2,
            "a = b * 2; b = 1; |new_var = b * 2; c = new_var; d = new_var;",
        );
        check(
            "a = «b[1]»; b[1] = b[1] * 2; c = b[1];",
            2,
            "|new_var = b[1]; a = new_var; b[1] = new_var * 2; c = b[1];",
        );
        check(
            "a = «cos(b)»; c[0] = 1; d = cos(b);",
            2,
            "|new_var = cos(b); a = new_var; c[0] = 1; d = new_var;",
        );
        // Every iteration would use the same value
        check_occurrences("a = «b * 2»; loop(8, c += b * 2; b += 1);", None);
        check_occurrences("a = «b[1]»; loop(8, c += b[1]; b[1] += 2);", None);
        check_occurrences("a = «b * 2»; while(c < b * 2) (b -= 1);", None);
        check(
            "loop(8, a = «b * 2»; c = b * 2; b += 1);",
            2,
            "loop(8, |new_var = b * 2; a = new_var; c = new_var; b += 1);",
        );
        check(
            "a = «b * 2»; loop(b * 2, b += 1);",
            2,
            "|new_var = b * 2; a = new_var; loop(new_var, b += 1);",
        );
        for code in [
            "function f() (b += 1); a = «b * 2»; f(); c = b * 2;",
            "a = «b[1]»; c[2] = 1; d = b[1];",
            "a = «b * 2»; file_var(0, b); c = b * 2;",
            "a = «b * 2»; match(\"%d\", \"1\", b); c = b * 2;",
            "a = «b * 2»; (c ? b : d) = 1; e = b * 2;",
            "a = «slider1 * 2»; gain = 1; c = slider1 * 2;",
            "a = «spl(0)»; spl0 = 1; b = spl(0);",
            // Not the same value each time
            "a = «rand(1)»; b = rand(1);",
            "a = «time_precise()»; b = time_precise();",
            "function f() (1); a = «f()»; b = f();",
        ] {
            check_occurrences(code, None);
        }
    }

    #[test]
    fn changed_occurrences_in_function() {
        let g = "function g() (b += 1); function h(p*) (p.b += 1);";
        for (code, expected) in [
            // Other functions can't change a local, unless it's given to them
            ("function f(x) (a = «x * 2»; g(); a = x * 2);", 2),
            ("function f(x) (a = «x * 2»; file_var(0, x); a = x * 2);", 1),
            ("function f(x) (a = «x * 2»; file_var(0, a); a = x * 2);", 2),
            (
                "function f(x) (a = «x * 2»; match(\"%d\", \"1\", x); a = x * 2);",
                1,
            ),
            ("function f(x) (a = «b * 2»; g(); a = b * 2);", 1),
            ("function f(x) (a = «b * 2»; x = 1; a = b * 2);", 2),
            // They can be the same variable
            ("function f(p*) (a = «p.b * 2»; o.b = 1; a = p.b * 2);", 1),
            (
                "function f(p*) (a = «p.b * 2»; this.b = 1; a = p.b * 2);",
                1,
            ),
            ("function f(p*) (a = «b * 2»; p = 1; a = b * 2);", 1),
            ("function f(p*) (a = «p.b * 2»; p.c = 1; a = p.b * 2);", 2),
            (
                "function f() instance(b) (a = «b * 2»; o.b = 1; a = b * 2);",
                1,
            ),
        ] {
            check_local_count(&format!("{g} {code}"), expected);
        }
    }

    /// Only a part of the operands is selected
    #[test]
    fn precedence() {
        for code in [
            "a = b * «c + d»;",
            "a = b - «c - d»;",
            "a = b + «c + d»;",
            "a = b«- c»;",
            "«a = b» + c;",
            "a = b * «c) + (d»;",
            "a = max(«b, c»);",
        ] {
            check(code, &[]);
        }
        // `-` is evaluated before `+`, and `%` before `*`
        check_global("a = b + «c - d»;", "|new_var = c - d; a = b + new_var;");
        check_global("a = b * «c % d»;", "|new_var = c % d; a = b * new_var;");
    }

    /// The variable is needed, not its value
    #[test]
    fn references() {
        for code in [
            "«a[1]» = 2;",
            "(b ? «a[1]» : c) = 2;",
            "(«a[1]») += 2;",
            "file_var(0, «a[1]»);",
            "function f(p*) (p.x); f(«a + 1»);",
            "function f(p*) (p.x); o.f(«a + 1»);",
        ] {
            check(code, &[]);
        }
        check_global("a[«b + 1»] = 2;", "|new_var = b + 1; a[new_var] = 2;");
        check_global("«(a + 1)»[2] = 2;", "|new_var = a + 1; new_var[2] = 2;");
        check_global("b = «a[1]»;", "|new_var = a[1]; b = new_var;");
    }

    #[test]
    fn ignored() {
        for code in [
            "a = «»b;",
            "a = «b»;",
            "a = «(b)»;",
            "a = «#b»;",
            "a = b«ar * 2»;",
            // The `;` after the function is missing
            "function f() (1)\na = «b * 2»;",
            "a = \"«b * 2»\";",
            "/* «b * 2» */",
            "«a = 1; b = 2;»",
            "«loop(2, a)»;",
            "a = .«5»;",
            "a = $«'b'»;",
            "function f(«a, b») (a);",
            "«function f() (1)»;",
            "function f() «(1 + 2)»;",
            "a = \"b\" «\"c\"»;",
            "a = <? printf(\"b\") ?> + «c * 2»;",
            "<? a = «c * 2»; ?>",
        ] {
            check(code, &[]);
        }
    }
}
