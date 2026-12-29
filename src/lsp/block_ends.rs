//! Shows what a long block is at its end, e.g. `loop(count)` or the name of the function. From the tokens, as the AST doesn't
//! have the position of the parentheses.

use std::ops::Range;

use super::code::{Token, TokenKind, parse_header, split_sections, tokenize};
use crate::file::File;

/// The start of shorter blocks is probably visible
const MIN_LINES: usize = 10;

pub struct BlockEnd {
    /// Byte index in the raw source: the end of the line, as what follows a block is often `;`
    pub position: usize,
    /// On a single line
    pub label: String,
}

enum Block {
    Function(String),
    /// `loop(`, with its first parameter once it's known
    Loop(Option<Range<usize>>),
    /// `while (`, which is followed by another block if it only contains the condition
    While,
    /// Second block of `while (condition) (code)`
    WhileBody(Range<usize>),
    /// Between `?` and `:`
    Yes(Range<usize>),
    /// After `:`
    No(Range<usize>),
    /// Including `[`
    Other,
}

/// Bracket that is not closed yet
struct Open {
    block: Block,
    /// Position of the bracket
    start: usize,
    /// Start of the current expression in it. `None` before its first token.
    expression: Option<usize>,
    /// Condition of the current `?`
    condition: Option<Range<usize>>,
}

impl Open {
    const fn new(block: Block, start: usize) -> Self {
        Self {
            block,
            start,
            expression: None,
            condition: None,
        }
    }
}

pub fn find(file: &File) -> Vec<BlockEnd> {
    let (_, sections) = split_sections(&file.raw);
    sections
        .into_iter()
        .flat_map(|section| find_in_section(file, section.range))
        .collect()
}

fn find_in_section(file: &File, range: Range<usize>) -> Vec<BlockEnd> {
    let source = file.raw.as_str();
    let all_tokens = tokenize(source, range);
    let is_text = |token: &&Token| matches!(token.kind, TokenKind::CommentOrString { .. });
    let comments: Vec<_> = all_tokens
        .iter()
        .filter(|token| is_text(token) && token.text.starts_with('/'))
        .collect();
    let tokens: Vec<_> = all_tokens
        .iter()
        .filter(|token| !is_text(token) || !token.text.starts_with('/'))
        .collect();
    let mut found = Vec::new();
    // The first one is the top level
    let mut stack = vec![Open::new(Block::Other, 0)];
    let mut previous: Option<&Token> = None;
    // Condition of the `while` that ends at the previous token
    let mut while_condition: Option<Range<usize>> = None;
    let mut idx = 0;
    while let Some(&token) = tokens.get(idx) {
        idx += 1;
        let last_condition = while_condition.take();
        if token.is_word("function") {
            // Functions can't be nested, so the previous brackets are not closed
            stack.truncate(1);
            let (function, has_body) = parse_header(&tokens, &mut idx);
            if has_body {
                let name = function.name.map(|name| name.text).unwrap_or_default();
                stack.push(Open::new(Block::Function(name), token.start));
            }
            previous = None;
            continue;
        }
        let next = tokens.get(idx);
        if token.is(b'<') && next.is_some_and(|next| next.is(b'?') && next.start == token.end()) {
            // The brackets of a `<? ?>` block are not the ones of the code around it
            idx = tokens
                .windows(2)
                .enumerate()
                .skip(idx + 1)
                .find(|(_, pair)| {
                    matches!(pair, [mark, end]
                        if mark.is(b'?') && end.is(b'>') && mark.end() == end.start)
                })
                .map_or(tokens.len(), |(mark, _)| mark + 2);
            previous = None;
            continue;
        }
        if token.is(b')') || token.is(b']') {
            if stack.len() > 1
                && let Some(open) = stack.pop()
            {
                if matches!(open.block, Block::While) && next.is_some_and(|next| next.is(b'(')) {
                    while_condition = Some(open.start + 1..token.start);
                } else if let Some(end) = block_end(file, &open, token, &comments) {
                    found.push(end);
                }
            }
        } else if let Some(current) = stack.last_mut() {
            if token.is(b';') || token.is(b',') {
                if let (Block::Loop(count @ None), Some(start)) =
                    (&mut current.block, current.expression)
                {
                    *count = Some(start..token.start);
                }
                current.expression = None;
                current.condition = None;
            } else if token.is(b'?') {
                let start = current.expression.take();
                current.condition = start.map(|start| start..token.start);
            } else if token.is(b':') {
                current.expression = None;
            } else {
                current.expression.get_or_insert(token.start);
            }
            if token.is(b'(') || token.is(b'[') {
                let condition = current.condition.clone();
                let after = |byte| previous.is_some_and(|previous| previous.is(byte));
                let after_word = |word| previous.is_some_and(|previous| previous.is_word(word));
                let block = if token.is(b'[') {
                    Block::Other
                } else if let Some(condition) = last_condition {
                    Block::WhileBody(condition)
                } else if after_word("loop") {
                    Block::Loop(None)
                } else if after_word("while") {
                    Block::While
                } else {
                    match condition {
                        Some(condition) if after(b'?') => Block::Yes(condition),
                        Some(condition) if after(b':') => Block::No(condition),
                        _ => Block::Other,
                    }
                };
                stack.push(Open::new(block, token.start));
            }
        }
        previous = Some(token);
    }
    found
}

/// Returns `None` if there is nothing to show
fn block_end(file: &File, open: &Open, end: &Token, comments: &[&Token]) -> Option<BlockEnd> {
    let (first_line, _) = file.raw_lines.line_at(open.start);
    let (last_line, line_start) = file.raw_lines.line_at(end.start);
    if last_line - first_line < MIN_LINES {
        return None;
    }
    let text = |range: &Range<usize>| {
        let text = file.raw.get(range.clone()).unwrap_or_default();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let label = match &open.block {
        Block::Function(name) => format!("function {name}"),
        Block::Loop(Some(count)) => format!("loop({})", text(count)),
        Block::Loop(None) => "loop".to_string(),
        Block::While => "while".to_string(),
        Block::WhileBody(condition) => format!("while ({})", text(condition)),
        Block::Yes(condition) => format!("{} ?", text(condition)),
        Block::No(condition) => format!("else: {}", text(condition)),
        Block::Other => return None,
    };
    let line = file.raw_lines.line(&file.raw, last_line).trim_end();
    let position = line_start + line.len();
    // It probably says the same thing already
    let first_comment = comments.partition_point(|comment| comment.start < end.start);
    let has_comment = comments
        .get(first_comment)
        .is_some_and(|comment| comment.start < position);
    (!has_comment).then_some(BlockEnd { position, label })
}

#[cfg(test)]
mod tests {
    use crate::lsp::inlay_hints::tests::check_only;
    use crate::lsp::settings::HintKind;

    /// `~` is replaced by enough lines
    #[track_caller]
    fn check(expected: &str) {
        check_only(
            HintKind::BlockEnds,
            &expected.replace('~', &"\n".repeat(10)),
        );
    }

    #[test]
    fn functions() {
        check(
            "@init\nfunction o.f(a, b*) local(c) (~a);{function o.f}\nfunction g() (~);{function g}\n",
        );
        check("@init\nfunction f() (a;\n\n);\n");
        // The previous one is not closed
        check("@init\nfunction f() ((~\nfunction g() (~);{function g}\n");
    }

    #[test]
    fn loops() {
        check("@init\nloop(a + f(1, 2),~b;\n);{loop(a + f(1, 2))}\n");
        check("@init\nloop(8, (~));{loop(8)}\n");
        check("@init\nwhile (a[0] <\n 2) (~);{while (a[0] < 2)}\n");
        check("@init\nwhile (~a < 2\n);{while}\nwhile (~a) (b);\n");
    }

    #[test]
    fn conditions() {
        check("@init\nb; a == 1 ? (~);{a == 1 ?}\n");
        check("@init\na ? (~) : ({a ?}~);{else: a}\n");
        check("@init\na ? (\n) : b ? (~) : ({b ?}~);{else: b}\n");
        check("@init\nx = f(1, a ? (~) : 2);{a ?}\n");
        // The outermost one
        check("@init\na ? (b ? (~));{a ?}\n");
        check("@init\nx = (~);\nf(~);\na[~];\n");
    }

    #[test]
    fn already_explained() {
        check("@init\na ? (~); // a\na ? (~) /* a */;\na ? (~);{a ?}\n// a\n");
        check("@init\na ? (~ /* a */ );{a ?}\n");
    }

    #[test]
    fn unbalanced() {
        check("@init\n)]) a ? (~);{a ?}\n@block\n(\n@gfx\nb ? (~);{b ?}\n");
        check("@init\na ? (~<? x ? ( ?>);{a ?}\n<? (");
        check("@init\n(\"(\" ? : ( , ; loop while ( function");
    }
}
