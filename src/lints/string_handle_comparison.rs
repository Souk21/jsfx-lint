use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::operators::CmpOperator;
use crate::{IssueKind, Program, issue::IssueTracker};

/// Report `#a == "b"` and `#a == #b`, which compare the indexes of the strings.
/// Identical literals have the same index, so `state == "b"` works.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        let parsed = section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref());
        for node in parsed.flat_map(AstWalk::new) {
            let Ast::Cmp { operator, lhs, rhs } = &node.ast else {
                continue;
            };
            let (lhs, rhs) = (without_parens(lhs), without_parens(rhs));
            let has_named = is_named_string(lhs) || is_named_string(rhs);
            if !has_named || !is_string(lhs) || !is_string(rhs) {
                continue;
            }
            let hint = match operator {
                CmpOperator::Eq | CmpOperator::ExactEq => "strcmp(a, b) == 0",
                CmpOperator::Ne | CmpOperator::ExactNe => "strcmp(a, b) != 0",
                CmpOperator::Lt => "strcmp(a, b) < 0",
                CmpOperator::Lte => "strcmp(a, b) <= 0",
                CmpOperator::Gt => "strcmp(a, b) > 0",
                CmpOperator::Gte => "strcmp(a, b) >= 0",
            };
            issues.add(
                IssueKind::StringHandleComparison,
                &node.location,
                format!("This compares the indexes of the strings, not their text. Use `{hint}`."),
            );
        }
    }
}

fn is_named_string(value: &LocatedAst) -> bool {
    matches!(value.ast, Ast::StringIdentifier { .. })
}

fn is_string(value: &LocatedAst) -> bool {
    is_named_string(value) || matches!(value.ast, Ast::String { .. })
}

fn without_parens(mut value: &LocatedAst) -> &LocatedAst {
    while let Ast::Compound { expressions, .. } = &value.ast
        && let [inner] = expressions.as_slice()
    {
        value = inner;
    }
    value
}

#[cfg(test)]
mod tests {
    use crate::*;

    #[track_caller]
    fn check(code: &str, expected: &[&str]) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        assert!(!issues.has(&IssueKind::ParseError), "{code}");
        let issues = issues.into_issues();
        let found: Vec<_> = issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::StringHandleComparison)
            .map(|issue| issue.text.split('`').nth(1).unwrap())
            .collect();
        assert_eq!(found, expected, "{code}");
    }

    #[test]
    fn handles() {
        check("x = #s == \"a\";", &["strcmp(a, b) == 0"]);
        check("x = \"a\" != #s;", &["strcmp(a, b) != 0"]);
        check("x = #s === \"a\" \"b\";", &["strcmp(a, b) == 0"]);
        check("x = #s !== (\"a\");", &["strcmp(a, b) != 0"]);
        check("x = (#s) == #t;", &["strcmp(a, b) == 0"]);
        check("x = #s < #t;", &["strcmp(a, b) < 0"]);
        check("#s != \"\" ? (x = 1);", &["strcmp(a, b) != 0"]);
        check(
            "function f(o*) (#o.s == \"a\" || #this.s == \"b\");",
            &["strcmp(a, b) == 0", "strcmp(a, b) == 0"],
        );
    }

    #[test]
    fn not_reported() {
        // Identical literals have the same index
        check("state = \"a\"; x = state == \"a\";", &[]);
        // The variable can have the index of the string
        check("s = #s; x = s == #s;", &[]);
        check("x = strcmp(#s, \"a\") == 0;", &[]);
        check("x = #s == 1;", &[]);
        check("x = \"a\" == \"b\";", &[]);
    }
}
