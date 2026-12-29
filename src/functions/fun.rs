use std::rc::Rc;

use crate::access::through_call;
use crate::access::var_kind::VarKind;
use crate::context::MaybeContext;
use crate::functions::{Arg, Fun, ModifierKind, has_assignment_to_mem_access};
use crate::located_ast::LocatedAst;
use crate::names::{self, Declarations, DeclaredAs, Resolution};
use crate::rcsubstring::RcSubString;
use crate::scopes::FunScope;
use crate::value::Value;
use crate::{access, ast::Ast};

use super::FunCall;

impl Fun {
    /// Returns `None` if `ast_loc` is not a function definition.
    /// Bootstraps a `Fun` that still needs to have symbols/scope collected etc
    pub fn start_setup(ast_loc: &LocatedAst) -> Option<Self> {
        let Ast::Fun {
            identifier,
            args: args_opt,
            modifiers: modifiers_opt,
            uuid,
            ..
        } = &ast_loc.ast
        else {
            unexpected!("Expected Ast::Fun, got {}", ast_loc.ast);
            return None;
        };
        let Some(fun_name) = identifier.ast.identifier() else {
            unexpected!("Expected an identifier, got {}", identifier.ast);
            return None;
        };
        let args_vec = args_opt
            .as_ref()
            .map_or_else(Vec::new, super::args::collect_args);
        let modifiers = super::modifiers::collect_fn_mods(modifiers_opt);
        Some(Self {
            name: fun_name.clone(),
            args: args_vec,
            // Context will be set after the scope is collected, in `finish_setup`
            context: MaybeContext::Unknown,
            modifiers,
            location: Some(identifier.location.clone()),
            is_builtin: false,
            uuid: *uuid,
            scope: FunScope::default(),
            // Same
            has_side_effects: false,
            is_hidden: false,
        })
    }

    /// Returns the code of the function that never runs
    pub fn finish_setup(
        &mut self,
        body: &LocatedAst,
        context: access::walker::Context,
        fun_calls_in_this_fn: &Vec<Rc<FunCall>>,
    ) -> Vec<access::walker::Unreachable> {
        let walker = access::walker::Walker::new(context, Some(&*self));
        let (found, unreachable, returns, state) = walker.walk_body(body);
        self.has_side_effects = found.accesses.iter().any(|access| access.info.is_write())
            || fun_calls_in_this_fn
                .iter()
                .filter_map(|fun_call| fun_call.fun.as_ref())
                .any(|fun| fun.has_side_effects)
            || has_assignment_to_mem_access(body);
        self.scope = FunScope {
            uses_namespaces: through_call::uses_namespaces(&found.accesses),
            writes: through_call::collect_writes(&found.accesses, state, self),
            accesses: found.accesses,
            used_args: found.used_args,
            calls: found.calls,
            returns,
        };
        self.context =
            super::context::collect(fun_calls_in_this_fn, &context.scope.builtin_vars, &*self);
        unreachable
    }

    pub fn get_arg(&self, index: usize) -> Option<&Arg> {
        self.args.get(index).or_else(|| {
            self.args
                .last()
                .filter(|last| self.is_builtin && last.name.as_str() == "...")
        })
    }

    /// `declaration` is an index in `Declarations::declared`
    pub(crate) fn own_var_kind(&self, declaration: usize) -> VarKind {
        // Arguments are the first ones
        if declaration < self.args.len() {
            VarKind::Arg {
                arg_index: declaration,
            }
        } else {
            VarKind::Local
        }
    }

    pub fn classify_variable(&self, variable: &RcSubString) -> VarKind {
        match names::resolve_variable(variable, Some(self)) {
            Resolution::Own { declaration } => self.own_var_kind(declaration),
            Resolution::Relative {
                relative,
                is_accessible,
                ..
            } => VarKind::from_relative_name(&relative, is_accessible),
        }
    }

    /// Converts a value computed in this function to one that is valid outside of it
    pub fn resolve_value(&self, value: &Value) -> Value {
        value.resolve_names(&|name| {
            matches!(
                self.classify_variable(name),
                VarKind::Global { accessible: true }
            )
        })
    }
}

impl Declarations for Fun {
    fn function_name(&self) -> &str {
        &self.name
    }

    fn declared(&self) -> impl Iterator<Item = (DeclaredAs, &str)> {
        let args = self.args.iter().enumerate().map(|(index, arg)| {
            let kind = DeclaredAs::Param {
                index,
                is_namespace: arg.is_ref,
            };
            (kind, arg.name.as_str())
        });
        let modifiers = self.modifiers.iter().flat_map(|(kind, modifiers)| {
            let args = modifiers.iter().flat_map(|modifier| &modifier.args);
            args.map(move |arg| {
                let kind = match kind {
                    ModifierKind::Local => DeclaredAs::Local,
                    ModifierKind::Instance => DeclaredAs::Instance,
                    ModifierKind::Global => DeclaredAs::Global {
                        is_namespace: arg.is_ref,
                    },
                };
                (kind, arg.name.as_str())
            })
        });
        args.chain(modifiers)
    }

    fn restricts_globals(&self) -> bool {
        self.modifiers.contains_key(&ModifierKind::Global)
    }
}
