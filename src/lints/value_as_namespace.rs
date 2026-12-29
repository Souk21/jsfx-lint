use crate::functions::{Arg, Fun};
use crate::location::Location;
use crate::{IssueKind, Program, functions::ParamKind, issue::IssueTracker};

/// Builtins that modify their argument, but that also accept any value (e.g. `atomic_set(buf[0], 1)`)
const ACCEPTS_VALUES: [&str; 8] = [
    "atomic_add",
    "atomic_exch",
    "atomic_set",
    "atomic_setifequal",
    "file_var",
    "slider_next_chg",
    "stack_exch",
    "stack_pop",
];

/// Report value used as a namespace
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_call in &section.fun_calls {
            let Some(fun) = &fun_call.fun else {
                // Unknown function
                continue;
            };
            for (param_index, param_potentials) in fun_call.params.iter().enumerate() {
                let arg = fun.get_arg(param_index);
                let Some(arg) = arg else {
                    // Arg not found
                    continue;
                };
                // Ignore string args, because a number is accepted as well
                if !arg.is_ref || arg.is_str {
                    continue;
                }
                if fun.is_builtin && ACCEPTS_VALUES.contains(&fun.name.as_str()) {
                    continue;
                }
                if !fun.is_builtin {
                    let is_namespace =
                        matches!(fun_call.namespaces.get(param_index), Some(Some(_)));
                    if !is_namespace && let Some(param) = param_potentials.first() {
                        report(fun, arg, &param.location, issues);
                    }
                    continue;
                }
                for param in param_potentials {
                    let param_is_value = matches!(
                        param.kind,
                        ParamKind::OtherValue | ParamKind::StringValue { .. }
                    );

                    if param_is_value && param_index < fun.args.len() {
                        report(fun, arg, &param.location, issues);
                    }
                }
            }
        }
    }
}

fn report(fun: &Fun, arg: &Arg, location: &Location, issues: &mut IssueTracker) {
    issues.add(
        IssueKind::ArgMustBeNamespace,
        location,
        format!("{}() arg {} must be a namespace", fun.name, arg.name),
    );
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;
    #[test]
    fn value_as_namespace() {
        let source = indoc! {"
            @init
            function foo(bar*) ( 0; );
            foo(0);
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::ArgMustBeNamespace));
    }
    #[test]
    fn function_as_namespace() {
        let source = indoc! {"
            @init
            function foo(bar*) ( 0; );
            function baz() ( 0; );
            foo(baz());
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::ArgMustBeNamespace));
    }

    #[test]
    fn builtins_accepting_values() {
        let source = indoc! {"
            @init
            function foo(a) ( stack_pop(a); a );
            atomic_set(0[1], 1);
            atomic_exch(0[1], 0[2]);
            stack_exch(foo(1));
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::ArgMustBeNamespace));
    }

    #[test]
    fn arg_as_namespace() {
        let source = indoc! {"
            @init
            function foo(baz*) ( baz = 2; );
            function bar(bal) ( foo(bal); );
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::ArgMustBeNamespace));
    }

    #[test]
    fn valid_namespaces() {
        let check = |params: &str, call: &str, expected: usize| {
            let source =
                format!("@init\nfunction f(o*) ( o.x = 1; );\nfunction g({params} ( {call}; );\n");
            let (_, issues) = File::lint_with_default_config(&source);
            assert_eq!(
                issues.count(&IssueKind::ArgMustBeNamespace),
                expected,
                "{source}"
            );
        };
        check(")", "f(a)", 0);
        check(")", "f((a.b))", 0);
        check(")", "f(this)", 0);
        check("a*)", "f(a.b)", 0);
        check(") instance(a)", "f(a)", 0);
        check(") local(a)", "f(a)", 1);
        check(") local(a)", "f(a.b)", 0);
        check(") local(a)", "gfx_measurestr(\"\", a, a)", 0);
        check(")", "f(a ? b : c)", 1);
        check(")", "f(a = 1)", 1);
    }
}
