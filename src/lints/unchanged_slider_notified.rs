use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::arithmetic;
use crate::ast::Ast;
use crate::functions::Fun;
use crate::iterators::ast_walk_signal::{AstWalkSignal, WalkSignal};
use crate::located_ast::LocatedAst;
use crate::meta::Meta;
use crate::variables::{MaybeBoundToSlider, is_bound_to_slider};
use crate::{IssueKind, Program, issue::IssueTracker};

/// Report `sliderchange(mask)` if no slider of the mask is ever modified by the effect.
///
/// Nothing is reported if a slider could be modified in a way that is not visible here.
/// Functions that are never called are ignored: they can't modify a slider, or notify REAPER.
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    if is_code_missing(program, issues) {
        return;
    }
    let nodes = code_that_runs(program);
    if nodes
        .iter()
        .any(|node| builtin_name(program, node) == Some("slider"))
    {
        return;
    }
    let modified = modified_sliders(program, &nodes);
    for node in nodes {
        let Some("sliderchange" | "slider_automate") = builtin_name(program, node) else {
            continue;
        };
        let Ast::FunCall { params, .. } = &node.ast else {
            continue;
        };
        let Some(mask) = params
            .as_ref()
            .and_then(|params| params.first())
            .and_then(arithmetic::literal_value)
        else {
            continue;
        };
        let sliders = sliders_of_mask(mask);
        let is_known = |id: &u32| !modified.contains(id) && is_declared(program, *id);
        if sliders.is_empty() || !sliders.iter().all(is_known) {
            continue;
        }
        let names: Vec<_> = sliders.iter().map(|id| format!("slider{id}")).collect();
        issues.add(
            IssueKind::UnchangedSliderNotified,
            &node.location,
            format!(
                "This mask is the one of {}, which the effect never modifies. The mask of `sliderN` is `2 ^ (N - 1)`, or use the slider variable instead.",
                names.join(", ")
            ),
        );
    }
}

/// Whether some code was not analyzed. It may modify sliders.
fn is_code_missing(program: &Program, issues: &IssueTracker) -> bool {
    let errors = [
        // The statements that couldn't be parsed are not in the AST
        IssueKind::ParseError,
        IssueKind::PreprocessorError,
        IssueKind::UnknownSection,
        IssueKind::ImportNotFound,
        IssueKind::ImportUnreadable,
    ];
    // Imports are ignored if the code has no path (e.g. from `stdin`), without any error
    let are_imports_ignored = program
        .files
        .first()
        .is_none_or(|file| file.full_path.is_none())
        && program
            .metas
            .iter()
            .any(|meta| matches!(meta, Meta::Import { .. }));
    are_imports_ignored || errors.iter().any(|kind| issues.has(kind))
}

/// Nodes of the top-level code, and of the functions that it calls (directly or not)
fn code_that_runs(program: &Program) -> Vec<&LocatedAst> {
    let mut nodes = Vec::new();
    let mut functions: HashMap<Uuid, Vec<&LocatedAst>> = HashMap::new();
    let roots = program
        .sections
        .values()
        .flat_map(|section| &section.chunks)
        .filter_map(|chunk| chunk.ast.as_ref());
    for root in roots {
        let mut current = None;
        for signal in AstWalkSignal::new(root) {
            match signal {
                WalkSignal::Enter(node) => {
                    if let Ast::Fun { uuid, .. } = &node.ast {
                        current = Some(*uuid);
                    }
                    match current {
                        Some(uuid) => functions.entry(uuid).or_default().push(node),
                        None => nodes.push(node),
                    }
                }
                WalkSignal::Exit(node) => {
                    if matches!(node.ast, Ast::Fun { .. }) {
                        current = None;
                    }
                }
            }
        }
    }
    // `nodes` grows as functions are found. Each one is only added once, as it's removed from `functions`.
    let mut index = 0;
    while let Some(node) = nodes.get(index) {
        if let Some(body) =
            called_function(program, node).and_then(|fun| functions.remove(&fun.uuid))
        {
            nodes.extend(body);
        }
        index += 1;
    }
    nodes
}

/// `None` if `node` is not a call, or if the function is not known
fn called_function<'a>(program: &'a Program, node: &LocatedAst) -> Option<&'a Fun> {
    let Ast::FunCall { uuid, .. } = &node.ast else {
        return None;
    };
    program
        .sections
        .values()
        .find_map(|section| section.uuid_to_fun_calls.get(uuid))?
        .fun
        .as_deref()
}

/// Functions of the effect can have the same name as a builtin one, so the name of the call is not enough
fn builtin_name<'a>(program: &'a Program, node: &LocatedAst) -> Option<&'a str> {
    called_function(program, node)
        .filter(|fun| fun.is_builtin)
        .map(|fun| fun.name.as_str())
}

/// 1-based. Empty if `mask` is not a valid mask (e.g. -1, which adds an undo point).
fn sliders_of_mask(mask: f64) -> Vec<u32> {
    const MAX_MASK: f64 = 9_007_199_254_740_992.0; // 2^53
    if !(1.0..MAX_MASK).contains(&mask) || mask.fract() != 0.0 {
        return Vec::new();
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mask = mask as u64;
    (0..u64::BITS)
        .filter(|bit| (mask >> bit) & 1 == 1)
        .map(|bit| bit + 1)
        .collect()
}

fn slider_id(meta: &Meta) -> Option<u32> {
    match meta {
        Meta::Slider { id, .. } | Meta::SliderPath { id, .. } => id.as_str().parse().ok(),
        _ => None,
    }
}

fn is_declared(program: &Program, id: u32) -> bool {
    program.metas.iter().any(|meta| slider_id(meta) == Some(id))
}

/// Sliders that are modified, or that may be
fn modified_sliders(program: &Program, nodes: &[&LocatedAst]) -> HashSet<u32> {
    let slider_of = |name: &str| match is_bound_to_slider(&program.metas, name) {
        MaybeBoundToSlider::Some(meta) => slider_id(meta),
        _ => None,
    };
    // Accesses of the code that runs, including the ones through functions
    let written = program
        .scope
        .variables
        .values()
        .filter(|variable| variable.is_written())
        .filter_map(|variable| slider_of(variable.name.as_str()));
    // Assignments that are not seen as accesses of the slider, and arguments that functions could modify
    let named = nodes
        .iter()
        .flat_map(|node| match &node.ast {
            Ast::Assignment { lhs, .. } => lhs.get_return_values(),
            Ast::FunCall { params, .. } => {
                let called = called_function(program, node);
                // Only parameters followed by a `*` can be modified. If the function is not known, any of them could be.
                let may_modify = |index: usize| {
                    called.is_none_or(|fun| fun.get_arg(index).is_none_or(|arg| arg.is_ref))
                };
                params
                    .iter()
                    .flatten()
                    .enumerate()
                    .filter(|(index, _)| may_modify(*index))
                    .flat_map(|(_, param)| param.get_return_values())
                    .collect()
            }
            _ => Vec::new(),
        })
        .filter_map(|value| slider_of(value.ast.identifier()?.as_str()));
    written.chain(named).collect()
}

#[cfg(test)]
mod tests {
    use crate::{IssueKind, file::File};

    #[track_caller]
    fn check(code: &str, expected: usize) {
        let source =
            format!("desc:test\nslider1:0<0,1>A\nslider2:gain=0<0,1>B\nslider3:0<0,1>C\n{code}\n");
        let (_, issues) = File::lint_with_default_config(&source);
        assert!(!issues.has(&IssueKind::ParseError), "{code}");
        let count = issues.count(&IssueKind::UnchangedSliderNotified);
        assert_eq!(count, expected, "{code}");
    }

    #[test]
    fn reported() {
        check("@block\nslider3 = 1; sliderchange(1);", 1);
        check("@block\nslider3 = 1; sliderchange(2);", 1);
        check("@block\nslider3 = 1; sliderchange(1 + 2);", 1);
        check("@block\nslider3 = 1; slider_automate(2 ^ 1);", 1);
        check("@block\nx = slider1 * 2; SliderChange(1);", 1);
        // Can't be modified by these calls
        check("@block\nx = floor(slider1); sliderchange(1);", 1);
        check(
            "@init\nfunction f(a) (a = 1);\n@block\nf(slider1); sliderchange(1);",
            1,
        );
    }

    #[test]
    fn modified() {
        check("@block\nslider1 = 1; sliderchange(1);", 0);
        check("@block\ngain = 1; sliderchange(2);", 0);
        check("@block\next_gr_meter = slider1 = 1; sliderchange(1);", 0);
        check("@block\nx ? slider1 = 1;\n@gfx\nsliderchange(1);", 0);
        // At least one is modified
        check("@block\nslider1 = 1; sliderchange(1 + 2);", 0);
        check(
            "@init\nfunction f() (slider1 = 1);\n@block\nf(); sliderchange(1);",
            0,
        );
        check(
            "@init\nfunction f() (slider1 = 1);\nfunction g() (f());\n@block\ng(); sliderchange(1);",
            0,
        );
        check(
            "@init\nfunction set() (this = 1);\n@block\ngain.set(); sliderchange(2);",
            0,
        );
        check(
            "@init\nfunction f(a*) (a = 1);\n@block\nf(slider1); sliderchange(1);",
            0,
        );
        check("@block\n(x ? slider1 : gain) = 1; sliderchange(1);", 0);
    }

    #[test]
    fn functions_that_are_not_called() {
        // They don't modify anything
        for code in [
            "function f() (slider1 = 1);",
            "function f() (slider1 = 1); function g() (f());",
            "function set() (this = 1); function g() (slider1.set());",
            "function set(a*) (a = 1); function g() (set(slider1));",
            "function f() (slider(n) = 1);",
        ] {
            check(&format!("@init\n{code}\n@block\nsliderchange(1);"), 1);
        }
        // They don't notify anything
        check("@init\nfunction f() (sliderchange(1));", 0);
        check("@init\nfunction f() (sliderchange(1));\n@block\nf();", 1);
    }

    #[test]
    fn overridden_builtins() {
        check(
            "@init\nfunction sliderchange(x) (x);\n@block\nsliderchange(1);",
            0,
        );
        check(
            "@init\nfunction slider(x) (x);\n@block\nslider(1); sliderchange(1);",
            1,
        );
    }

    #[test]
    fn unknown() {
        check("@block\nslider(n) = 1; sliderchange(1);", 0);
        check("@block\nsliderchange(mask);", 0);
        check("@block\nsliderchange(-1);", 0);
        check("@block\nsliderchange(0);", 0);
        // Not declared
        check("@block\nsliderchange(8);", 0);
        check(
            "@serialize\nfile_var(0, slider1);\n@block\nsliderchange(1);",
            0,
        );
        check("@block\nunknown(slider1); sliderchange(1);", 0);
        check("@unknown\nslider1 = 1;\n@block\nsliderchange(1);", 0);
        check("import missing.jsfx-inc\n@block\nsliderchange(1);", 0);
    }

    #[test]
    fn syntax_error() {
        // The statement that is not parsed modifies the slider
        for code in ["x = = slider1 = 1 2;", "slider1 = 1 2 );"] {
            let source = format!("slider1:0<0,1>A\n@block\n{code}\nsliderchange(1);\n");
            let (_, issues) = File::lint_with_default_config(&source);
            assert!(issues.has(&IssueKind::ParseError), "{code}");
            assert!(!issues.has(&IssueKind::UnchangedSliderNotified), "{code}");
        }
    }
}
