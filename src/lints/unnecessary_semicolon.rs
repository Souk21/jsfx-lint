use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::{IssueKind, Program, issue::IssueTracker, located_ast::LocatedAst};

pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for chunk in &section.chunks {
            let Some(root) = &chunk.ast else {
                // Chunk is not parsed
                continue;
            };
            for LocatedAst { ast, .. } in AstWalk::new(root) {
                let Ast::Compound {
                    extra_semicolons, ..
                } = ast
                else {
                    continue;
                };
                for location in extra_semicolons {
                    issues.add(
                        IssueKind::UnnecessarySemicolon,
                        location,
                        "Unnecessary semicolon".into(),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::IssueKind;
    use crate::file::File;
    use indoc::indoc;

    #[test]
    fn ok() {
        let source = indoc! {"
            @init
            a;
            b;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UnnecessarySemicolon));
    }

    #[test]
    fn unnecessary_semicolon() {
        let source = indoc! {"
            @init
            a;;
            b;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessarySemicolon));
    }

    #[test]
    fn any_statement() {
        let columns = |code: &str| -> Vec<_> {
            let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
            let issues = issues.into_issues().into_iter();
            issues
                .filter(|issue| issue.kind == IssueKind::UnnecessarySemicolon)
                .map(|issue| issue.location.line_col)
                .map(|position| (position.start_column, position.end_column))
                .collect()
        };
        assert_eq!(columns("a = 1; b = a; c = b;"), []);
        assert_eq!(columns("a = 1;; b = a; c = b;;;"), [(7, 8), (22, 24)]);
        assert_eq!(columns(";a = 1; ;"), [(1, 2), (9, 10)]);
    }
}
