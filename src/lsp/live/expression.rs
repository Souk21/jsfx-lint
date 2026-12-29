//! Expressions of the watchlist and the memory view: numbers, variables, `+ - * / ()`, `buf[]` and `gmem[]`. Same as the
//! ones of the memory view of the modified JSFX library, except for `gmem`. They have no side effects, as they are evaluated on every refresh.

use std::io;

use super::CLOSE_FACTOR;

/// The parser is recursive
const MAX_DEPTH: usize = 100;

/// Slots in the memory of an effect: `NSEEL_RAM_BLOCKS * NSEEL_RAM_ITEMSPERBLOCK`
pub const MEMORY_SIZE: u32 = 2048 * 65536;

#[derive(Debug)]
pub enum EvalError {
    /// To show to the user
    Invalid(String),
    /// The effect is running `@gfx`
    Busy,
    Io(io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Space {
    /// Memory of the effect
    Local,
    /// `gmem[]`, which is shared between effects
    Gmem,
}

/// Where the values come from
pub trait Source {
    /// Returns `None` if it doesn't exist
    fn variable(&mut self, name: &str) -> Option<f64>;
    fn memory(&mut self, space: Space, address: u32) -> Result<f64, EvalError>;
}

/// An empty expression is 0
pub fn evaluate(text: &str, source: &mut dyn Source) -> Result<f64, EvalError> {
    if text.trim().is_empty() {
        return Ok(0.0);
    }
    let mut parser = Parser {
        rest: text,
        depth: 0,
        source,
    };
    let value = parser.sum()?;
    if parser.peek().is_some() {
        return Err(parser.syntax_error());
    }
    Ok(value)
}

/// Names of the variables in an expression, or its syntax error
pub fn variables(text: &str) -> Result<Vec<String>, EvalError> {
    struct Names(Vec<String>);
    impl Source for Names {
        fn variable(&mut self, name: &str) -> Option<f64> {
            self.0.push(name.to_string());
            Some(0.0)
        }

        fn memory(&mut self, _: Space, _: u32) -> Result<f64, EvalError> {
            Ok(0.0)
        }
    }
    let mut names = Names(Vec::new());
    // What is parsed doesn't depend on the values
    evaluate(text, &mut names)?;
    Ok(names.0)
}

/// Rounds an address or a length like the official implementation
pub fn to_slot(value: f64) -> Option<u32> {
    let slot = (value + CLOSE_FACTOR).floor();
    // The conversion is exact, as it's a small integer. This is also false for NaN.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (0.0..f64::from(MEMORY_SIZE))
        .contains(&slot)
        .then_some(slot as u32)
}

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
    source: &'a mut dyn Source,
}

impl<'a> Parser<'a> {
    /// Next character that is not whitespace
    fn peek(&mut self) -> Option<char> {
        self.rest = self.rest.trim_start();
        self.rest.chars().next()
    }

    fn skip(&mut self) {
        let mut chars = self.rest.chars();
        chars.next();
        self.rest = chars.as_str();
    }

    fn take_while(&mut self, is_included: impl Fn(char) -> bool) -> &'a str {
        let end = self.rest.find(|char| !is_included(char));
        let (taken, rest) = self
            .rest
            .split_at_checked(end.unwrap_or(self.rest.len()))
            .unwrap_or((self.rest, ""));
        self.rest = rest;
        taken
    }

    fn syntax_error(&mut self) -> EvalError {
        EvalError::Invalid(match self.peek() {
            Some(char) => format!("Unexpected \"{char}\""),
            None => "The expression is incomplete".to_string(),
        })
    }

    fn expect(&mut self, char: char) -> Result<(), EvalError> {
        if self.peek() == Some(char) {
            self.skip();
            Ok(())
        } else {
            Err(EvalError::Invalid(format!("Missing \"{char}\"")))
        }
    }

    fn sum(&mut self) -> Result<f64, EvalError> {
        let mut value = self.product()?;
        while let Some(operator @ ('+' | '-')) = self.peek() {
            self.skip();
            let right = self.product()?;
            value += if operator == '+' { right } else { -right };
        }
        Ok(value)
    }

    fn product(&mut self) -> Result<f64, EvalError> {
        let mut value = self.value()?;
        while let Some(operator @ ('*' | '/')) = self.peek() {
            self.skip();
            let right = self.value()?;
            if operator == '*' {
                value *= right;
            } else {
                value = if right == 0.0 { 0.0 } else { value / right };
            }
        }
        Ok(value)
    }

    fn value(&mut self) -> Result<f64, EvalError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(EvalError::Invalid("The expression is too long".to_string()));
        }
        let value = match self.peek() {
            Some(sign @ ('+' | '-')) => {
                self.skip();
                let value = self.value()?;
                // `-a[0]` is `-(a[0])`, so there is nothing left to index
                if sign == '-' { -value } else { value }
            }
            _ => {
                let value = self.operand()?;
                self.index(value)?
            }
        };
        self.depth -= 1;
        Ok(value)
    }

    fn operand(&mut self) -> Result<f64, EvalError> {
        match self.peek() {
            Some('(') => {
                self.skip();
                let value = self.sum()?;
                self.expect(')')?;
                Ok(value)
            }
            Some('0'..='9' | '.' | '$') => self.number(),
            Some(char) if char.is_ascii_alphabetic() || char == '_' => {
                let name = self
                    .take_while(|char| char.is_ascii_alphanumeric() || matches!(char, '_' | '.'));
                if name.eq_ignore_ascii_case("gmem") {
                    // Not a variable, so it has no address
                    if self.peek() != Some('[') {
                        let message = "gmem must be followed by [], e.g. gmem[0]";
                        return Err(EvalError::Invalid(message.to_string()));
                    }
                    return self.element(Space::Gmem, 0.0);
                }
                let value = self.source.variable(name);
                value.ok_or_else(|| EvalError::Invalid(format!("Unknown variable \"{name}\"")))
            }
            _ => Err(self.syntax_error()),
        }
    }

    fn number(&mut self) -> Result<f64, EvalError> {
        let is_hex = |prefix: &&str| {
            let start = self.rest.get(..prefix.len());
            start.is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if let Some(prefix) = ["0x", "$x"].iter().find(|prefix| is_hex(prefix)) {
            self.rest = self.rest.get(prefix.len()..).unwrap_or_default();
            let digits = self.take_while(|char| char.is_ascii_hexdigit());
            let number = u32::from_str_radix(digits, 16).map(f64::from);
            return number.map_err(|_| EvalError::Invalid("Invalid hexadecimal number".into()));
        }
        if self.rest.starts_with('$') {
            return Err(self.syntax_error());
        }
        let text = self.take_while(|char| char.is_ascii_digit() || char == '.');
        let number = text.parse();
        number.map_err(|_| EvalError::Invalid(format!("Invalid number \"{text}\"")))
    }

    /// Reads the memory for each `[]` after a value
    fn index(&mut self, mut value: f64) -> Result<f64, EvalError> {
        while self.peek() == Some('[') {
            value = self.element(Space::Local, value)?;
        }
        Ok(value)
    }

    /// Reads the memory at the `[]` that is next, relative to `address`
    fn element(&mut self, space: Space, mut address: f64) -> Result<f64, EvalError> {
        self.expect('[')?;
        if self.peek() != Some(']') {
            address += self.sum()?;
        }
        self.expect(']')?;
        match to_slot(address) {
            Some(address) => self.source.memory(space, address),
            None => Ok(0.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each address contains its double, or its opposite in `gmem`
    struct Effect;

    impl Source for Effect {
        fn variable(&mut self, name: &str) -> Option<f64> {
            match name {
                "buf" => Some(100.0),
                "obj.a_1" => Some(2.5),
                "nan" => Some(f64::NAN),
                _ => None,
            }
        }

        fn memory(&mut self, space: Space, address: u32) -> Result<f64, EvalError> {
            Ok(match space {
                Space::Local => f64::from(address) * 2.0,
                Space::Gmem => -f64::from(address),
            })
        }
    }

    fn eval(text: &str) -> Result<f64, String> {
        evaluate(text, &mut Effect).map_err(|error| match error {
            EvalError::Invalid(message) => message,
            error => panic!("{error:?}"),
        })
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn values() {
        for (text, expected) in [
            ("", 0.0),
            (" 12 ", 12.0),
            (".5", 0.5),
            ("0x1F+$xa", 41.0),
            ("1 + 2*3 - 8/4", 5.0),
            ("10-2-3", 5.0),
            ("(1+2)*3", 9.0),
            ("2*-3", -6.0),
            ("1/0", 0.0),
            ("buf+obj.a_1", 102.5),
            ("buf[]", 200.0),
            ("buf[3]", 206.0),
            ("buf[1][2]", 408.0),
            ("buf[buf[0]]", 600.0),
            ("-buf[1]", -202.0),
            ("(buf+1)[1]", 204.0),
            // Rounded like an address
            ("(buf-0.000001)[]", 200.0),
            ("(0-5)[0]", 0.0),
            ("nan[0]", 0.0),
            ("gmem[3]", -3.0),
            ("GMEM [ buf[1] ] + 1", -201.0),
            ("gmem[]", 0.0),
            // Only the first index is in `gmem`
            ("(0-gmem[3])[1]", 8.0),
            ("gmem[0][1]", 2.0),
        ] {
            assert_eq!(eval(text), Ok(expected), "{text}");
        }
    }

    #[test]
    fn errors() {
        for (text, expected) in [
            ("missing", "Unknown variable \"missing\""),
            ("gmem", "gmem must be followed by [], e.g. gmem[0]"),
            ("gmem+1", "gmem must be followed by [], e.g. gmem[0]"),
            ("gmem[", "The expression is incomplete"),
            ("1 2", "Unexpected \"2\""),
            ("buf[", "The expression is incomplete"),
            ("buf[1", "Missing \"]\""),
            ("(1", "Missing \")\""),
            ("1+", "The expression is incomplete"),
            ("buf = 1", "Unexpected \"=\""),
            ("é", "Unexpected \"é\""),
            ("1.2.3", "Invalid number \"1.2.3\""),
            ("0xé", "Invalid hexadecimal number"),
            ("$é", "Unexpected \"$\""),
        ] {
            assert_eq!(eval(text), Err(expected.to_string()), "{text}");
        }
        for text in ["(", "-", "1[", "a[", "gmem["] {
            assert!(eval(&text.repeat(100_000)).is_err());
        }
        // Not recursive
        assert_eq!(eval(&"1+1-".repeat(100_000)), eval("+"));
    }

    #[test]
    fn names_of_variables() {
        let names = variables("(a+b.c)[d[0x1F]]/e").unwrap();
        assert_eq!(names, ["a", "b.c", "d", "e"]);
        assert!(variables("a+").is_err());
    }
}
