use crate::file::File;
use crate::{IssueKind, Severity};

/// Returns `line:column message` for each error (the first line of the code is 1), including the ones that are not syntax errors
fn errors(code: &str) -> Vec<String> {
    let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
    issues
        .into_issues()
        .into_iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| {
            let position = issue.location.line_col;
            let (line, column) = (position.start_line, position.start_column);
            format!("{line}:{column} {}", issue.text)
        })
        .collect()
}

fn check(cases: &[(&str, &[&str])]) {
    let failures: Vec<_> = cases
        .iter()
        .map(|(code, expected)| (code, expected, errors(code)))
        .filter(|(_, expected, found)| found != *expected)
        .map(|(code, expected, found)| {
            format!("{code}\n  expected: {expected:#?}\n  found: {found:#?}")
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn values() {
    check(&[
        ("x = 1 + ;", &["1:7 Missing value after \"+\""]),
        ("x = ;\ny = 2;", &["1:3 Missing value after \"=\""]),
        ("x =", &["1:3 Missing value after \"=\""]),
        ("x = max(1,);", &["1:10 Missing value after \",\""]),
        ("x = a ? 1 : ;", &["1:11 Missing value after \":\""]),
        (
            "x = ();",
            &["1:5 Missing expression between \"(\" and \")\""],
        ),
        ("x = 1 + * 2;", &["1:9 Unexpected \"*\" after \"+\""]),
        ("a =< b;", &["1:4 Unexpected \"<\" after \"=\""]),
        ("* 2;", &["1:1 Unexpected \"*\""]),
        ("1 = x;", &["1:1 \"1\" can't be modified with \"=\""]),
        ("#s *= 2;", &["1:1 \"#s\" can't be modified with \"*=\""]),
        ("x = 1, y = 2;", &["1:6 Unexpected \",\""]),
        (
            "x = 1 : 2;",
            &["1:7 Unexpected \":\": there is no \"?\" before it"],
        ),
    ]);
}

#[test]
fn semicolons() {
    check(&[
        ("x = 1\ny = 2;", &["1:5 Missing \";\" after \"1\""]),
        (
            "x = 1 y = 2;",
            &["1:7 Missing operator or \";\" between \"1\" and \"y\""],
        ),
        (
            "x = sin(1)(2);",
            &["1:11 Missing operator or \";\" between \")\" and \"(\""],
        ),
        (
            "function f() ( 1; )\nfunction g() ( 2; );\nf(); g();",
            &["1:19 Missing \";\" after \")\""],
        ),
        (
            "x = (\n  a = 1\n  b = 2;\n);",
            &["2:7 Missing \";\" after \"1\""],
        ),
        // The official implementation accepts them
        (";;x = 1;;;y = 2;", &[]),
        (";", &[]),
    ]);
}

#[test]
fn invalid_tokens() {
    check(&[
        ("x = 1abc;", &["1:6 Unexpected \"abc\" after a number"]),
        ("x = 0x;", &["1:5 Invalid number \"0x\""]),
        ("x = $foo + 1;", &["1:5 Invalid number \"$foo\""]),
        ("x = é;", &["1:5 Unexpected \"é\""]),
        (
            "function f() {\n  1;\n};\nf();",
            &[
                "1:14 Unexpected \"{\": blocks are between \"(\" and \")\"",
                "3:1 Unexpected \"}\": blocks are between \"(\" and \")\"",
            ],
        ),
        (
            "x = strlen(\"abc);\ny = 1;",
            &["1:12 This string is never closed"],
        ),
    ]);
}

#[test]
fn functions() {
    let nested = "1:16 Functions can't be defined inside of other code";
    let modifiers = "the modifiers of a function are \"local\", \"static\", \"instance\", \"global\" and \"globals\"";
    check(&[
        (
            "function f();\nf();",
            &["1:12 Missing body of the function \"f\", between \"(\" and \")\""],
        ),
        (
            "function f(a) a + 1;\nf(1);",
            &["1:13 Missing body of the function \"f\", between \"(\" and \")\""],
        ),
        (
            "function f(a + b) ( a );\nf(1, 2);",
            &["1:14 Unexpected \"+\" in the definition of a function"],
        ),
        ("function (a) ( a );", &["1:1 Missing name of the function"]),
        (
            "function f() locals(a) ( a = 1; );\nf();",
            &[&format!("1:14 Unexpected \"locals\": {modifiers}")],
        ),
        (
            "function f() ( function g() ( 1; ); g(); );\nf();",
            &[nested],
        ),
        (
            "function f() ();\nf();",
            &["1:14 Missing expression between \"(\" and \")\""],
        ),
        // Not keywords
        (
            "function local(local) local(global) ( global = local; );\nlocal(1);",
            &[],
        ),
        ("local = 1; global = local; global;", &[]),
    ]);
}

#[test]
fn brackets() {
    let paren = |position: &str| format!("{position} Missing \")\": this \"(\" is never closed");
    check(&[
        ("x = (1 + ;", &[&paren("1:5")]),
        ("x = (1 + 2;\ny = 3;\nz = (4);", &[&paren("1:5")]),
        ("x = sin((1 + 2);\ny = 3;", &[&paren("1:8")]),
        (
            "x = a[1;\ny = 3;",
            &["1:6 Missing \"]\": this \"[\" is never closed"],
        ),
        (
            "x = sin(a[1);\ny = 3;",
            &["1:10 Missing \"]\": this \"[\" is never closed"],
        ),
        (
            "x = 1);\ny = 2;",
            &["1:6 This \")\" doesn't close any \"(\""],
        ),
        ("x = a[1)];", &["1:8 This \")\" doesn't close any \"(\""]),
        // Inside of a function
        (
            "function f() (\n  x = (1 + 2;\n  y = 3;\n);\nfunction g() (\n  4;\n);\nf(); g();",
            &[&paren("2:7")],
        ),
        (
            "function f() (\n  x ? (\n    y = 3;\n);\nf();\nz = 1;",
            &[&paren("2:7")],
        ),
        // Not indented
        (
            "function f() (\nx = 1;\ny = (1 + 2;\nz = 3;\n);\nf();",
            &[&paren("3:5")],
        ),
        // Parameters
        ("function f(a (\n  a;\n);\nf(1);", &[&paren("1:11")]),
        (
            "function f(a local(b) (\n  b = a;\n);\nf(1);",
            &[&paren("1:11")],
        ),
        (
            "function f(a) local(b (\n  b = a;\n);\nf(1);",
            &[&paren("1:20")],
        ),
        (
            "function f a, b) ( a + b; );\nf(1, 2);",
            &["1:16 This \")\" doesn't close any \"(\""],
        ),
        (
            "function f(a) local b) ( b = a; );\nf(1);",
            &["1:22 This \")\" doesn't close any \"(\""],
        ),
        // The function itself
        (
            "function f() (\n  x = 1;\nfunction g() (\n  4;\n);\nf(); g();",
            &[&paren("1:14")],
        ),
        (
            "function f() (\n  x = 1;\n\nf();\ny = 1;",
            &[&paren("1:14")],
        ),
    ]);
}

#[test]
fn unclosed_strings() {
    let string = |position: &str| format!("{position} This string is never closed");
    let functions = "function foo(a) ( a );\nfunction bar(a) ( a );\n";
    let mut failures = Vec::new();
    // The code, and the position of the string
    for (code, position) in [
        ("foo(\"a);", "3:5"),
        ("foo(\"a (b));\nbar(1);", "3:5"),
        ("foo(\"a); bar(1);\nbar(2);", "3:5"),
        ("foo(\"a); // say \"hi\"\nbar(\"b\");", "3:5"),
        ("foo(\"a); // it's a comment\nbar(\"b\");", "3:5"),
        ("foo(\"a); bar(\"b\");", "3:5"),
        ("foo(\"a); bar(\"b\");\nfoo(\"c\"); bar(\"d e\");", "3:5"),
        ("foo(\"b\"); bar(\"a);\nfoo(\"c\");", "3:15"),
        ("foo(\"a) + bar(\"b\");\nfoo(\"c\");", "3:5"),
        ("foo('a); bar('b');\nfoo('c');", "3:5"),
        ("x = \"a;\ny = \"b\";\nfoo(x); bar(y);", "3:5"),
        ("x = \"a;\ny = \"\";\nfoo(x); bar(y);", "3:5"),
        ("foo(\"a);\nbar(\"%d\");\nfoo(\"\");\nbar(\"b\");", "3:5"),
        ("x = 1 ? \"a : \"b\";\nfoo(x);", "3:9"),
        ("x = \"c\";\nx == \"a ? (\n  foo(\"b\");\n);", "4:6"),
        // The other string really has several lines
        ("foo(\"a\nb\"); bar(\"c);\nfoo(\"d\");", "4:10"),
        ("foo(\"a\nb\");\nbar(\"c);\nfoo(\"d\");", "5:5"),
        // The opening quote is the one that is missing
        ("foo(\"\"); bar(\"\"); foo(\");\nbar(\"b\");", "3:23"),
    ] {
        let code = format!("{functions}{code}");
        let found = errors(&code);
        if found != [string(position)] {
            failures.push(format!(
                "{code}\n  expected: {position}\n  found: {found:#?}"
            ));
        }
    }
    let code = format!("{functions}foo(\"a);\nbar(\"b);\nfoo(\"c);");
    let found = errors(&code);
    if found != ["3:5", "4:5", "5:5"].map(string) {
        failures.push(format!("{code}\n  found: {found:#?}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    // Strings with several lines
    check(&[
        ("x = \"a\nb\"; y = \"(\nz = \"; x; y;", &[]),
        ("x = \"a;\n(\"; y = \"b\" \"c\"; x; y;", &[]),
        (
            "x = \"a\nb\" 1;\ny = \"c\";",
            &["1:5 Missing \";\" after \"a..."],
        ),
    ]);
}

/// The number of parameters depends on where the bracket or the string is closed
#[test]
fn uncertain_param_count() {
    let paren = |position: &str| format!("{position} Missing \")\": this \"(\" is never closed");
    check(&[
        ("max(abs(a, b);", &[&paren("1:4")]),
        ("max(1, max(abs(a, b);", &[&paren("1:11")]),
        ("x = (max(1, 2, 3);", &[&paren("1:5")]),
        ("x = max(abs((a), b);", &[&paren("1:8")]),
        ("loop(sin(1, x += 1;);", &[&paren("1:5")]),
        ("max(a), b);", &["1:10 This \")\" doesn't close any \"(\""]),
        (
            "max(a[1, 2);",
            &["1:6 Missing \"]\": this \"[\" is never closed"],
        ),
        ("max(\"a, 1);", &["1:5 This string is never closed"]),
        // Other calls
        (
            "function f() (\n  max(1);\n  max(abs(a, b);\n  max(2);\n);\nmax(3);\nf();",
            &[
                "2:3 Not enough params for max (expected 2 got 1)",
                &paren("3:6"),
                "4:3 Not enough params for max (expected 2 got 1)",
                "6:1 Not enough params for max (expected 2 got 1)",
            ],
        ),
    ]);
}

/// Each statement has its own errors, and they don't cause other ones
#[test]
fn several_statements() {
    check(&[
        (
            "function f(a) (\n  x = a + ;\n  y = 2;\n  z = 3 4;\n);\nf(1) +;\nfunction g() ( f(2); );\ng();\nw = [;",
            &[
                "2:9 Missing value after \"+\"",
                "4:9 Missing operator or \";\" between \"3\" and \"4\"",
                "6:6 Missing value after \"+\"",
                "9:5 Missing \"]\": this \"[\" is never closed",
            ],
        ),
        (
            "f(1)(2);\nx = ;",
            &[
                "1:1 Unknown function f()",
                "1:5 Missing operator or \";\" between \")\" and \"(\"",
                "2:3 Missing value after \"=\"",
            ],
        ),
        // Only one error between two `;`
        ("x = 1 é + * 2 3 ), y;\nz = 1;", &["1:7 Unexpected \"é\""]),
    ]);
}

/// The variables that are only used after the error are still known
#[test]
fn code_after_errors_is_analyzed() {
    let code = "@init\nx = 1 + ;\ny = (2;\nfoo();\nz = 3;\n";
    let (program, issues) = File::lint_with_default_config(code);
    assert!(issues.has(&IssueKind::UnknownFunction));
    for name in ["x", "y", "z"] {
        assert!(program.scope.variables.contains_key(name), "{name}");
    }
}

/// Takes too long if the time is quadratic
#[test]
fn many_errors() {
    for code in [
        "x = (1;\n",
        "x = 1 + ;\n",
        "function f() (\n",
        "é { ) ",
        "( [ ",
        "f(1) 2 ",
        "f(\"a); ",
        "f(\"a); g(\"b\");\n",
        "f(\"a);\n",
        "\"' ",
    ] {
        assert!(!errors(&code.repeat(1_000)).is_empty());
    }
}
