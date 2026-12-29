//! Accesses of variables, and the values that are known.
//!
//! The code of each function is analyzed once (`walker.rs`), and only keeps its own accesses. For the global variables that
//! are accessed by a called function, there is one result per function and namespaces, as in the official implementation
//! (`derivedCopies`). See `through_call.rs`.

use std::rc::Rc;

use uuid::Uuid;

use crate::access::state::Known;
use crate::access::var_kind::VarKind;
use crate::names::RelativeName;
use crate::value::Value;
use crate::{ast::Ast, location::Location, operators::BinaryOperator, rcsubstring::RcSubString};

mod info;
mod origin;
pub mod state;
mod tests;
pub mod through_call;
pub mod var_kind;
pub mod walker;

/// Access in the global scope
#[derive(Debug)]
pub struct TopLevel {
    pub origin: Origin,
    pub info: Info,
    pub section: &'static str,
}

/// Access in the code of a function, or in top-level code
#[derive(Debug, Clone)]
pub struct Access {
    pub info: Info,
    pub var_kind: VarKind,
    /// `None` if it doesn't exist outside of the function
    pub name: Option<Rc<RelativeName>>,
    pub uuid: Uuid,
    pub origin: Origin,
    /// Whether it's done by a called function, through `this` or a parameter. The location is the one of the call.
    pub is_through_call: bool,
}

#[derive(Debug, Clone)]
pub struct Info {
    pub accessed_as: RcSubString,
    pub location: Location,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Read,
    Write { value: Value, potential: bool },
    PassedByRef,
}

/// Origin of the access.
/// Example:
/// ```text
/// function foo() (
///     // Access `this.in` (uuid: A)
///     this.in = 10;
/// );
/// function bar() (
///     // Access `hello.in` (uuid: B) (origin: A)
///     hello.foo();
/// );
/// bar();
/// ```
#[derive(Debug, Clone)]
pub enum Origin {
    Global,
    This(Uuid),
    Instance(Uuid),
    Ref(Uuid),
}

#[derive(Debug, Clone)]
pub enum ReturnKind {
    Named(RcSubString),
    Value(Known),
}

#[derive(Debug, Clone)]
pub struct Return {
    pub location: Location,
    /// eg. when returning `c > d ? a : b` both a and b are potential
    pub potential: bool,
    pub kind: ReturnKind,
}

impl Kind {
    /// Same access, in code that may not run
    pub fn into_potential(self) -> Self {
        match self {
            Self::Write { value, .. } => Self::Write {
                value,
                potential: true,
            },
            other => other,
        }
    }
}

pub fn get_op_result(ast: &Ast, lhs: Value, rhs: Value) -> Value {
    let operator = match ast {
        Ast::Add { .. } => BinaryOperator::Add,
        Ast::Sub { .. } => BinaryOperator::Sub,
        Ast::Div { .. } => BinaryOperator::Div,
        Ast::Mul { .. } => BinaryOperator::Mul,
        Ast::Pow { .. } => BinaryOperator::Pow,
        Ast::ModShift { operator, .. } => BinaryOperator::ModShift(operator.clone()),
        Ast::AndOr { operator, .. } => BinaryOperator::AndOr(operator.clone()),
        Ast::Cmp { operator, .. } => BinaryOperator::Cmp(operator.clone()),
        _ => return Value::Unknown,
    };
    Value::binary(&operator, lhs, rhs)
}
