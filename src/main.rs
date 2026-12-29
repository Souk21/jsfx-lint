use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::io::{BufWriter, Write};
use std::mem::ManuallyDrop;
use std::process::ExitCode;
use std::rc::Rc;

use jsfx_lint::config;
use jsfx_lint::file::File;
use jsfx_lint::issue::{IssueTracker, write_report};
use jsfx_lint::lsp;
use jsfx_lint::program::Program;
use jsfx_lint::{IssueKind, Severity};

const USAGE: &str = "Usage: jsfx-lint [--lint <name>=<severity>]... <filepath | ->
       jsfx-lint --lsp

  --lint <name>=<severity>  Change the severity of a lint: error, warning, style or silent.
                            Can be repeated. If a lint appears several times, the last one wins.
  --lsp                     Run the language server

Exit code: 0 if there is no error (warnings and style issues don't count), 1 if there are errors,
           2 if the file could not be linted";

/// The effect has issues whose severity is `error`
const EXIT_LINT_ERRORS: u8 = 1;
/// Invalid arguments, unreadable file...
const EXIT_FAILURE: u8 = 2;

#[derive(Debug, PartialEq)]
enum Command {
    Lsp,
    Lint {
        /// `-` for stdin
        path: String,
        /// Only the severities that were changed
        config: HashMap<IssueKind, Severity>,
    },
}

fn main() -> ExitCode {
    run().unwrap_or_else(|error| {
        eprintln!("Error: {error}");
        ExitCode::from(EXIT_FAILURE)
    })
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    #[cfg(windows)]
    {
        // Enable ANSI escape codes on Windows 10
        colored::control::set_virtual_terminal(true).expect("Unable to enable virtual terminal");
    }

    let (path, config) = match parse_args(env::args().skip(1))? {
        Command::Lsp => {
            lsp::run_stdio()?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::Lint { path, config } => (path, config),
    };
    let entry_file = if path == "-" {
        Rc::new(File::from_stdin()?)
    } else {
        Rc::new(File::from_cli_arg(&path)?)
    };

    let mut issue_tracker = IssueTracker::new_with_config(config);
    // Dropping it is slow, and useless as the process ends
    let program = ManuallyDrop::new(Program::from_file(&entry_file, &mut issue_tracker));
    let issues = program.lint(issue_tracker);
    let mut stdout = BufWriter::new(std::io::stdout().lock());
    write_report(&issues, &mut stdout)?;
    stdout.flush()?;
    let has_errors = issues.iter().any(|issue| issue.severity == Severity::Error);
    Ok(if has_errors {
        ExitCode::from(EXIT_LINT_ERRORS)
    } else {
        ExitCode::SUCCESS
    })
}

/// `args` doesn't include the name of the program
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let mut path = None;
    let mut is_lsp = false;
    let mut config = HashMap::new();
    while let Some(arg) = args.next() {
        let flag = if arg == "--lint" {
            Some(args.next().ok_or("`--lint` needs a value")?)
        } else {
            arg.strip_prefix("--lint=").map(str::to_string)
        };
        if let Some(flag) = flag {
            let (issue_kind, severity) =
                config::parse_flag(&flag).map_err(|error| format!("`--lint`: {error}"))?;
            config.insert(issue_kind, severity);
        } else if arg == "--lsp" {
            is_lsp = true;
        } else if arg.starts_with("--") {
            return Err(format!("unknown option `{arg}`\n\n{USAGE}"));
        } else if path.replace(arg).is_some() {
            return Err(format!("only one file can be linted\n\n{USAGE}"));
        }
    }
    match (is_lsp, path) {
        (true, None) if config.is_empty() => Ok(Command::Lsp),
        (true, _) => Err("`--lsp` can't be used with other arguments: the editor sends the files and the severities".into()),
        (false, Some(path)) => Ok(Command::Lint { path, config }),
        (false, None) => Err(format!("no file to lint\n\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, parse_args};
    use jsfx_lint::{IssueKind, Severity};
    use std::collections::HashMap;

    fn parse(args: &str) -> Result<Command, String> {
        parse_args(args.split_whitespace().map(str::to_string))
    }

    fn lint<const N: usize>(path: &str, config: [(IssueKind, Severity); N]) -> Command {
        Command::Lint {
            path: path.to_string(),
            config: HashMap::from(config),
        }
    }

    #[test]
    fn valid_args() {
        use IssueKind::{ArgNeverRead, UnusedSlider};
        assert_eq!(parse("--lsp"), Ok(Command::Lsp));
        assert_eq!(parse("a.jsfx"), Ok(lint("a.jsfx", [])));
        assert_eq!(parse("-"), Ok(lint("-", [])));
        assert_eq!(
            parse("--lint arg_never_read=silent a.jsfx --lint=unused_slider=error"),
            Ok(lint(
                "a.jsfx",
                [
                    (ArgNeverRead, Severity::Silent),
                    (UnusedSlider, Severity::Error)
                ]
            ))
        );
        assert_eq!(
            parse("--lint arg_never_read=silent --lint arg_never_read=error -"),
            Ok(lint("-", [(ArgNeverRead, Severity::Error)]))
        );
    }

    #[test]
    fn invalid_args() {
        for args in [
            "",
            "--nope a.jsfx",
            "a.jsfx b.jsfx",
            "a.jsfx --lint",
            "a.jsfx --lint nope=error",
            "a.jsfx --lint arg_never_read",
            "--lint arg_never_read=silent",
            "--lsp a.jsfx",
            "--lsp --lint arg_never_read=silent",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
    }
}
