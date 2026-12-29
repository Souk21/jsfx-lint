use crate::access::var_kind::VarKind;
use crate::functions::{Arg, Depth, FunCall, Param};
use crate::rcsubstring::RcSubString;
use crate::section::Section;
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
                for param in param_potentials {
                    let param_is_value = matches!(
                        param.kind,
                        ParamKind::OtherValue | ParamKind::StringValue { .. }
                    );

                    let param_is_incorrect_arg =
                        param_is_incorrect_arg(param, fun_call, section, program);
                    let Some(declared_arg) = fun.args.get(param_index) else {
                        // Variadic argument
                        continue;
                    };
                    if param_is_value || param_is_incorrect_arg {
                        issues.add(
                            IssueKind::ArgMustBeNamespace,
                            &param.location,
                            format!(
                                "{}() arg {} must be a namespace",
                                fun.name, declared_arg.name
                            ),
                        );
                    }
                }
            }
        }
    }
}

fn param_is_incorrect_arg(
    param: &Param,
    fun_call: &FunCall,
    section: &Section,
    program: &Program,
) -> bool {
    let ParamKind::Identifier { name } = &param.kind else {
        return false;
    };
    let Depth::Nested { parent_fun: parent } = fun_call.depth else {
        return false;
    };
    let Some(parent) = section.uuid_to_fun_defs.get(&parent).or_else(|| {
        program
            .sections
            .get("init")
            .map(|s| s.uuid_to_fun_defs.get(&parent))?
    }) else {
        unexpected!("Parent function not found");
        return false;
    };
    let name_rc = RcSubString::from_str(name.as_str());
    match parent.classify_variable(&name_rc, false) {
        VarKind::RefArg { .. }
        | VarKind::Instance { .. }
        | VarKind::TempString
        | VarKind::Local
        | VarKind::This { .. } => false,
        VarKind::Arg { arg_index } => {
            let arg = parent.args.get(arg_index);
            !matches!(arg, Some(Arg { is_ref: true, .. }))
        }
        VarKind::Global { accessible } => !accessible,
    }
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
}
