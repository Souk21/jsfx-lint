//! Format strings of `sprintf()` and `match()`

use crate::static_regex::static_regex;

/// Part of a format string that starts with `%`, e.g. `%5.2f` or `%{var}d`
#[derive(Debug, PartialEq, Eq)]
pub struct Specifier {
    /// Global variable named between `{}`. Can be empty.
    pub variable: Option<String>,
    /// Whether it ends with a letter. Otherwise, it's malformed (or not a specifier, e.g. `%*` in `match()`).
    pub has_type: bool,
}

impl Specifier {
    /// Whether its value is one of the additional parameters of the function
    pub const fn uses_param(&self) -> bool {
        self.variable.is_none() && self.has_type
    }
}

/// Finds the specifiers, except `%%`
pub fn specifiers(format: &str) -> Vec<Specifier> {
    // Modifiers can be before and after the variable. `%%` is matched, so its second `%` doesn't start a specifier.
    let reg = static_regex(r"%%|%[-+ .0-9]*(?:\{([^}]*)\}[-+ .0-9]*)?([a-zA-Z])?");
    reg.captures_iter(format)
        .filter(|captures| captures.get(0).is_some_and(|all| all.as_str() != "%%"))
        .map(|captures| Specifier {
            variable: captures.get(1).map(|name| name.as_str().to_string()),
            has_type: captures.get(2).is_some(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables(format: &str) -> Vec<String> {
        let found = specifiers(format).into_iter();
        found.filter_map(|specifier| specifier.variable).collect()
    }

    fn param_count(format: &str) -> usize {
        let found = specifiers(format);
        found.iter().filter(|found| found.uses_param()).count()
    }

    #[test]
    fn named_variables() {
        for format in [
            "%{x}d", "%5.2{x}f", "%{x}5.2f", "%-10{x}s", "%3-5{x}s", "%% %{x}d", "%%%{x}d",
        ] {
            assert_eq!(variables(format), ["x"], "{format}");
            assert_eq!(param_count(format), 0, "{format}");
        }
        assert_eq!(variables("%{a.b}d%{#c}s"), ["a.b", "#c"]);
        assert!(variables("%%{x}d").is_empty());
    }

    #[test]
    fn params() {
        for (format, expected) in [
            ("%d%X", 2),
            ("%05.2f", 1),
            ("% d", 1),
            ("%+d", 1),
            ("%d.%{x}d", 1),
            ("%d%%", 1),
            ("%%%d", 1),
            ("%%d", 0),
            ("100%", 0),
            ("%{}d", 0),
            ("é%dé", 1),
            ("", 0),
        ] {
            assert_eq!(param_count(format), expected, "{format}");
        }
    }
}
