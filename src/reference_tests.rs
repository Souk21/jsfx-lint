//! Compares the variables found by the linter with the ones created by the official implementation.
//!
//! The expected names below are the ones of the official implementation, so `resolved_names` doesn't need it. To check them
//! again, and to compare the results on real effects:
//!
//! ```sh
//! tools/reference/build.sh path/to/justinfrankel/jsfx target/reference
//! export JSFX_REFERENCE=$PWD/target/reference
//! cargo test reference_tests
//! JSFX_EFFECTS="$HOME/Library/Application Support/REAPER/Effects" cargo test --release reference_tests -- --nocapture
//! ```

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use uuid::Uuid;

use crate::Severity;
use crate::access::Kind;
use crate::ast::Ast;
use crate::file::File;
use crate::get_builtin_funs;
use crate::issue::IssueTracker;
use crate::iterators::ast_walk::AstWalk;
use crate::program::Program;

/// Code of @init, and the variables it accesses. `error` if it can't be compiled.
const CASES: &[(&str, &str)] = &[
    // Escaped characters in literals
    (r"a = '\\'; b = 'c';", "a b"),
    (r"a = '\''; b = 'c';", "a b"),
    (r#"a = strlen("\\"); b = strlen("c");"#, "a b"),
    (r#"a = strlen("\""); b = strlen("c");"#, "a b"),
    (r#"a = strlen("\\\""); b = strlen("c");"#, "a b"),
    // Tokens
    ("a = 1.; b = .5; c = 0X1f; d = $xF;", "a b c d"),
    ("a = $PI; b = $~7; c = $'c'; d = $'\n';", "a b c d"),
    ("a\x0b=\x0c1; b = 2; // c\rd = 3;", "a b d"),
    ("a = 1 /*/ 2 */; /* b", "a"),
    ("a = 1abc;", "error"),
    ("a = 1e5;", "error"),
    ("a = 1.5.2;", "error"),
    ("a = 0x;", "error"),
    ("a = 0x1G;", "error"),
    ("a = $~;", "error"),
    ("a = $~7a;", "error"),
    ("a = $pix;", "error"),
    ("a = $'é';", "error"),
    ("a = .b;", "error"),
    ("a = \"b", "error"),
    // Statements
    (";;a = 1;;; b = 2;;", "a b"),
    ("a = 1; b = (2;; c = 3;);", "a b c"),
    ("function f() ( a = 1; ) f();", "error"),
    ("function f() ( a = 1; );; f();", "a"),
    ("function (b);", "error"),
    ("a = (1; b = 2;", "error"),
    ("a = 1); b = 2;", "error"),
    ("a = (1]; b = 2;", "error"),
    // `this`
    (
        "function f() ( this.x = 1; this = 2; ); a.b.f(); f();",
        "a.b a.b.x f f.x",
    ),
    (
        "function f() ( this..x = 1; this...y = 1; ); a.b.f(); f();",
        "a.x x y",
    ),
    (
        "function f() ( this.. = 1; this. = 2; ); a.b.f();",
        "a. a.b",
    ),
    (
        "function f() ( this.x = 1; ); function g() ( this..f(); ); a.g();",
        "f.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() ( this..f(); ); function h() ( a.g(); ); h();",
        "f.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() ( this..f(); ); a.b.g();",
        "a.x",
    ),
    (
        "function a() ( this..v = 1; this.w = 2; ); function b() ( this.p.q.a(); this..z.a(); );
        function c(r*) ( r.k.b(); r.a(); ); x.y.c(n.m);",
        "n.m.k.p.q.w n.m.k.p.v n.m.v n.m.w n.m.z.w n.v",
    ),
    // Names of functions with a dot
    (
        "function a.f() ( this.x = 1; ); a.f(); b.a.f();",
        "a.x b.a.x",
    ),
    (
        "function A.f() ( this.x = 1; ); function a.g() ( a.f(); ); o.a.g();",
        "o.a.x",
    ),
    (
        "function A.f() ( this.x = 1; ); function A.g() global() ( A.f(); ); o.A.g();",
        "o.a.x",
    ),
    (
        "function A.f() ( this.x = 1; ); function A.g() ( this.A.f(); b.A.f(); ); o.A.g();",
        "b.a.x o.a.x",
    ),
    (
        "function a.b.f() ( this.x = 1; ); function a.b.g() ( a.b.f(); ); o.a.b.g();",
        "o.a.b.x",
    ),
    (
        "function a.f() ( this.x = 1; ); function a.b.g() ( a.f(); ); o.a.b.g();",
        "o.a.b.x",
    ),
    // Namespace parameters
    ("function f(o*) ( o.v = 1; o = 2; ); f(a.b);", "a.b a.b.v"),
    (
        "function f(o*) ( o.v = 1; o..u = 2; ); function g() instance(i) ( f(this); f(i.j); f(this.k); ); a.b.g();",
        "a.b.i.j.v a.b.i.u a.b.k.v a.b.u a.b.v a.u",
    ),
    (
        "function f(o*) ( o = 1; ); function g() ( f(this..z); ); a.b.g();",
        "a.z",
    ),
    ("function f(o*) ( o.v = 1; ); f((p));", "p.v"),
    ("function f(o*) ( o.v = 1; ); f((1; p));", "error"),
    ("function f(o*) ( o.v = 1; ); f(c ? a : b);", "error"),
    ("function f(o*) ( o.v = 1; ); f(a = 2);", "error"),
    (
        "function f(o*) ( o.v = 1; ); function g() local(l) ( f(l); ); g();",
        "error",
    ),
    (
        "function f(o*) ( o = 1; ); function g(l) ( f(l); ); g(2);",
        "error",
    ),
    (
        "function g(l) local(k) ( gfx_measurestr(\"a\", l, k); ); g(2);",
        "",
    ),
    // The longest name is not the one that is called, as `bar` is a parameter
    (
        "function f() ( this.x = 1; ); function o.f() ( this.y = 1; ); function g(o*) ( o.f(); ); g(a);",
        "a.x",
    ),
    (
        "function o.f() ( this.y = 1; ); function g(o*) ( o.f(); ); g(a);",
        "error",
    ),
    (
        "function o() ( this.y = 1; ); function g(o*) ( o(); ); g(a);",
        "error",
    ),
    // `local` and other parameters
    ("function f() local(l) ( l.v = 1; l = 2; ); f();", "l.v"),
    ("function f(l) ( l.v = 1; l = 2; ); f(3);", "l.v"),
    // `instance`
    (
        "function f() ( this.x = 1; ); function g() instance(f) ( f(); ); a.g();",
        "a.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() instance(i.f) ( i.f(); ); a.g();",
        "a.i.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() instance(i) ( i.j.f(); ); a.g();",
        "a.i.j.x",
    ),
    ("function f(o*) instance(o) ( o.v = 1; ); a.f(b);", "b.v"),
    (
        "function f() ( this.x = 1; ); function g(f) instance(f) ( f(); f = 2; ); a.g(1);",
        "a.x",
    ),
    (
        "function f() ( this.x = 1; ); function g(i) instance(i) ( i.f(); i.y = 1; ); a.g(1);",
        "a.i.x a.i.y",
    ),
    // `global`
    ("function f() global() ( x = 1; ); f();", "error"),
    ("function f() global(a*) ( a.x = 1; ); f();", "a.x"),
    ("function f() global(a*) ( a = 1; ); f();", "error"),
    ("function f() global() ( reg00 = 1; ); f();", ""),
    ("function f(reg00) ( reg00 = 1; x = reg00; ); f(1);", "x"),
    (
        "function f() ( this.x = 1; ); function g() global(f) ( a.f(); ); g();",
        "error",
    ),
    (
        "function f() ( this.x = 1; ); function g() global(a) ( a.f(); ); g();",
        "error",
    ),
    (
        "function f() ( this.x = 1; ); function g() global(a.f) ( a.f(); ); g();",
        "a.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() global(a*) ( a.f(); ); g();",
        "a.x",
    ),
    (
        "function f() ( this.x = 1; ); function g() global() ( f(); ); g();",
        "f.x",
    ),
    (
        "function A.f() ( this.x = 1; ); function g() global() ( A.f(); ); g();",
        "error",
    ),
    (
        "function f(o*) ( o.v = 1; ); function g() global(a) ( f(a); ); g();",
        "a.v",
    ),
    // Which function is called
    (
        "function f(a) ( this.x = 1; ); function f() ( this.y = 1; ); o.f(); o.f(1);",
        "o.y",
    ),
    (
        "function f(a) ( this.x = 1; ); function f(a, b) ( this.y = 1; ); o.f(1); p.f(1, 2);",
        "o.x p.y",
    ),
    ("function f() ( this.x = 1; ); o.f(1, 2);", "error"),
    (
        "function f() ( this.x = 1; ); function o.f(a, b) ( this.y = 1; ); o.f();",
        "o.x",
    ),
    (
        "function f() ( this.x = 1; ); function o.f() ( this.y = 1; ); function f() ( this.z = 1; ); p.o.f();",
        "p.o.y",
    ),
    ("function abs(x) ( y = x; ); o.abs(2);", "y"),
    ("o.abs(2);", "error"),
    // Strings
    ("function f() ( #this.t = \"a\"; ); a.b.f();", "#a.b.t"),
    (
        "function f() instance(#t t) ( #t = \"a\"; #t.u = \"b\"; t = 1; ); a.b.f();",
        "#a.b.t #a.b.t.u a.b.t",
    ),
    (
        "function f(o*) ( o.v = 1; #o.t = \"a\"; ); f(p);",
        "#p.t p.v",
    ),
    (
        "function f(o*) ( o.v = 1; ); function g() ( f(#this.t); ); a.b.g();",
        "a.b.t.v",
    ),
    ("function f(o*) ( o.v = 1; ); f(#s);", "error"),
];

struct Reference {
    program: PathBuf,
    dir: PathBuf,
}

enum Compiled {
    Names(BTreeSet<String>),
    Error(String),
}

impl Reference {
    /// `None` if it's not available
    fn new() -> Option<Self> {
        let program = PathBuf::from(std::env::var_os("JSFX_REFERENCE")?);
        let dir = std::env::temp_dir().join(format!("jsfx-lint-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let functions: BTreeSet<_> = get_builtin_funs()
            .iter()
            .map(|fun| fun.name.to_string())
            .collect();
        let functions = Vec::from_iter(functions).join("\n");
        std::fs::write(dir.join("functions"), functions).unwrap();
        Some(Self { program, dir })
    }

    fn compile(&self, program: &Program) -> Compiled {
        let dir = self.dir.join(Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let mut command = Command::new(&self.program);
        command.arg(self.dir.join("functions"));
        let chunks = program
            .sections
            .iter()
            .flat_map(|(kind, section)| section.chunks.iter().map(move |chunk| (kind, chunk)));
        for (idx, (kind, chunk)) in chunks.enumerate() {
            let path = dir.join(format!("{idx}_{kind}.eel"));
            std::fs::write(&path, chunk.source.as_str()).unwrap();
            command.arg(path);
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        let mut names = BTreeSet::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            match line.split_once(' ') {
                Some(("variable", name)) => names.insert(name.to_ascii_lowercase()),
                Some(("string", name)) => names.insert(format!("#{}", name.to_ascii_lowercase())),
                Some(("error", error)) => return Compiled::Error(error.to_string()),
                _ => false,
            };
        }
        Compiled::Names(names)
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn names_of_linter(program: &Program) -> BTreeSet<String> {
    let variables = program.scope.variables.iter();
    variables
        .filter(|(name, variable)| {
            let is_accessed =
                |access: &crate::access::TopLevel| !matches!(access.info.kind, Kind::PassedByRef);
            // Registers are not in the variables of the effect
            let is_register = name.len() == 5 && name.starts_with("reg");
            let is_shared = is_register || name.starts_with("_global.") || *name == "gmem";
            !is_shared && *name != "#" && variable.accesses.iter().any(is_accessed)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

#[test]
fn resolved_names() {
    let reference = Reference::new();
    let mut failures = Vec::new();
    for (code, expected) in CASES {
        let (program, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        let mut check = |who: &str, found: Option<BTreeSet<String>>| {
            let found = found.map_or("error".to_string(), |names| Vec::from_iter(names).join(" "));
            if found != *expected {
                failures.push(format!("{code}\n  expected: {expected}\n  {who}: {found}"));
            }
        };
        let issues = issues.into_issues();
        let has_error = issues.iter().any(|issue| issue.severity == Severity::Error);
        check("linter", (!has_error).then(|| names_of_linter(&program)));
        if let Some(reference) = &reference {
            let names = match reference.compile(&program) {
                Compiled::Names(names) => Some(names),
                Compiled::Error(_) => None,
            };
            check("reference", names);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Compares the names in all the effects of a directory
#[test]
fn installed_effects() {
    let (Some(reference), Some(dir)) = (Reference::new(), std::env::var_os("JSFX_EFFECTS")) else {
        return;
    };
    let paths: Vec<_> = walkdir::WalkDir::new(dir)
        .follow_links(true)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_effect(entry.path()))
        .map(|entry| entry.path().to_string_lossy().to_string())
        .collect();
    let next = AtomicUsize::new(0);
    let check_all = || {
        let mut count = 0;
        let mut failures = Vec::new();
        while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
            count += 1;
            failures
                .extend(check_effect(path, &reference).map(|failure| format!("{path}: {failure}")));
        }
        (count, failures)
    };
    let results: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..3)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn_scoped(scope, check_all)
                    .unwrap()
            })
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });
    let count: usize = results.iter().map(|(count, _)| count).sum();
    let failures: Vec<_> = results
        .into_iter()
        .flat_map(|(_, failures)| failures)
        .collect();
    println!("{count} effects, {} differences", failures.len());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn is_effect(path: &Path) -> bool {
    let is_other = path.extension().is_some_and(|extension| {
        ["rpl", "txt", "md", "lua", "ini", "png"]
            .iter()
            .any(|other| extension.eq_ignore_ascii_case(other))
    });
    !is_other
        && std::fs::read(path).is_ok_and(|source| {
            source
                .split(|byte| *byte == b'\n')
                .any(|line| line.starts_with(b"desc:"))
        })
}

fn check_effect(path: &str, reference: &Reference) -> Option<String> {
    let file = File::from_filesystem(path.to_string(), path.to_string(), true).ok()?;
    let mut issues = IssueTracker::new();
    let program = Program::from_file(&Rc::new(file), &mut issues);
    let expected = match reference.compile(&program) {
        Compiled::Names(names) => names,
        Compiled::Error(error) => {
            let issues = program.lint(issues);
            let has_error = issues.iter().any(|issue| issue.severity == Severity::Error);
            return (!has_error).then(|| format!("no issue for `{error}`"));
        }
    };
    let found = names_of_linter(&program);
    // The linter doesn't consider that `x;` reads `x`
    let not_read: BTreeSet<_> = program
        .sections
        .values()
        .flat_map(|section| &section.chunks)
        .filter_map(|chunk| chunk.ast.as_ref())
        .flat_map(AstWalk::new)
        .filter_map(|ast| match &ast.ast {
            Ast::Compound { expressions, .. } => Some(expressions),
            _ => None,
        })
        .flatten()
        .filter_map(|expression| expression.ast.identifier())
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let is_string = |name: &String| name.starts_with('#');
    // Strings are created even in functions that are never called
    let missing: Vec<_> = expected
        .difference(&found)
        .filter(|name| !is_string(name) && !not_read.contains(*name) && *name != "_global.")
        .take(5)
        .collect();
    let unexpected: Vec<_> = found.difference(&expected).take(5).collect();
    (!missing.is_empty() || !unexpected.is_empty())
        .then(|| format!("missing: {missing:?}, unexpected: {unexpected:?}"))
}
