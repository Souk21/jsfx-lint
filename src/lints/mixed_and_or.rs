use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::operators::LogicalAndOrOperator;
use crate::{IssueKind, Program, issue::IssueTracker};

/// Report `a || b && c`, which is `(a || b) && c`, unlike in most languages. `a && b || c` is the same everywhere.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        let parsed = section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref());
        for node in parsed.flat_map(AstWalk::new) {
            let Ast::LogicalAndOr {
                operator: LogicalAndOrOperator::And,
                lhs,
                ..
            } = &node.ast
            else {
                continue;
            };
            // With parentheses, it would be in an `Ast::Compound`
            if matches!(
                lhs.ast,
                Ast::LogicalAndOr {
                    operator: LogicalAndOrOperator::Or,
                    ..
                }
            ) {
                issues.add(
                    IssueKind::MixedAndOr,
                    &node.location,
                    "`&&` and `||` have the same precedence, unlike in C: this means `(a || b) && c`. Add parentheses to make it explicit."
                        .to_string(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    #[track_caller]
    fn check(code: &str, expected: usize) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        assert!(!issues.has(&IssueKind::ParseError), "{code}");
        assert_eq!(issues.count(&IssueKind::MixedAndOr), expected, "{code}");
    }

    #[test]
    fn mixed() {
        check("x = a || b && c;", 1);
        check("x = a || b || c && d;", 1);
        check("x = a || b && c && d;", 1);
        check("x = a && b || c && d;", 1);
        check("x = (a) || (b) && (c);", 1);
        check("x = a == 1 || b > 2 && !c;", 1);
        check("function f(a) (a || b && c ? 1 : 2);", 1);
        check("x = y && (a || b && c);", 1);
    }

    #[test]
    fn not_ambiguous() {
        check("x = (a || b) && c;", 0);
        check("x = a || (b && c);", 0);
        check("x = a && b || c;", 0);
        check("x = a && (b || c);", 0);
        check("x = a || b || c;", 0);
        check("x = a && b && c;", 0);
        check("x = f(a || b) && c;", 0);
        check("x = (a && b || c) && d;", 0);
    }
}
