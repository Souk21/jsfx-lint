use std::rc::Rc;

use crate::arithmetic;
use crate::location::{Location, LocationId};
use crate::operators::{BinaryOperator, UnaryOperator};
use crate::rcsubstring::RcSubString;

/// Expressions with more operands and operators than this are `Unknown`, as they are analyzed recursively
const MAX_EXPRESSION_SIZE: usize = 100;

#[derive(Debug, Clone)]
pub enum Value {
    Number(f64),
    /// String literal, as written in the source (i.e. with its escape sequences)
    String(Rc<str>),
    /// Depends on variables that are not written before, in the code that was analyzed (e.g. they're set in another section).
    /// See `constants.rs`.
    Expression(Rc<Expression>),
    Unknown,
}

#[derive(Debug, PartialEq)]
pub struct Expression {
    size: usize,
    kind: ExpressionKind,
}

#[derive(Debug, PartialEq)]
enum ExpressionKind {
    Variable(VariableRead),
    Unary(UnaryOperator, Value),
    Binary(BinaryOperator, Value, Value),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableRead {
    pub name: RcSubString,
    /// Location of the read access of the variable
    pub location: LocationId,
    /// Whether the name is known to be the one of a global variable. Otherwise, it depends on the function it's in.
    is_global: bool,
}

impl Value {
    pub fn variable(name: &RcSubString, location: &Location) -> Self {
        Self::expression(
            1,
            ExpressionKind::Variable(VariableRead {
                name: name.clone(),
                location: location.id(),
                is_global: false,
            }),
        )
    }

    pub fn unary(operator: &UnaryOperator, operand: Self) -> Self {
        match operand {
            Self::Number(value) => Self::Number(arithmetic::unary(operator, value)),
            Self::Expression(_) => Self::expression(
                operand.size().saturating_add(1),
                ExpressionKind::Unary(operator.clone(), operand),
            ),
            // The number that identifies a string is not known
            Self::String(_) | Self::Unknown => Self::Unknown,
        }
    }

    pub fn binary(operator: &BinaryOperator, lhs: Self, rhs: Self) -> Self {
        match (lhs, rhs) {
            (Self::Number(lhs), Self::Number(rhs)) => arithmetic::binary(operator, lhs, rhs).into(),
            (Self::String(_) | Self::Unknown, _) | (_, Self::String(_) | Self::Unknown) => {
                Self::Unknown
            }
            (lhs, rhs) => Self::expression(
                lhs.size().saturating_add(rhs.size()).saturating_add(1),
                ExpressionKind::Binary(operator.clone(), lhs, rhs),
            ),
        }
    }

    /// Replaces the names that were read in a function. `is_global` returns whether they're the ones of global variables.
    /// The other ones depend on the call, so their value is unknown.
    pub fn resolve_names(&self, is_global: &impl Fn(&RcSubString) -> bool) -> Self {
        self.replace_variables(&|read| {
            if read.is_global {
                Self::expression(1, ExpressionKind::Variable(read.clone()))
            } else if is_global(&read.name) {
                let read = VariableRead {
                    is_global: true,
                    ..read.clone()
                };
                Self::expression(1, ExpressionKind::Variable(read))
            } else {
                Self::Unknown
            }
        })
    }

    /// Computes the value again, with the ones that `replace` returns for its variables
    pub fn replace_variables(&self, replace: &impl Fn(&VariableRead) -> Self) -> Self {
        let Self::Expression(expression) = self else {
            return self.clone();
        };
        match &expression.kind {
            ExpressionKind::Variable(read) => replace(read),
            ExpressionKind::Unary(operator, operand) => {
                Self::unary(operator, operand.replace_variables(replace))
            }
            ExpressionKind::Binary(operator, lhs, rhs) => Self::binary(
                operator,
                lhs.replace_variables(replace),
                rhs.replace_variables(replace),
            ),
        }
    }

    fn expression(size: usize, kind: ExpressionKind) -> Self {
        if size > MAX_EXPRESSION_SIZE {
            return Self::Unknown;
        }
        Self::Expression(Rc::new(Expression { size, kind }))
    }

    fn size(&self) -> usize {
        match self {
            Self::Expression(expression) => expression.size,
            _ => 1,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Number(l0), Self::Number(r0)) => *l0 == *r0,
            (Self::String(l0), Self::String(r0)) => l0 == r0,
            (Self::Expression(l0), Self::Expression(r0)) => l0 == r0,
            _ => false,
        }
    }
}

impl From<Option<f64>> for Value {
    fn from(value: Option<f64>) -> Self {
        value.map_or(Self::Unknown, Self::Number)
    }
}
