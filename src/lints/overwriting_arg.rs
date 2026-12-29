use crate::access::var_kind::VarKind;
use crate::{IssueKind, Program, issue::IssueTracker};

/// Report arguments whose value is never used, because something else is always assigned first
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_def in &section.fun_defs {
            for (arg_index, arg) in fun_def.args.iter().enumerate() {
                if arg.is_ref {
                    // Ref args are not considered as overwriting
                    continue;
                }
                if fun_def.scope.used_args.contains(&arg_index) {
                    continue;
                }
                let first_write = fun_def.scope.accesses.iter().find(|access| {
                    access.info.is_write()
                        && matches!(access.var_kind, VarKind::Arg { arg_index: idx } if idx == arg_index)
                });
                if let Some(access) = first_write {
                    issues.add(
                        IssueKind::OverwritingArg,
                        &access.info.location,
                        format!(
                            "Function {}() overwrites argument {} before reading it. It might be a `local()`.",
                            fun_def.name, access.info.accessed_as
                        ),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;
    #[test]
    fn overwriting_arg() {
        let source = indoc! {"
            @init
            function foo(bar) (
                bar = 1;
            );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::OverwritingArg));
    }
    #[test]
    fn overwriting_ref_arg_no_warning() {
        let source = indoc! {"
            @init
            function foo(bar*) (
                bar = 1;
            );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::OverwritingArg));
    }

    fn has_issue(function: &str) -> bool {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{function}\n"));
        issues.has(&IssueKind::OverwritingArg)
    }

    #[test]
    fn always_overwritten_first() {
        for function in [
            "function foo(a, b) ( b = a * 2; b + 1 );",
            "function foo(a, b) ( a ? (b = 1; b + 1) : 0 );",
            "function foo(a, b) ( a ? b = 1 : b = 2; b );",
            "function foo(a, b) ( loop(a, b = rand(5); c += b) );",
            "function foo(a, b) ( while(b = rand(5); b > a) );",
            "function foo(a, b) ( a && (b = 1; b + 1) );",
        ] {
            assert!(has_issue(function), "{function}");
        }
    }

    #[test]
    fn may_be_read_first() {
        for function in [
            "function foo(a, b) ( a ? b = 1; b );",
            "function foo(a, b) ( a ? b = 1 : 0; b );",
            "function foo(a, b) ( a ? b = 1 : b );",
            "function foo(a, b) ( a && (b = 1); b );",
            "function foo(a, b) ( loop(a, b = 1); b );",
            "function foo(a, b) ( loop(a, c += b; b = 1) );",
            "function foo(a, b) ( while(a > 0) ( b = 1; a -= 1 ); b );",
            "function foo(a, b) ( b += 1; b = a );",
            "function foo(a, b) ( b = b + a; b );",
            "function foo(a, b) ( (a ? b : c) = 1; b );",
        ] {
            assert!(!has_issue(function), "{function}");
        }
    }
}
