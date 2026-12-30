use crate::iterators::ast_walk::AstWalk;
use crate::{IssueKind, Program, ast::Ast, issue::IssueTracker, located_ast::LocatedAst};

/// Report `while (a) ? (b)`: the `?` makes the loop a condition, so `b` is not its body
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        let parsed = section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref());
        for node in parsed.flat_map(AstWalk::new) {
            let (Ast::If { condition, .. } | Ast::LogicalAndOr { lhs: condition, .. }) = &node.ast
            else {
                continue;
            };
            let text = match last_expression(condition) {
                Ast::While { body: None, .. } => {
                    "This `while` has no body: it's the condition of what follows, which is not repeated. A body must directly follow the `while`."
                }
                Ast::While { .. } | Ast::Loop { .. } => {
                    "Loop used as a condition, but loops don't return a useful value."
                }
                _ => continue,
            };
            issues.add(IssueKind::LoopAsCondition, &condition.location, text.into());
        }
    }
}

/// `(a; b)` returns `b`
fn last_expression(node: &LocatedAst) -> &Ast {
    match &node.ast {
        Ast::Compound { expressions, .. } => expressions.last().map_or(&node.ast, last_expression),
        ast => ast,
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    #[track_caller]
    fn check(code: &str, expected: usize) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        assert!(!issues.has(&IssueKind::ParseError), "{code}");
        assert_eq!(
            issues.count(&IssueKind::LoopAsCondition),
            expected,
            "{code}"
        );
    }

    #[test]
    fn reported() {
        check("while (a < b) ? (a += 1);", 1);
        check("c > 0 ? while (a < b) ? (a += 1);", 1);
        check("while (a < b) (a += 1) ? (c = 1);", 1);
        check("loop(3, a += 1) ? (c = 1);", 1);
        check("(b = 1; loop(3, a += 1)) ? (c = 1);", 1);
        check("while (a < b) && (a += 1);", 1);
        check("function f() (while (a < b) ? (a += 1));", 1);
    }

    #[test]
    fn not_reported() {
        check("while (a < b) (a += 1);", 0);
        check("while (a += 1; a < b);", 0);
        check("c ? while (a < b) (a += 1);", 0);
        check("c ? (while (a < b) (a += 1)) : loop(3, a += 1);", 0);
        check("c && loop(3, a += 1);", 0);
        check("(loop(3, a += 1); a) ? (c = 1);", 0);
        check("while (a ? (a -= 1); a > 0);", 0);
    }
}
