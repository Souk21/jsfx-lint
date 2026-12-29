use std::env;
use std::error::Error;
use std::io::{BufWriter, Write};
use std::rc::Rc;

use jsfx_lint::config;
use jsfx_lint::file::File;
use jsfx_lint::issue::{IssueTracker, write_report};
use jsfx_lint::lsp;
use jsfx_lint::program::Program;

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        // Enable ANSI escape codes on Windows 10
        colored::control::set_virtual_terminal(true).expect("Unable to enable virtual terminal");
    }

    let args: Vec<String> = env::args().collect();
    if args.len() != 2 {
        return Err("Usage: jsfx-lint [filepath | - | --lsp]".into());
    }
    let path = &args[1];
    if path == "--lsp" {
        return lsp::run_stdio();
    }
    let entry_file = if path == "-" {
        Rc::new(File::from_stdin()?)
    } else {
        Rc::new(File::from_cli_arg(&args[1])?)
    };

    let config = config::load().unwrap_or_else(|error| {
        eprintln!("Error: {error}");
        std::process::exit(1);
    });
    let mut issue_tracker = IssueTracker::new_with_config(config);
    let program = Program::from_file(&entry_file, &mut issue_tracker);
    let issues = program.lint(issue_tracker);
    let mut stdout = BufWriter::new(std::io::stdout().lock());
    write_report(&issues, &mut stdout)?;
    stdout.flush()?;
    Ok(())
}
