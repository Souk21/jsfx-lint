use crate::access::var_kind::VarKind;
use crate::functions::{Arg, Fun, ModifierKind};
use crate::rcsubstring::RcSubString;
use crate::{IssueKind, Location, Program, issue::IssueTracker};

pub fn lint(program: &Program, issues: &mut IssueTracker) {
    function_casing(program, issues);
    variable_casing(program, issues);
    argument_casing(program, issues);
    ref_arg_casing(program, issues);
    local_global_arg_casing(program, issues);
    instance_arg_casing(program, issues);
}

fn instance_arg_casing(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_def in &section.fun_defs {
            for (kind, modifiers) in &fun_def.modifiers {
                if !matches!(kind, ModifierKind::Instance) {
                    continue;
                }
                for modifier in modifiers {
                    for arg in &modifier.args {
                        for access in &fun_def.scope.accesses {
                            let VarKind::Instance = &access.var_kind else {
                                continue;
                            };
                            let without_suffix = access.info.accessed_as.to_lower()
                                == arg.name.to_lower()
                                && access.info.accessed_as != arg.name;
                            let with_suffix = access
                                .info
                                .accessed_as
                                .strip_prefix_case(&format!("{}.", arg.name.as_str()))
                                .is_some()
                                && !access.info.accessed_as.starts_with(arg.name.as_str());
                            if without_suffix || with_suffix {
                                issues.add_with_replacement(
                                    IssueKind::InconsistentCasing,
                                    &access.info.location,
                                    with_casing_of(&access.info.accessed_as, &arg.name),
                                    format!(
                                        "Casing is inconsistent, instance() argument {} was accessed as {}",
                                        arg.name, access.info.accessed_as
                                    ),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn local_global_arg_casing(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_def in &section.fun_defs {
            for (kind, modifiers) in &fun_def.modifiers {
                for arg in modifiers.iter().flat_map(|modifier| &modifier.args) {
                    match kind {
                        ModifierKind::Local => local_arg_casing(fun_def, arg, issues),
                        ModifierKind::Global => global_arg_casing(program, fun_def, arg, issues),
                        ModifierKind::Instance => (),
                    }
                }
            }
        }
    }
}

fn local_arg_casing(fun_def: &Fun, arg: &Arg, issues: &mut IssueTracker) {
    for access in &fun_def.scope.accesses {
        if matches!(access.var_kind, VarKind::Local)
            && access.info.accessed_as.to_lower() == arg.name.to_lower()
            && access.info.accessed_as != arg.name
        {
            issues.add_with_replacement(
                IssueKind::InconsistentCasing,
                &access.info.location,
                Some(arg.name.to_string()),
                format!(
                    "Casing is inconsistent, modifier argument `{}` was accessed as `{}`",
                    arg.name, access.info.accessed_as
                ),
            );
        }
    }
}

/// `global()` doesn't declare the variable, so its casing is wrong if it's not the one of the variable
fn global_arg_casing(program: &Program, fun_def: &Fun, arg: &Arg, issues: &mut IssueTracker) {
    let mut accesses = fun_def
        .scope
        .accesses
        .iter()
        .filter(|access| {
            matches!(access.var_kind, VarKind::Global { .. })
                && access.info.accessed_as.to_lower() == arg.name.to_lower()
        })
        .peekable();
    if accesses.peek().is_none() {
        return;
    }
    let variable = program.scope.variables.get(arg.name.to_lower());
    // There is no variable if the function is never called
    let declared = variable.map_or(&arg.name, |variable| &variable.name);
    let mut report = |location: Option<&Location>, name: &RcSubString| {
        issues.add_with_replacement(
            IssueKind::InconsistentCasing,
            location,
            Some(declared.to_string()),
            format!("Casing is inconsistent: `{name}` was originally declared as `{declared}`"),
        );
    };
    if arg.name != *declared {
        report(arg.location.as_ref(), &arg.name);
    }
    for access in accesses {
        // `variable_casing` reports the other ones
        let is_in_variable = variable.is_some_and(|variable| {
            let id = access.info.location.id();
            let mut accesses = variable.accesses.iter();
            accesses.any(|other| other.info.location.id() == id)
        });
        if access.info.accessed_as != *declared && !is_in_variable {
            report(Some(&access.info.location), &access.info.accessed_as);
        }
    }
}

fn ref_arg_casing(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_def in &section.fun_defs {
            for (arg_index, arg) in fun_def.args.iter().enumerate() {
                if !arg.is_ref {
                    continue;
                }
                for access in &fun_def.scope.accesses {
                    if !matches!(access.var_kind, VarKind::RefArg { arg_index: idx, .. } if idx == arg_index)
                    {
                        continue;
                    }
                    let name = access.info.accessed_as.trim_start_matches('#');
                    if !name.starts_with(arg.name.as_str()) {
                        issues.add_with_replacement(
                            IssueKind::InconsistentCasing,
                            &access.info.location,
                            with_casing_of(&access.info.accessed_as, &arg.name),
                            format!(
                                "Casing is inconsistent, ref argument {} was accessed as {}",
                                arg.name, access.info.accessed_as
                            ),
                        );
                    }
                }
            }
        }
    }
}

fn argument_casing(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_def in &section.fun_defs {
            for (arg_index, arg) in fun_def.args.iter().enumerate() {
                for access in &fun_def.scope.accesses {
                    if arg.is_ref {
                        continue;
                    }
                    if !matches!(access.var_kind, VarKind::Arg { arg_index: idx } if idx == arg_index)
                    {
                        continue;
                    }
                    if access.info.accessed_as != arg.name {
                        issues.add_with_replacement(
                            IssueKind::InconsistentCasing,
                            &access.info.location,
                            Some(arg.name.to_string()),
                            format!(
                                "Casing is inconsistent, argument {} was accessed as {}",
                                arg.name, access.info.accessed_as
                            ),
                        );
                    }
                }
            }
        }
    }
}

fn variable_casing(program: &Program, issues: &mut IssueTracker) {
    for variable in program.scope.variables.values() {
        for access in &variable.accesses {
            if access.origin.get_uuid().is_some() {
                // Ignore accesses as ref/this/instance
                continue;
            }
            if access.info.accessed_as != variable.name {
                issues.add_with_replacement(
                    IssueKind::InconsistentCasing,
                    &access.info.location,
                    Some(variable.name.to_string()),
                    format!(
                        "Casing is inconsistent: `{}` was originally declared as `{}`",
                        access.info.accessed_as, variable.name
                    ),
                );
            }
        }
    }
}

fn function_casing(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_call in &section.fun_calls {
            let Some(fun) = &fun_call.fun else {
                continue;
            };
            let called_name = fun_call.fun_name();
            if called_name != fun.name.as_str() {
                issues.add_with_replacement(
                    IssueKind::InconsistentCasing,
                    &fun_call.location,
                    with_function_name(&fun_call.accessed_as, called_name, &fun.name),
                    format!(
                        "Casing is inconsistent: function `{}()` was invoked as `{}()`",
                        fun.name, called_name
                    ),
                );
            }
        }
    }
}

/// Replaces the start of `accessed_as` by `declared`, which only has a different casing. The `#` of strings is kept.
fn with_casing_of(accessed_as: &str, declared: &str) -> Option<String> {
    let start = if declared.starts_with('#') {
        0
    } else {
        accessed_as.len() - accessed_as.trim_start_matches('#').len()
    };
    let (prefix, name) = accessed_as.split_at_checked(start)?;
    let (own, rest) = name.split_at_checked(declared.len())?;
    own.eq_ignore_ascii_case(declared)
        .then(|| format!("{prefix}{declared}{rest}"))
}

/// Replaces the name of the function at the end of `accessed_as`, after the object it's called on
fn with_function_name(accessed_as: &str, called_name: &str, declared: &str) -> Option<String> {
    let object = accessed_as.strip_suffix(called_name)?;
    Some(format!("{object}{declared}"))
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;
    #[test]
    fn inconsistent_fn_casing() {
        let source = indoc! {"
            @init
            function foo() ( bar = 0; );
            Foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_var_casing() {
        let source = indoc! {"
            @init
            foo = 0;
            bar = Foo;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_arg_casing() {
        let source = indoc! {"
            @init
            function foo(Bar) ( bar = 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_ref_arg_casing() {
        let source = indoc! {"
            @init
            function foo(bar*) ( Bar = 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_ref_arg_with_suffix_casing() {
        let source = indoc! {"
            @init
            function foo(bar*) ( Bar.baz = 0; );
            "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_modifier_arg_casing() {
        let source = indoc! {"
            @init
            function foo() local(bar) ( Bar = 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_modifier_arg_with_suffix_casing() {
        let source = indoc! {"
            @init
            function foo() instance(bar) ( Bar.baz = 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn inconsistent_instance_arg_casing() {
        let source = indoc! {"
            @init
            function foo() instance(bar) ( Bar = 0; );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::InconsistentCasing));
    }

    /// Position and replacement of each issue
    #[track_caller]
    fn check(code: &str, expected: &[(&str, &str)]) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        let issues = issues.into_issues();
        let found: Vec<_> = issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::InconsistentCasing)
            .map(|issue| {
                let line_col = &issue.location.line_col;
                let position = format!("{}:{}", line_col.start_line, line_col.start_column);
                (position, issue.replacement.clone().unwrap())
            })
            .collect();
        let found: Vec<_> = found
            .iter()
            .map(|(position, name)| (position.as_str(), name.as_str()))
            .collect();
        assert_eq!(found, expected, "{code}");
    }

    #[test]
    fn global_modifier_casing() {
        // The modifier is wrong, not the access
        check(
            "Foo = 1;\nfunction f() global(foo) (Foo + 1);\nx = f();",
            &[("2:21", "Foo")],
        );
        // Both are wrong
        check(
            "Foo = 1;\nfunction f() global(foo) (foo + 1);\nx = f();",
            &[("2:21", "Foo"), ("2:27", "Foo")],
        );
        // Only the access, which is reported once
        check(
            "Foo = 1;\nfunction f() global(Foo) (foo + 1);\nx = f();",
            &[("2:27", "Foo")],
        );
        // Never called
        check("function f() global(foo) (Foo + 1);", &[("1:27", "foo")]);
        check(
            "Foo = 1;\nfunction f() global(foo) (foo + 1);",
            &[("2:21", "Foo"), ("2:27", "Foo")],
        );
        // Not the same variable
        check(
            "Foo = 1;\nfunction f() global(foo) local(foo) (foo = 1);\nx = f();",
            &[],
        );
    }

    #[test]
    fn consistent_casing() {
        let source = indoc! {"
            @init
            function foo() ( bar = 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn consistent_casing_with_suffix() {
        let source = indoc! {"
            @init
            function foo(bar*) ( bar.baz = 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn consistent_arg_casing() {
        let source = indoc! {"
            @init
            function foo(bar) ( bar = 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn consistent_modifier_arg_casing() {
        let source = indoc! {"
            @init
            function foo() global(bar) ( bar = 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }

    #[test]
    fn consistent_instance_casing() {
        let source = indoc! {"
            @init
            function foo() instance(bar) ( bar = 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }
    #[test]
    fn lookalike() {
        let source = indoc! {"
            @init
            function foo()
            instance(
              c,
              Cb0
            )
            (
              Cb0 = 1;
            );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::InconsistentCasing));
    }
}
