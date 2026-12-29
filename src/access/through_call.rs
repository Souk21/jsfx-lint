//! Accesses of a called function, seen from the code that calls it.
//!
//! - The global variables that it accesses by their name are the same for every call. They are not added to the calling
//!   function: `Reached` finds them, by going once through each function that is called by a section.
//! - The names that are relative to `this` or to a parameter depend on the namespaces of the call (`names.rs`). If these are
//!   known, `EffectsCache` finds the full names, once per function and namespaces. Otherwise, they are relative to the ones of
//!   the calling function.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::{Rc, Weak};

use uuid::Uuid;

use super::state::{Key, Known, State};
use super::{Access, Info, Kind, Origin, TopLevel};
use crate::access::var_kind::VarKind;
use crate::functions::{Fun, FunCall};
use crate::names::{Namespace, Namespaces, RelativeName};
use crate::rcsubstring::RcSubString;
use crate::scopes::GlobalScope;
use crate::value::Value;

/// Call of a function that is not a builtin
#[derive(Debug)]
pub struct Call {
    /// Number of accesses before the call, in the code that contains it
    position: usize,
    pub potential: bool,
    /// Owned by its section. A strong reference would drop the functions recursively, and a long chain of functions would
    /// overflow the stack.
    called: Weak<Fun>,
    target: RelativeName,
    namespaces: Vec<Option<RelativeName>>,
}

impl Call {
    pub fn new(call: &FunCall, called: &Rc<Fun>, position: usize) -> Self {
        Self {
            position,
            potential: false,
            called: Rc::downgrade(called),
            target: call.target.clone(),
            namespaces: call.namespaces.clone(),
        }
    }
}

/// Variable that can be written by a function, or by the ones it calls
#[derive(Debug)]
pub struct Write {
    name: RelativeName,
    key: Key,
    /// Last value
    value: Value,
}

impl Access {
    pub fn global(info: Info, name: Rc<RelativeName>, origin: Origin) -> Self {
        Self {
            info,
            var_kind: VarKind::Global { accessible: true },
            name: Some(name),
            uuid: Uuid::new_v4(),
            origin,
            is_through_call: false,
        }
    }

    /// Whether the name is relative to `this` or to a parameter
    fn is_relative(&self) -> bool {
        self.name
            .as_ref()
            .is_some_and(|name| name.namespace != Namespace::Global)
    }
}

/// Function, context, and whether the call may not run
type Visited<C> = HashSet<(Uuid, C, bool)>;

/// A function during a call
struct Frame<C> {
    fun: Rc<Fun>,
    context: C,
    potential: bool,
    next_access: usize,
    next_call: usize,
}

/// Goes through the accesses of a function and of the ones it calls, in the order of the code. Each one is only visited once
/// for each `context`. It's not recursive, as there can be a long chain of functions.
fn visit<C: Clone + Eq + Hash>(
    fun: Rc<Fun>,
    context: C,
    potential: bool,
    visited: &mut Visited<C>,
    enter: impl Fn(&C, &Call, &Fun) -> Option<C>,
    mut on_access: impl FnMut(&Access, &C, bool),
) {
    let mut start = |fun: Rc<Fun>, context: C, potential| {
        visited
            .insert((fun.uuid, context.clone(), potential))
            .then_some(Frame {
                fun,
                context,
                potential,
                next_access: 0,
                next_call: 0,
            })
    };
    let mut stack: Vec<_> = start(fun, context, potential).into_iter().collect();
    while let Some(frame) = stack.last_mut() {
        let scope = &frame.fun.scope;
        let call = scope.calls.get(frame.next_call);
        let end = call.map_or(scope.accesses.len(), |call| call.position);
        for access in scope.accesses.iter().take(end).skip(frame.next_access) {
            on_access(access, &frame.context, frame.potential);
        }
        frame.next_access = end;
        let Some(call) = call else {
            stack.pop();
            continue;
        };
        frame.next_call += 1;
        let Some(called) = call.called.upgrade() else {
            unexpected!("The called function was dropped");
            continue;
        };
        let potential = frame.potential || call.potential;
        let entered = enter(&frame.context, call, &called)
            .and_then(|context| start(called, context, potential));
        stack.extend(entered);
    }
}

/// Access of a called function to a variable that is relative to a known namespace
#[derive(Debug)]
pub struct Effect {
    name: Rc<RelativeName>,
    key: Key,
    origin: Origin,
    kind: Kind,
}

/// Results of the calls whose namespaces are known, for each called function and namespaces.
/// It's `derivedCopies` in the official implementation.
#[derive(Default)]
pub struct EffectsCache {
    effects: RefCell<HashMap<(Uuid, Namespaces), Rc<[Effect]>>>,
}

impl EffectsCache {
    pub fn of_call(&self, call: &FunCall, called: &Rc<Fun>) -> Rc<[Effect]> {
        let namespaces = Namespaces::default().enter(&call.target, &call.namespaces);
        if namespaces.is_empty() || !called.scope.uses_namespaces {
            return Rc::default();
        }
        let key = (called.uuid, namespaces);
        if let Some(effects) = self.effects.borrow().get(&key) {
            return effects.clone();
        }
        let effects = find_effects(called, key.1.clone());
        self.effects.borrow_mut().insert(key, effects.clone());
        effects
    }
}

fn find_effects(called: &Rc<Fun>, namespaces: Namespaces) -> Rc<[Effect]> {
    let mut effects = Vec::new();
    visit(
        called.clone(),
        Rc::new(namespaces),
        false,
        &mut HashSet::new(),
        |namespaces, call, called| {
            // The namespaces that are known without this call are already handled in the function that contains it
            let entered = namespaces.enter_relative(&call.target, &call.namespaces);
            (called.scope.uses_namespaces && !entered.is_empty()).then(|| Rc::new(entered))
        },
        |access, namespaces, potential| {
            let Some(name) = &access.name else {
                return;
            };
            if access.is_through_call || !access.is_relative() {
                return;
            }
            let Some(full_name) = namespaces.full_name(name) else {
                return;
            };
            let name = RelativeName::global(RcSubString::from_str(&full_name), name.is_string);
            effects.push(Effect {
                key: Key::from(&name),
                name: Rc::new(name),
                origin: access.origin.clone(),
                kind: if potential {
                    access.info.kind.clone().into_potential()
                } else {
                    access.info.kind.clone()
                },
            });
        },
    );
    effects.into()
}

/// Namespace of the call that a name of the called function is relative to. `None` if it's missing, or if it's not a
/// namespace. Both are errors.
fn namespace_in_caller<'a>(
    namespace: Namespace,
    callee_this: &'a RelativeName,
    call: &'a FunCall,
) -> Option<&'a RelativeName> {
    match namespace {
        Namespace::Global => None,
        Namespace::This => Some(callee_this),
        Namespace::Param(index) => call.namespaces.get(index)?.as_ref(),
    }
}

/// Adds the accesses that go through the namespaces of the call
pub fn add_accesses(call: &FunCall, called: &Fun, effects: &[Effect], accesses: &mut Vec<Access>) {
    accesses.extend(effects.iter().map(|effect| {
        let info = Info {
            accessed_as: effect.name.to_text(),
            location: call.location.clone(),
            kind: effect.kind.clone(),
        };
        Access {
            is_through_call: true,
            ..Access::global(info, effect.name.clone(), effect.origin.clone())
        }
    }));
    if !called.scope.uses_namespaces {
        return;
    }
    let callee_this = call.target.callee_this();
    // The called function can access the same name at several places, but the location is the one of the call
    let mut added = HashSet::new();
    for access in &called.scope.accesses {
        let Some(name) = &access.name else {
            continue;
        };
        let Some(namespace) = namespace_in_caller(name.namespace, &callee_this, call)
            .filter(|namespace| namespace.namespace != Namespace::Global)
        else {
            continue;
        };
        let kind = std::mem::discriminant(&access.info.kind);
        if !added.insert((name.namespace, name.name.as_str(), name.is_string, kind)) {
            continue;
        }
        let name = Rc::new(namespace.join(&name.name, name.is_string));
        accesses.push(Access {
            info: Info {
                accessed_as: name.to_text(),
                location: call.location.clone(),
                kind: access.info.kind.clone(),
            },
            var_kind: VarKind::from_relative_name(&name, true),
            name: Some(name),
            uuid: Uuid::new_v4(),
            origin: access.origin.clone(),
            is_through_call: true,
        });
    }
}

/// Updates the values of the variables that the called function modifies
pub fn apply_writes(call: &FunCall, called: &Fun, effects: &[Effect], state: &mut State) {
    let callee_this = call.target.callee_this();
    for write in &called.scope.writes {
        let key = if write.name.namespace == Namespace::Global {
            write.key.clone()
        } else {
            let namespace = namespace_in_caller(write.name.namespace, &callee_this, call);
            let Some(namespace) = namespace else {
                continue;
            };
            Key::from(&namespace.join(&write.name.name, write.name.is_string))
        };
        // Never certain: it would be reported for a single call, even if the function is meant to handle several cases
        state.set(key, Known::uncertain(write.value.clone()));
    }
    // `join` is not exact if the namespaces of the call are too short for the name (see `callee_this`)
    for effect in effects {
        if matches!(effect.kind, Kind::Write { .. })
            && state.get(&effect.key).is_some_and(|known| known.is_certain)
        {
            state.set(effect.key.clone(), Known::UNKNOWN);
        }
    }
}

/// `accesses` are the ones of the function, and `state` contains the values at the end of its body
pub fn collect_writes(accesses: &[Access], state: State, fun: &Fun) -> Vec<Write> {
    let inaccessible: HashSet<_> = accesses
        .iter()
        .filter(|access| matches!(access.var_kind, VarKind::Global { accessible: false }))
        .filter_map(|access| access.name.as_deref().map(Key::from))
        .collect();
    state
        .into_last_writes()
        .into_iter()
        .filter(|(key, _)| !inaccessible.contains(key))
        .filter_map(|(key, value)| {
            let Key::Relative {
                namespace,
                name,
                is_string,
            } = &key
            else {
                return None;
            };
            let name = RelativeName {
                namespace: *namespace,
                ..RelativeName::global(RcSubString::from_str(name), *is_string)
            };
            Some(Write {
                name,
                key,
                value: fun.resolve_value(&value),
            })
        })
        .collect()
}

/// Whether some accesses are relative to `this` or to a parameter, including the ones of the called functions
pub fn uses_namespaces(accesses: &[Access]) -> bool {
    accesses.iter().any(Access::is_relative)
}

/// Functions that are called by the top-level code of a section, directly or not
#[derive(Default)]
pub struct Reached {
    visited: Visited<()>,
}

impl Reached {
    /// Adds the accesses of top-level code to `scope`, with the ones of the functions it calls
    pub fn add_to_scope(
        &mut self,
        found: super::walker::Accesses,
        section: &'static str,
        scope: &mut GlobalScope,
    ) {
        let mut calls = found.calls.into_iter().peekable();
        for (position, access) in found.accesses.into_iter().enumerate() {
            while let Some(call) = calls.next_if(|call| call.position <= position) {
                self.add_call(&call, section, scope);
            }
            scope.add_access(TopLevel {
                origin: access.origin,
                info: access.info,
                section,
            });
        }
        for call in calls {
            self.add_call(&call, section, scope);
        }
    }

    fn add_call(&mut self, call: &Call, section: &'static str, scope: &mut GlobalScope) {
        let Some(called) = call.called.upgrade() else {
            unexpected!("The called function was dropped");
            return;
        };
        visit(
            called,
            (),
            call.potential,
            &mut self.visited,
            |(), _, _| Some(()),
            |access, (), potential| {
                if !matches!(access.var_kind, VarKind::Global { accessible: true }) {
                    return;
                }
                let mut info = access.info.clone();
                if potential {
                    info.kind = info.kind.into_potential();
                }
                scope.add_access(TopLevel {
                    origin: Origin::Global,
                    info,
                    section,
                });
            },
        );
    }
}
