use std::collections::HashMap;

use crate::arithmetic;
use crate::ast::Ast;
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::operators::AssignmentOperator;
use crate::section::Section;
use crate::variables::IsBuiltin;
use crate::{IssueKind, Program, issue::IssueTracker};

/// Builtin functions that don't modify anything, don't read the memory, and always return the same value
const PURE_FUNCTIONS: [&str; 18] = [
    "abs", "acos", "asin", "atan", "atan2", "ceil", "cos", "exp", "floor", "invsqrt", "log",
    "log10", "max", "min", "sign", "sin", "sqrt", "tan",
];

/// Lowercase name to value, for the variables that are known at this point of the code
type Constants = HashMap<String, f64>;

/// `base[index]`, as a sum
struct Address<'a> {
    constant: f64,
    /// Whether `constant` is only made of integers. Otherwise, it depends on the order of the additions.
    is_exact: bool,
    others: Vec<&'a LocatedAst>,
}

/// A write that was not followed by a read of the memory so far
struct Write<'a> {
    address: Address<'a>,
    lhs: &'a LocatedAst,
}

/// Report memory that is written, then written again at the same address before anything could read it.
///
/// Only looks at consecutive statements that are simple enough to be sure of it. Everything else is assumed to read the memory.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    if issues.has(&IssueKind::ParseError) {
        // The statements that couldn't be parsed are not in the AST, and they may read the memory
        return;
    }
    for section in program.sections.values() {
        for root in section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref()) {
            let mut finder = Finder {
                program,
                section,
                issues,
            };
            finder.nested_code(root, &Constants::new());
        }
    }
}

struct Finder<'a> {
    program: &'a Program,
    section: &'a Section,
    issues: &'a mut IssueTracker,
}

impl Finder<'_> {
    fn statements(&mut self, statements: &[LocatedAst], mut constants: Constants) {
        let mut writes: Vec<Write> = Vec::new();
        for statement in statements {
            if let Ast::Assignment { operator, lhs, rhs } = &statement.ast
                && self.is_simple(rhs)
            {
                let is_plain = *operator == AssignmentOperator::Assign;
                if let Some(name) = lhs.ast.identifier() {
                    writes.retain(|write| !write.address.depends_on(name.as_str()));
                    let value = literal_or_constant(rhs, &constants).filter(|_| is_plain);
                    forget(&mut constants, name.as_str());
                    // Sliders and builtins can be modified by REAPER
                    if let Some(value) = value
                        && self.is_plain_variable(name.as_str())
                    {
                        constants.insert(name.as_str().to_ascii_lowercase(), value);
                    }
                    continue;
                }
                if let Some(address) = self.address(lhs, &constants) {
                    if !is_plain {
                        // `+=` reads this address, and maybe the one of another write
                        writes.clear();
                    }
                    if let Some(index) = writes.iter().position(|write| write.address == address) {
                        let previous = writes.remove(index);
                        self.report(lhs, previous.lhs);
                    }
                    writes.push(Write { address, lhs });
                    continue;
                }
            }
            writes.clear();
            self.forget_modified(statement, &mut constants);
            self.nested_code(statement, &constants);
        }
    }

    /// `constants` must be the ones that are not modified by `node`
    fn nested_code(&mut self, node: &LocatedAst, constants: &Constants) {
        match &node.ast {
            Ast::Program(inner) => self.nested_code(inner, constants),
            Ast::Compound { expressions, .. } => self.statements(expressions, constants.clone()),
            Ast::If { yes, no, .. } => {
                for branch in [yes, no].into_iter().flatten() {
                    self.nested_code(branch, constants);
                }
            }
            Ast::Loop { body, .. } => self.nested_code(body, constants),
            Ast::While { condition, body } => {
                for code in [condition, body].into_iter().flatten() {
                    self.nested_code(code, constants);
                }
            }
            Ast::Fun { body, args, .. } => {
                let is_ref = |arg: &LocatedAst| {
                    matches!(&arg.ast, Ast::Arg { identifier, .. }
                        if matches!(identifier.ast, Ast::Identifier { is_ref: true, .. }))
                };
                // Two names could be the same variable
                if !args.iter().flatten().any(is_ref) {
                    self.nested_code(body, &Constants::new());
                }
            }
            _ => (),
        }
    }

    fn report(&mut self, lhs: &LocatedAst, previous: &LocatedAst) {
        let line = previous.location.to_printable().shown_line_col.start_line + 1;
        self.issues.add(
            IssueKind::OverwrittenMemoryWrite,
            &lhs.location,
            format!("This is the same address as in the assignment at line {line}, whose value is overwritten before being read."),
        );
    }

    /// `None` if `node` is not a memory access, or if it's not simple enough
    fn address<'b>(&self, node: &'b LocatedAst, constants: &Constants) -> Option<Address<'b>> {
        let Ast::MemoryAccess { rvalue, index } = &node.ast else {
            return None;
        };
        let mut address = Address {
            constant: 0.0,
            is_exact: true,
            others: Vec::new(),
        };
        for part in std::iter::once(rvalue).chain(index) {
            let is_known = |node: &LocatedAst| {
                node.ast
                    .identifier()
                    .is_none_or(|name| self.is_plain_variable(name.as_str()))
            };
            if !self.is_simple(part) || !AstWalk::new(part).all(is_known) {
                return None;
            }
            address.add(part, constants);
        }
        // The address is truncated, so be careful with rounding errors
        address.is_exact.then_some(address)
    }

    /// Excludes sliders, builtins, `gmem` and `_global.*`, that can be modified or read by something else
    fn is_plain_variable(&self, name: &str) -> bool {
        !name.eq_ignore_ascii_case("gmem")
            && matches!(
                self.program.scope.is_builtin(name, &self.program.metas),
                IsBuiltin::None
            )
    }

    /// Forgets the variables that may be modified by `node`, wherever it is
    fn forget_modified(&self, node: &LocatedAst, constants: &mut Constants) {
        for node in AstWalk::new(node) {
            match &node.ast {
                Ast::Assignment { lhs, .. } => {
                    for value in lhs.get_return_values() {
                        match &value.ast {
                            Ast::Identifier { value, .. } => forget(constants, value.as_str()),
                            Ast::MemoryAccess { .. } | Ast::StringIdentifier { .. } => (),
                            _ => constants.clear(),
                        }
                    }
                }
                Ast::FunCall { .. } if !self.is_pure_call(node) => constants.clear(),
                _ => (),
            }
        }
    }

    /// Functions of the effect can have the same name as a builtin one, so the name is not enough
    fn is_pure_call(&self, node: &LocatedAst) -> bool {
        let Ast::FunCall { uuid, .. } = &node.ast else {
            return false;
        };
        self.section
            .uuid_to_fun_calls
            .get(uuid)
            .and_then(|call| call.fun.as_ref())
            .is_some_and(|fun| fun.is_builtin && PURE_FUNCTIONS.contains(&fun.name.as_str()))
    }

    /// Whether it's only made of operators, numbers, variables and pure functions
    fn is_simple(&self, node: &LocatedAst) -> bool {
        AstWalk::new(node).all(|node| match &node.ast {
            Ast::FunCall { .. } => self.is_pure_call(node),
            Ast::Compound { expressions, .. } => expressions.len() == 1,
            Ast::Add { .. }
            | Ast::Sub { .. }
            | Ast::Mul { .. }
            | Ast::Div { .. }
            | Ast::Pow { .. }
            | Ast::ModShift { .. }
            | Ast::AndOr { .. }
            | Ast::Cmp { .. }
            | Ast::Unary { .. }
            | Ast::Number(_)
            | Ast::Identifier { .. } => true,
            _ => false,
        })
    }
}

impl<'a> Address<'a> {
    fn add(&mut self, node: &'a LocatedAst, constants: &Constants) {
        if let Some(value) = literal_or_constant(node, constants) {
            self.is_exact &= value.fract() == 0.0;
            self.constant += value;
            return;
        }
        match &node.ast {
            Ast::Add { lhs, rhs } => {
                self.add(lhs, constants);
                self.add(rhs, constants);
            }
            Ast::Compound { expressions, .. } if expressions.len() == 1 => {
                for expression in expressions {
                    self.add(expression, constants);
                }
            }
            _ => self.others.push(node),
        }
    }

    fn depends_on(&self, name: &str) -> bool {
        self.others
            .iter()
            .flat_map(|node| AstWalk::new(node))
            .filter_map(|node| node.ast.identifier())
            .any(|other| may_be_same_variable(other.as_str(), name))
    }
}

impl PartialEq for Address<'_> {
    #[allow(clippy::float_cmp)]
    fn eq(&self, other: &Self) -> bool {
        // In the same order, otherwise the result could be rounded differently
        self.constant == other.constant
            && self.others.len() == other.others.len()
            && self
                .others
                .iter()
                .zip(&other.others)
                .all(|(lhs, rhs)| is_same_code(lhs, rhs))
    }
}

/// `x` and `this.x` can be the same variable, so only compare what's after the last dot.
/// `this` and `this..` can be any variable: in `foo.bar()`, `this` is `foo`.
fn may_be_same_variable(lhs: &str, rhs: &str) -> bool {
    let last = |name: &str| name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    let (lhs, rhs) = (last(lhs), last(rhs));
    let is_any = |name: &str| name.is_empty() || name == "this";
    lhs == rhs || is_any(&lhs) || is_any(&rhs)
}

fn forget(constants: &mut Constants, name: &str) {
    constants.retain(|constant, _| !may_be_same_variable(constant, name));
}

fn literal_or_constant(node: &LocatedAst, constants: &Constants) -> Option<f64> {
    match &node.ast {
        Ast::Identifier { value, .. } => {
            constants.get(&value.as_str().to_ascii_lowercase()).copied()
        }
        _ => arithmetic::literal_value(node),
    }
}

/// Only for nodes that are simple
fn is_same_code(lhs: &LocatedAst, rhs: &LocatedAst) -> bool {
    let mut lhs = AstWalk::new(lhs);
    let mut rhs = AstWalk::new(rhs);
    loop {
        let (lhs, rhs) = match (lhs.next(), rhs.next()) {
            (None, None) => return true,
            (Some(lhs), Some(rhs)) => (&lhs.ast, &rhs.ast),
            _ => return false,
        };
        let is_same = match (lhs, rhs) {
            (Ast::Identifier { value: lhs, .. }, Ast::Identifier { value: rhs, .. })
            | (Ast::Number(lhs), Ast::Number(rhs)) => lhs.eq_ignore_ascii_case(rhs),
            (Ast::ModShift { operator: lhs, .. }, Ast::ModShift { operator: rhs, .. }) => {
                lhs == rhs
            }
            (Ast::AndOr { operator: lhs, .. }, Ast::AndOr { operator: rhs, .. }) => lhs == rhs,
            (Ast::Cmp { operator: lhs, .. }, Ast::Cmp { operator: rhs, .. }) => lhs == rhs,
            (Ast::Unary { operator: lhs, .. }, Ast::Unary { operator: rhs, .. }) => lhs == rhs,
            (
                Ast::FunCall {
                    name: lhs,
                    params: lhs_params,
                    ..
                },
                Ast::FunCall {
                    name: rhs,
                    params: rhs_params,
                    ..
                },
            ) => {
                let count = |params: &Option<Vec<LocatedAst>>| params.as_ref().map_or(0, Vec::len);
                count(lhs_params) == count(rhs_params)
                    && matches!((lhs.ast.identifier(), rhs.ast.identifier()),
                        (Some(lhs), Some(rhs)) if lhs.eq_ignore_ascii_case(rhs))
            }
            _ => std::mem::discriminant(lhs) == std::mem::discriminant(rhs),
        };
        if !is_same {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;

    #[track_caller]
    fn check(code: &str, expected: usize) {
        let (_, issues) = File::lint_with_default_config(&format!("@init\n{code}\n"));
        assert!(!issues.has(&IssueKind::ParseError), "{code}");
        let count = issues.count(&IssueKind::OverwrittenMemoryWrite);
        assert_eq!(count, expected, "{code}");
    }

    #[test]
    fn reported() {
        check("buf[50] = 1; buf[51] = 2; buf[50] = 3;", 1);
        check("buf[i] = 1; buf[i] = 2;", 1);
        check("buf[i + 1] = 1; BUF[1 + i] = 2;", 1);
        check("buf[] = 1; buf[0] = 2;", 1);
        check("buf[0] = 1; x = 2; buf[0] = x;", 1);
        check("buf[0] += 1; buf[0] = 2;", 1);
        check("buf[max(i, 2)] = 1; buf[max(i, 2)] = 2;", 1);
        check("function f(i) (buf[i] = 1; buf[i] = 2;);", 1);
        check("c ? (buf[i] = 1; buf[i] = 2;);", 1);
    }

    #[test]
    fn aliases() {
        check("a = 0; b = 0; a[0] = 1; b[0] = 2;", 1);
        check("a = 100; b = 90; a[i] = 1; b[i + 10] = 2;", 1);
        check("a = 0; b = 0; loop(8, a[0] = 1; b[0] = 1; i += 1;);", 1);
        check("a = 0; b = 0; loop(8, a[0] = 1; b[0] = 1; a += 1;);", 0);
        check("a = 0; b = 1; a[0] = 1; b[0] = 2;", 0);
        check("a[0] = 1; b[0] = 2;", 0);
        check("a = 0; b = 0; f = 1; c ? (b = 9); a[0] = 1; b[0] = 2;", 0);
        check("slider1 = 0; a = 0; slider1[0] = 1; a[0] = 2;", 0);
    }

    #[test]
    fn may_be_read() {
        check("buf[0] = 1; x = buf[0]; buf[0] = 2;", 0);
        check("buf[0] = 1; buf[0] = buf[0] + 1;", 0);
        check("buf[0] = 1; buf[0] += 1;", 0);
        check("buf[0] = 1; other[buf[0]] = 1; buf[0] = 2;", 0);
        check("buf[0] = 1; fft(buf, 16); buf[0] = 2;", 0);
        check("function f() (buf[0]); buf[0] = 1; x = f(); buf[0] = 2;", 0);
        check("buf[0] = 1; c ? x = buf[0]; buf[0] = 2;", 0);
        check("gmem[0] = 1; gmem[0] = 2;", 0);
        check(
            "function min(a, b) (x = buf[0]; a); buf[0] = 1; y = min(1, 2); buf[0] = 2;",
            0,
        );
    }

    #[test]
    fn syntax_error() {
        // The statement that is not parsed reads the memory
        for code in ["x = = buf[0] 1 2;", "x = buf[0] );", "1 = (buf[0];"] {
            let source = format!("@init\nbuf[0] = 1;\n{code}\nbuf[0] = 2;\n");
            let (_, issues) = File::lint_with_default_config(&source);
            assert!(issues.has(&IssueKind::ParseError), "{code}");
            assert!(!issues.has(&IssueKind::OverwrittenMemoryWrite), "{code}");
        }
    }

    #[test]
    fn preprocessor() {
        // Same source, but not the same code
        check(
            "<? n = 0; ?>\n<? printf(\"buf[%d] = 1;\", n += 1); ?>\n<? printf(\"buf[%d] = 1;\", n += 1); ?>",
            0,
        );
    }

    #[test]
    fn different_address() {
        check("buf[i] = 1; i += 1; buf[i] = 2;", 0);
        check("buf[i] = 1; buf[j] = 2;", 0);
        check("buf[0.5 + i + 0.5] = 1; buf[i + 1] = 2;", 0);
        check("buf[i += 1] = 1; buf[i += 1] = 2;", 0);
        check("buf[i - j] = 1; buf[j - i] = 2;", 0);
        check("buf[-i] = 1; buf[!i] = 2;", 0);
        check("buf[rand(10)] = 1; buf[rand(10)] = 2;", 0);
        check("buf[min(a, b)] = 1; buf[max(a, b)] = 2;", 0);
        check(
            "function f() instance(i) (buf[i] = 1; this.i = 2; buf[i] = 2;);",
            0,
        );
        check(
            "function f() (buf[this] = 1; obj = 2; buf[this] = 2;); obj.f();",
            0,
        );
        check("function f() (buf[x] = 1; this.. = 2; buf[x] = 2;);", 0);
        check("function f(a*) (buf[i] = 1; a = 2; buf[i] = 2;);", 0);
    }

    #[test]
    fn may_not_be_overwritten() {
        check("buf[0] = 1; c ? buf[0] = 2;", 0);
        check("c ? buf[0] = 1 : buf[0] = 2;", 0);
        check("loop(n, buf[0] = 1;); buf[0] = 2;", 0);
    }
}
