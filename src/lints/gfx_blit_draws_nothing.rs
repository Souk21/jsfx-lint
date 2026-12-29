use crate::{IssueKind, Program, issue::IssueTracker};

/// `gfx_blit` compiles with less parameters, but returns without drawing
const MIN_PARAMS: usize = 3;

pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_call in &section.fun_calls {
            let Some(fun) = &fun_call.fun else {
                // Unknown function
                continue;
            };
            let param_count = fun_call.params.len();
            // Calls without parameters are already reported by `wrong_arg_count`
            if fun.is_builtin
                && fun.name.as_str() == "gfx_blit"
                && (1..MIN_PARAMS).contains(&param_count)
            {
                issues.add(
                    IssueKind::GfxBlitDrawsNothing,
                    &fun_call.location,
                    format!(
                        "gfx_blit() draws nothing with less than {MIN_PARAMS} params (got {param_count})"
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::IssueKind;
    use crate::file::File;

    fn count(source: &str) -> usize {
        let (_, issues) = File::lint_with_default_config(source);
        issues.count(&IssueKind::GfxBlitDrawsNothing)
    }

    #[test]
    fn not_enough_params() {
        for call in ["gfx_blit(1)", "gfx_blit(1, 1)", "GFX_Blit(1, 1)"] {
            assert_eq!(count(&format!("@gfx\n{call};\n")), 1, "{call}");
        }
    }

    #[test]
    fn enough_params() {
        for call in [
            "gfx_blit(1, 1, 0)",
            "gfx_blit(1, 1, 0, 0, 0, 9, 9, 0, 0, 9, 9)",
            "gfx_blitext(1, 0, 0)",
        ] {
            assert_eq!(count(&format!("@gfx\n{call};\n")), 0, "{call}");
        }
    }
}
