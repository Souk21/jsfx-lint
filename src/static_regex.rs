use regex::Regex;

/// Compiles a regex that is hardcoded in the source.
///
/// # Panics
/// If `pattern` is invalid. That doesn't depend on user input, so tests would catch it.
#[allow(clippy::unwrap_used)]
pub fn static_regex(pattern: &'static str) -> Regex {
    Regex::new(pattern).unwrap()
}
