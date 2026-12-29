mod global_scope;

use crate::access;
use crate::access::Return;
use crate::variables::{BuiltinVar, Variable};
use indexmap::IndexMap;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

#[derive(Debug)]
pub struct GlobalScope {
    /// In the order they were first accessed, starting with @init
    pub variables: IndexMap<String, Variable>,
    pub builtin_vars: HashMap<String, Rc<BuiltinVar>>,
}

#[derive(Debug, Default)]
pub struct FunScope {
    /// In the order of the code. The ones of the called functions are only included if they go through the namespaces of the
    /// call.
    pub accesses: Vec<access::Access>,
    pub calls: Vec<access::through_call::Call>,
    /// Indices of the arguments whose value, as given by the caller, may be read
    pub used_args: BTreeSet<usize>,
    /// Including the ones of the called functions
    pub writes: Vec<access::through_call::Write>,
    /// Whether some accesses are relative to `this` or to a parameter
    pub uses_namespaces: bool,
    /// Returns of the function. All `Return` here are `ReturnKind::Value`
    pub returns: Vec<Return>,
}
