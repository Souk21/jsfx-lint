use std::rc::Rc;

use indexmap::IndexMap;
use uuid::Uuid;

use crate::iterators::ast_walk::AstWalk;
use crate::names::{FoundFunction, FunctionSearch, RelativeName};
use crate::{
    ast::Ast, context::MaybeContext, located_ast::LocatedAst, location::Location,
    rcsubstring::RcSubString, scopes::FunScope, section::Section,
};

mod args;
pub mod context;
mod fun;
mod fun_call;
mod modifiers;
pub mod params;
mod similar;
mod tests;

#[derive(Debug)]
pub enum ParamKind {
    Identifier {
        name: RcSubString,
    },
    StringValue {
        value: String,
    },
    /// Value can be a number, a function call, a compound statement etc.
    OtherValue,
}

#[derive(Debug)]
pub struct Param {
    pub kind: ParamKind,
    pub location: Location,
}

#[derive(Debug)]
pub enum Depth {
    TopLevel,
    Nested {
        /// Parent `FunDef`
        parent_fun: Uuid,
    },
}

#[derive(Debug)]
pub struct FunCall {
    /// Each param `Ast` can have multiple return values, if it contains a conditional.
    /// e.g. `foo(a ? b : c)` first param returns `b` and `c`
    pub params: Vec<Vec<Param>>,
    /// If `fun` is `None`, that means the called function is unknown
    pub fun: Option<Rc<Fun>>,
    /// Prefix at call site, without the dot
    /// e.g. `foo` in `foo.bar()`
    pub prefix: Option<RcSubString>,
    pub uuid: Uuid,
    pub location: Location,
    /// The function call as it appears in the source code. (e.g. `foo.bar()` is accessed as `foo.bar`)
    pub accessed_as: RcSubString,
    pub depth: Depth,
    /// Namespace and name of the called function. Not relevant for builtins.
    pub target: RelativeName,
    /// Each param that is used as a namespace. `None` if it's not one, which is an error if the argument is a ref.
    /// Always empty for builtins.
    pub namespaces: Vec<Option<RelativeName>>,
    /// `false` if the `global()` modifiers don't allow the call
    pub is_accessible: bool,
    /// If the called function is unknown, a similar name that could be called instead
    pub suggestion: Option<String>,
    /// The number of parameters may be wrong, because of a syntax error
    pub has_uncertain_params: bool,
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Arg {
    /// Name of the argument, as it appears in the function definition, without the potential `*` but with the potential `#`
    pub name: RcSubString,
    pub is_ref: bool,
    pub optional: bool,
    pub is_str: bool,
    pub location: Option<Location>,
}

#[derive(Debug)]
pub struct Modifier {
    pub args: Vec<Arg>,
    pub location: Location,
}

#[derive(Debug, Eq, PartialEq, Hash, Clone)]
pub enum ModifierKind {
    Global,
    Local,
    Instance,
}

#[derive(Debug)]
pub struct Fun {
    pub name: RcSubString,
    pub args: Vec<Arg>,
    pub modifiers: IndexMap<ModifierKind, Vec<Modifier>>,
    pub context: MaybeContext,
    pub location: Option<Location>,
    pub is_builtin: bool,
    pub uuid: Uuid,
    pub scope: FunScope,
    /// A function has side effects if its body includes any write accesses,
    /// or calls to functions with side effects.
    /// This includes writes to its locals, as they keep their values between calls.
    pub has_side_effects: bool,
    /// Builtin that should not be suggested (e.g. because it's obsolete)
    pub is_hidden: bool,
}

/// `name` is the one of the call, and `target` is `name` without the namespace it's relative to
pub fn find_matching_function(
    section: &Section,
    name: &str,
    target: &str,
    param_count: usize,
    init_section: &Option<Section>,
    builtins: &[Rc<Fun>],
) -> Option<Rc<Fun>> {
    let init_functions = init_section
        .iter()
        .flat_map(|init| init.fun_defs.iter().rev());
    let functions = section
        .fun_defs
        .iter()
        .rev()
        .chain(init_functions)
        .map(|fun| (fun.name.as_str(), fun.args.len(), fun));
    //IDEA here JSFX proposes all the different matching function (eg. foo() expects 2, 3 or 6 params)
    let with_wrong_count = match FunctionSearch::new(target, param_count).find(functions) {
        FoundFunction::Exact(fun) => return Some(fun.clone()),
        FoundFunction::WrongParamCount(fun) => Some(fun),
        FoundFunction::None => None,
    };
    let mut same_name = builtins
        .iter()
        .filter(|fun| fun.name.as_str().eq_ignore_ascii_case(name));
    same_name
        .clone()
        .find(|fun| match_arg_count(param_count, &fun.args))
        .or(with_wrong_count)
        .or_else(|| same_name.next())
        .cloned()
}

fn has_assignment_to_mem_access(body: &LocatedAst) -> bool {
    AstWalk::new(body).any(|ast_loc| {
        let Ast::Assignment { lhs, .. } = &ast_loc.ast else {
            return false;
        };
        lhs.get_return_values()
            .iter()
            .any(|ret| matches!(ret.ast, Ast::MemoryAccess { .. }))
    })
}

pub fn get_args_min_max(args: &Vec<Arg>) -> (usize, usize) {
    let mut min = 0;
    let mut max = 0;
    for arg in args {
        if arg.name.as_str() == "..." {
            max = 32;
        } else if arg.optional {
            max += 1;
        } else {
            min += 1;
            max += 1;
        }
    }
    max = max.clamp(0, 32);
    min = min.clamp(0, 32);
    (min, max)
}

pub fn match_arg_count(param_count: usize, args: &Vec<Arg>) -> bool {
    let (min, max) = get_args_min_max(args);
    match_min_max(param_count, min, max)
}

/// Whether a function that has between `min` and `max` arguments can be called with `param_count` parameters
pub fn match_min_max(param_count: usize, min: usize, max: usize) -> bool {
    // Note: When resolving fun call, due to implicit param passing, this situation arises:
    // ```
    // function foo() {};
    // function foo(a) {};
    // foo(); // foo(a) is called with a = 0
    // ```
    // And due to implicit param discarding, this situation arises:
    // ```
    // function foo(a) {};
    // function foo() {};
    // foo(1); // foo() is called and '1' is discarded
    // ```
    let implicit_zero = param_count == 0 && min == 1 && max == 1;
    let implicit_discard = param_count == 1 && min == 0 && max == 0;
    let normal_match = param_count >= min && param_count <= max;
    implicit_zero || implicit_discard || normal_match
}
