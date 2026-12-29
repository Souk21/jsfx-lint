//! Finds the variables of an object that are used by the functions that are called on it, or that receive it. For example, `obj.a`
//! if `obj.set()` uses `this.a`, or if `init(obj)` uses `p.a` and has a `p*` parameter.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ptr;

use super::code::{Call, Code, Function, Name};
use super::symbol::{find_callable, on_this, params_of, resolve_namespace_arg};
use crate::names::{
    FoundFunction, Namespace, Namespaces, RelativeName, Resolution, finish_call, is_same_or_child,
    resolve_call, resolve_variable,
};
use crate::rcsubstring::RcSubString;

/// The number of objects can be exponential, if each method calls another one on several objects
const MAX_VISITS: usize = 20_000;

/// Name of `this`, or of the parameter, when the object on which the function is called is not known. No global can have it.
const UNKNOWN_OBJECT: &str = "this";

/// Function that is called on an object, or with an object as a parameter
pub struct Visit<'a> {
    pub code: &'a Code,
    pub function: &'a Function,
    namespaces: Namespaces,
}

impl<'a> Visit<'a> {
    /// The variables that are relative to the objects, with their full name
    fn members(&self) -> impl Iterator<Item = (&'a Name, bool, String)> {
        self.function.members.iter().filter_map(|name| {
            let relative = relative_variable(&name.text, Some(self.function))?;
            if relative.namespace == Namespace::Global {
                return None;
            }
            let full_name = self.namespaces.full_name(&relative)?;
            Some((name, relative.is_string, full_name))
        })
    }
}

fn relative_variable(identifier: &str, function: Option<&Function>) -> Option<RelativeName> {
    match resolve_variable(&RcSubString::from_str(identifier), function) {
        Resolution::Relative { relative, .. } => Some(relative),
        Resolution::Own { .. } => None,
    }
}

/// Goes through the functions, from the calls that use something relative to `root`, as their object or as a parameter: the
/// global objects, the `this` of any function, or a parameter of `scope`. If `object` is set, the ones that can't change its
/// variables are skipped.
///
/// If it's `this` itself, only the calls of `scope` are followed: the other functions are only visited, as their objects can
/// have thousands of variables.
fn walk<'a>(
    codes: &[&'a Code],
    root: Namespace,
    scope: Option<&Function>,
    object: Option<&str>,
    mut visit: impl FnMut(&Visit<'a>),
) {
    let mut walker = Walker {
        codes,
        object,
        targets: HashMap::new(),
        seen: HashSet::new(),
        queue: VecDeque::new(),
    };
    let namespaces = Namespaces::only(root, UNKNOWN_OBJECT);
    let is_scope = |function: &Function| scope.is_some_and(|scope| ptr::eq(scope, function));
    if root == Namespace::Global {
        for &code in codes {
            walker.enter_calls(code, None, &namespaces, true);
            for function in &code.functions {
                walker.enter_calls(code, Some(function), &namespaces, true);
            }
        }
    } else {
        for (code, function) in all_functions(codes).filter(|(_, function)| is_scope(function)) {
            walker.push(code, function, namespaces.clone());
        }
    }
    let is_any_member = root == Namespace::This && object == Some(UNKNOWN_OBJECT);
    if root == Namespace::This && !is_any_member {
        for (code, function) in all_functions(codes) {
            walker.push(code, function, namespaces.clone());
        }
    }
    while let Some(visited) = walker.queue.pop_front() {
        visit(&visited);
        // The calls on globals don't depend on the object
        let Visit {
            code,
            function,
            namespaces,
        } = &visited;
        walker.enter_calls(code, Some(function), namespaces, false);
    }
    if is_any_member {
        for (code, function) in all_functions(codes) {
            walker.push(code, function, namespaces.clone());
        }
        walker.queue.iter().for_each(visit);
    }
}

fn all_functions<'a>(codes: &[&'a Code]) -> impl Iterator<Item = (&'a Code, &'a Function)> {
    let codes = codes.iter().copied();
    codes.flat_map(|code| code.functions.iter().map(move |function| (code, function)))
}

struct Walker<'a, 'b> {
    codes: &'b [&'a Code],
    object: Option<&'b str>,
    /// Function of each call, as finding it is slow
    targets: HashMap<*const Call, Option<(&'a Code, &'a Function)>>,
    seen: HashSet<(*const Function, Namespaces)>,
    queue: VecDeque<Visit<'a>>,
}

impl<'a> Walker<'a, '_> {
    fn push(&mut self, code: &'a Code, function: &'a Function, namespaces: Namespaces) {
        let key = (ptr::from_ref(function), namespaces.clone());
        if self.seen.len() < MAX_VISITS && self.seen.insert(key) {
            self.queue.push_back(Visit {
                code,
                function,
                namespaces,
            });
        }
    }

    /// Enters the functions called by `caller`, either with globals, or with something that is relative to it. These can be the
    /// objects on which they are called, or their parameters.
    fn enter_calls(
        &mut self,
        code: &'a Code,
        caller: Option<&'a Function>,
        namespaces: &Namespaces,
        on_globals: bool,
    ) {
        for call in caller.map_or(&code.calls, |caller| &caller.calls) {
            let mut relative = resolve_call(&RcSubString::from_str(&call.name.text), caller);
            finish_call(&mut relative, caller);
            let object = self.object;
            let enter = |args: &[Option<RelativeName>]| {
                let mut entered = if on_globals {
                    // The ones of `namespaces` are not known
                    namespaces.enter(&relative, args)
                } else {
                    namespaces.enter_relative(&relative, args)
                };
                if let Some(object) = object {
                    // The object, one of its parents, or one of its children
                    entered.retain(|other| {
                        is_same_or_child(other, object) || is_same_or_child(object, other)
                    });
                }
                Some(entered).filter(|entered| !entered.is_empty())
            };
            let args = call.args.iter();
            let mut args: Vec<_> = args
                .map(|arg| resolve_namespace_arg(arg.as_deref()?, caller))
                .collect();
            // Before finding the function, which is slow
            if enter(&args).is_none() {
                continue;
            }
            let codes = self.codes;
            let target = *self.targets.entry(ptr::from_ref(call)).or_insert_with(|| {
                match find_callable(codes, call, code, caller) {
                    FoundFunction::Exact((code, _, function))
                    | FoundFunction::WrongParamCount((code, _, function)) => Some((code, function)),
                    FoundFunction::None => None,
                }
            });
            let Some((code, function)) = target else {
                continue;
            };
            let params = params_of(function);
            for (idx, arg) in args.iter_mut().enumerate() {
                if !params
                    .get(idx)
                    .is_some_and(|(_, is_namespace)| *is_namespace)
                {
                    *arg = None;
                }
            }
            if let Some(entered) = enter(&args) {
                self.push(code, function, entered);
            }
        }
    }
}

/// Finds the variables of `object` used by its methods and by the functions that receive it, or by any function if it's
/// relative to `this`. `function` is the one that contains `object`. Returns each access with its name, relative to the object.
pub fn members_of<'a>(
    object: &str,
    function: Option<&Function>,
    codes: &[&'a Code],
) -> Vec<(&'a Code, &'a Name, String)> {
    let mut found = Vec::new();
    // `foo.bar` can be relative to something even if `foo` is not
    let Some(child) = relative_variable(&format!("{object}._"), function) else {
        return found;
    };
    let full_name = Namespaces::only(child.namespace, UNKNOWN_OBJECT).full_name(&child);
    let Some(object) = full_name
        .as_deref()
        .and_then(|name| name.strip_suffix("._"))
    else {
        return found;
    };
    walk(codes, child.namespace, function, Some(object), |visit| {
        for (name, is_string, full_name) in visit.members() {
            if is_string == child.is_string
                && is_same_or_child(&full_name, object)
                && let Some(member) = full_name.get(object.len() + 1..)
            {
                found.push((visit.code, name, member.to_string()));
            }
        }
    });
    found
}

/// Full names of a variable or string of `function`, on each object on which it's called, without duplicates (e.g.
/// `obj.member` for `this.member`)
pub fn names_on_objects(identifier: &str, function: &Function, codes: &[&Code]) -> Vec<String> {
    let Some(member) = relative_variable(identifier, Some(function)) else {
        return Vec::new();
    };
    if member.namespace == Namespace::Global {
        return vec![identifier.to_string()];
    }
    let prefix = if member.is_string { "#" } else { "" };
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    walk(codes, Namespace::Global, None, None, |visit| {
        if ptr::eq(visit.function, function)
            && let Some(name) = visit.namespaces.full_name(&member)
            && seen.insert(name.to_ascii_lowercase())
        {
            names.push(format!("{prefix}{name}"));
        }
    });
    names
}

/// Full names of `this` in `function`, on each object on which it's called, without duplicates
pub fn objects_of(function: &Function, codes: &[&Code]) -> Vec<String> {
    let names = names_on_objects("this._", function, codes).into_iter();
    names
        .filter_map(|name| Some(name.strip_suffix("._")?.to_string()))
        .collect()
}

/// Finds where `this.member` is assigned from outside of `function`, on the objects on which it's called
/// (e.g. `obj.member = 1`)
pub fn assignments_on_objects<'a>(
    member: &str,
    function: &Function,
    codes: &[&'a Code],
) -> Vec<(&'a Code, &'a Name)> {
    let Some(member) = relative_variable(&on_this(member), Some(function)) else {
        return Vec::new();
    };
    let mut targets = HashSet::new();
    let mut assignments: Vec<(&Code, &Name, String)> = Vec::new();
    walk(codes, Namespace::Global, None, None, |visit| {
        if ptr::eq(visit.function, function)
            && let Some(target) = visit.namespaces.full_name(&member)
        {
            targets.insert(target.to_ascii_lowercase());
        }
        for (name, is_string, full_name) in visit.members() {
            if name.is_assigned && is_string == member.is_string {
                assignments.push((visit.code, name, full_name));
            }
        }
    });
    let globals = codes.iter().flat_map(|code| {
        let assigned = code.globals.iter().filter(|name| name.is_assigned);
        assigned.filter_map(|name| {
            let string = name.text.strip_prefix('#');
            let full_name = string.unwrap_or(&name.text).to_string();
            (string.is_some() == member.is_string).then_some((*code, name, full_name))
        })
    });
    let mut seen = HashSet::new();
    globals
        .chain(assignments)
        // Only the first one of each variable
        .filter(|(_, _, full_name)| {
            let full_name = full_name.to_ascii_lowercase();
            targets.contains(&full_name) && seen.insert(full_name)
        })
        .map(|(code, name, _)| (code, name))
        .collect()
}
