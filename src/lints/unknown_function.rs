use crate::{IssueKind, Program, issue::IssueTracker};

/// Report unknown functions
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for fun_call in &section.fun_calls {
            if fun_call.fun.is_some() {
                continue;
            }
            // `loop` is only a function if it doesn't have 2 parameters
            if fun_call.has_uncertain_params && fun_call.accessed_as.eq_ignore_ascii_case("loop") {
                continue;
            }
            let mut text = format!("Unknown function {}()", fun_call.accessed_as);
            if let Some(suggestion) = &fun_call.suggestion {
                text.push_str(&format!(", did you mean {suggestion}()?"));
            }
            issues.add_with_replacement(
                IssueKind::UnknownFunction,
                &fun_call.location,
                fun_call.suggestion.clone(),
                text,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;

    /// Checks the end of the message, and the replacement
    #[track_caller]
    fn check(code: &str, suggestion: Option<&str>) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        let issues = issues.into_issues();
        let mut unknown = issues
            .iter()
            .filter(|issue| issue.kind == IssueKind::UnknownFunction);
        let issue = unknown.next().unwrap();
        assert!(unknown.next().is_none());
        assert_eq!(issue.replacement.as_deref(), suggestion, "{code}");
        let end = suggestion.map(|name| format!(", did you mean {name}()?"));
        assert!(issue.text.ends_with(end.as_deref().unwrap_or("()")));
    }

    #[test]
    fn suggestions() {
        check("strcyp(#a, \"b\");", Some("strcpy"));
        check("GFX_LINETOO(1, 2);", Some("gfx_lineto"));
        check("looop(2, x += 1);", Some("loop"));
        check("function setGain(a) (a); setGian(1);", Some("setGain"));
        // The object is kept
        check(
            "function set_value() (this.a = 1); o.p.set_vaule();",
            Some("o.p.set_value"),
        );
        // The closest one, even if it's not the first one
        check(
            "function abcdeX() (1); function abcdef() (1); abcdefg();",
            Some("abcdef"),
        );
        // Functions of the effect first
        check("function strcpz() (1); strcpx();", Some("strcpz"));
    }

    #[test]
    fn no_suggestion() {
        check("something_else();", None);
        check("f();", None);
        check("function g() (1); f();", None);
        // Builtins are not methods
        check("o.strcyp();", None);
        // Can't be called yet
        check("fooobar(); function foobar() (1);", None);
        check("function foobar() (fooobar());", None);
        check("fooobar();\n@block\nfunction foobar() (1);", None);
    }
    #[test]
    fn unknown_function() {
        let source = indoc! {"
            @init
            foo();
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::UnknownFunction));
    }
}
