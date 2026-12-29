use std::collections::HashMap;
use std::error::Error;
use std::fmt::Display;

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
        let (issue_kind, severity) = parse_entry(&key, value.as_str(), &value)?;
        config.insert(issue_kind, severity);
    }
    Ok(config)
}

/// Reads the settings of an editor: an object with the same keys and values as `config.toml`, or nothing.
/// Also returns the errors. Invalid entries are ignored, as settings are often edited by hand while the server is running.
pub(crate) fn from_settings(
    lints: Option<&serde_json::Value>,
) -> (HashMap<IssueKind, Severity>, Vec<String>) {
    let mut config = get_default_config();
    let mut errors = Vec::new();
    match lints {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Object(lints)) => {
            for (key, value) in lints {
                match parse_entry(key, value.as_str(), value) {
                    Ok((issue_kind, severity)) => {
                        config.insert(issue_kind, severity);
                    }
                    Err(error) => errors.push(error),
                }
            }
        }
        Some(other) => errors.push(format!("expected an object, not {other}")),
    }
    (config, errors)
}

/// `value` is only used in errors
fn parse_entry(
    key: &str,
    severity: Option<&str>,
    value: &impl Display,
) -> Result<(IssueKind, Severity), String> {
    let issue_kind = string_to_issue_kind(key).ok_or_else(|| format!("unknown lint `{key}`"))?;
    let severity = severity.and_then(string_to_severity).ok_or_else(|| {
        format!("invalid severity for `{key}`: {value} (expected \"error\", \"warning\", \"style\" or \"silent\")")
    })?;
    Ok((issue_kind, severity))
}

#[cfg(test)]
mod tests {
    use super::{from_settings, parse};
    use crate::{IssueKind, Severity, get_default_config};
    use serde_json::{Value, json};
    use std::collections::HashMap;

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

    #[test]
    fn invalid_settings_are_ignored() {
        let (config, errors) = from_settings(Some(&json!({
            "arg_never_read": "silent", "nope": "error", "parse_error": 1,
        })));
        assert_eq!(config[&IssueKind::ArgNeverRead], Severity::Silent);
        assert_eq!(config[&IssueKind::ParseError], Severity::Error);
        assert_eq!(errors.len(), 2, "{errors:?}");

        for (settings, error_count) in [(None, 0), (Some(Value::Null), 0), (Some(json!([])), 1)] {
            let (config, errors) = from_settings(settings.as_ref());
            assert_eq!(config, get_default_config());
            assert_eq!(errors.len(), error_count);
        }
    }

    #[test]
    fn vscode_settings_have_all_the_lints() {
        let manifest = include_str!("../editors/vscode/package.json");
        let manifest: Value = serde_json::from_str(manifest).unwrap();
        let settings = &manifest["contributes"]["configuration"]["properties"];
        let lints = settings["jsfx-lint.lints"]["properties"]
            .as_object()
            .unwrap();
        let defaults: HashMap<_, _> = lints
            .iter()
            .map(|(name, lint)| (name.as_str(), lint["default"].as_str().unwrap().to_string()))
            .collect();
        let expected: HashMap<_, _> = get_default_config()
            .iter()
            .map(|(kind, severity)| (kind.name(), format!("{severity:?}").to_lowercase()))
            .collect();
        assert_eq!(defaults, expected);
    }
}
