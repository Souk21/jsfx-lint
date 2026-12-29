use std::rc::Rc;

use crate::access;
use crate::first_pass::FirstPass;
use crate::functions::{Fun, FunCall};
use crate::iterators::ast_walk_signal::AstWalkSignal;
use crate::scopes::GlobalScope;
use crate::section::Section;
use crate::{get_builtin_funs, get_builtin_vars};

pub fn collect(first_pass: &mut FirstPass) -> GlobalScope {
    let builtins = get_builtin_funs();
    let mut scope = GlobalScope::new(get_builtin_vars());

    // First, collect symbols in @init
    if let Some(init_sec) = first_pass.sections.get_mut("init") {
        collect_section(init_sec, &None, &builtins, &mut scope);
    }

    // Remove the @init section from the map (without reordering the others),
    // to be able to mutably borrow the other sections while having an `init_sec` immutable borrow
    let init_sec = first_pass.sections.shift_remove("init");

    // Then collect symbols in all other sections
    for section in first_pass.sections.values_mut() {
        collect_section(section, &init_sec, &builtins, &mut scope);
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
    scope: &mut GlobalScope,
) {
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
                fun.finish_setup(body, section, &fun_calls, scope);
                let fun = Rc::new(fun);
                section.fun_defs.push(fun.clone());
                section.uuid_to_fun_defs.insert(fun.uuid, fun);
            } else if let Some((id, params, uuid)) = ast_sig.is_entering_fun_call() {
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
                let fun_call = Rc::new(fun_call);
                section.fun_calls.push(fun_call.clone());
                section
                    .uuid_to_fun_calls
                    .insert(fun_call.uuid, fun_call.clone());
                if let Some((_, fun_calls)) = &mut current {
                    fun_calls.push(fun_call);
                }
            }
        }
        let mut top_level_accesses = Vec::new();
        access::get_accesses(root, &mut top_level_accesses, section);
        for access in &top_level_accesses {
            scope.add_access(access, section.kind);
        }
    }
}
