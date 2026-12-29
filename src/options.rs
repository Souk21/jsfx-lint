//! Parser of the `options:` line

use std::ops::Range;

use crate::OPTIONS;

/// Option declared in `data/options.md`
#[derive(Debug)]
pub struct OptionInfo {
    pub name: &'static str,
    /// Description of its value. `None` for flags.
    pub value: Option<&'static str>,
    pub doc: &'static str,
}

pub fn find_option(name: &str) -> Option<&'static OptionInfo> {
    OPTIONS
        .iter()
        .find(|option| option.name.eq_ignore_ascii_case(name))
}

const PREFIX: &str = "options:";

/// Returns the options that follow `options:`, and their position in the line
pub fn strip_options_prefix(line: &str) -> Option<(&str, usize)> {
    Some((line.strip_prefix(PREFIX)?, PREFIX.len()))
}

/// Returns the position of the name of each option in the metadata of an effect
pub fn option_names_in_metas(metas: &str) -> Vec<Range<usize>> {
    let mut names = Vec::new();
    let mut line_start = 0;
    for line in metas.split_inclusive('\n') {
        if let Some((options, prefix_len)) = strip_options_prefix(line) {
            let start = line_start + prefix_len;
            let ranges = option_names(options).into_iter();
            names.extend(ranges.map(|range| start + range.start..start + range.end));
        }
        line_start += line.len();
    }
    names
}

/// Returns the position of the name of each option in `text`, which is what follows `options:`.
/// Same as the official implementation: options are EEL2 tokens, and the punctuation between them is ignored. So they can
/// be separated by spaces, commas...
pub fn option_names(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut names = Vec::new();
    let mut position = 0;
    while let Some(token) = next_token(bytes, position) {
        position = token.end;
        if is_punctuation(bytes, &token) {
            continue;
        }
        names.push(token);
        // The value is the next token, whatever it is
        if let Some(equal) = next_token(bytes, position)
            && bytes.get(equal.start) == Some(&b'=')
        {
            position = next_token(bytes, equal.end).map_or(bytes.len(), |value| value.end);
        }
    }
    names
}

const fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'#' | b'$')
}

fn is_punctuation(bytes: &[u8], token: &Range<usize>) -> bool {
    bytes
        .get(token.start)
        .is_none_or(|byte| !is_word_start(*byte) && !matches!(byte, b'"' | b'\''))
}

/// Follows `nseel_simple_tokenizer`
fn next_token(bytes: &[u8], from: usize) -> Option<Range<usize>> {
    let start = skip_spaces_and_comments(bytes, from);
    let first = *bytes.get(start)?;
    let rest = bytes.get(start..).unwrap_or_default();
    let mut end = start + 1;
    if matches!(rest, [b'$', b'\'', _, b'\'', ..]) {
        end = start + 4;
    } else if is_word_start(first) || matches!(rest, [b'.', b'0'..=b'9', ..]) {
        if rest.starts_with(b"$~") {
            end += 1;
        }
        while bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
        {
            end += 1;
        }
    } else if matches!(first, b'"' | b'\'') {
        while let Some(byte) = bytes.get(end) {
            end += 1;
            if *byte == first {
                break;
            }
            if *byte == b'\\' {
                end += 1;
            }
        }
    }
    Some(start..end.min(bytes.len()))
}

fn skip_spaces_and_comments(bytes: &[u8], from: usize) -> usize {
    let mut position = from;
    loop {
        let rest = bytes.get(position..).unwrap_or_default();
        match rest {
            [b' ' | b'\t' | b'\r' | b'\n' | 0x0B | 0x0C, ..] => position += 1,
            // Until the end of the line
            [b'/', b'/', ..] => return bytes.len(),
            [b'/', b'*', comment @ ..] => {
                let len = comment.windows(2).position(|end| end == b"*/");
                position += len.map_or(rest.len(), |len| len + "/**/".len());
            }
            _ => return position,
        }
    }
}

impl OptionInfo {
    /// Same syntax as in `data/options.md`
    pub fn declaration(&self) -> String {
        match self.value {
            Some(value) => format!("{}={value}", self.name),
            None => self.name.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(text: &str, expected: &[&str]) {
        let names: Vec<_> = option_names(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(names, expected, "{text}");
    }

    #[test]
    fn separators() {
        for text in [
            "gmem=a no_meter",
            " gmem = a,no_meter;",
            "gmem=a, , no_meter\t",
            "gmem=\"a b\"no_meter",
            "/* c */gmem=a/**/no_meter // comment",
            "é gmem=é no_meter",
        ] {
            check(text, &["gmem", "no_meter"]);
        }
    }

    #[test]
    fn values() {
        check("prealloc=* maxmem=1", &["prealloc", "maxmem"]);
        check("maxmem no_meter", &["maxmem", "no_meter"]);
        check("gfx_idle=1", &["gfx_idle"]);
        // The name of the shared memory is only `a`
        check("gmem=a-b", &["gmem", "b"]);
        for text in ["gmem", "gmem=", "gmem= "] {
            check(text, &["gmem"]);
        }
        for value in [".5", "$'a'", "$~7"] {
            check(&format!("maxmem={value} no_meter"), &["maxmem", "no_meter"]);
        }
    }

    #[test]
    fn incomplete() {
        for text in ["", " ", "=", "/", "/*", "/* */", "/*/", "//", ",;"] {
            check(text, &[]);
        }
        check("\"\\", &["\"\\"]);
        check("'\\é", &["'\\é"]);
    }

    #[test]
    fn find() {
        assert!(find_option("GMEM").is_some_and(|option| option.value.is_some()));
        assert!(find_option("no_meter").is_some_and(|option| option.value.is_none()));
        assert!(find_option("gmem=").is_none());
    }
}
