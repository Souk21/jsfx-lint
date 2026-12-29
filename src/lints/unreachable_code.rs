use crate::{IssueKind, Program, issue::IssueTracker};

/// Report code that never runs, because a condition is always true or always false.
///
/// It's found with the accesses (see `access/walker.rs`). Values are only followed inside a section or a function body.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for code in &section.unreachable {
            issues.add(
                IssueKind::UnreachableCode,
                &code.location,
                format!("Unreachable code: {}", code.reason),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    fn count(source: &str) -> usize {
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::ParseError), "{source}");
        issues.count(&IssueKind::UnreachableCode)
    }

    #[track_caller]
    fn assert_unreachable(code: &str) {
        assert_eq!(count(&format!("@init\n{code}\n")), 1, "{code}");
    }

    #[track_caller]
    fn assert_reachable(code: &str) {
        assert_eq!(count(&format!("@init\n{code}\n")), 0, "{code}");
    }

    #[test]
    fn location() {
        let source = "@init\na = 10 + 2;\na ? (\n  b = 1;\n) : (\n  b = 2;\n);\n";
        let (_, issues) = File::lint_with_default_config(source);
        let issues = issues.into_issues();
        let issue = issues
            .iter()
            .find(|issue| issue.kind == IssueKind::UnreachableCode)
            .unwrap();
        // 0-based
        let line_col = &issue.location.line_col;
        assert!(
            line_col.start_line >= 4 && line_col.end_line <= 6,
            "{line_col:?}"
        );
        assert!(issue.text.contains("always true"));
    }

    #[test]
    fn literal_conditions() {
        assert_unreachable("0 ? (x = 1);");
        assert_unreachable("1 ? (x = 1) : (x = 2);");
        assert_unreachable("0 ? (x = 1) : (x = 2);");
        assert_unreachable("0 && (x = 1);");
        assert_unreachable("1 || (x = 1);");
        assert_unreachable("while (0) (x += 1;);");
        assert_unreachable("loop(0, x += 1);");
        assert_reachable("1 ? (x = 1);");
        assert_reachable("1 && (x = 1);");
        assert_reachable("0 || (x = 1);");
        assert_reachable("while (1) (x += 1;);");
        assert_reachable("loop(1, x += 1);");
        assert_reachable("y ? (x = 1) : (x = 2);");
    }

    #[test]
    fn operators() {
        for condition in [
            "0.000001",
            "!3",
            "1 == 2",
            "1 != 1.000001",
            "1 === 1.000001",
            "3 < 2",
            "7 & 8",
            "4 % 2",
            "1 >> 1",
            "$xF - 15",
            "0x10 - 16",
            "$pi > 4",
            "2 ^ 2 - 4",
            "-1 + 1",
            "1 && 0",
            "0 || 0",
        ] {
            assert_unreachable(&format!("y = {condition}; y ? (x = 1);"));
        }
        // Unknown, so nothing is reported
        for condition in ["1 / 0", "1 % 0", "1 << 40", "$'a'", "'a'", "x[0]", "sin(0)"] {
            assert_reachable(&format!("y = {condition}; y ? (x = 1) : (x = 2);"));
        }
    }

    #[test]
    fn variables() {
        assert_unreachable("a = 1; A += 1; a == 2 ? (x = 1) : (x = 2);");
        assert_unreachable("a = b = 0; a ? (x = 1);");
        assert_reachable("a = 0; a = y; a ? (x = 1);");
        assert_reachable("a = 0; a += y; a ? (x = 1);");
        assert_reachable("a = 0; (y ? a : b) = 1; a ? (x = 1);");
        assert_reachable("a = 1; a - (a = 2) ? (x = 1) : (x = 2);");
    }

    #[test]
    fn branches() {
        assert_reachable("a = 0; y ? (a = 1); a ? (x = 1);");
        assert_reachable("a = 0; y ? (z = 1) : (a = 1); a ? (x = 1);");
        assert_reachable("a = 0; y && (a = 1); a ? (x = 1);");
        // Changes in a branch are not visible in the other
        assert_reachable("a = y; z ? (a = 0) : (a ? (x = 1));");
        assert_unreachable("a = 0; z ? (a = 1) : (a ? (x = 1));");
        // Variables modified only by unreachable code
        assert_unreachable("a = 0; 0 ? (a = 1);");
        assert_eq!(count("@init\na = 0; 0 ? (a = 1); a ? (x = 1);\n"), 2);
        // Only the outermost code is reported
        assert_unreachable("0 ? (0 ? (x = 1));");
    }

    #[test]
    fn loops() {
        assert_reachable("a = 0; loop(3, a ? (x = 1); a = 1);");
        assert_reachable("a = 0; while (a < 3) (a ? (x = 1); a += 1;);");
        assert_reachable("a = 0; while (a ? (x = 1); a += 1; a < 3);");
        assert_reachable("a = 0; loop(y, a = 1); a ? (x = 1);");
        assert_reachable("a = 0; while ((a ? (x = 1); a += 1) < 3) (z = 1;);");
        assert_unreachable("a = 0; loop(3, a ? (x = 1); x += 1);");
        assert_unreachable("a = 3; while (a < 3) (a += 1;);");
        // Written by an iteration, in code that doesn't run in the first one
        assert_reachable("a = b = 0; loop(3, b ? (x = 1); a ? (b = 1); a = 1);");
        assert_reachable("a = b = 0; loop(3, b ? (x = 1); a && (b = 1); a = 1);");
        assert_reachable("a = b = 0; loop(3, b ? (x = 1); loop(a, b = 1); a = 1);");
        // The condition is the last part that runs
        assert_unreachable("while (a = 0; b += 1; b < 3); a ? (x = 1);");
        assert_reachable("while (a = 0; b += 1; b < 3) (a = 1); b ? (x = 1);");
    }

    #[test]
    fn calls() {
        assert_reachable("function f() (a = 1); a = 0; f(); a ? (x = 1);");
        assert_reachable("function g() (a = 1); function f() (g()); a = 0; f(); a ? (x = 1);");
        assert_reachable("function f(r*) (r = 1); a = 0; f(a); a ? (x = 1);");
        assert_reachable("function f() (this.b = 1); a.b = 0; a.f(); a.b ? (x = 1);");
        assert_reachable("function f() instance(b) (b = 1); a.b = 0; a.f(); a.b ? (x = 1);");
        assert_reachable("function f() (a = 1); a = 0; loop(2, a ? (x = 1); f());");
        assert_reachable("a = 0; unknown(); a ? (x = 1);");
        assert_reachable("a = 0; atomic_set(a, 1); a ? (x = 1);");
        assert_reachable("a = 0; file_var(0, a); a ? (x = 1);");
        assert_reachable("a = 0; atomic_exch(b, a); a ? (x = 1);");
        assert_reachable("a = 0; stack_pop(a); a ? (x = 1);");
        assert_reachable("a = 0; slider_next_chg(1, a); a ? (x = 1);");
        assert_reachable("a = 0; match(\"%{a}d\", #s); a ? (x = 1);");
        assert_reachable("a = 0; match(\"%4{a}d\", #s); a ? (x = 1);");
        assert_unreachable("a = 0; sin(a); a ? (x = 1);");
        assert_unreachable("a = 0; atomic_get(a); a ? (x = 1);");
        assert_unreachable("function f(v) (v = 1); a = 0; f(a); a ? (x = 1);");
    }

    #[test]
    fn functions() {
        assert_unreachable("function f() local(a) (a = 0; a ? (x = 1)); f();");
        assert_unreachable("function f(a) (a = 0; a ? (x = 1)); f(1);");
        assert_unreachable("function f() (0 ? (x = 1)); f();");
        assert_reachable("function f(a) (a ? (x = 1)); f(0);");
        // Not the same variable as the one of the called function
        assert_unreachable(
            "function g() (a = 1); function f() local(a) (a = 0; g(); a ? (x = 1)); f();",
        );
        // Local variables keep their value between calls
        assert_reachable("function f() local(a) (a ? (x = 1); a = 1); f();");
        // `r` could be `g`
        assert_reachable("function f(r*) (g = 0; r = 1; g ? (x = 1)); f(g);");
        // The value at the definition isn't the one at the call
        assert_reachable("a = 0; function f() (a ? (x = 1)); a = y; f();");
    }

    #[test]
    fn modified_from_outside() {
        assert_eq!(
            count("slider1:foo=0<0,1,1>Foo\n@init\nfoo = 0; foo ? (x = 1);\n"),
            0
        );
        assert_reachable("reg01 = 0; reg01 ? (x = 1);");
        assert_reachable("_global.a = 0; _global.a ? (x = 1);");
        // Values are not followed from a section to another
        assert_eq!(count("@init\na = 0;\n@block\na ? (x = 1); a = 1;\n"), 0);
    }

    #[test]
    fn nested_code() {
        // Runs in a thread with the default stack size (2 MiB)
        for (open, close) in [
            ("(", ")"),
            ("-", ""),
            ("1 + ", ""),
            ("sin(", ")"),
            ("y = ", ""),
        ] {
            assert_reachable(&format!("x = {}1{};", open.repeat(230), close.repeat(230)));
        }
        // Close to `MAX_AST_DEPTH`
        for (open, close, repeat) in [
            ("-", "", 470),
            ("1 ? ", "", 470),
            ("y && ", "", 470),
            ("loop(y, ", ")", 230),
        ] {
            let (open, close) = (open.repeat(repeat), close.repeat(repeat));
            count(&format!("@init\nx = {open}1{close};\n"));
        }
        let whiles = format!("{}x{}", "while(".repeat(60), ")".repeat(60));
        assert_reachable(&format!("a = 1; {whiles};"));
        let whiles = format!("{}x{}", "while(".repeat(60), ")(y += 1)".repeat(60));
        assert_reachable(&format!("a = 1; {whiles};"));
    }
}
