use std::collections::HashMap;
use std::fmt::Display;

use crate::{IssueKind, Severity, get_default_config, string_to_issue_kind, string_to_severity};

/// Parses the value of a `--lint` flag: `name=severity`
pub fn parse_flag(flag: &str) -> Result<(IssueKind, Severity), String> {
    let (name, severity) = flag
        .split_once('=')
        .ok_or_else(|| format!("expected `name=severity`, not `{flag}`"))?;
    parse_entry(name, Some(severity), &format!("\"{severity}\""))
}

/// Reads the settings of an editor: an object with the severity of each lint, by name, or nothing.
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
    use super::{from_settings, parse_flag};
    use crate::{IssueKind, Severity, get_default_config};
    use serde_json::{Value, json};
    use std::collections::HashMap;

    #[test]
    fn flags() {
        assert_eq!(
            parse_flag("arg_never_read=silent"),
            Ok((IssueKind::ArgNeverRead, Severity::Silent))
        );
        let error = |flag| parse_flag(flag).unwrap_err();
        assert!(error("arg_never_read").contains("`name=severity`"));
        assert!(error("nope=error").contains("`nope`"));
        assert!(error("parse_error=bad").contains("`parse_error`: \"bad\""));
        assert!(error("parse_error=").contains("`parse_error`: \"\""));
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
