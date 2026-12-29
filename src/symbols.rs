use std::rc::Rc;

use crate::access::through_call::{EffectsCache, Reached};
use crate::access::walker::{Context, Walker};
use crate::first_pass::FirstPass;
use crate::functions::{Fun, FunCall};
use crate::iterators::ast_walk_signal::AstWalkSignal;
use crate::meta::Meta;
use crate::scopes::GlobalScope;
use crate::section::Section;
use crate::{get_builtin_funs, get_builtin_vars};

pub fn collect(first_pass: &mut FirstPass) -> GlobalScope {
    let builtins = get_builtin_funs();
    let mut scope = GlobalScope::new(get_builtin_vars());
    let effects = EffectsCache::default();
    let metas = &first_pass.metas;

    // First, collect symbols in @init
    if let Some(init_sec) = first_pass.sections.get_mut("init") {
        collect_section(init_sec, &None, &builtins, metas, &effects, &mut scope);
    }

    // Remove the @init section from the map (without reordering the others),
    // to be able to mutably borrow the other sections while having an `init_sec` immutable borrow
    let init_sec = first_pass.sections.shift_remove("init");

    // Then collect symbols in all other sections
    for section in first_pass.sections.values_mut() {
        collect_section(section, &init_sec, &builtins, metas, &effects, &mut scope);
    }

    // Put back the @init section first
    if let Some(init_sec) = init_sec {
        first_pass.sections.shift_insert(0, "init", init_sec);
    }

    scope
}

fn collect_section(
    section: &mut Section,
    init_section: &Option<Section>,
    builtins: &[Rc<Fun>],
    metas: &[Meta],
    effects: &EffectsCache,
    scope: &mut GlobalScope,
) {
    let mut reached = Reached::default();
    for chunk in &section.chunks {
        // The function that is being visited, and its calls
        let mut current: Option<(Fun, Vec<Rc<FunCall>>)> = None;
        let Some(root) = chunk.ast.as_ref() else {
            // Chunk was not fully parsed, skip it
            continue;
        };
        for ast_sig in AstWalkSignal::new(root) {
            if let Some(fun_ast) = ast_sig.is_entering_function() {
                current = Fun::start_setup(fun_ast).map(|fun| (fun, Vec::new()));
            } else if let Some(body) = ast_sig.is_exiting_function() {
                let Some((mut fun, fun_calls)) = current.take() else {
                    continue;
                };
                let context = Context {
                    section,
                    scope,
                    metas,
                    effects,
                };
                let unreachable = fun.finish_setup(body, context, &fun_calls);
                section.unreachable.extend(unreachable);
                section.fun_defs.push(Rc::new(fun));
            } else if let Some((id, params, has_uncertain_params, uuid)) =
                ast_sig.is_entering_fun_call()
            {
                let parent_fun = current.as_ref().map(|(fun, _)| fun);
                let Some(fun_call) = FunCall::new(
                    params,
                    id,
                    section,
                    init_section,
                    builtins,
                    parent_fun,
                    uuid,
                ) else {
                    continue;
                };
                let fun_call = Rc::new(FunCall {
                    has_uncertain_params,
                    ..fun_call
                });
                section.fun_calls.push(fun_call.clone());
                section
                    .uuid_to_fun_calls
                    .insert(fun_call.uuid, fun_call.clone());
                if let Some((_, fun_calls)) = &mut current {
                    fun_calls.push(fun_call);
                }
            }
        }
        let context = Context {
            section,
            scope,
            metas,
            effects,
        };
        let (found, unreachable) = Walker::new(context, None).walk_top_level(root);
        section.unreachable.extend(unreachable);
        reached.add_to_scope(found, section.kind, scope);
    }
}
