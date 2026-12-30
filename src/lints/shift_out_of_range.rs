use crate::arithmetic;
use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::operators::ModShiftOperator;
use crate::{IssueKind, Program, issue::IssueTracker};

/// Report `a << 40`. Shifts are on 32-bit integers.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        let parsed = section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref());
        for node in parsed.flat_map(AstWalk::new) {
            let Ast::ModShift {
                operator: ModShiftOperator::Left | ModShiftOperator::Right,
                rhs,
                ..
            } = &node.ast
            else {
                continue;
            };
            let Some(count) = arithmetic::literal_value(rhs).map(f64::trunc) else {
                continue;
            };
            if !(0.0..32.0).contains(&count) {
                issues.add(
                    IssueKind::ShiftOutOfRange,
                    &node.location,
                    format!("Shift by {count}: shifts are on 32-bit integers, so the result is not defined outside of 0 to 31."),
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
        assert_eq!(
            issues.count(&IssueKind::ShiftOutOfRange),
            expected,
            "{code}"
        );
    }

    #[test]
    fn reported() {
        check("x = 1 << 32;", 1);
        check("x |= (1<<40);", 1);
        check("x = y >> 64;", 1);
        check("x = 1 << -1;", 1);
        check("x = 1 << (30 + 2);", 1);
    }

    #[test]
    fn not_reported() {
        check("x = 1 << 0;", 0);
        check("x = 1 << 31;", 0);
        check("x = 1 << 31.5;", 0);
        check("x = 1 << -0.5;", 0);
        check("x = 1 << n;", 0);
        check("x = y % 64;", 0);
    }
}
