use std::collections::HashMap;

use crate::{
    IssueKind, Program, access,
    access::var_kind::VarKind,
    arithmetic::{self, and_or, compare, from_bool, is_true, mod_shift},
    ast::Ast,
    functions::Fun,
    issue::IssueTracker,
    iterators::ast_walk::AstWalk,
    located_ast::LocatedAst,
    operators::{AssignmentOperator, LogicalAndOrOperator},
    rcsubstring::RcSubString,
    section::Section,
    variables::IsBuiltin,
};

/// Report code that never runs, because a condition is always true or always false.
///
/// Values are only followed inside a section or a function body, in the order the code runs.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for section in program.sections.values() {
        for chunk in &section.chunks {
            let Some(root) = chunk.ast.as_ref() else {
                // Chunk is not parsed
                continue;
            };
            Evaluator::new(program, section, None, issues).eval(root);
            for ast in AstWalk::new(root) {
                let Ast::Fun { body, uuid, .. } = &ast.ast else {
                    continue;
                };
                let Some(fun) = section.uuid_to_fun_defs.get(uuid) else {
                    unexpected!("Function was not collected");
                    continue;
                };
                Evaluator::new(program, section, Some(fun), issues).eval(body);
            }
        }
    }
}

/// Goes through the code in the order it runs, and keeps track of the variables that have a known value
struct Evaluator<'a> {
    program: &'a Program,
    section: &'a Section,
    /// `None` for top level code
    fun: Option<&'a Fun>,
    issues: &'a mut IssueTracker,
    /// Variables with a known value, by lowercase name
    known: HashMap<String, f64>,
    /// Previous value of each variable that was modified, to go back to the state before a branch
    changes: Vec<(String, Option<f64>)>,
}

impl<'a> Evaluator<'a> {
    fn new(
        program: &'a Program,
        section: &'a Section,
        fun: Option<&'a Fun>,
        issues: &'a mut IssueTracker,
    ) -> Self {
        Self {
            program,
            section,
            fun,
            issues,
            known: HashMap::new(),
            changes: Vec::new(),
        }
    }

    /// Returns the value of the expression, if it's always the same
    fn eval(&mut self, root: &LocatedAst) -> Option<f64> {
        match &root.ast {
            Ast::Program(inner) => self.eval(inner),
            Ast::Compound { expressions, .. } => {
                let mut last = None;
                for expression in expressions {
                    last = self.eval(expression);
                }
                last
            }
            Ast::Number(number) => arithmetic::parse_number(number),
            Ast::Identifier { value, .. } => self
                .known
                .get(&value.as_str().to_ascii_lowercase())
                .copied(),
            Ast::If { condition, yes, no } => {
                self.eval_if(condition, yes.as_deref(), no.as_deref())
            }
            Ast::LogicalAndOr { operator, lhs, rhs } => self.eval_logical(operator, lhs, rhs),
            Ast::Assignment { operator, lhs, rhs } => {
                self.eval_assignment(root, operator, lhs, rhs)
            }
            Ast::Add { lhs, rhs } => self.eval_binary(lhs, rhs, |a, b| Some(a + b)),
            Ast::Sub { lhs, rhs } => self.eval_binary(lhs, rhs, |a, b| Some(a - b)),
            Ast::Mul { lhs, rhs } => self.eval_binary(lhs, rhs, |a, b| Some(a * b)),
            Ast::Div { lhs, rhs } => self.eval_binary(lhs, rhs, |a, b| Some(a / b)),
            Ast::Pow { lhs, rhs } => self.eval_binary(lhs, rhs, |a, b| Some(a.powf(b))),
            Ast::ModShift { operator, lhs, rhs } => {
                self.eval_binary(lhs, rhs, |a, b| mod_shift(operator, a, b))
            }
            Ast::AndOr { operator, lhs, rhs } => {
                self.eval_binary(lhs, rhs, |a, b| and_or(operator, a, b))
            }
            Ast::Cmp { operator, lhs, rhs } => {
                self.eval_binary(lhs, rhs, |a, b| Some(compare(operator, a, b)))
            }
            Ast::Unary { operator, operand } => {
                let value = self.eval(operand)?;
                Some(arithmetic::unary(operator, value))
            }
            Ast::MemoryAccess { rvalue, index } => {
                self.eval(rvalue);
                if let Some(index) = index {
                    self.eval(index);
                }
                None
            }
            Ast::FunCall { params, .. } => {
                for param in params.iter().flatten() {
                    self.eval(param);
                }
                self.forget_written_in(root);
                None
            }
            Ast::Loop { count, body } => {
                let count_value = self.eval(count);
                if count_value.is_some_and(|count| count < 1.0) {
                    self.report(body, "the loop count is always less than 1");
                } else {
                    self.eval_repeated(root, &[body]);
                }
                None
            }
            Ast::While { condition, body } => {
                self.eval_while(root, condition.as_deref(), body.as_deref());
                None
            }
            // Function bodies don't run where they are defined
            Ast::Fun { .. }
            | Ast::FunMod { .. }
            | Ast::Arg { .. }
            | Ast::Unnecessary { .. }
            | Ast::StringIdentifier { .. }
            | Ast::String { .. }
            | Ast::CharLit(_)
            | Ast::Void => None,
        }
    }

    fn eval_if(
        &mut self,
        condition: &LocatedAst,
        yes: Option<&LocatedAst>,
        no: Option<&LocatedAst>,
    ) -> Option<f64> {
        if let Some(value) = self.eval(condition) {
            let (taken, skipped, reason) = if is_true(value) {
                (yes, no, "the condition is always true")
            } else {
                (no, yes, "the condition is always false")
            };
            if let Some(skipped) = skipped {
                self.report(skipped, reason);
            }
            return taken.and_then(|taken| self.eval(taken));
        }
        let start = self.changes.len();
        if let Some(yes) = yes {
            self.eval(yes);
        }
        let changed_by_yes = self.rollback(start);
        if let Some(no) = no {
            self.eval(no);
        }
        self.forget_changed_since(start);
        for name in changed_by_yes {
            self.set(name, None);
        }
        None
    }

    fn eval_logical(
        &mut self,
        operator: &LogicalAndOrOperator,
        lhs: &LocatedAst,
        rhs: &LocatedAst,
    ) -> Option<f64> {
        let Some(lhs) = self.eval(lhs).map(is_true) else {
            // `rhs` may not run
            let start = self.changes.len();
            self.eval(rhs);
            self.forget_changed_since(start);
            return None;
        };
        match (operator, lhs) {
            (LogicalAndOrOperator::And, false) => {
                self.report(rhs, "the left side of `&&` is always false");
                Some(0.0)
            }
            (LogicalAndOrOperator::Or, true) => {
                self.report(rhs, "the left side of `||` is always true");
                Some(1.0)
            }
            _ => self.eval(rhs).map(|value| from_bool(is_true(value))),
        }
    }

    fn eval_binary(
        &mut self,
        lhs: &LocatedAst,
        rhs: &LocatedAst,
        compute: impl Fn(f64, f64) -> Option<f64>,
    ) -> Option<f64> {
        let lhs = self.eval(lhs);
        let start = self.changes.len();
        let rhs = self.eval(rhs);
        if self.changes.len() != start {
            // `lhs` may be a variable modified by `rhs`, e.g. `a + (a = 1)`
            return None;
        }
        compute(lhs?, rhs?).filter(|value| value.is_finite())
    }

    fn eval_assignment(
        &mut self,
        root: &LocatedAst,
        operator: &AssignmentOperator,
        lhs: &LocatedAst,
        rhs: &LocatedAst,
    ) -> Option<f64> {
        let Ast::Identifier { value: name, .. } = &lhs.ast else {
            self.eval(lhs);
            self.eval(rhs);
            if !matches!(lhs.ast, Ast::MemoryAccess { .. }) {
                // e.g. `(a ? b : c) = 1`
                self.forget_written_in(root);
            }
            return None;
        };
        let value = match operator.to_binary() {
            Some(operator) => {
                self.eval_binary(lhs, rhs, |a, b| arithmetic::binary(&operator, a, b))
            }
            None => self.eval(rhs),
        };
        let value = value.filter(|_| self.can_be_known(name));
        self.set(name.as_str().to_ascii_lowercase(), value);
        value
    }

    fn eval_while(
        &mut self,
        root: &LocatedAst,
        condition: Option<&LocatedAst>,
        body: Option<&LocatedAst>,
    ) {
        let Some(condition) = condition else {
            return;
        };
        let Some(body) = body else {
            // `while (code)`, which always runs at least once
            self.eval_repeated(root, &[condition]);
            return;
        };
        // The values before the loop are only valid the first time the condition is evaluated. This is enough to know
        // that the body never runs, but don't report anything inside of the condition, as it can run again.
        // Skip conditions that contain other loops, as evaluating each of them twice would be exponential.
        let has_loop = AstWalk::new(condition).any(|ast| matches!(ast.ast, Ast::While { .. }));
        let first_value = if has_loop {
            None
        } else {
            let mut ignored = IssueTracker::new();
            Evaluator {
                program: self.program,
                section: self.section,
                fun: self.fun,
                issues: &mut ignored,
                known: self.known.clone(),
                changes: Vec::new(),
            }
            .eval(condition)
        };
        if first_value.is_some_and(|value| !is_true(value)) {
            self.eval(condition);
            self.report(body, "the condition is always false");
        } else {
            self.eval_repeated(root, &[condition, body]);
        }
    }

    /// Evaluates the parts of a loop, that can run any number of times
    fn eval_repeated(&mut self, root: &LocatedAst, parts: &[&LocatedAst]) {
        self.forget_written_in(root);
        let start = self.changes.len();
        for part in parts {
            self.eval(part);
        }
        self.forget_changed_since(start);
    }

    fn report(&mut self, code: &LocatedAst, reason: &str) {
        self.issues.add(
            IssueKind::UnreachableCode,
            &code.location,
            format!("Unreachable code: {reason}"),
        );
    }

    /// Whether only the code that is being evaluated can modify the variable
    fn can_be_known(&self, name: &RcSubString) -> bool {
        self.fun.map_or_else(
            // Sliders, builtins and `_global.*` can be modified by REAPER or by other effects
            || {
                matches!(
                    self.program.scope.is_builtin(name, &self.program.metas),
                    IsBuiltin::None
                )
            },
            // Others can be aliases of each other, depending on how the function is called
            |fun| {
                matches!(
                    fun.classify_variable(name, false),
                    VarKind::Local | VarKind::Arg { .. }
                )
            },
        )
    }

    fn set(&mut self, name: String, value: Option<f64>) {
        let previous = match value {
            Some(value) => self.known.insert(name.clone(), value),
            None => self.known.remove(&name),
        };
        self.changes.push((name, previous));
    }

    /// Restores the variables modified since `start`, and returns their names
    fn rollback(&mut self, start: usize) -> Vec<String> {
        let mut names = Vec::new();
        while self.changes.len() > start {
            let Some((name, previous)) = self.changes.pop() else {
                break;
            };
            match previous {
                Some(value) => self.known.insert(name.clone(), value),
                None => self.known.remove(&name),
            };
            names.push(name);
        }
        names
    }

    fn forget_changed_since(&mut self, start: usize) {
        for name in self.rollback(start) {
            self.set(name, None);
        }
    }

    fn forget_written_in(&mut self, code: &LocatedAst) {
        if self.known.is_empty() {
            return;
        }
        let mut accesses = Vec::new();
        access::get_accesses(code, &mut accesses, self.section);
        for access in accesses {
            if !access.info.is_read() {
                self.set(access.info.accessed_as.as_str().to_ascii_lowercase(), None);
            }
        }
        let calls_unknown_function = AstWalk::new(code).any(|ast| {
            let Ast::FunCall { uuid, .. } = &ast.ast else {
                return false;
            };
            let call = self.section.uuid_to_fun_calls.get(uuid);
            call.is_none_or(|call| call.fun.is_none())
        });
        if calls_unknown_function {
            // It could modify anything
            let names: Vec<_> = self.known.keys().cloned().collect();
            for name in names {
                self.set(name, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    fn count(source: &str) -> usize {
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::ParseError), "{source}");
        issues.count(&IssueKind::UnreachableCode)
    }

    #[track_caller]
    fn assert_unreachable(code: &str) {
        assert_eq!(count(&format!("@init\n{code}\n")), 1, "{code}");
    }

    #[track_caller]
    fn assert_reachable(code: &str) {
        assert_eq!(count(&format!("@init\n{code}\n")), 0, "{code}");
    }

    #[test]
    fn location() {
        let source = "@init\na = 10 + 2;\na ? (\n  b = 1;\n) : (\n  b = 2;\n);\n";
        let (_, issues) = File::lint_with_default_config(source);
        let issues = issues.into_issues();
        let issue = issues
            .iter()
            .find(|issue| issue.kind == IssueKind::UnreachableCode)
            .unwrap();
        // 0-based
        let line_col = &issue.location.line_col;
        assert!(
            line_col.start_line >= 4 && line_col.end_line <= 6,
            "{line_col:?}"
        );
        assert!(issue.text.contains("always true"));
    }

    #[test]
    fn literal_conditions() {
        assert_unreachable("0 ? (x = 1);");
        assert_unreachable("1 ? (x = 1) : (x = 2);");
        assert_unreachable("0 ? (x = 1) : (x = 2);");
        assert_unreachable("0 && (x = 1);");
        assert_unreachable("1 || (x = 1);");
        assert_unreachable("while (0) (x += 1;);");
        assert_unreachable("loop(0, x += 1);");
        assert_reachable("1 ? (x = 1);");
        assert_reachable("1 && (x = 1);");
        assert_reachable("0 || (x = 1);");
        assert_reachable("while (1) (x += 1;);");
        assert_reachable("loop(1, x += 1);");
        assert_reachable("y ? (x = 1) : (x = 2);");
    }

    #[test]
    fn operators() {
        for condition in [
            "0.000001",
            "!3",
            "1 == 2",
            "1 != 1.000001",
            "1 === 1.000001",
            "3 < 2",
            "7 & 8",
            "4 % 2",
            "1 >> 1",
            "$xF - 15",
            "0x10 - 16",
            "$pi > 4",
            "2 ^ 2 - 4",
            "-1 + 1",
            "1 && 0",
            "0 || 0",
        ] {
            assert_unreachable(&format!("y = {condition}; y ? (x = 1);"));
        }
        // Unknown, so nothing is reported
        for condition in ["1 / 0", "1 % 0", "1 << 40", "$'a'", "'a'", "x[0]", "sin(0)"] {
            assert_reachable(&format!("y = {condition}; y ? (x = 1) : (x = 2);"));
        }
    }

    #[test]
    fn variables() {
        assert_unreachable("a = 1; A += 1; a == 2 ? (x = 1) : (x = 2);");
        assert_unreachable("a = b = 0; a ? (x = 1);");
        assert_reachable("a = 0; a = y; a ? (x = 1);");
        assert_reachable("a = 0; a += y; a ? (x = 1);");
        assert_reachable("a = 0; (y ? a : b) = 1; a ? (x = 1);");
        assert_reachable("a = 1; a - (a = 2) ? (x = 1) : (x = 2);");
    }

    #[test]
    fn branches() {
        assert_reachable("a = 0; y ? (a = 1); a ? (x = 1);");
        assert_reachable("a = 0; y ? (z = 1) : (a = 1); a ? (x = 1);");
        assert_reachable("a = 0; y && (a = 1); a ? (x = 1);");
        // Changes in a branch are not visible in the other
        assert_reachable("a = y; z ? (a = 0) : (a ? (x = 1));");
        assert_unreachable("a = 0; z ? (a = 1) : (a ? (x = 1));");
        // Variables modified only by unreachable code
        assert_unreachable("a = 0; 0 ? (a = 1);");
        assert_eq!(count("@init\na = 0; 0 ? (a = 1); a ? (x = 1);\n"), 2);
        // Only the outermost code is reported
        assert_unreachable("0 ? (0 ? (x = 1));");
    }

    #[test]
    fn loops() {
        assert_reachable("a = 0; loop(3, a ? (x = 1); a = 1);");
        assert_reachable("a = 0; while (a < 3) (a ? (x = 1); a += 1;);");
        assert_reachable("a = 0; while (a ? (x = 1); a += 1; a < 3);");
        assert_reachable("a = 0; loop(y, a = 1); a ? (x = 1);");
        assert_reachable("a = 0; while ((a ? (x = 1); a += 1) < 3) (z = 1;);");
        assert_unreachable("a = 0; loop(3, a ? (x = 1); x += 1);");
        assert_unreachable("a = 3; while (a < 3) (a += 1;);");
    }

    #[test]
    fn calls() {
        assert_reachable("function f() (a = 1); a = 0; f(); a ? (x = 1);");
        assert_reachable("function g() (a = 1); function f() (g()); a = 0; f(); a ? (x = 1);");
        assert_reachable("function f(r*) (r = 1); a = 0; f(a); a ? (x = 1);");
        assert_reachable("function f() (this.b = 1); a.b = 0; a.f(); a.b ? (x = 1);");
        assert_reachable("function f() instance(b) (b = 1); a.b = 0; a.f(); a.b ? (x = 1);");
        assert_reachable("function f() (a = 1); a = 0; loop(2, a ? (x = 1); f());");
        assert_reachable("a = 0; unknown(); a ? (x = 1);");
        assert_reachable("a = 0; atomic_set(a, 1); a ? (x = 1);");
        assert_reachable("a = 0; file_var(0, a); a ? (x = 1);");
        assert_reachable("a = 0; atomic_exch(b, a); a ? (x = 1);");
        assert_reachable("a = 0; stack_pop(a); a ? (x = 1);");
        assert_reachable("a = 0; slider_next_chg(1, a); a ? (x = 1);");
        assert_reachable("a = 0; match(\"%{a}d\", #s); a ? (x = 1);");
        assert_reachable("a = 0; match(\"%4{a}d\", #s); a ? (x = 1);");
        assert_unreachable("a = 0; sin(a); a ? (x = 1);");
        assert_unreachable("a = 0; atomic_get(a); a ? (x = 1);");
        assert_unreachable("function f(v) (v = 1); a = 0; f(a); a ? (x = 1);");
    }

    #[test]
    fn functions() {
        assert_unreachable("function f() local(a) (a = 0; a ? (x = 1)); f();");
        assert_unreachable("function f(a) (a = 0; a ? (x = 1)); f(1);");
        assert_unreachable("function f() (0 ? (x = 1)); f();");
        assert_reachable("function f(a) (a ? (x = 1)); f(0);");
        // Local variables keep their value between calls
        assert_reachable("function f() local(a) (a ? (x = 1); a = 1); f();");
        // `r` could be `g`
        assert_reachable("function f(r*) (g = 0; r = 1; g ? (x = 1)); f(g);");
        // The value at the definition isn't the one at the call
        assert_reachable("a = 0; function f() (a ? (x = 1)); a = y; f();");
    }

    #[test]
    fn modified_from_outside() {
        assert_eq!(
            count("slider1:foo=0<0,1,1>Foo\n@init\nfoo = 0; foo ? (x = 1);\n"),
            0
        );
        assert_reachable("reg01 = 0; reg01 ? (x = 1);");
        assert_reachable("_global.a = 0; _global.a ? (x = 1);");
        // Values are not followed from a section to another
        assert_eq!(count("@init\na = 0;\n@block\na ? (x = 1); a = 1;\n"), 0);
    }

    #[test]
    fn nested_code() {
        // Runs in a thread with the default stack size (2 MiB)
        for (open, close) in [
            ("(", ")"),
            ("-", ""),
            ("1 + ", ""),
            ("sin(", ")"),
            ("y = ", ""),
        ] {
            assert_reachable(&format!("x = {}1{};", open.repeat(230), close.repeat(230)));
        }
        let whiles = format!("{}x{}", "while(".repeat(60), ")".repeat(60));
        assert_reachable(&format!("a = 1; {whiles};"));
        let whiles = format!("{}x{}", "while(".repeat(60), ")(y += 1)".repeat(60));
        assert_reachable(&format!("a = 1; {whiles};"));
    }
}
