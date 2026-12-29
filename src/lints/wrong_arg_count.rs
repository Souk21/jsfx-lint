use crate::functions::Fun;
use crate::location::Location;
use crate::{IssueKind, Program, issue::IssueTracker};
use std::rc::Rc;

/// Report wrong number of arguments
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_call in &section.fun_calls {
            if fun_call.has_uncertain_params {
                continue;
            }
            let Some(fun) = &fun_call.fun else {
                // Unknown function
                continue;
            };
            let param_count = fun_call.params.len();
            warn_param_count(fun, param_count, issues, &fun_call.location);
        }
    }
}

fn warn_param_count(
    found: &Rc<Fun>,
    param_count: usize,
    issues: &mut IssueTracker,
    location: &Location,
) {
    let (min, max) = crate::functions::get_args_min_max(&found.args);
    if param_count < min {
        // Can't pass 0 implicitly to a ref arg (that expects a namespace), except for builtins (e.g. `stack_pop()`)
        let needs_namespace = !found.is_builtin && found.args.first().is_some_and(|arg| arg.is_ref);
        if !needs_namespace && param_count == 0 && min == 1 {
            let arg_name = found.args.first().map_or("", |arg| arg.name.as_str());
            issues.add(
                IssueKind::ImplicitlyPassingZero,
                location,
                format!(
                    "Implicitly passing 0 as first arg to {}(). {}() expects 1 param `{arg_name}`",
                    found.name, found.name
                ),
            );
        } else {
            issues.add(
                IssueKind::ParamCount,
                location,
                format!(
                    "Not enough params for {} (expected {min} got {param_count})",
                    found.name
                ),
            );
        }
    } else if param_count > max {
        if param_count == 1 && max == 0 {
            issues.add(
                IssueKind::DiscardedParam,
                location,
                format!("{}() param is discarded", found.name),
            );
        } else {
            issues.add(
                IssueKind::ParamCount,
                location,
                format!(
                    "Too many params for {} (expected {max} got {param_count})",
                    found.name
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::IssueKind;
    use crate::file::File;
    use indoc::indoc;

    #[test]
    fn implicitly_passing_zero() {
        let source = indoc! {"
            @init
            function foo(bar) ( 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::ImplicitlyPassingZero));
    }

    #[test]
    fn implicitly_passing_zero_namespace() {
        // This should trigger ParamCount and not ImplicitlyPassingZero, as you can't explicitly pass 0 to ref args
        let source = indoc! {"
            @init
            function foo(a*) ( 0; );
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::ParamCount));
    }

    #[test]
    fn implicitly_discarding() {
        let source = indoc! {"
            @init
            function foo() ( 0; );
            foo(1);
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::DiscardedParam));
    }

    /// Lints a line of `@gfx`, where all the builtins are available
    fn lint_gfx(code: &str) -> crate::issue::IssueTracker {
        File::lint_with_default_config(&format!("slider1:0<0,1>a\n@gfx\n{code}\n")).1
    }

    #[test]
    fn builtin_param_counts() {
        for code in [
            "gfx_getfont();",
            "gfx_getfont(#font);",
            "gfx_getfont(#font, ascent, descent, leading);",
            "gfx_getchar(0, unichar);",
            "gfx_measurechar(65, w, h);",
            "gfx_set(1, 1, 1, 1, 0, -1, 0.5);",
            "gfx_blit(1);",
            "gfx_blit(1, 1, 0);",
            "gfx_deltablit(1, 0, 0, 9, 9, 0, 0, 9, 9);",
            "slider_automate(slider1);",
            "slider_automate(slider1, 1);",
            "slider_show(slider1, 1);",
            "strcpy_substr(#str, \"abc\", 1);",
            "strcpy_substr(#str, \"abc\", 1, 1);",
            "gfx_x = file_text(0);",
            "file_riff(0, nch, rate); gfx_x = nch + rate;",
            "file_riff(0, nch = 'rqsr', rate = srate); gfx_x = nch + rate;",
            "get_host_placement();",
            "get_host_placement(chain_pos, flags, #track);",
            "set_midi_note_name(0, 60, -1, \"kick\");",
            "printf(\"%d\", 1);",
            "gfx_x = get_bypass(0) + set_bypass(0, 1) + get_slider(0) + set_slider(0, 1);",
            "gfx_x = __denormal_likely(gfx_y) + __denormal_unlikely(gfx_y);",
        ] {
            let issues = lint_gfx(code);
            for kind in [
                IssueKind::UnknownFunction,
                IssueKind::ParamCount,
                IssueKind::DiscardedParam,
                IssueKind::ImplicitlyPassingZero,
                IssueKind::WrongContext,
            ] {
                assert!(!issues.has(&kind), "{kind:?}: {code}");
            }
        }
    }

    #[test]
    fn builtin_wrong_param_counts() {
        for code in [
            "slider_show(slider1);",
            "gfx_deltablit(1, 0, 0, 9, 9, 0, 0, 9);",
            "gfx_x = file_text(0, 1);",
            "gfx_measurechar(65, w);",
            "set_midi_note_name(0, 60, -1);",
            "strcpy_substr(#str, \"abc\");",
        ] {
            assert!(lint_gfx(code).has(&IssueKind::ParamCount), "{code}");
        }
    }

    #[test]
    fn builtin_outputs_are_assigned() {
        let issues = lint_gfx(
            "gfx_a2 = 0.5; gfx_measurechar(65, w, h); gfx_getfont(#font, ascent); gfx_x = w + h + ascent; gfx_drawstr(#font);",
        );
        assert!(!issues.has(&IssueKind::GlobalNeverRead));
        assert!(!issues.has(&IssueKind::GlobalNeverWritten));
    }

    #[test]
    fn builtin_with_implicit_ref_arg() {
        let (_, issues) = File::lint_with_default_config("@init\na = stack_pop();\n");
        assert!(!issues.has(&IssueKind::ParamCount));
        assert!(issues.has(&IssueKind::ImplicitlyPassingZero));
    }
}
