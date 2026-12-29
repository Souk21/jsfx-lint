use std::rc::Rc;

use uuid::Uuid;

use crate::access::through_call::{Calls, get_accesses_from_user_fun_call};
use crate::access::var_kind::VarKind;
use crate::names::RelativeName;
use crate::value::Value;
use crate::{
    access, arithmetic,
    ast::Ast,
    format_string::specifiers,
    functions::{Fun, FunCall, ParamKind},
    located_ast::LocatedAst,
    location::Location,
    operators::{AssignmentOperator, BinaryOperator, LogicalAndOrOperator, UnaryOperator},
    rcsubstring::RcSubString,
    section::Section,
};

mod info;
mod origin;
mod returns;
mod tests;
mod through_call;
mod undetermined;
pub mod var_kind;

/// Access in the global scope
#[derive(Debug)]
pub struct TopLevel {
    pub origin: Origin,
    pub info: Info,
    pub section: &'static str,
}

/// Access in a function scope
#[derive(Debug)]
pub struct WithinFunction {
    pub info: Info,
    pub var_kind: VarKind,
    /// `None` if it doesn't exist outside of the function
    pub name: Option<ResolvedName>,
    pub uuid: Uuid,
    pub origin: Origin,
}

/// Access that is not yet determined to be a `TopLevel` or a `WithinFunction`
/// Returned by `get_accesses`
#[derive(Debug, Clone)]
pub struct Undetermined {
    pub origin: Origin,
    pub info: Info,
    /// Set if it's already known what `accessed_as` refers to, e.g. because the access is in a called function
    pub name: Option<ResolvedName>,
}

/// Name that can depend on how the function that contains the access is called
#[derive(Debug, Clone)]
pub struct ResolvedName {
    /// Relative to the function that contains the access, or the call that leads to it
    pub relative: Rc<RelativeName>,
    /// Relative to the function that is at the end of `calls`. The full name can only be computed from this one.
    source: Rc<RelativeName>,
    calls: Option<Rc<Calls>>,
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
    Undetermined,
}

#[derive(Debug, Clone)]
pub enum ReturnKind {
    Named(RcSubString),
    Value(Value),
}

#[derive(Debug, Clone)]
pub struct Return {
    pub location: Location,
    /// eg. when returning `c > d ? a : b` both a and b are potential
    pub potential: bool,
    pub kind: ReturnKind,
}

/// Recursively fills `accesses` with `root`'s accesses and returns potential `Return` values/named
pub fn get_accesses(
    root: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
) -> Option<Vec<Return>> {
    match &root.ast {
        Ast::StringIdentifier { value, .. } | Ast::Identifier { value, .. } => Some(vec![Return {
            kind: ReturnKind::Named(value.clone()),
            location: root.location.clone(),
            potential: false,
        }]),
        Ast::If { condition, yes, no } => {
            get_accesses_from_if(condition, accesses, section, yes, no)
        }
        Ast::Compound { expressions, .. } => {
            get_accesses_from_compound(expressions, accesses, section)
        }
        Ast::Assignment { operator, lhs, rhs } => {
            get_accesses_from_assignment(rhs, accesses, section, lhs, operator, root)
        }
        Ast::Add { lhs, rhs }
        | Ast::Sub { lhs, rhs }
        | Ast::Div { lhs, rhs }
        | Ast::Pow { lhs, rhs }
        | Ast::Mul { lhs, rhs }
        | Ast::ModShift { lhs, rhs, .. }
        | Ast::AndOr { lhs, rhs, .. }
        | Ast::Cmp { lhs, rhs, .. } => get_accesses_from_op(rhs, accesses, section, lhs, root),
        Ast::LogicalAndOr { operator, lhs, rhs } => {
            get_accesses_from_logical(operator, lhs, rhs, accesses, section, root)
        }
        Ast::Unary { operand, operator } => {
            get_accesses_from_unary(operand, accesses, section, operator, root)
        }
        Ast::Loop { count, body } => get_accesses_from_loop(count, accesses, section, body),
        Ast::While { condition, body } => {
            get_accesses_from_while(condition, accesses, section, body)
        }
        Ast::MemoryAccess { rvalue, index } => {
            get_accesses_from_mem_access(index, accesses, section, rvalue)
        }
        Ast::FunCall { uuid, params, .. } => {
            get_accesses_from_fun_call(params, accesses, section, uuid, root)
        }
        Ast::Number(num) => get_accesses_from_number(num, root),
        Ast::Program(p) => get_accesses(p, accesses, section),
        Ast::String { .. } => {
            let value = Value::String(root.ast.get_entire_string().into());
            Some(vec![Return::value(value, root)])
        }
        Ast::CharLit(literal) => {
            let value = arithmetic::parse_char_literal(literal).into();
            Some(vec![Return::value(value, root)])
        }
        Ast::Void | Ast::Fun { .. } => None,
        Ast::Arg { .. } | Ast::Unnecessary { .. } | Ast::FunMod { .. } => {
            unexpected!("{root} can't be in an expression");
            None
        }
    }
}

fn get_accesses_from_number(num: &RcSubString, root: &LocatedAst) -> Option<Vec<Return>> {
    let value = arithmetic::parse_number(num)?;
    Some(vec![Return::value(Value::Number(value), root)])
}

fn get_accesses_from_mem_access(
    index: &Option<Box<LocatedAst>>,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    rvalue: &LocatedAst,
) -> Option<Vec<Return>> {
    if let Some(index) = index {
        let ret_i = get_accesses(index, accesses, section);
        fun_returns_to_read_accesses(&ret_i, accesses);
    }
    let ret_r = get_accesses(rvalue, accesses, section);
    fun_returns_to_read_accesses(&ret_r, accesses);
    None
}

fn get_accesses_from_while(
    condition: &Option<Box<LocatedAst>>,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    body: &Option<Box<LocatedAst>>,
) -> Option<Vec<Return>> {
    if let Some(condition) = condition {
        // It can run several times, so values from before the loop are only valid the first time.
        // Collect its accesses separately, so that these values are not used.
        let mut cond_accesses = Vec::new();
        let cond_ret = get_accesses(condition, &mut cond_accesses, section);
        fun_returns_to_read_accesses(&cond_ret, &mut cond_accesses);
        accesses.append(&mut cond_accesses);
    }
    if let Some(body) = body {
        // "while()" used as rvalue always return 0, no need to read body's returns
        // The body may never run
        let start = accesses.len();
        get_accesses(body, accesses, section);
        mark_potential_from(start, accesses);
    }
    None
}

fn get_accesses_from_loop(
    count: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    body: &LocatedAst,
) -> Option<Vec<Return>> {
    let ret_count = get_accesses(count, accesses, section);
    fun_returns_to_read_accesses(&ret_count, accesses);
    // "loop()" used as rvalue always return 1, no need to read body's returns
    // The body may never run
    let start = accesses.len();
    get_accesses(body, accesses, section);
    mark_potential_from(start, accesses);
    None
}

fn get_accesses_from_compound(
    exprs: &Vec<LocatedAst>,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
) -> Option<Vec<Return>> {
    let mut last = None;
    for expr in exprs {
        last = get_accesses(expr, accesses, section);
    }
    last
}

fn get_accesses_from_fun_call(
    params: &Option<Vec<LocatedAst>>,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    uuid: &Uuid,
    root: &LocatedAst,
) -> Option<Vec<Return>> {
    let Some(fun_call) = section.uuid_to_fun_calls.get(uuid) else {
        unexpected!("Function call was not collected");
        return None;
    };
    get_accesses_from_params(params, accesses, section, &fun_call.fun);
    let Some(called_fun) = &fun_call.fun else {
        // Function is unknown, nothing more to do here
        return None;
    };
    if called_fun.is_builtin {
        get_accesses_from_builtin_fun_call(accesses, fun_call, called_fun, root);
    } else {
        get_accesses_from_user_fun_call(fun_call, called_fun, accesses);
    }
    if called_fun.scope.returns.is_empty() {
        return None;
    }
    let returns = called_fun.scope.returns.clone();
    Some(returns)
}

fn get_accesses_from_builtin_fun_call(
    accesses: &mut Vec<Undetermined>,
    fun_call: &Rc<FunCall>,
    called_fun: &Rc<Fun>,
    root: &LocatedAst,
) {
    // The called function is a builtin, its definition was never parsed and no scope exist for it.
    // Consider all ref args written and read.
    for (i, params) in fun_call.params.iter().enumerate() {
        // Also finds the additional params of `...`
        let Some(arg) = called_fun.get_arg(i) else {
            // Too many params
            continue;
        };
        if !arg.is_ref {
            continue;
        }
        for param in params {
            let ParamKind::Identifier { name } = &param.kind else {
                // Not a named param
                continue;
            };
            let name_rc = RcSubString::from_str(name);
            accesses.push(Undetermined {
                origin: Origin::Undetermined,
                info: Info {
                    location: param.location.clone(),
                    accessed_as: name_rc.clone(),
                    kind: Kind::Read,
                },
                name: None,
            });
            accesses.push(Undetermined {
                origin: Origin::Undetermined,
                info: Info {
                    location: param.location.clone(),
                    accessed_as: name_rc,
                    kind: Kind::Write {
                        value: Value::Unknown,
                        potential: false,
                    },
                },
                name: None,
            });
        }
    }

    // Try to register accesses in format strings
    get_accesses_from_format(called_fun, fun_call, accesses, root);
}

/// Accesses of the variables that are named in a format string, e.g. `%{var}d`
fn get_accesses_from_format(
    called_fun: &Rc<Fun>,
    fun_call: &Rc<FunCall>,
    accesses: &mut Vec<Undetermined>,
    root: &LocatedAst,
) {
    // These match any non-empty "%{}" so there could be false positives
    // But for now it's outside the scope of this project to create a precise parser for C style format strings
    // i.e. "%{hello}d" will read hello
    // but "%{hello}" will read hello when it shouldn't
    let (format_index, kind) = match called_fun.name.as_str() {
        "sprintf" => (1, Kind::Read),
        "match" | "matchi" => (
            0,
            // Not all the variables are written if the string doesn't match
            Kind::Write {
                value: Value::Unknown,
                potential: true,
            },
        ),
        _ => return,
    };
    let Some(formats) = fun_call.params.get(format_index) else {
        return;
    };
    for format in formats {
        if let ParamKind::StringValue { value } = &format.kind {
            let names = specifiers(value).into_iter().filter_map(|s| s.variable);
            for name in names.filter(|name| !name.is_empty()) {
                // Note: variables named in a format string are always global (and bypass global() modifiers)
                // Note: `this` won't resolve, but we can still access "instance" variables by calling them by their global name,
                //        but there's no need to mark them as instance/ref because they will always point to the same "object",
                //        and we're only interested in marking instance/ref accesses that access multiple global variables.
                accesses.push(Undetermined {
                    origin: Origin::Global,
                    name: Some(ResolvedName::direct(RelativeName::global(
                        RcSubString::from_str(&name),
                        false,
                    ))),
                    info: Info {
                        accessed_as: RcSubString::from_str(&name),
                        location: root.location.clone(),
                        kind: kind.clone(),
                    },
                });
            }
        }
    }
}

fn get_accesses_from_params(
    params: &Option<Vec<LocatedAst>>,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    fun: &Option<Rc<Fun>>,
) {
    let Some(params) = params else {
        return;
    };
    // We check read and writes of params here
    // For things like `fun(b = a + 1)`
    // That means that even if the associated arg is not read inside the function, we count the param as read
    for (param_idx, param) in params.iter().enumerate() {
        let rets = get_accesses(param, accesses, section);
        let Some(rets) = rets else {
            // No returns
            continue;
        };
        let is_ref = fun
            .as_ref()
            .and_then(|fun| fun.get_arg(param_idx))
            .is_some_and(|arg| arg.is_ref);
        if is_ref {
            // Don't read the ref args here. They will be read only through the ref arg inside the function
            // It's done this way to avoid this situation:
            // Here, if passing `a` to `foo` by ref is considered a read,
            // the linter looks for writes to `a`, can't find any, so it reports an issue.
            // ```
            // function foo(bar*) ( _ = bar.baz; );
            // foo(a); // a is never written
            // ```
            for ret in rets {
                if let Some(passed_by_ref) = ret.to_passed_by_ref() {
                    accesses.push(passed_by_ref);
                }
            }
        } else {
            for ret in rets {
                if let Some(read) = ret.to_read() {
                    accesses.push(read);
                }
            }
        }
    }
}

fn get_accesses_from_unary(
    operand: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    operator: &UnaryOperator,
    root: &LocatedAst,
) -> Option<Vec<Return>> {
    let ret = get_accesses(operand, accesses, section);
    let value = returns_to_value(accesses, &ret);
    fun_returns_to_read_accesses(&ret, accesses);
    Some(vec![Return::value(Value::unary(operator, value), root)])
}

fn get_accesses_from_logical(
    operator: &LogicalAndOrOperator,
    lhs: &LocatedAst,
    rhs: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    root: &LocatedAst,
) -> Option<Vec<Return>> {
    let rets_lhs = get_accesses(lhs, accesses, section);
    let val_lhs = returns_to_value(accesses, &rets_lhs);
    fun_returns_to_read_accesses(&rets_lhs, accesses);

    // `rhs` may never run, depending on `lhs`
    let start = accesses.len();
    let rets_rhs = get_accesses(rhs, accesses, section);
    let val_rhs = returns_to_value(accesses, &rets_rhs);
    fun_returns_to_read_accesses(&rets_rhs, accesses);
    mark_potential_from(start, accesses);

    let operator = BinaryOperator::LogicalAndOr(operator.clone());
    let value = Value::binary(&operator, val_lhs, val_rhs);
    Some(vec![Return::value(value, root)])
}

/// Marks the writes added since `start` as potential
fn mark_potential_from(start: usize, accesses: &mut [Undetermined]) {
    for access in accesses.iter_mut().skip(start) {
        if let Kind::Write { potential, .. } = &mut access.info.kind {
            *potential = true;
        }
    }
}

fn get_accesses_from_op(
    rhs: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    lhs: &LocatedAst,
    root: &LocatedAst,
) -> Option<Vec<Return>> {
    let rets_rhs = get_accesses(rhs, accesses, section);
    let rets_lhs = get_accesses(lhs, accesses, section);

    let val_lhs = returns_to_value(accesses, &rets_lhs);
    let val_rhs = returns_to_value(accesses, &rets_rhs);

    fun_returns_to_read_accesses(&rets_rhs, accesses);
    fun_returns_to_read_accesses(&rets_lhs, accesses);

    let value = get_op_result(&root.ast, val_lhs, val_rhs);
    Some(vec![Return::value(value, root)])
}

fn returns_to_value(accesses: &Vec<Undetermined>, returns: &Option<Vec<Return>>) -> Value {
    returns
        .as_ref()
        .map_or(Value::Unknown, |rets_a| match &rets_a[..] {
            [r] if !r.potential => match &r.kind {
                ReturnKind::Named(name) => {
                    get_value_from_previous_accesses(name, &r.location, accesses)
                }
                ReturnKind::Value(value) => value.clone(),
            },
            _ => Value::Unknown,
        })
}

fn get_accesses_from_assignment(
    rhs: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    lhs: &LocatedAst,
    operator: &AssignmentOperator,
    root: &LocatedAst,
) -> Option<Vec<Return>> {
    let ret_rhs = get_accesses(rhs, accesses, section);
    // Try to find the value in current accesses, but no further
    // (There could still be concurrent writes in @gfx, but we'll ignore that for now)
    //IDEA don't ignore that :)
    let rhs_value = returns_to_value(accesses, &ret_rhs);
    fun_returns_to_read_accesses(&ret_rhs, accesses);
    let ret_lhs = get_accesses(lhs, accesses, section)?;
    for ret in &ret_lhs {
        match &ret.kind {
            ReturnKind::Named(name) => {
                // Assigning to a variable
                let lhs_value = get_value_from_previous_accesses(name, &ret.location, accesses);
                let value = get_assignment_value(operator, lhs_value, rhs_value.clone());

                // Read `lhs` if operator is not "="
                if !matches!(operator, AssignmentOperator::Assign)
                    && let Some(read) = ret.to_read()
                {
                    accesses.push(read);
                }

                if let Some(write) = ret.to_write(value.clone()) {
                    accesses.push(write);
                }
            }
            ReturnKind::Value(value) => {
                // Assigning to a value. Return a value but obviously don't add read/write access for lhs
                // Note: JSFX doesn't allow `1 += 2` but allows `(1) += 2`, hence this
                let value = get_assignment_value(operator, value.clone(), rhs_value);
                return Some(vec![Return {
                    kind: ReturnKind::Value(value),
                    location: root.location.clone(),
                    potential: ret.potential,
                }]);
            }
        }
    }
    Some(ret_lhs)
}

fn get_accesses_from_if(
    condition: &LocatedAst,
    accesses: &mut Vec<Undetermined>,
    section: &Section,
    yes: &Option<Box<LocatedAst>>,
    no: &Option<Box<LocatedAst>>,
) -> Option<Vec<Return>> {
    let cond_rets = get_accesses(condition, accesses, section);
    fun_returns_to_read_accesses(&cond_rets, accesses);
    let mut yes_access = None;
    let mut no_access = None;
    let mut yes_ret = None;
    let mut no_ret = None;
    if let Some(yes) = yes {
        let mut yes_vec = Vec::new();
        yes_ret = get_accesses(yes, &mut yes_vec, section);
        yes_access = Some(yes_vec);
    }
    if let Some(no) = no {
        let mut no_vec = Vec::new();
        no_ret = get_accesses(no, &mut no_vec, section);
        no_access = Some(no_vec);
    }
    let mut all_ret = Vec::new();
    match (yes_ret, no_ret) {
        (Some(yes), None) => {
            for ret in yes {
                all_ret.push(ret.into_potential());
            }
        }
        (None, Some(no)) => {
            for ret in no {
                all_ret.push(ret.into_potential());
            }
        }
        (Some(yes), Some(no)) => {
            // Names are always kept, as both can be read or written
            let first = yes.first().cloned();
            let is_same_value = yes.iter().chain(&no).all(|ret| {
                matches!(ret.kind, ReturnKind::Value(_))
                    && first.as_ref().is_some_and(|first| ret.is_equivalent(first))
            });
            if is_same_value {
                all_ret.extend(first);
            } else {
                all_ret.extend(yes.into_iter().map(Return::into_potential));
                all_ret.extend(no.into_iter().map(Return::into_potential));
            }
        }
        (None, None) => (),
    }
    match (yes_access, no_access) {
        (Some(yes), None) => {
            for acc in yes {
                accesses.push(acc.to_potential());
            }
        }
        (None, Some(no)) => {
            for acc in no {
                accesses.push(acc.to_potential());
            }
        }
        (Some(yes), Some(no)) => {
            for acc in yes {
                accesses.push(acc.to_potential());
            }
            for acc in no {
                accesses.push(acc.to_potential());
            }
        }
        (None, None) => (),
    }
    if all_ret.is_empty() {
        None
    } else {
        Some(all_ret)
    }
}

fn get_assignment_value(operator: &AssignmentOperator, lhs: Value, rhs: Value) -> Value {
    match operator.to_binary() {
        Some(operator) => Value::binary(&operator, lhs, rhs),
        // `=` only needs to know `rhs`
        None => rhs,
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

/// `location` is the one of the read access
fn get_value_from_previous_accesses(
    name: &RcSubString,
    location: &Location,
    accesses: &Vec<Undetermined>,
) -> Value {
    let mut last = None;
    for access in accesses {
        if let Undetermined {
            info:
                Info {
                    accessed_as: access_name,
                    kind: access::Kind::Write { value, potential },
                    ..
                },
            ..
        } = access
            && name.to_lower() == access_name.to_lower()
        {
            last = Some(if *potential { &Value::Unknown } else { value });
        }
    }
    last.cloned()
        .unwrap_or_else(|| Value::variable(name, location))
}

pub fn fun_returns_to_read_accesses(rets: &Option<Vec<Return>>, access: &mut Vec<Undetermined>) {
    if let Some(rets) = rets {
        for r in rets {
            if let Some(read) = r.to_read() {
                access.push(read);
            }
        }
    }
}
