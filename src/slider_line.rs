//! Parser of the `sliderN:` lines. Follows `effectLoadState::load` in the official implementation (`effectload.cpp`).
//!
//! It only finds the position of each part, so it can be used by both the linter and the language server.

use std::ops::Range;

use crate::MAX_SLIDER_COUNT;

/// Positions are byte ranges in the line
type Span = Range<usize>;

const PREFIX: &str = "slider";

/// `N` in `sliderN:`
#[derive(Debug, PartialEq, Eq)]
pub enum SliderId {
    Valid(Span),
    /// The line is ignored: it's over `MAX_SLIDER_COUNT`
    OverMax(Span),
    /// The line is ignored: it starts with a `0`
    LeadingZero(Span),
}

/// Curve of the slider, e.g. `:log` in `slider1:100<20,20000,1:log>`
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SliderShape {
    Linear,
    /// `:log`. The official implementation uses a linear shape if the minimum or the maximum is under 0.00001.
    Log,
    /// `:log=middle`, the value at the middle of the slider
    LogMiddle(f64),
    /// `:sqr` or `:sqr=exponent`. The exponent is 2 by default.
    Power(f64),
}

#[derive(Debug, PartialEq)]
pub enum SliderValue {
    /// `/path:default:description`
    Path {
        path: Span,
        default: Span,
        description: Span,
    },
    /// Starts with a `/`, but the rest is missing
    IncompletePath,
    Params(Params),
}

/// `identifier=default<min,max,step{label,label}>description` or `identifier=default,description`
#[derive(Debug, PartialEq)]
pub struct Params {
    /// What is before the `=`, if there is one. Can be empty. Spaces before the `=` are a part of it.
    pub identifier: Option<Span>,
    pub default: Span,
    pub min: Option<Span>,
    pub max: Option<Span>,
    /// Includes the shape and the labels
    pub step: Option<Span>,
    /// `None` if it's not specified
    pub shape: Option<SliderShape>,
    /// There is a `!` after the shape: the host gets the values without the shape
    pub no_external_shaping: bool,
    /// Without the empty ones, which are skipped
    pub labels: Vec<Span>,
    /// `None` if the line ends before it. The slider doesn't exist without it, or if it's empty.
    pub description: Option<Span>,
}

/// Returns `None` if it's not a slider
pub fn parse_id(line: &str) -> Option<SliderId> {
    let (prefix, rest) = line.split_at_checked(PREFIX.len())?;
    if !prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let len = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (id, rest) = rest.split_at_checked(len)?;
    if id.is_empty() || !rest.starts_with(':') {
        return None;
    }
    let span = PREFIX.len()..PREFIX.len() + len;
    Some(if id.starts_with('0') {
        SliderId::LeadingZero(span)
    } else if id.parse().is_ok_and(|id: usize| id <= MAX_SLIDER_COUNT) {
        SliderId::Valid(span)
    } else {
        SliderId::OverMax(span)
    })
}

/// Parses what is after the `:`, which is at `start`
pub fn parse_value(line: &str, start: usize) -> SliderValue {
    if line.as_bytes().get(start) == Some(&b'/') {
        return parse_path(line, start);
    }
    SliderValue::Params(parse_params(line, start))
}

fn parse_path(line: &str, start: usize) -> SliderValue {
    let path = start..find_any(line, start, b":");
    let default_start = path.end + 1;
    let default = default_start..find_any(line, default_start, b":");
    // `default_start` is after the end of the line if the first `:` is missing
    if default.end >= line.len() {
        return SliderValue::IncompletePath;
    }
    let description = skip(line, default.end + 1, b" ")..line.len();
    SliderValue::Path {
        path,
        default,
        description,
    }
}

fn parse_params(line: &str, start: usize) -> Params {
    let mut params = Params {
        identifier: None,
        default: start..start,
        min: None,
        max: None,
        step: None,
        shape: None,
        no_external_shaping: false,
        labels: Vec::new(),
        description: None,
    };
    let mut default_start = start;
    let equal = find_any(line, start, b",<=");
    if is_at(line, equal, b'=') {
        params.identifier = Some(skip(line, start, b" ")..equal);
        default_start = equal + 1;
    }
    let mut end = find_any(line, default_start, b",<");
    params.default = default_start..end;

    if is_at(line, end, b'<') {
        let min = end + 1..find_any(line, end + 1, b",>");
        end = min.end;
        params.min = Some(min);
        if is_at(line, end, b',') {
            let max = end + 1..find_any(line, end + 1, b",>");
            end = max.end;
            params.max = Some(max);
        }
        if is_at(line, end, b',') {
            let step = end + 1..find_any(line, end + 1, b">");
            end = step.end;
            params.labels = parse_labels(line, &step);
            parse_shape(line, &step, &mut params);
            params.step = Some(step);
        }
        // Other parameters are ignored
        end = find_any(line, end, b">");
    }
    if end < line.len() {
        params.description = Some(skip(line, end + 1, b" ,")..line.len());
    }
    params
}

fn parse_shape(line: &str, step: &Span, params: &mut Params) {
    let number = |span: &Option<Span>| {
        span.clone()
            .and_then(|span| parse_number(line.get(span)?))
            .unwrap_or(0.0)
    };
    let (min, max) = (number(&params.min), number(&params.max));
    let end = find_any(line, step.start, b"{").min(step.end);
    let mut position = step.start;
    // The last one wins
    while position < end {
        position = find_any(line, position, b":");
        let name = line.get(position..position + ":log".len());
        let is_log = name.is_some_and(|name| name.eq_ignore_ascii_case(":log"));
        let is_power = name.is_some_and(|name| name.eq_ignore_ascii_case(":sqr"));
        if position >= end || !(is_log || is_power) {
            position += 1;
            continue;
        }
        position += ":log".len();
        if is_at(line, position, b'!') {
            params.no_external_shaping = true;
            position += 1;
        }
        let value = is_at(line, position, b'=').then(|| {
            let text = line.get(position + 1..).unwrap_or_default();
            parse_number(text).unwrap_or(0.0)
        });
        params.shape = Some(match value {
            None if is_log => SliderShape::Log,
            Some(middle) if is_log => {
                let ratio = (middle - min) / (max - min);
                #[allow(clippy::float_cmp)]
                if ratio > 0.0 && ratio < 1.0 && ratio != 0.5 {
                    SliderShape::LogMiddle(middle)
                } else {
                    SliderShape::Linear
                }
            }
            Some(exponent) if exponent > 0.0 => SliderShape::Power(exponent),
            _ => SliderShape::Power(2.0),
        });
    }
}

fn parse_labels(line: &str, step: &Span) -> Vec<Span> {
    let mut labels = Vec::new();
    let mut start = find_any(line, step.start, b"{") + 1;
    while start < step.end {
        // The `}` is optional
        let end = find_any(line, start, b",}>");
        if end > start {
            labels.push(start..end);
        }
        if !is_at(line, end, b',') {
            break;
        }
        start = end + 1;
    }
    labels
}

/// Returns the position of the first one of `chars` (which are ASCII), or the end of the line
fn find_any(line: &str, from: usize, chars: &[u8]) -> usize {
    let rest = line.as_bytes().get(from..).unwrap_or_default();
    rest.iter()
        .position(|byte| chars.contains(byte))
        .map_or(line.len(), |position| from + position)
}

fn skip(line: &str, from: usize, chars: &[u8]) -> usize {
    let rest = line.as_bytes().get(from..).unwrap_or_default();
    from + rest.iter().take_while(|byte| chars.contains(byte)).count()
}

fn is_at(line: &str, position: usize, byte: u8) -> bool {
    line.as_bytes().get(position) == Some(&byte)
}

/// Parses the number at the start of `text`, and ignores what follows it, like `strtod` in C.
/// Returns `None` if there is no number, which is 0 in the official implementation.
pub fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r']);
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let sign = if text.starts_with('-') { -1.0 } else { 1.0 };
    let starts_with = |word: &str| {
        unsigned
            .get(..word.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(word))
    };
    if starts_with("inf") {
        return Some(sign * f64::INFINITY);
    }
    if starts_with("nan") {
        return Some(f64::NAN);
    }
    if starts_with("0x")
        && let Some(number) = unsigned.get("0x".len()..).and_then(parse_hex)
    {
        return Some(sign * number);
    }

    let digits = |from: usize| {
        let rest = unsigned.as_bytes().get(from..).unwrap_or_default();
        rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
    };
    let mut end = digits(0);
    if is_at(unsigned, end, b'.') {
        end += 1 + digits(end + 1);
    }
    if is_at(unsigned, end, b'e') || is_at(unsigned, end, b'E') {
        let sign_len =
            usize::from(is_at(unsigned, end + 1, b'+') || is_at(unsigned, end + 1, b'-'));
        let exponent_len = digits(end + 1 + sign_len);
        if exponent_len > 0 {
            end += 1 + sign_len + exponent_len;
        }
    }
    // Not a number if there are no digits, e.g. `.`
    let number: f64 = unsigned.get(..end)?.parse().ok()?;
    Some(sign * number)
}

/// Parses what is after `0x`. Exponents are not supported.
fn parse_hex(text: &str) -> Option<f64> {
    let mut number = 0.0;
    let mut has_digits = false;
    // Value of the next digit of the fractional part
    let mut fraction: Option<f64> = None;
    for char in text.chars() {
        if let Some(digit) = char.to_digit(16) {
            has_digits = true;
            if let Some(scale) = &mut fraction {
                *scale /= 16.0;
                number += f64::from(digit) * *scale;
            } else {
                number = number * 16.0 + f64::from(digit);
            }
        } else if char == '.' && fraction.is_none() {
            fraction = Some(1.0);
        } else {
            break;
        }
    }
    has_digits.then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(parse_id("slider1:"), Some(SliderId::Valid(6..7)));
        assert_eq!(parse_id("SLIDER256:0"), Some(SliderId::Valid(6..9)));
        assert_eq!(parse_id("slider257:"), Some(SliderId::OverMax(6..9)));
        assert_eq!(
            parse_id("slider99999999999999999999999:"),
            Some(SliderId::OverMax(6..29))
        );
        assert_eq!(parse_id("slider0:"), Some(SliderId::LeadingZero(6..7)));
        assert_eq!(parse_id("slider01:"), Some(SliderId::LeadingZero(6..8)));
        for line in [
            "slider",
            "slider:",
            "slider1",
            "slider1 :",
            " slider1:",
            "slidé1:",
            "slider1a:",
        ] {
            assert_eq!(parse_id(line), None, "{line}");
        }
    }

    /// Returns the identifier, default, min, max, step, and description
    fn params(value: &str) -> [Option<&str>; 6] {
        let SliderValue::Params(params) = parse_value(value, 0) else {
            panic!("Expected parameters: {value}");
        };
        [
            params.identifier,
            Some(params.default),
            params.min,
            params.max,
            params.step,
            params.description,
        ]
        .map(|span| span.map(|span| &value[span]))
    }

    #[test]
    fn values() {
        let check =
            |value, expected: [Option<&str>; 6]| assert_eq!(params(value), expected, "{value}");
        check(
            "  a=1<2,3,4{b,c}>, d ",
            [
                Some("a"),
                Some("1"),
                Some("2"),
                Some("3"),
                Some("4{b,c}"),
                Some("d "),
            ],
        );
        check(
            "a =1<2>b",
            [Some("a "), Some("1"), Some("2"), None, None, Some("b")],
        );
        check("a=1,b", [Some("a"), Some("1"), None, None, None, Some("b")]);
        check(" =1,b", [Some(""), Some("1"), None, None, None, Some("b")]);
        // The first `,` or `<` ends the default value
        check(
            "1,a=2<3>b",
            [None, Some("1"), None, None, None, Some("a=2<3>b")],
        );
        check(
            "1<a=2>b",
            [None, Some("1"), Some("a=2"), None, None, Some("b")],
        );
        check(
            "1<2,3,4>b>c",
            [
                None,
                Some("1"),
                Some("2"),
                Some("3"),
                Some("4"),
                Some("b>c"),
            ],
        );
        // Incomplete
        check("", [None, Some(""), None, None, None, None]);
        check("a=1", [Some("a"), Some("1"), None, None, None, None]);
        check("1<2,3", [None, Some("1"), Some("2"), Some("3"), None, None]);
    }

    #[test]
    fn labels() {
        let check = |value: &str, expected: &[&str]| {
            let SliderValue::Params(params) = parse_value(value, 0) else {
                panic!("Expected parameters: {value}");
            };
            let labels: Vec<_> = params.labels.into_iter().map(|span| &value[span]).collect();
            assert_eq!(labels, expected, "{value}");
        };
        check("0<0,1,1{a, b }>c", &["a", " b "]);
        check("0<0,1,{a,,b,}>c", &["a", "b"]);
        check("0<0,1,1{a,b>c,d}", &["a", "b"]);
        check("0<0,1,1{a}b,c>d", &["a"]);
        check("0<0,1,1:log{é", &["é"]);
        check("0<0,1,1{}>c", &[]);
        check("0<0,1,1>c{d}", &[]);
        check("0<0,{a,b}>c", &[]);
    }

    #[test]
    fn shapes() {
        let check = |step: &str, expected: Option<SliderShape>, no_external: bool| {
            let value = format!("0<0,100,{step}>:log");
            let SliderValue::Params(params) = parse_value(&value, 0) else {
                panic!("Expected parameters: {value}");
            };
            assert_eq!(params.shape, expected, "{step}");
            assert_eq!(params.no_external_shaping, no_external, "{step}");
        };
        use SliderShape::{Linear, Log, LogMiddle, Power};
        check("1", None, false);
        check("1:log", Some(Log), false);
        check(":LOG!", Some(Log), true);
        check("1 :log=20", Some(LogMiddle(20.0)), false);
        check("1:log!=20{a}", Some(LogMiddle(20.0)), true);
        // The middle must be inside of the range, and not at its center
        for middle in ["0", "50", "100", "-1", "a", ""] {
            check(&format!("1:log={middle}"), Some(Linear), false);
        }
        check("1:sqr", Some(Power(2.0)), false);
        check("1:sqr=3.5", Some(Power(3.5)), false);
        check("1:sqr=-1", Some(Power(2.0)), false);
        check("1:log:sqr", Some(Power(2.0)), false);
        for step in ["1:", "1:lo", "1:foo", "1:loé", "1{:log}", "::é"] {
            check(step, None, false);
        }
    }

    #[test]
    fn paths() {
        let line = "slider1:/a b: c :  d: e";
        let SliderValue::Path {
            path,
            default,
            description,
        } = parse_value(line, 8)
        else {
            panic!("Expected a path");
        };
        assert_eq!(&line[path], "/a b");
        assert_eq!(&line[default], " c ");
        assert_eq!(&line[description], "d: e");
        for value in ["/", "/a", "/a:", "/a:b"] {
            assert_eq!(
                parse_value(value, 0),
                SliderValue::IncompletePath,
                "{value}"
            );
        }
        // It must be the first character
        assert!(matches!(parse_value(" /a:b:c", 0), SliderValue::Params(_)));
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn numbers() {
        for (text, expected) in [
            ("1", 1.0),
            (" \t-1.5é", -1.5),
            ("+.5", 0.5),
            ("1.", 1.0),
            ("1.1.2", 1.1),
            ("1.12e3", 1120.0),
            ("1e-1", 0.1),
            ("1e", 1.0),
            ("1e+", 1.0),
            ("-INFINITY", f64::NEG_INFINITY),
            ("0x1F", 31.0),
            ("-0x.8", -0.5),
            ("0xg", 0.0),
        ] {
            assert_eq!(parse_number(text), Some(expected), "{text}");
        }
        assert!(parse_number("nan").is_some_and(f64::is_nan));
        for text in ["", " ", ".", "-", "é", "e5", "{a}", "- 1"] {
            assert_eq!(parse_number(text), None, "{text}");
        }
    }
}
