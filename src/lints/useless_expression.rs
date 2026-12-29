use crate::access::through_call::EffectsCache;
use crate::access::walker::{Context, Walker};
use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::section::Section;
use crate::{IssueKind, Program, issue::IssueTracker};
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for chunk in &section.chunks {
            let Some(root) = chunk.ast.as_ref() else {
                // Chunk is not parsed
                continue;
            };
            for ast in AstWalk::new(root) {
                let LocatedAst {
                    ast: Ast::Compound { expressions, .. },
                    ..
                } = ast
                else {
                    continue;
                };
                let skip_last = expressions.len().saturating_sub(1);
                for expression in expressions.iter().take(skip_last) {
                    match &expression.ast {
                        Ast::Identifier { .. }
                        | Ast::StringIdentifier { .. }
                        | Ast::Number(_)
                        | Ast::String { .. }
                        | Ast::CharLit(_) => {
                            issues.add(
                                IssueKind::UselessExpression,
                                &expression.location,
                                "Useless expression".into(),
                            );
                        }

                        Ast::FunCall { uuid, .. } => {
                            let fun_call = section.uuid_to_fun_calls.get(uuid);
                            debug_assert!(fun_call.is_some(), "Function call was not collected");
                            let Some(fun) = fun_call.and_then(|fun_call| fun_call.fun.as_ref())
                            else {
                                // Unknown function
                                continue;
                            };
                            if fun.has_side_effects {
                                continue;
                            }
                            issues.add(
                                IssueKind::UselessExpression,
                                &expression.location,
                                "Useless expression".into(),
                            );
                        }

                        Ast::LogicalAndOr { .. }
                        | Ast::ModShift { .. }
                        | Ast::AndOr { .. }
                        | Ast::Add { .. }
                        | Ast::Sub { .. }
                        | Ast::Mul { .. }
                        | Ast::Div { .. }
                        | Ast::Pow { .. }
                        | Ast::Unary { .. }
                        | Ast::MemoryAccess { .. }
                        | Ast::Cmp { .. } => {
                            // Expression has side effects if it has `write` accesses
                            // Or if it calls functions with side effects
                            if writes_variables(expression, section, program) {
                                continue;
                            }
                            let calls_with_side_effects = AstWalk::new(expression).any(|child| {
                                let Ast::FunCall { uuid, .. } = &child.ast else {
                                    return false;
                                };
                                let fun_call = section.uuid_to_fun_calls.get(uuid);
                                debug_assert!(
                                    fun_call.is_some(),
                                    "Function call was not collected"
                                );
                                fun_call
                                    .and_then(|fun_call| fun_call.fun.as_ref())
                                    .is_some_and(|fun| fun.has_side_effects)
                            });
                            if calls_with_side_effects {
                                continue;
                            }
                            issues.add(
                                IssueKind::UselessExpression,
                                &expression.location,
                                "Useless expression".into(),
                            );
                        }
                        _ => (),
                    }
                }
            }
        }
    }
}

/// Without the ones that are written by functions of the effect
fn writes_variables(expression: &LocatedAst, section: &Section, program: &Program) -> bool {
    let context = Context {
        section,
        scope: &program.scope,
        metas: &program.metas,
        effects: &EffectsCache::default(),
    };
    let (found, _) = Walker::new(context, None).walk_top_level(expression);
    found.accesses.iter().any(|access| access.info.is_write())
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;
    #[test]
    fn useless_expression() {
        let source = indoc! {"
            @init
            function foo() (
                1;
                3;
             );"};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn useful_expression() {
        let source = indoc! {"
            @init
            function foo() (
                3;
             );"};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn nested() {
        let source = indoc! {"
            @init
            function unit(x) (x);
            unit(2 > 1 ? (
                unit(3 % (a; b))
            ));
            "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }
    #[test]
    fn side_effect_fun() {
        let source = indoc! {"
            @init
            function side_effect() (
                a = 1;
            );
            side_effect();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn no_side_effect_fun() {
        let source = indoc! {"
            @init
            function no_side_effect() ( 0; );
            no_side_effect();
            _;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }
    #[test]
    fn fn_call_nested() {
        let source = indoc! {"
            @init
            function side_effect() (
                a = 1;
            );
            0 && side_effect();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }
    #[test]
    fn fn_call_nested2() {
        let source = indoc! {"
            @init
            0 && (a += 1);
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn mem_access() {
        let source = indoc! {"
            @init
            function foo() (
              1000[0] = 1
            );
            foo();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn nested_mem_access() {
        let source = indoc! {"
            @init
            function foo() (
              1000[0] = 1
            );
            function bar() (
                foo();
            );
            bar();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }
    #[test]
    fn ref_arg() {
        let source = indoc! {"
            @init
            function foo(a*) (
              a = 1
            );
            foo(b);
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn builtin_side_effect() {
        let source = indoc! {"
            @init
            function foo() (
              freembuf(1000);
              _;
            );
            foo();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn builtin_pure() {
        let source = indoc! {"
            @init
            function foo() (
              floor(1000);
              _;
            );
            foo();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }

    #[test]
    fn nested_builtin() {
        let source = indoc! {"
            @init
            function foo() (
              a > b ? ( floor(10) ) : ( ceil() );
              _;
            );
            foo();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }

    /// Locals keep their values between calls
    #[test]
    fn modified_local() {
        for body in [
            "n = 1",
            "n += 1; n",
            "c ? n = 1; n",
            "loop(3, n += 1); n",
            "abs(n += 1)",
            "(c ? n : 1) = 2; n",
            "(c ? 1 : n) = 2; n",
            "(c ? 1 : n) += 2; n",
            "#s = \"a\"; strlen(#s)",
            "strcpy(#s, \"a\"); strlen(#s)",
        ] {
            for call in ["foo(1)", "bar()", "1 + foo(1)"] {
                let source = format!(
                    "@init\nfunction foo(c) local(n, #s) ({body});\nfunction bar() (foo(1));\n{call};\n0;\n"
                );
                let (_, issues) = File::lint_with_default_config(&source);
                assert!(!issues.has(&IssueKind::UselessExpression), "{source}");
            }
        }
    }

    #[test]
    fn read_local() {
        let source = indoc! {"
            @init
            function foo() local(n) (n + 1);
            foo();
            0;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UselessExpression));
    }
}
