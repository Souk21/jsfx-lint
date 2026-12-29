//! Finds the other occurrences of the extracted expression that can be replaced by the new variable, because nothing can
//! change its value between them.

use std::ops::Range;

use super::{
    Body, declare_before, is_close, is_open, is_pure, parse, shape, user_of_variable,
    written_params,
};
use crate::ast::Ast;
use crate::iterators::ast_walk_signal::{AstWalkSignal, WalkSignal};
use crate::located_ast::LocatedAst;
use crate::lsp::code::{Function, Token, TokenKind};
use crate::lsp::quick_fixes::Edit;
use crate::lsp::symbol::Document;
use crate::names::{Namespace, RelativeName, Resolution, is_same_or_child, resolve_variable};
use crate::rcsubstring::RcSubString;

/// Returns the edits and the number of occurrences, if there are several ones. `selected` is `expression` without the
/// parentheses around it. It must not have side effects.
pub(super) fn replace_all(
    document: &Document,
    body: &Body,
    function: Option<&Function>,
    selected: &Range<usize>,
    expression: &LocatedAst,
    name: &str,
) -> Option<(Vec<Edit>, usize)> {
    let occurrences = find_same(document, body, function, selected)?;
    let changes = Changes::new(document, function, expression, name);
    let mut best = (Vec::new(), 0..0);
    let mut last_count = 1;
    let mut statement = body.statement_at(selected.start)?;
    // From the innermost block to the outermost one
    loop {
        let block = body.block_of(&statement)?;
        let in_block: Vec<_> = occurrences
            .iter()
            .filter(|tokens| block.start <= tokens.start && tokens.end <= block.end)
            .cloned()
            .collect();
        if in_block.len() > last_count {
            last_count = in_block.len();
            if let Some((found, first)) =
                find_unchanged(body, &block, &in_block, selected, &changes)
                && found.len() > best.0.len()
            {
                best = (found, first);
            }
        }
        let Some(open) = body.open_before(statement.start) else {
            break;
        };
        statement = body.statement_at(open)?;
    }

    let (found, first_statement) = best;
    if found.len() < 2 {
        return None;
    }
    let start = body.range_of(&first_statement)?.start;
    let mut edits = Vec::new();
    for (idx, tokens) in found.iter().enumerate() {
        let replaced = body.with_parens(tokens);
        if idx == 0 {
            if replaced == first_statement {
                edits.push((start..start, format!("{name} = ")));
                continue;
            }
            let value = body.source.get(body.range_of(selected)?)?;
            edits.push(declare_before(document, start, name, value)?);
        }
        edits.push((body.range_of(&replaced)?, name.to_string()));
    }
    Some((edits, found.len()))
}

/// Finds the same expression in the same function, or in the code of the section that is not in a function. `None` if there is
/// no other one.
fn find_same(
    document: &Document,
    body: &Body,
    function: Option<&Function>,
    selected: &Range<usize>,
) -> Option<Vec<Range<usize>>> {
    let expected = body.tokens.get(selected.clone())?;
    let code = document
        .sections
        .iter()
        .zip(&document.codes)
        .find(|(section, _)| {
            let start = expected.first().map(|token| token.start);
            start.is_some_and(|start| section.range.contains(&start))
        })?
        .1;
    let is_here = |tokens: &Range<usize>| {
        let start = body.get(tokens.start).map(|token| token.start);
        let other = start.and_then(|start| code.function_containing(start));
        other.map(std::ptr::from_ref) == function.map(std::ptr::from_ref)
    };
    let mut found = Vec::new();
    let mut idx = 0;
    while let Some(tokens) = body.tokens.get(idx..idx + selected.len()) {
        let range = idx..idx + selected.len();
        let is_selected = range == *selected;
        let is_overlapping = range.start < selected.end && selected.start < range.end;
        let is_found = is_selected
            || (!is_overlapping
                && tokens.iter().zip(expected).all(|(a, b)| is_same(a, b))
                && can_be_expression(body, &range)
                && is_here(&range));
        idx = if is_found { range.end } else { idx + 1 };
        if is_found {
            found.push(range);
        }
    }
    if found.len() < 2 {
        return None;
    }
    if selected.len() > 1 {
        retain_expressions(body, selected, &mut found)?;
    }
    (found.len() > 1).then_some(found)
}

fn is_same(token: &Token, other: &Token) -> bool {
    token.kind == other.kind
        && if token.kind == TokenKind::Identifier {
            token.text.eq_ignore_ascii_case(other.text)
        } else {
            token.text == other.text
        }
}

/// Excludes what would be a syntax error between parentheses, and the comments that would be lost
fn can_be_expression(body: &Body, tokens: &Range<usize>) -> bool {
    let is_string = |token: &Token| matches!(token.kind, TokenKind::CommentOrString { .. });
    let is_after_operand = body.before(tokens.start).is_some_and(|token| {
        is_close(token) || matches!(token.kind, TokenKind::Identifier | TokenKind::Number)
    });
    let is_part_before = body
        .before(tokens.start)
        .is_some_and(|token| token.is(b'.') || is_string(token));
    let is_part_after = body
        .get(tokens.end)
        .is_some_and(|token| token.is(b'.') || token.is(b'(') || is_string(token));
    !is_after_operand
        && !is_part_before
        && !is_part_after
        && (tokens.start..tokens.end.saturating_sub(1)).all(|idx| body.is_blank_after(idx))
}

/// `b + c` is not an expression in `a * b + c`
fn retain_expressions(
    body: &Body,
    selected: &Range<usize>,
    found: &mut Vec<Range<usize>>,
) -> Option<()> {
    let mut code = Vec::new();
    for tokens in found.iter().filter(|tokens| *tokens != selected) {
        let statement = body.statement_at(tokens.start)?;
        let text = body.text_with(&statement, &[], "")?;
        let range = body.range_of(tokens)?;
        let with_parens = format!("({})", body.source.get(range)?);
        code.push(text);
        code.push(body.text_with(&statement, std::slice::from_ref(tokens), &with_parens)?);
    }
    let code: Vec<_> = code.iter().map(String::as_str).collect();
    let parsed = parse(&code)?;
    let mut are_expressions = parsed.chunks(2).map(|parsed| match parsed {
        [original, with_parens] => shape(original) == shape(with_parens),
        _ => false,
    });
    found.retain(|tokens| tokens == selected || are_expressions.next().unwrap_or(false));
    Some(())
}

/// Finds the occurrences that have the same value as the selected one, if the variable is declared before the first statement
/// of `block` that contains one of them. Also returns this statement.
fn find_unchanged(
    body: &Body,
    block: &Range<usize>,
    occurrences: &[Range<usize>],
    selected: &Range<usize>,
    changes: &Changes,
) -> Option<(Vec<Range<usize>>, Range<usize>)> {
    let (first, last) = (occurrences.first()?, occurrences.last()?);
    let statements: Vec<_> = body
        .statements_of(block)
        .into_iter()
        .filter(|statement| first.start < statement.end && statement.start < last.end)
        // Defining a function doesn't run it
        .filter(|statement| {
            let first = body.get(statement.start);
            !first.is_some_and(|token| token.is_word("function"))
        })
        .collect();
    let mut code = Vec::new();
    for statement in &statements {
        let replaced: Vec<_> = occurrences
            .iter()
            .filter(|tokens| statement.start <= tokens.start && tokens.end <= statement.end)
            .cloned()
            .collect();
        code.push(body.text_with(statement, &replaced, changes.new_name)?);
    }
    let code: Vec<_> = code.iter().map(String::as_str).collect();
    let parsed = parse(&code)?;
    let selected = occurrences.iter().position(|tokens| tokens == selected)?;
    let found = changes.find_unchanged(&parsed, selected)?;
    let found: Vec<_> = found
        .into_iter()
        .filter_map(|idx| occurrences.get(idx).cloned())
        .collect();
    let start = found.first()?.start;
    let statement = statements
        .into_iter()
        .find(|statement| statement.contains(&start))?;
    Some((found, statement))
}

impl Body<'_> {
    /// The statements around the one that is given, including it
    fn block_of(&self, statement: &Range<usize>) -> Option<Range<usize>> {
        let mut start = statement.start;
        while let Some(before) = self.before(start) {
            if is_open(before) || before.is(b',') {
                break;
            }
            start = if is_close(before) {
                self.open_before(start - 1)?
            } else {
                start - 1
            };
        }
        let end = self.find_from(statement.start, |token| is_close(token) || token.is(b','));
        Some(start..end.unwrap_or(self.tokens.len()))
    }

    fn statements_of(&self, block: &Range<usize>) -> Vec<Range<usize>> {
        let mut statements = Vec::new();
        let mut start = block.start;
        while start < block.end {
            let end = self.find_from(start, |token| token.is(b';') || is_close(token));
            let end = end.unwrap_or(block.end).min(block.end);
            if start < end {
                statements.push(start..end);
            }
            start = end + 1;
        }
        statements
    }

    /// Text of a statement, with something else instead of some of its tokens. `None` if it can't be parsed on its own.
    fn text_with(
        &self,
        statement: &Range<usize>,
        replaced: &[Range<usize>],
        new_text: &str,
    ) -> Option<String> {
        let range = self.range_of(statement)?;
        let mut text = String::new();
        let mut start = range.start;
        for tokens in replaced {
            let replaced = self.range_of(tokens)?;
            text += self.source.get(start..replaced.start)?;
            text += new_text;
            start = replaced.end;
        }
        text += self.source.get(start..range.end)?;
        let tokens = self.tokens.get(statement.clone())?;
        let is_unclosed = tokens
            .iter()
            .any(|token| matches!(token.kind, TokenKind::CommentOrString { is_open: true }));
        (!is_unclosed && !text.contains("<?") && !text.contains("?>")).then_some(text)
    }
}

/// Finds what can change the value of an expression
struct Changes<'a> {
    document: &'a Document<'a>,
    function: Option<&'a Function>,
    /// The variable that is in the code instead of the expression
    new_name: &'a str,
    names: Vec<&'a RcSubString>,
    reads_memory: bool,
    /// Calls something like `strlen()` or `spl()`
    reads_state: bool,
    /// Reads something that a function can change
    reads_shared: bool,
}

impl<'a> Changes<'a> {
    fn new(
        document: &'a Document<'a>,
        function: Option<&'a Function>,
        expression: &'a LocatedAst,
        new_name: &'a str,
    ) -> Self {
        let mut changes = Self {
            document,
            function,
            new_name,
            names: Vec::new(),
            reads_memory: false,
            reads_state: false,
            reads_shared: false,
        };
        let mut called = Vec::new();
        for signal in AstWalkSignal::new(expression) {
            let WalkSignal::Enter(node) = signal else {
                continue;
            };
            match &node.ast {
                Ast::FunCall { name, .. } => {
                    called.push(&raw const **name);
                    let name = name.ast.identifier().map_or("", RcSubString::as_str);
                    changes.reads_state |= !super::is_math(document, name);
                }
                Ast::MemoryAccess { .. } => changes.reads_memory = true,
                Ast::Identifier { value, .. } | Ast::StringIdentifier { value, .. }
                    if !called.contains(&std::ptr::from_ref(node)) =>
                {
                    changes.names.push(value);
                }
                _ => (),
            }
        }
        changes.reads_shared = changes.reads_memory
            || changes.reads_state
            || changes.names.iter().any(|name| !changes.is_own(name));
        changes
    }

    fn is_own(&self, name: &RcSubString) -> bool {
        matches!(
            resolve_variable(name, self.function),
            Resolution::Own { .. }
        )
    }

    /// `statements` have the new variable instead of each occurrence. Returns the indices of the ones that have the same
    /// value as the selected one, if the variable is declared before the statement of the first one.
    fn find_unchanged(&self, statements: &[LocatedAst], selected: usize) -> Option<Vec<usize>> {
        let mut found = Vec::new();
        let mut count = 0;
        for statement in statements {
            // Since the start of the statement
            let mut is_changed = false;
            let mut parents: Vec<&LocatedAst> = Vec::new();
            // `AstWalkSignal` doesn't exit the root
            let signals = AstWalkSignal::new(statement).chain([WalkSignal::Exit(statement)]);
            for signal in signals {
                let is_change = match signal {
                    WalkSignal::Enter(node) => {
                        // The next iterations are after the changes of the previous ones
                        let is_repeated = matches!(node.ast, Ast::While { .. })
                            || matches!(
                                parents.last().map(|parent| &parent.ast),
                                Some(Ast::Loop { body, .. }) if std::ptr::eq(&raw const **body, node)
                            );
                        is_repeated && self.is_changed_in(node)
                    }
                    WalkSignal::Exit(node) => {
                        parents.pop();
                        self.is_changed_by(node)
                    }
                };
                if is_change {
                    if found.contains(&selected) {
                        return Some(found);
                    }
                    found.clear();
                    is_changed = true;
                }
                let WalkSignal::Enter(node) = signal else {
                    continue;
                };
                if self.is_new(node) {
                    if !is_changed
                        && user_of_variable(&parents, node, self.document, node).is_none()
                    {
                        found.push(count);
                    }
                    count += 1;
                }
                parents.push(node);
            }
        }
        found.contains(&selected).then_some(found)
    }

    fn is_new(&self, node: &LocatedAst) -> bool {
        matches!(&node.ast, Ast::Identifier { value, .. } if value.as_str() == self.new_name)
    }

    fn is_changed_in(&self, root: &LocatedAst) -> bool {
        AstWalkSignal::new(root)
            .any(|signal| matches!(signal, WalkSignal::Enter(node) if self.is_changed_by(node)))
    }

    /// Doesn't include what the operands do
    fn is_changed_by(&self, node: &LocatedAst) -> bool {
        match &node.ast {
            Ast::Assignment { lhs, .. } => {
                let mut values = lhs.get_return_values().into_iter();
                values.any(|value| self.is_changed_with(value))
            }
            Ast::FunCall { name, .. } => {
                let called = name.ast.identifier().map_or("", RcSubString::as_str);
                if is_pure(self.document, called) {
                    return false;
                }
                let object = called.rsplit_once('.').map(|(object, _)| object);
                self.reads_shared
                    || written_params(self.document, node).any(|param| self.is_changed_with(param))
                    || object.is_some_and(|object| {
                        self.names.iter().any(|name| is_same_or_child(name, object))
                    })
            }
            _ => false,
        }
    }

    /// Whether the value can change when a variable does
    fn is_changed_with(&self, variable: &LocatedAst) -> bool {
        match &variable.ast {
            Ast::Identifier { .. } if self.is_new(variable) => true,
            Ast::Identifier { value, .. } => {
                (self.reads_state && !self.is_own(value))
                    || self.names.iter().any(|name| self.can_be_same(name, value))
            }
            Ast::StringIdentifier { .. } => {
                self.reads_state || self.names.iter().any(|name| name.starts_with('#'))
            }
            Ast::MemoryAccess { .. } => self.reads_memory || self.reads_state,
            // e.g. `slider(1)`
            Ast::FunCall { .. } => self.reads_shared,
            _ => false,
        }
    }

    /// Whether two names can refer to the same variable
    fn can_be_same(&self, name: &RcSubString, other: &RcSubString) -> bool {
        if name.eq_ignore_ascii_case(other) {
            return true;
        }
        let resolve = |name| match resolve_variable(name, self.function) {
            Resolution::Own { .. } => None,
            Resolution::Relative { relative, .. } => Some(relative),
        };
        let (Some(name), Some(other)) = (resolve(name), resolve(other)) else {
            return false;
        };
        if name.namespace == Namespace::Global && other.namespace == Namespace::Global {
            // The slider can have another name
            return is_slider(&name.name) || is_slider(&other.name);
        }
        // The objects can be the same. The name is empty for the object itself.
        let last = |relative: &RelativeName| {
            let name = relative.name.as_str();
            name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase()
        };
        let (name, other) = (last(&name), last(&other));
        name.is_empty() || other.is_empty() || name == other
    }
}

fn is_slider(name: &str) -> bool {
    name.split_at_checked("slider".len())
        .is_some_and(|(start, digits)| {
            start.eq_ignore_ascii_case("slider")
                && !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}
