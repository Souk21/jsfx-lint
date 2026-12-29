use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::{IssueKind, Program, issue::IssueTracker, located_ast::LocatedAst, location::Location};

/// A comma is only needed between two names
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    let chunks = program
        .sections
        .values()
        .flat_map(|section| &section.chunks);
    // Sections that are not fully parsed are skipped
    for parsed in chunks.filter_map(|chunk| chunk.ast.as_ref()) {
        for LocatedAst { ast, .. } in AstWalk::new(parsed) {
            let Ast::Fun {
                args,
                commas,
                identifier,
                modifiers,
                ..
            } = ast
            else {
                continue;
            };
            let Some(fun_name) = identifier.ast.identifier() else {
                unexpected!("Expected an identifier, got {}", identifier.ast);
                continue;
            };
            let list = format!("{fun_name}()");
            warn_commas_in_list(args.as_deref(), commas.as_deref(), &list, issues);
            for modifier in modifiers.iter().flatten() {
                let Ast::FunMod { args, commas, kind } = &modifier.ast else {
                    continue;
                };
                let list = format!("{fun_name}() {kind}()");
                warn_commas_in_list(args.as_deref(), commas.as_deref(), &list, issues);
            }
        }
    }
}

/// `only_commas` are the commas of a list without names
fn warn_commas_in_list(
    args: Option<&[LocatedAst]>,
    only_commas: Option<&LocatedAst>,
    list: &str,
    issues: &mut IssueTracker,
) {
    if let Some(commas) = only_commas {
        let Ast::Unnecessary { lex } = &commas.ast else {
            unexpected!("Expected Ast::Unnecessary, got {}", commas.ast);
            return;
        };
        warn(lex.len(), &commas.location, "in", list, issues);
    }
    for (i, arg) in args.unwrap_or_default().iter().enumerate() {
        let Ast::Arg {
            leading_commas,
            trailing_comma,
            ..
        } = &arg.ast
        else {
            continue;
        };
        if let Some((count, location)) = leading_commas {
            if i == 0 {
                warn(*count, location, "at the start of", list, issues);
            } else if *count > 1 {
                // The first one separates the names
                let mut location = location.clone();
                location.line_col.start_column += 1;
                warn(count - 1, &location, "in", list, issues);
            }
        }
        if let Some((count, location)) = trailing_comma {
            warn(*count, location, "at the end of", list, issues);
        }
    }
}

fn warn(count: usize, location: &Location, place: &str, list: &str, issues: &mut IssueTracker) {
    let s = if count > 1 { "s" } else { "" };
    issues.add(
        IssueKind::UnnecessaryComma,
        location,
        format!("Unnecessary comma{s} {place} {list} arg list"),
    );
}

#[cfg(test)]
mod tests {
    use crate::IssueKind;
    use crate::file::File;
    use indoc::indoc;

    #[test]
    fn arg_list() {
        let source = indoc! {"
            @init
            function foo(a,,b) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }

    #[test]
    fn mod_arg_list() {
        let source = indoc! {"
            @init
            function foo() local(a,,b) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }
    #[test]
    fn only_commas_in_args() {
        let source = indoc! {"
            @init
            function foo(,,,) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }
    #[test]
    fn only_commas_in_mod_args() {
        let source = indoc! {"
            @init
            function foo() local(,,,) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }
    #[test]
    fn after() {
        let source = indoc! {"
            @init
            function foo(a,,) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }

    #[test]
    fn after_mod_arg() {
        let source = indoc! {"
            @init
            function foo() local(a,,) ( 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnnecessaryComma));
    }

    #[test]
    fn only_needed_between_names() {
        for (list, expected) in [
            ("a", 0),
            ("a,b", 0),
            ("a b", 0),
            (",a", 1),
            ("a,", 1),
            (",,a", 1),
            (",a,b,", 2),
            (",a,,b,", 3),
        ] {
            for code in [
                format!("function foo({list}) ( 0; );"),
                format!("function foo() local({list}) ( 0; );"),
                format!("function foo() global({list}) ( 0; );"),
            ] {
                let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
                assert!(!issues.has(&IssueKind::ParseError), "{code}");
                assert_eq!(
                    issues.count(&IssueKind::UnnecessaryComma),
                    expected,
                    "{code}"
                );
            }
        }
    }
}
