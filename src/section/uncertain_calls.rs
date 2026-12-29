//! The number of parameters of a call is not certain if it depends on how the code was repaired. For example, `max(abs(a, b);`
//! can be `max(abs(a), b);` or `max(abs(a, b));`.

use std::collections::HashSet;

use lrpar::Lexeme;

use crate::lexer::{T_LEFT_BRACKET, T_LEFT_PAREN, T_RIGHT_BRACKET, T_RIGHT_PAREN, T_SEMICOLON};
use crate::section::statements::Statement;

/// Code between two `;`, including the content of its brackets, unless they have a `;` too
#[derive(Default)]
struct Code {
    /// Positions of its `(`
    parens: Vec<usize>,
    is_repaired: bool,
}

#[derive(Default)]
struct Group {
    code: Code,
    has_semicolon: bool,
}

/// Returns the position of the `(` of the calls. `repairs` are the positions of the tokens next to which the code was repaired.
pub fn find(statements: &[Statement], repairs: &HashSet<usize>) -> HashSet<usize> {
    let mut uncertain = HashSet::new();
    if repairs.is_empty() {
        return uncertain;
    }
    let mut end_code = |code: Code| {
        if code.is_repaired {
            uncertain.extend(code.parens);
        }
    };
    for statement in statements {
        let mut parents: Vec<Group> = Vec::new();
        let mut group = Group::default();
        for token in statement {
            let span = token.span();
            let is_added = span.is_empty();
            let is_repaired = !is_added && repairs.contains(&span.start());
            match token.tok_id() {
                T_LEFT_PAREN | T_LEFT_BRACKET => {
                    group.code.is_repaired |= is_repaired;
                    if token.tok_id() == T_LEFT_PAREN {
                        group.code.parens.push(span.start());
                    }
                    parents.push(std::mem::take(&mut group));
                }
                T_RIGHT_PAREN | T_RIGHT_BRACKET => {
                    group.code.is_repaired |= is_added;
                    let Some(parent) = parents.pop() else {
                        continue;
                    };
                    let closed = std::mem::replace(&mut group, parent);
                    if closed.has_semicolon {
                        end_code(closed.code);
                    } else {
                        group.code.is_repaired |= closed.code.is_repaired;
                        group.code.parens.extend(closed.code.parens);
                    }
                    group.code.is_repaired |= is_repaired;
                }
                T_SEMICOLON => {
                    end_code(std::mem::take(&mut group.code));
                    group.has_semicolon = true;
                }
                _ => group.code.is_repaired |= is_repaired,
            }
        }
        end_code(group.code);
    }
    uncertain
}
