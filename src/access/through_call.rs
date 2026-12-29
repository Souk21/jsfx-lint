//! Accesses of a called function, seen from the function that calls it

use std::rc::Rc;

use super::{Info, Origin, ResolvedName, Undetermined};
use crate::access::var_kind::VarKind;
use crate::functions::{Fun, FunCall};
use crate::names::{Namespace, Namespaces, RelativeName};
use crate::rcsubstring::RcSubString;

/// The calls between a function and an access. The first one is in the function.
#[derive(Debug)]
pub struct Calls {
    call: Rc<FunCall>,
    next: Option<Rc<Self>>,
}

impl Calls {
    /// Namespaces of the last called function. They are only valid for what the globals of the first call are used for.
    fn namespaces(&self) -> Namespaces {
        let mut namespaces = Namespaces::default();
        let mut current = Some(self);
        while let Some(Self { call, next }) = current {
            namespaces = namespaces.enter(&call.target, &call.namespaces);
            current = next.as_deref();
        }
        namespaces
    }
}

impl Drop for Calls {
    /// The default implementation is recursive, so a long chain of functions would overflow the stack
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(calls) = next {
            next = Rc::try_unwrap(calls)
                .ok()
                .and_then(|mut calls| calls.next.take());
        }
    }
}

/// `Calls` with one more call, for all the consecutive accesses that go through the same ones
struct Path {
    next: Option<Rc<Calls>>,
    calls: Rc<Calls>,
    namespaces: Option<Namespaces>,
}

impl Path {
    fn new(call: &Rc<FunCall>, next: Option<&Rc<Calls>>) -> Self {
        Self {
            next: next.cloned(),
            calls: Rc::new(Calls {
                call: call.clone(),
                next: next.cloned(),
            }),
            namespaces: None,
        }
    }

    fn is_for(&self, next: Option<&Rc<Calls>>) -> bool {
        match (&self.next, next) {
            (Some(next), Some(other)) => Rc::ptr_eq(next, other),
            (None, None) => true,
            _ => false,
        }
    }
}

/// Gets accesses from a function call, for a user-defined function (i.e. not a builtin).
pub(super) fn get_accesses_from_user_fun_call(
    call: &Rc<FunCall>,
    called_fun: &Fun,
    accesses: &mut Vec<Undetermined>,
) {
    let callee_this = call.target.callee_this();
    let mut path: Option<Path> = None;
    for access in &called_fun.scope.accesses {
        let Some(name) = &access.name else {
            // Locals and parameters
            continue;
        };
        let namespace = match name.relative.namespace {
            Namespace::Global => {
                if !matches!(access.var_kind, VarKind::Global { accessible: false }) {
                    accesses.push(Undetermined {
                        origin: Origin::Global,
                        info: access.info.clone(),
                        name: Some(name.clone()),
                    });
                }
                continue;
            }
            Namespace::This => &callee_this,
            Namespace::Param(index) => match call.namespaces.get(index) {
                Some(Some(namespace)) => namespace,
                // Missing, or not a namespace. Both are errors.
                _ => continue,
            },
        };
        let path = match &mut path {
            Some(path) if path.is_for(name.calls.as_ref()) => path,
            path => path.insert(Path::new(call, name.calls.as_ref())),
        };
        let name = if namespace.namespace == Namespace::Global {
            // The name can't change anymore
            let namespaces = path
                .namespaces
                .get_or_insert_with(|| path.calls.namespaces());
            let full_name = namespaces.full_name(&name.source);
            ResolvedName::direct(RelativeName::global(
                RcSubString::from_str(&full_name),
                name.source.is_string,
            ))
        } else {
            ResolvedName {
                relative: Rc::new(namespace.join(&name.relative.name, name.relative.is_string)),
                source: name.source.clone(),
                calls: Some(path.calls.clone()),
            }
        };
        accesses.push(Undetermined {
            origin: access.origin.clone(),
            info: Info {
                accessed_as: name.relative.to_text(),
                location: call.location.clone(),
                kind: access.info.kind.clone(),
            },
            name: Some(name),
        });
    }
}
