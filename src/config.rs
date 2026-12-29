use std::collections::HashMap;
use std::error::Error;

use toml::Table;

use crate::{IssueKind, Severity, get_default_config, string_to_issue_kind, string_to_severity};

/// Reads the optional `config.toml` from the executable's directory. Lints that are not in it have their default severity.
pub fn load() -> Result<HashMap<IssueKind, Severity>, Box<dyn Error>> {
    let config_path = std::env::current_exe()?.with_file_name("config.toml");
    if !config_path.exists() {
        return Ok(get_default_config());
    }
    std::fs::read_to_string(&config_path)
        .map_err(Box::<dyn Error>::from)
        .and_then(|source| parse(&source))
        .map_err(|error| format!("{}: {error}", config_path.display()).into())
}

fn parse(source: &str) -> Result<HashMap<IssueKind, Severity>, Box<dyn Error>> {
    let mut config = get_default_config();
    for (key, value) in source.parse::<Table>()? {
        let issue_kind =
            string_to_issue_kind(&key).ok_or_else(|| format!("unknown lint `{key}`"))?;
        let severity = value.as_str().and_then(string_to_severity).ok_or_else(|| {
            format!("invalid severity for `{key}`: {value} (expected \"error\", \"warning\", \"style\" or \"silent\")")
        })?;
        config.insert(issue_kind, severity);
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::parse;
    use crate::{IssueKind, Severity, get_default_config};

    #[test]
    fn overrides_defaults() {
        let config = parse("arg_never_read = \"silent\"").unwrap();
        assert_eq!(config[&IssueKind::ArgNeverRead], Severity::Silent);
        assert_eq!(config[&IssueKind::ParseError], Severity::Error);
        assert_eq!(config.len(), get_default_config().len());
    }

    #[test]
    fn invalid_configs_are_errors() {
        let error = |source| parse(source).unwrap_err().to_string();
        assert!(error("nope = \"error\"").contains("`nope`"));
        assert!(error("parse_error = 1").contains("`parse_error`: 1"));
        assert!(error("parse_error = \"bad\"").contains("`parse_error`: \"bad\""));
        assert!(!error("parse_error = ").is_empty());
    }
}
