use std::rc::Rc;

use uuid::Uuid;

use super::{Depth, Fun, FunCall};
use crate::{
    access::var_kind::VarKind,
    ast::Ast,
    located_ast::LocatedAst,
    names::{self, Namespace, RelativeName, Resolution},
    section::Section,
};

impl FunCall {
    /// Returns the called function name without the prefix (keeping call-site casing)
    pub fn fun_name(&self) -> &str {
        self.prefix.as_ref().map_or_else(
            || self.accessed_as.as_str(),
            |prefix| {
                self.accessed_as
                    .get(prefix.len() + ".".len()..)
                    .unwrap_or_default()
            },
        )
    }

    /// Whether the name of the call, or its start, is in an `instance()` modifier.
    /// In this situation:
    /// ```text
    /// function bar() (
    ///     this.inner = 1;
    /// );
    /// function foo() instance(bar) (
    ///     bar();
    /// );
    /// object.foo();
    /// ```
    /// `bar()` is the same as `this.bar()`, so `object.inner` is set.
    pub fn matches_instance_arg(&self) -> bool {
        self.target.namespace == Namespace::This && self.target.alias.is_empty()
    }

    /// `parent_fun` is the function that contains the call.
    /// Returns `None` if `id` is not an identifier
    pub fn new(
        params: &Option<Vec<LocatedAst>>,
        id: &LocatedAst,
        section: &Section,
        init_section: &Option<Section>,
        builtins: &[Rc<Fun>],
        parent_fun: Option<&Fun>,
        uuid: &Uuid,
    ) -> Option<Self> {
        let param_count = params.as_ref().map_or(0, Vec::len);
        let Some(name) = id.ast.identifier() else {
            unexpected!("Expected an identifier, got {}", id.ast);
            return None;
        };
        let mut target = names::resolve_call(name, parent_fun);
        let fun = super::find_matching_function(
            section,
            name,
            &target.name,
            param_count,
            init_section,
            builtins,
        );
        let mut is_accessible = true;
        let mut namespaces = Vec::new();
        if let Some(fun) = fun.as_ref().filter(|fun| !fun.is_builtin) {
            is_accessible = names::finish_call(&mut target, parent_fun);
            namespaces = params
                .iter()
                .flatten()
                .zip(&fun.args)
                .map(|(param, arg)| {
                    arg.is_ref
                        .then(|| find_namespace(param, parent_fun))
                        .flatten()
                })
                .collect();
        }
        let suggestion = match &fun {
            Some(_) => None,
            None => super::similar::find(name, section, init_section, builtins),
        };
        let prefix = fun
            .as_ref()
            .and_then(|fun| name.len().checked_sub(fun.name.len() + ".".len()))
            .map(|len| name.substr(..len));
        Some(Self {
            uuid: *uuid,
            params: fun
                .as_ref()
                .map_or_else(Vec::new, |_| super::params::collect(params)),
            namespaces,
            fun,
            prefix,
            target,
            is_accessible,
            suggestion,
            has_uncertain_params: false,
            location: id.location.clone(),
            accessed_as: name.clone(),
            depth: parent_fun.map_or(Depth::TopLevel, |parent_fun| Depth::Nested {
                parent_fun: parent_fun.uuid,
            }),
        })
    }
}

/// Returns `None` if `param` can't be used as a namespace. Only names can, but not the ones of strings, locals and other
/// parameters.
fn find_namespace(param: &LocatedAst, function: Option<&Fun>) -> Option<RelativeName> {
    match &param.ast {
        Ast::Compound { expressions, .. } => match expressions.as_slice() {
            [expression] => find_namespace(expression, function),
            _ => None,
        },
        Ast::Identifier { value, .. } | Ast::StringIdentifier { value, .. } => {
            match names::resolve_variable(value, function) {
                Resolution::Relative { relative, .. }
                    if !relative.is_string || relative.namespace != Namespace::Global =>
                {
                    Some(relative)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

impl VarKind {
    pub(crate) fn from_relative_name(name: &RelativeName, accessible: bool) -> Self {
        match name.namespace {
            Namespace::Global => Self::Global { accessible },
            Namespace::This if name.alias.is_empty() => Self::Instance,
            Namespace::This => Self::This,
            Namespace::Param(arg_index) => Self::RefArg {
                arg_index,
                suffix: name.name.clone(),
            },
        }
    }
}
