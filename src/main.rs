use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::rc::Rc;

use toml::Table;

use jsfx_lint::file::File;
use jsfx_lint::issue::IssueTracker;
use jsfx_lint::program::Program;
use jsfx_lint::{
    IssueKind, Severity, get_default_config, string_to_issue_kind, string_to_severity,
};

fn main() -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        // Enable ANSI escape codes on Windows 10
        colored::control::set_virtual_terminal(true).expect("Unable to enable virtual terminal");
    }

    let args: Vec<String> = env::args().collect();
    if args.len() != 2 {
        return Err("Usage: jsfx-lint [filepath | -]".into());
    }
    let path = &args[1];
    let entry_file = if path == "-" {
        Rc::new(File::from_stdin()?)
    } else {
        Rc::new(File::from_cli_arg(&args[1])?)
    };

    let config = get_config()?;
    let mut issue_tracker = IssueTracker::new_with_config(config);
    let program = Program::from_file(&entry_file, &mut issue_tracker)?;
    program.lint(&mut issue_tracker);
    issue_tracker.report()?;
    Ok(())
}

fn get_config() -> Result<HashMap<IssueKind, Severity>, Box<dyn Error>> {
    let mut config = get_default_config();
    let config_path = env::current_exe()?
        .parent()
        .expect("Unable to find parent directory")
        .join("config.toml");
    if config_path.exists() {
        let config_toml = std::fs::read_to_string(config_path)?;
        let config_table = config_toml.parse::<Table>()?;
        for (key, value) in config_table {
            let Some(value) = value.as_str() else {
                panic!("Value is not a string");
            };
            let Some(severity) = string_to_severity(value) else {
                panic!("Value is not a valid severity");
            };
            let Some(issue_kind) = string_to_issue_kind(&key) else {
                panic!("Key is not a valid issue kind");
            };
            config.insert(issue_kind, severity);
        }
    }
    Ok(config)
}
