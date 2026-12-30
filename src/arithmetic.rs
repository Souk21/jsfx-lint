//! Results of the operators on known values, as computed by EEL2.
//! Functions return `None` if the result is not a finite number, or if it depends on the platform.

use crate::ast::Ast;
use crate::located_ast::LocatedAst;
use crate::operators::{
    AndOrOperator, BinaryOperator, CmpOperator, LogicalAndOrOperator, ModShiftOperator,
    UnaryOperator,
};

/// Numbers closer than this are equal for `==`, and closer than this to 0 are false (`NSEEL_CLOSEFACTOR` in EEL2)
const CLOSE_FACTOR: f64 = 0.00001;

/// 2^53. Bigger integers can't all be represented by a `f64`.
const MAX_INTEGER: f64 = 9_007_199_254_740_992.0;

/// Returns `None` for the syntaxes that are not worth supporting (`$'c'` and `$~8`)
pub fn parse_number(number: &str) -> Option<f64> {
    let lower = number.to_ascii_lowercase();
    match lower.as_str() {
        "$pi" => return Some(std::f64::consts::PI),
        "$e" => return Some(std::f64::consts::E),
        "$phi" => return Some(std::f64::consts::GOLDEN_RATIO),
        _ => (),
    }
    if let Some(hex) = lower
        .strip_prefix("0x")
        .or_else(|| lower.strip_prefix("$x"))
    {
        return u32::from_str_radix(hex, 16).ok().map(f64::from);
    }
    lower.parse().ok().filter(|value: &f64| value.is_finite())
}

/// `literal` is the source between the quotes, e.g. `ab` or `\n`.
/// Returns `None` if it's longer than 4 bytes, which is an error in EEL2.
pub fn parse_char_literal(literal: &str) -> Option<f64> {
    let mut value: u32 = 0;
    let mut len = 0;
    let mut bytes = literal.bytes().peekable();
    while let Some(byte) = bytes.next() {
        // Same escape sequences as `nseel_filter_escaped_string` in EEL2
        let escaped = if byte == b'\\' {
            bytes.peek().copied()
        } else {
            None
        };
        let byte = match escaped {
            None => byte,
            Some(digit @ (b'0'..=b'9' | b'x' | b'X')) => {
                let radix: u8 = if digit.is_ascii_digit() { 8 } else { 16 };
                if radix == 16 {
                    bytes.next();
                }
                let mut code: u8 = 0;
                while let Some(digit) = bytes
                    .peek()
                    .and_then(|byte| char::from(*byte).to_digit(radix.into()))
                    .and_then(|digit| u8::try_from(digit).ok())
                {
                    code = code.wrapping_mul(radix).wrapping_add(digit);
                    bytes.next();
                }
                code
            }
            Some(escaped) => {
                bytes.next();
                match escaped {
                    b'r' | b'R' => b'\r',
                    b'n' | b'N' => b'\n',
                    b't' | b'T' => b'\t',
                    b'b' | b'B' => 8,
                    _ => escaped,
                }
            }
        };
        len += 1;
        value = (value << 8) | u32::from(byte);
    }
    (len <= 4).then_some(f64::from(value))
}

pub fn is_true(value: f64) -> bool {
    value.abs() >= CLOSE_FACTOR
}

pub const fn from_bool(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

pub fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

pub fn unary(operator: &UnaryOperator, value: f64) -> f64 {
    match operator {
        UnaryOperator::Not => from_bool(!is_true(value)),
        UnaryOperator::Neg => -value,
        UnaryOperator::Pos => value,
    }
}

pub fn logical_and_or(operator: &LogicalAndOrOperator, lhs: f64, rhs: f64) -> f64 {
    from_bool(match operator {
        LogicalAndOrOperator::And => is_true(lhs) && is_true(rhs),
        LogicalAndOrOperator::Or => is_true(lhs) || is_true(rhs),
    })
}

#[allow(clippy::float_cmp)]
pub fn compare(operator: &CmpOperator, lhs: f64, rhs: f64) -> f64 {
    from_bool(match operator {
        CmpOperator::Eq => (lhs - rhs).abs() < CLOSE_FACTOR,
        CmpOperator::Ne => (lhs - rhs).abs() >= CLOSE_FACTOR,
        CmpOperator::ExactEq => lhs == rhs,
        CmpOperator::ExactNe => lhs != rhs,
        CmpOperator::Gt => lhs > rhs,
        CmpOperator::Gte => lhs >= rhs,
        CmpOperator::Lt => lhs < rhs,
        CmpOperator::Lte => lhs <= rhs,
    })
}

/// Operands are truncated to 32-bit integers
pub fn mod_shift(operator: &ModShiftOperator, lhs: f64, rhs: f64) -> Option<f64> {
    let (lhs, rhs) = (to_i32(lhs)?, to_i32(rhs)?);
    match operator {
        // The sign of both operands is ignored
        ModShiftOperator::Mod => lhs
            .unsigned_abs()
            .checked_rem(rhs.unsigned_abs())
            .map(f64::from),
        ModShiftOperator::Left => lhs.checked_shl(u32::try_from(rhs).ok()?).map(f64::from),
        ModShiftOperator::Right => lhs.checked_shr(u32::try_from(rhs).ok()?).map(f64::from),
    }
}

/// Operands are truncated to 64-bit integers
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn and_or(operator: &AndOrOperator, lhs: f64, rhs: f64) -> Option<f64> {
    if lhs.abs().max(rhs.abs()) > MAX_INTEGER || lhs.is_nan() || rhs.is_nan() {
        return None;
    }
    let (lhs, rhs) = (lhs as i64, rhs as i64);
    Some(match operator {
        AndOrOperator::And => lhs & rhs,
        AndOrOperator::Or => lhs | rhs,
        AndOrOperator::Xor => lhs ^ rhs,
    } as f64)
}

/// Value of an expression made only of numbers, e.g. `2 ^ 3`. Doesn't look at the variables.
pub fn literal_value(node: &LocatedAst) -> Option<f64> {
    let (operator, lhs, rhs) = match &node.ast {
        Ast::Number(number) => return parse_number(number),
        Ast::Compound { expressions, .. } => {
            let [expression] = expressions.as_slice() else {
                return None;
            };
            return literal_value(expression);
        }
        Ast::Unary { operator, operand } => {
            return Some(unary(operator, literal_value(operand)?));
        }
        Ast::Add { lhs, rhs } => (BinaryOperator::Add, lhs, rhs),
        Ast::Sub { lhs, rhs } => (BinaryOperator::Sub, lhs, rhs),
        Ast::Mul { lhs, rhs } => (BinaryOperator::Mul, lhs, rhs),
        Ast::Div { lhs, rhs } => (BinaryOperator::Div, lhs, rhs),
        Ast::Pow { lhs, rhs } => (BinaryOperator::Pow, lhs, rhs),
        Ast::ModShift { operator, lhs, rhs } => {
            (BinaryOperator::ModShift(operator.clone()), lhs, rhs)
        }
        Ast::AndOr { operator, lhs, rhs } => (BinaryOperator::AndOr(operator.clone()), lhs, rhs),
        _ => return None,
    };
    binary(&operator, literal_value(lhs)?, literal_value(rhs)?)
}

pub fn binary(operator: &BinaryOperator, lhs: f64, rhs: f64) -> Option<f64> {
    match operator {
        BinaryOperator::Add => finite(lhs + rhs),
        BinaryOperator::Sub => finite(lhs - rhs),
        BinaryOperator::Mul => finite(lhs * rhs),
        BinaryOperator::Div => finite(lhs / rhs),
        BinaryOperator::Pow => finite(lhs.powf(rhs)),
        BinaryOperator::ModShift(operator) => mod_shift(operator, lhs, rhs),
        BinaryOperator::AndOr(operator) => and_or(operator, lhs, rhs),
        BinaryOperator::Cmp(operator) => Some(compare(operator, lhs, rhs)),
        BinaryOperator::LogicalAndOr(operator) => Some(logical_and_or(operator, lhs, rhs)),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn to_i32(value: f64) -> Option<i32> {
    let truncated = value.trunc();
    (f64::from(i32::MIN)..=f64::from(i32::MAX))
        .contains(&truncated)
        .then_some(truncated as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_operands_are_truncated() {
        assert_eq!(mod_shift(&ModShiftOperator::Mod, 5.9, 2.7), Some(1.0));
        assert_eq!(mod_shift(&ModShiftOperator::Mod, -5.0, 3.0), Some(2.0));
        assert_eq!(and_or(&AndOrOperator::Or, 1.9, 4.9), Some(5.0));
        assert_eq!(and_or(&AndOrOperator::And, -1.0, 6.5), Some(6.0));
        assert_eq!(
            and_or(&AndOrOperator::Or, 4_294_967_296.0, 1.0),
            Some(4_294_967_297.0)
        );
    }

    #[test]
    fn char_literals() {
        for (literal, expected) in [
            ("", Some(0.0)),
            ("a", Some(97.0)),
            ("ab", Some(24930.0)),
            ("\u{e9}", Some(50089.0)),
            ("abcd", Some(1_633_837_924.0)),
            ("abcde", None),
            (r"\n", Some(10.0)),
            (r"\'", Some(39.0)),
            (r"\\", Some(92.0)),
            (r"\101", Some(65.0)),
            (r"\x41b", Some(27.0)),
            (r"\8", Some(56.0)),
            (r"\", Some(92.0)),
        ] {
            assert_eq!(parse_char_literal(literal), expected, "{literal}");
        }
    }

    #[test]
    fn unknown_results() {
        assert_eq!(mod_shift(&ModShiftOperator::Mod, 5.0, 0.9), None);
        assert_eq!(mod_shift(&ModShiftOperator::Left, 1.0, 40.0), None);
        assert_eq!(mod_shift(&ModShiftOperator::Right, 1.0, -1.0), None);
        assert_eq!(mod_shift(&ModShiftOperator::Mod, 1e10, 3.0), None);
        assert_eq!(and_or(&AndOrOperator::Or, f64::NAN, 1.0), None);
        assert_eq!(binary(&BinaryOperator::Div, 1.0, 0.0), None);
    }

    #[test]
    fn tolerance() {
        assert!(!is_true(0.000_001));
        assert_eq!(unary(&UnaryOperator::Not, 0.000_001), 1.0);
        assert_eq!(
            logical_and_or(&LogicalAndOrOperator::And, 1.0, 0.000_001),
            0.0
        );
        assert_eq!(compare(&CmpOperator::Eq, 1.0, 1.000_001), 1.0);
        assert_eq!(
            compare(&CmpOperator::ExactEq, 1.0, 1.0 + f64::EPSILON / 2.0),
            1.0
        );
        assert_eq!(compare(&CmpOperator::ExactEq, 1.0, 1.0 + f64::EPSILON), 0.0);
    }
}
