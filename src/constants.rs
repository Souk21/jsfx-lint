//! Global variables that always have the same value

use std::collections::{HashMap, HashSet};

use crate::access::{self, TopLevel};
use crate::arithmetic;
use crate::ast::Ast;
use crate::located_ast::LocatedAst;
use crate::location::{Location, LocationId};
use crate::operators::BinaryOperator;
use crate::program::Program;
use crate::value::Value;
use crate::variables::{IsBuiltin, Variable};

/// How many variables can depend on each other, in the worst case (i.e. if they're in the opposite order).
/// This is only to limit the time it takes.
const MAX_PASSES: usize = 100;

pub struct Constant<'a> {
    /// `Value::Number` or `Value::String`
    pub value: Value,
    /// The reads that see this value. A location can be there several times, if its function is called several times.
    pub reads: Vec<&'a TopLevel>,
}

struct Candidate<'a> {
    value: Value,
    reads: Vec<&'a TopLevel>,
    read_locations: HashSet<LocationId>,
}

/// Finds the variables that are never written (always 0), or only written at one place, with a value that is known or that
/// only depends on other constants.
pub fn find(program: &Program) -> Vec<Constant<'_>> {
    let candidates: HashMap<_, _> = program
        .scope
        .variables
        .iter()
        // Sliders, builtins and `_global.*` can be modified by REAPER or by other effects
        .filter(|(name, _)| {
            !name.starts_with('#')
                && matches!(
                    program.scope.is_builtin(name, &program.metas),
                    IsBuiltin::None
                )
        })
        .filter_map(|(name, variable)| {
            let (value, reads) = variable.constant_reads()?;
            let read_locations = reads.iter().map(|read| read.info.location.id()).collect();
            Some((
                name.as_str(),
                Candidate {
                    value,
                    reads,
                    read_locations,
                },
            ))
        })
        .collect();
    let mut resolved: HashMap<&str, Value> = HashMap::new();
    // In the order of the code, so most of the values are found in the first pass
    let names = program.scope.variables.keys().map(String::as_str);
    let mut pending: Vec<_> = names
        .filter_map(|name| Some((name, candidates.get(name)?)))
        .collect();
    // Variables that depend on themselves are never resolved
    for _ in 0..MAX_PASSES {
        let count = pending.len();
        pending.retain(|(name, candidate)| {
            let value = candidate.value.replace_variables(&|read| {
                let name = read.name.to_lower();
                candidates
                    .get(name)
                    .filter(|variable| variable.read_locations.contains(&read.location))
                    .and_then(|_| resolved.get(name))
                    .cloned()
                    .unwrap_or(Value::Unknown)
            });
            let is_resolved = matches!(value, Value::Number(_) | Value::String(_));
            if is_resolved {
                resolved.insert(name, value);
            }
            !is_resolved
        });
        if pending.len() == count {
            break;
        }
    }
    candidates
        .into_iter()
        .filter_map(|(name, candidate)| {
            Some(Constant {
                value: resolved.remove(name)?,
                reads: candidate.reads,
            })
        })
        .collect()
}

/// Computes an expression. `variable` returns the value of the variable that is read at a location.
/// Returns `None` if it's not a number, or if it's not known.
pub fn evaluate(
    expression: &LocatedAst,
    variable: &impl Fn(&Location) -> Option<f64>,
) -> Option<f64> {
    let ast = &expression.ast;
    match ast {
        Ast::Number(number) => arithmetic::parse_number(number),
        Ast::CharLit(literal) => arithmetic::parse_char_literal(literal),
        Ast::Identifier { .. } => variable(&expression.location),
        Ast::Compound { expressions, .. } => evaluate(expressions.last()?, variable),
        Ast::Unary { operator, operand } => {
            Some(arithmetic::unary(operator, evaluate(operand, variable)?))
        }
        Ast::LogicalAndOr { operator, lhs, rhs } => arithmetic::binary(
            &BinaryOperator::LogicalAndOr(operator.clone()),
            evaluate(lhs, variable)?,
            evaluate(rhs, variable)?,
        ),
        Ast::Add { lhs, rhs }
        | Ast::Sub { lhs, rhs }
        | Ast::Mul { lhs, rhs }
        | Ast::Div { lhs, rhs }
        | Ast::Pow { lhs, rhs }
        | Ast::ModShift { lhs, rhs, .. }
        | Ast::AndOr { lhs, rhs, .. }
        | Ast::Cmp { lhs, rhs, .. } => {
            let lhs = Value::Number(evaluate(lhs, variable)?);
            let rhs = Value::Number(evaluate(rhs, variable)?);
            match access::get_op_result(ast, lhs, rhs) {
                Value::Number(value) => Some(value),
                _ => None,
            }
        }
        _ => None,
    }
}

impl Variable {
    /// Returns the value of the variable if it's never written, or only written at one place. It can be a `Value::Expression`.
    /// Also returns the reads that are considered to see this value: all of them, except the ones that run before the write
    /// in @init. The other sections run repeatedly, so they can only see another value the first time.
    fn constant_reads(&self) -> Option<(Value, Vec<&TopLevel>)> {
        let accesses = self.accesses.iter().enumerate();
        let mut writes = accesses.filter(|(_, access)| access.info.is_write());
        let Some((write_idx, write)) = writes.next() else {
            let reads = self.accesses.iter().filter(|access| access.info.is_read());
            return Some((Value::Number(0.0), reads.collect()));
        };
        let value = write.info.constant_written()?;
        let write_location = write.info.location.id();
        // The same place can be written several times, if its function is called several times
        if writes.any(|(_, other)| {
            other.info.location.id() != write_location
                || other.info.constant_written() != Some(value)
        }) {
            return None;
        }
        // Accesses of @init are first
        let sees_write = |idx: usize, read: &TopLevel| read.section != "init" || idx > write_idx;
        let (reads, early_reads): (Vec<_>, Vec<_>) = self
            .accesses
            .iter()
            .enumerate()
            .filter(|(_, access)| access.info.is_read())
            .partition(|(idx, read)| sees_write(*idx, read));
        // A function can be called both before and after the write
        let mut excluded: HashSet<_> = early_reads
            .into_iter()
            .map(|(_, read)| read.info.location.id())
            .collect();
        // e.g. `a` in `b = a = 1` is also read
        excluded.insert(write_location);
        let reads = reads.into_iter().map(|(_, read)| read);
        let reads = reads.filter(|read| !excluded.contains(&read.info.location.id()));
        Some((value.clone(), reads.collect()))
    }
}
