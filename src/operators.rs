// Operator classification is somewhat unconventional, but it adheres to the original grammar specification.

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CmpOperator {
    /// Represents the `==` operator
    Eq,
    /// Represents the `!=` operator
    Ne,
    /// Represents the `>` operator
    Gt,
    /// Represents the `>=` operator
    Gte,
    /// Represents the `<` operator
    Lt,
    /// Represents the `<=` operator
    Lte,
    /// Represents the `===` operator
    ExactEq,
    /// Represents the `!==` operator
    ExactNe,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum ModShiftOperator {
    /// Represents the `<<` operator
    Left,
    /// Represents the `>>` operator
    Right,
    /// Represents the `%` operator
    Mod,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum LogicalAndOrOperator {
    /// Represents the `&&` operator
    And,
    /// Represents the `||` operator
    Or,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum AndOrOperator {
    /// Represents the `&` operator
    And,
    /// Represents the `|` operator
    Or,
    /// Represents the `~` operator
    Xor,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum UnaryOperator {
    /// Represents the `!` operator
    Not,
    /// Represents the `-` operator
    Neg,
    /// Represents the `+` operator
    Pos,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum AssignmentOperator {
    /// Represents the `=` operator
    Assign,
    /// Represents the `+=` operator
    Add,
    /// Represents the `-=` operator
    Sub,
    /// Represents the `*=` operator
    Mul,
    /// Represents the `/=` operator
    Div,
    /// Represents the `%=` operator
    Mod,
    /// Represents the `|=` operator
    Or,
    /// Represents the `&=` operator
    And,
    /// Represents the `~=` operator
    Xor,
    /// Represents the `^=` operator
    Pow,
}

/// Operators that compute a value from two others, without the ones that write to a variable
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum BinaryOperator {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    ModShift(ModShiftOperator),
    AndOr(AndOrOperator),
    Cmp(CmpOperator),
    LogicalAndOr(LogicalAndOrOperator),
}

impl AssignmentOperator {
    /// Returns `None` for `=`, which doesn't use the previous value
    pub const fn to_binary(&self) -> Option<BinaryOperator> {
        Some(match self {
            Self::Assign => return None,
            Self::Add => BinaryOperator::Add,
            Self::Sub => BinaryOperator::Sub,
            Self::Mul => BinaryOperator::Mul,
            Self::Div => BinaryOperator::Div,
            Self::Pow => BinaryOperator::Pow,
            Self::Mod => BinaryOperator::ModShift(ModShiftOperator::Mod),
            Self::Or => BinaryOperator::AndOr(AndOrOperator::Or),
            Self::And => BinaryOperator::AndOr(AndOrOperator::And),
            Self::Xor => BinaryOperator::AndOr(AndOrOperator::Xor),
        })
    }
}
