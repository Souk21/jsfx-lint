//! Goes through the code of a function (or through top-level code) in the order it runs, to find its accesses, the values of
//! its variables, and the code that never runs

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use uuid::Uuid;

use super::state::{Key, Known, State};
use super::through_call::{Call, EffectsCache};
use super::{Access, Info, Kind, Origin, Return, ReturnKind, get_op_result};
use crate::access::var_kind::VarKind;
use crate::arithmetic::{self, from_bool, is_true};
use crate::ast::Ast;
use crate::format_string::specifiers;
use crate::functions::{Fun, FunCall, ParamKind};
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::location::Location;
use crate::meta::Meta;
use crate::names::{self, RelativeName, Resolution};
use crate::operators::{AssignmentOperator, BinaryOperator, LogicalAndOrOperator};
use crate::rcsubstring::RcSubString;
use crate::scopes::GlobalScope;
use crate::section::Section;
use crate::value::Value;
use crate::variables::IsBuiltin;

/// What the code can refer to
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub section: &'a Section,
    pub scope: &'a GlobalScope,
    pub metas: &'a [Meta],
    pub effects: &'a EffectsCache,
}

/// Code that never runs
#[derive(Debug)]
pub struct Unreachable {
    pub location: Location,
    pub reason: &'static str,
}

/// Accesses and calls, in the order of the code
#[derive(Debug, Default)]
pub struct Accesses {
    pub accesses: Vec<Access>,
    pub calls: Vec<Call>,
    /// Indices of the arguments whose value, as given by the caller, may be read
    pub used_args: BTreeSet<usize>,
}

/// Result of an expression
#[derive(Default)]
struct Outcome {
    /// What it can return. Empty if it's not known.
    returns: Vec<Return>,
    /// Set if a condition is always true or false, as only one of `returns` is possible
    known: Option<Known>,
}

impl Outcome {
    fn value(known: Known, ast: &LocatedAst) -> Self {
        vec![Return {
            kind: ReturnKind::Value(known),
            location: ast.location.clone(),
            potential: false,
        }]
        .into()
    }
}

impl From<Vec<Return>> for Outcome {
    fn from(returns: Vec<Return>) -> Self {
        Self {
            returns,
            known: None,
        }
    }
}

/// What a name refers to
struct Resolved {
    /// `None` for temporary strings
    key: Option<Key>,
    var_kind: VarKind,
    name: Option<Rc<RelativeName>>,
    /// Whether only the code that is being analyzed can modify the variable
    can_be_certain: bool,
}

pub struct Walker<'a> {
    context: Context<'a>,
    /// `None` for top-level code
    fun: Option<&'a Fun>,
    /// By name, as it's written
    resolved: HashMap<String, Rc<Resolved>>,
    pub(super) found: Accesses,
    pub(super) state: State,
    /// Indices of the arguments that were always overwritten before the current code
    overwritten_args: BTreeSet<usize>,
    unreachable: Vec<Unreachable>,
    /// Whether the current code is already known to never run, or is evaluated in advance. Nothing is reported.
    is_quiet: bool,
    /// Only looking for the variables that are written, wherever it is. Conditions are never certain.
    is_scanning: bool,
}

impl<'a> Walker<'a> {
    pub fn new(context: Context<'a>, fun: Option<&'a Fun>) -> Self {
        Self {
            context,
            fun,
            resolved: HashMap::new(),
            found: Accesses::default(),
            state: State::default(),
            overwritten_args: BTreeSet::new(),
            unreachable: Vec::new(),
            is_quiet: false,
            is_scanning: false,
        }
    }

    pub fn walk_top_level(mut self, root: &LocatedAst) -> (Accesses, Vec<Unreachable>) {
        self.walk(root);
        (self.found, self.unreachable)
    }

    /// Also returns the values that the function returns
    pub fn walk_body(
        mut self,
        body: &LocatedAst,
    ) -> (Accesses, Vec<Unreachable>, Vec<Return>, State) {
        let outcome = self.walk(body);
        // An identifier as the last expression is not a read by itself
        self.read_all(&outcome);
        let returns = outcome
            .returns
            .into_iter()
            .map(|ret| Return {
                // Depends on the call for the rest of the code
                kind: ReturnKind::Value(Known::uncertain(
                    self.resolve_value(self.value_of_return(&ret).value),
                )),
                ..ret
            })
            .collect();
        (self.found, self.unreachable, returns, self.state)
    }

    fn walk(&mut self, root: &LocatedAst) -> Outcome {
        match &root.ast {
            Ast::StringIdentifier { value, .. } | Ast::Identifier { value, .. } => vec![Return {
                kind: ReturnKind::Named(value.clone()),
                location: root.location.clone(),
                potential: false,
            }]
            .into(),
            Ast::Number(number) => match arithmetic::parse_number(number) {
                Some(value) => {
                    let known = Known {
                        value: Value::Number(value),
                        is_certain: true,
                    };
                    Outcome::value(known, root)
                }
                None => Outcome::default(),
            },
            Ast::String { .. } => {
                let value = Value::String(root.ast.get_entire_string().into());
                Outcome::value(Known::uncertain(value), root)
            }
            Ast::CharLit(literal) => {
                let value = arithmetic::parse_char_literal(literal).into();
                Outcome::value(Known::uncertain(value), root)
            }
            Ast::Program(inner) => self.walk(inner),
            Ast::Compound { expressions, .. } => {
                let mut last = Outcome::default();
                for expression in expressions {
                    last = self.walk(expression);
                }
                last
            }
            Ast::If { condition, yes, no } => {
                self.walk_if(condition, yes.as_deref(), no.as_deref())
            }
            Ast::LogicalAndOr { operator, lhs, rhs } => self.walk_logical(root, operator, lhs, rhs),
            Ast::Assignment { operator, lhs, rhs } => {
                self.walk_assignment(root, operator, lhs, rhs)
            }
            Ast::Add { lhs, rhs }
            | Ast::Sub { lhs, rhs }
            | Ast::Div { lhs, rhs }
            | Ast::Pow { lhs, rhs }
            | Ast::Mul { lhs, rhs }
            | Ast::ModShift { lhs, rhs, .. }
            | Ast::AndOr { lhs, rhs, .. }
            | Ast::Cmp { lhs, rhs, .. } => self.walk_binary(root, lhs, rhs),
            Ast::Unary { operator, operand } => {
                let operand = self.walk(operand);
                let Known { value, is_certain } = self.value_of(&operand);
                self.read_all(&operand);
                let value = Value::unary(operator, value);
                Outcome::value(Known { value, is_certain }, root)
            }
            Ast::MemoryAccess { rvalue, index } => {
                let rvalue = self.walk(rvalue);
                self.read_all(&rvalue);
                if let Some(index) = index {
                    let index = self.walk(index);
                    self.read_all(&index);
                }
                Outcome::default()
            }
            Ast::Loop { count, body } => {
                self.walk_loop(count, body);
                // Always returns 1, but this is reported by `loop_as_r_value`
                Outcome::default()
            }
            Ast::While { condition, body } => {
                self.walk_while(condition.as_deref(), body.as_deref());
                Outcome::default()
            }
            Ast::FunCall { uuid, params, .. } => {
                self.walk_call(root, uuid, params.as_deref().unwrap_or_default())
            }
            // Function bodies don't run where they are defined
            Ast::Void | Ast::Fun { .. } => Outcome::default(),
            Ast::Arg { .. } | Ast::Unnecessary { .. } | Ast::FunMod { .. } => {
                unexpected!("{root} can't be in an expression");
                Outcome::default()
            }
        }
    }

    fn walk_if(
        &mut self,
        condition: &LocatedAst,
        yes: Option<&LocatedAst>,
        no: Option<&LocatedAst>,
    ) -> Outcome {
        let is_true = self.walk_condition(condition);
        let start = self.position();
        let (yes, no, known) = if let Some(is_true) = is_true {
            let reason = if is_true {
                "the condition is always true"
            } else {
                "the condition is always false"
            };
            let mut walk_branch = |branch: Option<&LocatedAst>, is_taken: bool| {
                let branch = branch?;
                if is_taken {
                    Some(self.walk(branch))
                } else {
                    Some(self.walk_unreachable(branch, reason))
                }
            };
            let yes = walk_branch(yes, is_true);
            let no = walk_branch(no, !is_true);
            let taken = if is_true { &yes } else { &no };
            let known = taken
                .as_ref()
                .map_or(Known::UNKNOWN, |taken| self.value_of(taken));
            (yes, no, Some(known))
        } else {
            let overwritten_before = self.overwritten_args.clone();
            let branch = self.state.start_branch();
            let yes = yes.map(|yes| self.walk(yes));
            let mut changed = self.state.rollback(branch);
            let overwritten_by_yes =
                std::mem::replace(&mut self.overwritten_args, overwritten_before);
            let branch = self.state.start_branch();
            let no = no.map(|no| self.walk(no));
            changed.append(&mut self.state.rollback(branch));
            self.overwritten_args
                .retain(|arg_index| overwritten_by_yes.contains(arg_index));
            self.state.forget(changed);
            (yes, no, None)
        };
        self.make_potential_from(start);
        let returns = |branch: Option<Outcome>| branch.unwrap_or_default().returns;
        Outcome {
            returns: merge_returns(returns(yes), returns(no)),
            known,
        }
    }

    fn walk_logical(
        &mut self,
        root: &LocatedAst,
        operator: &LogicalAndOrOperator,
        lhs: &LocatedAst,
        rhs: &LocatedAst,
    ) -> Outcome {
        let lhs = self.walk(lhs);
        let lhs_value = self.value_of(&lhs);
        self.read_all(&lhs);
        let start = self.position();
        let short_circuit = match (operator, self.condition(&lhs_value)) {
            (LogicalAndOrOperator::And, Some(false)) => {
                Some("the left side of `&&` is always false")
            }
            (LogicalAndOrOperator::Or, Some(true)) => Some("the left side of `||` is always true"),
            (_, Some(_)) => None,
            (_, None) => {
                // `rhs` may not run
                let overwritten_args = self.overwritten_args.clone();
                let branch = self.state.start_branch();
                let rhs = self.walk(rhs);
                let rhs_value = self.value_of(&rhs);
                self.read_all(&rhs);
                let changed = self.state.rollback(branch);
                self.overwritten_args = overwritten_args;
                self.state.forget(changed);
                self.make_potential_from(start);
                let operator = BinaryOperator::LogicalAndOr(operator.clone());
                let value = Value::binary(&operator, lhs_value.value, rhs_value.value);
                return Outcome::value(Known::uncertain(value), root);
            }
        };
        let known = if let Some(reason) = short_circuit {
            let rhs = self.walk_unreachable(rhs, reason);
            self.read_all(&rhs);
            Known {
                value: Value::Number(from_bool(*operator == LogicalAndOrOperator::Or)),
                is_certain: true,
            }
        } else {
            let rhs = self.walk(rhs);
            let rhs_value = self.value_of(&rhs);
            self.read_all(&rhs);
            let operator = BinaryOperator::LogicalAndOr(operator.clone());
            Known {
                value: Value::binary(&operator, lhs_value.value, rhs_value.value),
                is_certain: rhs_value.is_certain,
            }
        };
        self.make_potential_from(start);
        Outcome::value(known, root)
    }

    fn walk_binary(&mut self, root: &LocatedAst, lhs: &LocatedAst, rhs: &LocatedAst) -> Outcome {
        let lhs = self.walk(lhs);
        let writes = self.state.writes();
        let rhs = self.walk(rhs);
        // `lhs` may be a variable modified by `rhs`, e.g. `a + (a = 1)`
        let is_lhs_certain = self.state.writes() == writes;
        let lhs_value = self.value_of(&lhs);
        let rhs_value = self.value_of(&rhs);
        self.read_all(&lhs);
        self.read_all(&rhs);
        let known = Known {
            is_certain: is_lhs_certain && lhs_value.is_certain && rhs_value.is_certain,
            value: get_op_result(&root.ast, lhs_value.value, rhs_value.value),
        };
        Outcome::value(known, root)
    }

    fn walk_assignment(
        &mut self,
        root: &LocatedAst,
        operator: &AssignmentOperator,
        lhs: &LocatedAst,
        rhs: &LocatedAst,
    ) -> Outcome {
        let is_name = matches!(
            lhs.ast,
            Ast::Identifier { .. } | Ast::StringIdentifier { .. }
        );
        let lhs = self.walk(lhs);
        let writes = self.state.writes();
        let rhs = self.walk(rhs);
        let is_lhs_certain = is_name && self.state.writes() == writes;
        let rhs_value = self.value_of(&rhs);
        self.read_all(&rhs);
        let mut returns = Vec::new();
        for ret in lhs.returns {
            let lhs_value = self.value_of_return(&ret);
            let known = match operator.to_binary() {
                Some(operator) => Known {
                    is_certain: is_lhs_certain && lhs_value.is_certain && rhs_value.is_certain,
                    value: Value::binary(&operator, lhs_value.value, rhs_value.value.clone()),
                },
                // `=` only needs to know `rhs`
                None => rhs_value.clone(),
            };
            match &ret.kind {
                ReturnKind::Named(name) => {
                    if !matches!(operator, AssignmentOperator::Assign) {
                        self.read(name, &ret.location);
                    }
                    self.write(name, &ret.location, known, ret.potential);
                    returns.push(ret);
                }
                ReturnKind::Value(_) => {
                    // Assigning to a value, so nothing is written, except by the other branches: `(a ? 1 : b) = 2`
                    // Note: JSFX doesn't allow `1 += 2` but allows `(1) += 2`, hence this
                    returns.push(Return {
                        kind: ReturnKind::Value(known),
                        location: root.location.clone(),
                        potential: ret.potential,
                    });
                }
            }
        }
        returns.into()
    }

    fn walk_loop(&mut self, count: &LocatedAst, body: &LocatedAst) {
        let count = self.walk(count);
        let count_value = self.value_of(&count);
        self.read_all(&count);
        let start = self.position();
        if !self.is_scanning
            && count_value
                .certain_number()
                .is_some_and(|count| count < 1.0)
        {
            self.walk_unreachable(body, "the loop count is always less than 1");
        } else {
            self.forget_written_in(&[body]);
            let overwritten_args = self.overwritten_args.clone();
            let branch = self.state.start_branch();
            self.walk(body);
            let changed = self.state.rollback(branch);
            self.overwritten_args = overwritten_args;
            self.state.forget(changed);
        }
        // The body may never run
        self.make_potential_from(start);
    }

    fn walk_while(&mut self, condition: Option<&LocatedAst>, body: Option<&LocatedAst>) {
        if let (Some(condition), Some(body)) = (condition, body)
            && self.is_false_at_first(condition)
        {
            self.walk_condition(condition);
            let start = self.position();
            self.walk_unreachable(body, "the condition is always false");
            self.make_potential_from(start);
            return;
        }
        let parts: Vec<_> = condition.into_iter().chain(body).collect();
        self.forget_written_in(&parts);
        // It always runs at least once, and it's the last part to run
        if let Some(condition) = condition {
            self.walk_condition(condition);
        }
        if let Some(body) = body {
            let start = self.position();
            let overwritten_args = self.overwritten_args.clone();
            let branch = self.state.start_branch();
            self.walk(body);
            // The values after the condition are already the ones after any number of iterations
            self.state.rollback(branch);
            self.overwritten_args = overwritten_args;
            self.make_potential_from(start);
        }
    }

    /// The values before a loop are only valid the first time its condition is evaluated. This is enough to know that the body
    /// never runs.
    fn is_false_at_first(&mut self, condition: &LocatedAst) -> bool {
        // Skip conditions that contain other loops, as evaluating each of them twice would be exponential.
        let has_loop = || AstWalk::new(condition).any(|ast| matches!(ast.ast, Ast::While { .. }));
        if self.is_scanning || has_loop() {
            return false;
        }
        let (is_true, _) = self.try_walk(|walker| walker.walk_condition(condition));
        is_true == Some(false)
    }

    /// Forgets the values of the variables that are modified by a loop, as it can run several times
    fn forget_written_in(&mut self, parts: &[&LocatedAst]) {
        if self.is_scanning {
            // The outermost one finds all of them
            return;
        }
        let ((), written) = self.try_walk(|walker| {
            walker.is_scanning = true;
            for part in parts {
                walker.walk(part);
            }
            walker.is_scanning = false;
        });
        self.state.forget(written);
    }

    /// Runs `walk` and cancels all it did, except for the caches. Returns the variables it modified.
    fn try_walk<T>(&mut self, walk: impl FnOnce(&mut Self) -> T) -> (T, Vec<Key>) {
        let (accesses, calls) = self.position();
        let was_quiet = std::mem::replace(&mut self.is_quiet, true);
        let overwritten_args = self.overwritten_args.clone();
        let branch = self.state.start_branch();
        let result = walk(self);
        let written = self.state.rollback(branch);
        self.overwritten_args = overwritten_args;
        self.is_quiet = was_quiet;
        self.found.accesses.truncate(accesses);
        self.found.calls.truncate(calls);
        (result, written)
    }

    /// Keeps the accesses, but not the values
    fn walk_unreachable(&mut self, code: &LocatedAst, reason: &'static str) -> Outcome {
        if !self.is_quiet {
            self.unreachable.push(Unreachable {
                location: code.location.clone(),
                reason,
            });
        }
        // Only the outermost code is reported
        let was_quiet = std::mem::replace(&mut self.is_quiet, true);
        let overwritten_args = self.overwritten_args.clone();
        let branch = self.state.start_branch();
        let outcome = self.walk(code);
        self.state.rollback(branch);
        self.overwritten_args = overwritten_args;
        self.is_quiet = was_quiet;
        outcome
    }

    /// Returns whether it's true, if it's always the case or never
    fn walk_condition(&mut self, condition: &LocatedAst) -> Option<bool> {
        let outcome = self.walk(condition);
        let value = self.value_of(&outcome);
        self.read_all(&outcome);
        self.condition(&value)
    }

    fn condition(&self, value: &Known) -> Option<bool> {
        if self.is_scanning {
            return None;
        }
        value.certain_number().map(is_true)
    }

    fn walk_call(&mut self, root: &LocatedAst, uuid: &Uuid, params: &[LocatedAst]) -> Outcome {
        let context = self.context;
        let Some(call) = context.section.uuid_to_fun_calls.get(uuid) else {
            unexpected!("Function call was not collected");
            return Outcome::default();
        };
        for (param_idx, param) in params.iter().enumerate() {
            self.walk_param(call, param_idx, param);
        }
        let Some(called) = &call.fun else {
            // It could modify anything
            self.state.make_uncertain();
            return Outcome::default();
        };
        if called.is_builtin {
            self.call_builtin(call, called, root);
        } else {
            self.call_function(call, called);
        }
        called.scope.returns.clone().into()
    }

    /// Even if the function doesn't read its parameter, it's read by the call. e.g. `fun(b = a + 1)`
    fn walk_param(&mut self, call: &FunCall, param_idx: usize, param: &LocatedAst) {
        let outcome = self.walk(param);
        let fun = call.fun.as_ref();
        let is_ref = fun
            .and_then(|fun| fun.get_arg(param_idx))
            .is_some_and(|arg| arg.is_ref);
        if !is_ref {
            self.read_all(&outcome);
            return;
        }
        // Don't read the ref args here. They will be read only through the ref arg inside the function
        // It's done this way to avoid this situation:
        // Here, if passing `a` to `foo` by ref is considered a read,
        // the linter looks for writes to `a`, can't find any, so it reports an issue.
        // ```
        // function foo(bar*) ( _ = bar.baz; );
        // foo(a); // a is never written
        // ```
        for ret in &outcome.returns {
            if let ReturnKind::Named(name) = &ret.kind {
                self.add_access(name, &ret.location, Kind::PassedByRef);
            }
        }
    }

    /// The definition of the function is not known. Consider all ref args written and read.
    fn call_builtin(&mut self, call: &FunCall, called: &Fun, root: &LocatedAst) {
        for (i, params) in call.params.iter().enumerate() {
            // Also finds the additional params of `...`
            if !called.get_arg(i).is_some_and(|arg| arg.is_ref) {
                // By value, or too many params
                continue;
            }
            for param in params {
                if let ParamKind::Identifier { name } = &param.kind {
                    self.read(name, &param.location);
                    self.write(name, &param.location, Known::UNKNOWN, false);
                }
            }
        }
        self.call_with_format(call, called, root);
    }

    /// Accesses of the variables that are named in a format string, e.g. `%{var}d`
    fn call_with_format(&mut self, call: &FunCall, called: &Fun, root: &LocatedAst) {
        // These match any non-empty "%{}" so there could be false positives
        // But for now it's outside the scope of this project to create a precise parser for C style format strings
        // i.e. "%{hello}d" will read hello
        // but "%{hello}" will read hello when it shouldn't
        let (format_index, kind) = match called.name.as_str() {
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
        for format in call.params.get(format_index).into_iter().flatten() {
            let ParamKind::StringValue { value } = &format.kind else {
                continue;
            };
            let names = specifiers(value).into_iter().filter_map(|s| s.variable);
            for name in names.filter(|name| !name.is_empty()) {
                // Note: variables named in a format string are always global (and bypass global() modifiers)
                // Note: `this` won't resolve, but we can still access "instance" variables by calling them by their global name,
                //        but there's no need to mark them as instance/ref because they will always point to the same "object",
                //        and we're only interested in marking instance/ref accesses that access multiple global variables.
                let accessed_as = RcSubString::from_str(&name);
                let name = Rc::new(RelativeName::global(accessed_as.clone(), false));
                if matches!(kind, Kind::Write { .. }) {
                    self.state.set(Key::from(&*name), Known::UNKNOWN);
                }
                let info = Info {
                    accessed_as,
                    location: root.location.clone(),
                    kind: kind.clone(),
                };
                self.push(Access::global(info, name, Origin::Global));
            }
        }
    }

    fn call_function(&mut self, call: &FunCall, called: &Rc<Fun>) {
        let context = self.context;
        if !self.is_scanning {
            self.found
                .calls
                .push(Call::new(call, called, self.found.accesses.len()));
        }
        let full_names = context.effects.of_call(call, called);
        super::through_call::apply_writes(call, called, &full_names, &mut self.state);
        if !self.is_scanning {
            super::through_call::add_accesses(call, called, &full_names, &mut self.found.accesses);
        }
    }

    /// Values that depend on a variable that was not modified by the code are `Value::Expression`
    fn value_of(&self, outcome: &Outcome) -> Known {
        if let Some(known) = &outcome.known {
            return known.clone();
        }
        match outcome.returns.as_slice() {
            [ret] if !ret.potential => self.value_of_return(ret),
            _ => Known::UNKNOWN,
        }
    }

    fn value_of_return(&self, ret: &Return) -> Known {
        match &ret.kind {
            ReturnKind::Value(known) => known.clone(),
            ReturnKind::Named(name) => {
                let resolved = self
                    .resolved
                    .get(name.as_str())
                    .cloned()
                    .unwrap_or_else(|| Rc::new(self.find_resolved(name)));
                let Some(key) = &resolved.key else {
                    return Known::UNKNOWN;
                };
                self.state
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| Known::uncertain(Value::variable(name, &ret.location)))
            }
        }
    }

    fn read_all(&mut self, outcome: &Outcome) {
        for ret in &outcome.returns {
            if let ReturnKind::Named(name) = &ret.kind {
                self.read(name, &ret.location);
            }
        }
    }

    fn read(&mut self, name: &RcSubString, location: &Location) {
        self.add_access(name, location, Kind::Read);
    }

    fn write(&mut self, name: &RcSubString, location: &Location, known: Known, potential: bool) {
        let resolved = self.resolve(name);
        let value = self.resolve_value(known.value.clone());
        if let Some(key) = &resolved.key {
            let known = if potential {
                Known::UNKNOWN
            } else {
                Known {
                    is_certain: known.is_certain && resolved.can_be_certain,
                    ..known
                }
            };
            self.state.set(key.clone(), known);
        }
        self.add_access(name, location, Kind::Write { value, potential });
    }

    fn add_access(&mut self, name: &RcSubString, location: &Location, kind: Kind) {
        if self.is_scanning {
            return;
        }
        let resolved = self.resolve(name);
        if let VarKind::Arg { arg_index } = resolved.var_kind {
            match kind {
                Kind::Write {
                    potential: false, ..
                } => {
                    self.overwritten_args.insert(arg_index);
                }
                Kind::Write { .. } => (),
                Kind::Read | Kind::PassedByRef => {
                    if !self.overwritten_args.contains(&arg_index) {
                        self.found.used_args.insert(arg_index);
                    }
                }
            }
        }
        let uuid = Uuid::new_v4();
        let origin = match &resolved.var_kind {
            VarKind::This => Origin::This(uuid),
            VarKind::Instance => Origin::Instance(uuid),
            VarKind::RefArg { .. } => Origin::Ref(uuid),
            _ => Origin::Global,
        };
        self.push(Access {
            info: Info {
                accessed_as: name.clone(),
                location: location.clone(),
                kind,
            },
            var_kind: resolved.var_kind.clone(),
            name: resolved.name.clone(),
            uuid,
            origin,
            is_through_call: false,
        });
    }

    fn push(&mut self, access: Access) {
        if !self.is_scanning {
            self.found.accesses.push(access);
        }
    }

    /// Position in `found`
    const fn position(&self) -> (usize, usize) {
        (self.found.accesses.len(), self.found.calls.len())
    }

    /// Marks the writes added since `start` as potential
    fn make_potential_from(&mut self, start: (usize, usize)) {
        let (accesses, calls) = start;
        for access in self.found.accesses.iter_mut().skip(accesses) {
            if let Kind::Write { potential, .. } = &mut access.info.kind {
                *potential = true;
            }
        }
        for call in self.found.calls.iter_mut().skip(calls) {
            call.potential = true;
        }
    }

    /// Converts a value computed in a function to one that is valid outside of it
    fn resolve_value(&self, value: Value) -> Value {
        match self.fun {
            Some(fun) => fun.resolve_value(&value),
            None => value,
        }
    }

    fn resolve(&mut self, name: &RcSubString) -> Rc<Resolved> {
        if let Some(resolved) = self.resolved.get(name.as_str()) {
            return resolved.clone();
        }
        let resolved = Rc::new(self.find_resolved(name));
        self.resolved.insert(name.to_string(), resolved.clone());
        resolved
    }

    fn find_resolved(&self, name: &RcSubString) -> Resolved {
        if self.fun.is_some() && name.as_str() == "#" {
            return Resolved {
                key: None,
                var_kind: VarKind::TempString,
                name: None,
                can_be_certain: false,
            };
        }
        match names::resolve_variable(name, self.fun) {
            Resolution::Own { declaration } => Resolved {
                key: Some(Key::Own(declaration)),
                var_kind: self
                    .fun
                    .map_or(VarKind::Local, |fun| fun.own_var_kind(declaration)),
                name: None,
                can_be_certain: true,
            },
            Resolution::Relative {
                relative,
                is_accessible,
                ..
            } => Resolved {
                key: Some(Key::from(&relative)),
                var_kind: VarKind::from_relative_name(&relative, is_accessible),
                name: Some(Rc::new(relative)),
                // Sliders, builtins and `_global.*` can be modified by REAPER or by other effects.
                // In functions, names can be aliases of each other, depending on how the function is called.
                can_be_certain: self.fun.is_none()
                    && matches!(
                        self.context.scope.is_builtin(name, self.context.metas),
                        IsBuiltin::None
                    ),
            },
        }
    }
}

/// Returns of a condition
fn merge_returns(yes: Vec<Return>, no: Vec<Return>) -> Vec<Return> {
    if let (Some(first), false) = (yes.first(), no.is_empty())
        && let ReturnKind::Value(Known { value, .. }) = &first.kind
        && yes.iter().chain(&no).all(|ret| {
            ret.potential == first.potential
                && matches!(&ret.kind, ReturnKind::Value(other) if other.value == *value)
        })
    {
        return vec![Return {
            kind: ReturnKind::Value(Known::uncertain(value.clone())),
            ..first.clone()
        }];
    }
    // Names are always kept, as both can be read or written
    let to_potential = |ret| Return {
        potential: true,
        ..ret
    };
    yes.into_iter().chain(no).map(to_potential).collect()
}
