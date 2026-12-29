use std::io::Write;
use std::process::{Command, Stdio};

/// `a` is never read, which is a warning by default
const WARNING: &str = "desc:x\n@init\nfunction foo(a) ( 0 );\nfoo(1);\n";
const PARSE_ERROR: &str = "desc:x\n@init\nx = (;\n";

fn exit_code(args: &[&str], stdin: &str) -> Option<i32> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsfx-lint"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Fails if the process exits without reading it
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait().unwrap().code()
}

#[test]
fn success_without_errors() {
    assert_eq!(exit_code(&["-"], "desc:x\n"), Some(0));
    assert_eq!(exit_code(&["-"], WARNING), Some(0));
}

#[test]
fn lint_errors() {
    assert_eq!(exit_code(&["-"], PARSE_ERROR), Some(1));
}

#[test]
fn severity_flags_change_the_exit_code() {
    let args = ["--lint", "arg_never_read=error", "-"];
    assert_eq!(exit_code(&args, WARNING), Some(1));
    let args = ["--lint", "parse_error=warning", "-"];
    assert_eq!(exit_code(&args, PARSE_ERROR), Some(0));
}

#[test]
fn failures() {
    assert_eq!(exit_code(&[], ""), Some(2));
    assert_eq!(exit_code(&["--lint", "nope=error", "-"], ""), Some(2));
    assert_eq!(exit_code(&["does/not/exist.jsfx"], ""), Some(2));
}
