//! Finds where to show the names of the parameters in calls

use std::collections::HashSet;
use std::rc::Rc;

use super::code::{TokenKind, tokenize};
use crate::ast::Ast;
use crate::file::File;
use crate::functions::Fun;
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::location::Location;
use crate::program::Program;

/// Builtins whose parameters have names that don't explain anything
const WITHOUT_NAMES: [&str; 4] = ["atan2", "max", "min", "pow"];

pub struct ParameterName<'a> {
    pub file: &'a Rc<File>,
    /// Byte index of the parameter in the raw source
    pub position: usize,
    pub name: &'a str,
}

/// Finds the parameters of the calls in `files`, except the ones whose name is obvious
pub fn parameter_names<'a>(program: &'a Program, files: &[Rc<File>]) -> Vec<ParameterName<'a>> {
    let files: HashSet<_> = files.iter().map(Rc::as_ptr).collect();
    let mut found = Vec::new();
    for section in program.sections.values() {
        let chunks = section.chunks.iter();
        let roots = chunks
            .filter(|chunk| files.contains(&Rc::as_ptr(&chunk.file)))
            .filter_map(|chunk| chunk.ast.as_ref());
        for node in roots.flat_map(AstWalk::new) {
            if let Ast::FunCall {
                name,
                params: Some(params),
                has_uncertain_params: false,
                uuid,
            } = &node.ast
                && let Some(call) = section.uuid_to_fun_calls.get(uuid)
                && let Some(fun) = &call.fun
                && are_names_useful(fun)
            {
                add_names(&name.location, params, fun, &mut found);
            }
        }
    }
    found
}

fn are_names_useful(fun: &Fun) -> bool {
    match fun.args.as_slice() {
        // e.g. `tanh(x)`
        [arg] => !fun.is_builtin && arg.name.len() > 1,
        _ => !fun.is_builtin || !WITHOUT_NAMES.contains(&fun.name.as_str()),
    }
}

fn add_names<'a>(
    function_name: &'a Location,
    params: &'a [LocatedAst],
    fun: &'a Fun,
    found: &mut Vec<ParameterName<'a>>,
) {
    let mut previous = function_name;
    for (idx, (param, arg)) in params.iter().zip(&fun.args).enumerate() {
        let name = arg.name.trim_start_matches('#');
        if name == "..." {
            return;
        }
        if !is_named(param, name)
            && let Some(position) = start_of(param, previous, idx == 0)
        {
            found.push(ParameterName {
                file: &param.location.file,
                position,
                name,
            });
        }
        previous = &param.location;
    }
}

/// Whether the value is a variable that has the same name as the parameter, maybe in an object
fn is_named(param: &LocatedAst, name: &str) -> bool {
    match &param.ast {
        Ast::Compound { expressions, .. } => match expressions.as_slice() {
            [expression] => is_named(expression, name),
            _ => false,
        },
        Ast::Identifier { value, .. } | Ast::StringIdentifier { value, .. } => value
            .rsplit(['.', '#'])
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(name)),
        _ => false,
    }
}

/// Returns the byte index of a parameter in the raw source, including its parentheses, which are not in the AST. `previous`
/// is the parameter before it, or the name of the function. `None` if it's in generated code.
fn start_of(param: &LocatedAst, previous: &Location, is_first: bool) -> Option<usize> {
    let raw = &param.location.file.raw;
    let start = param.location.to_raw_range();
    let previous = previous.to_raw_range();
    if start.in_preprocessor || previous.in_preprocessor {
        return None;
    }
    let start = start.range.start;
    let between = tokenize(raw, previous.range.end..start);
    let separator = if is_first {
        between.iter().position(|token| token.is(b'('))
    } else {
        between.iter().rposition(|token| token.is(b','))
    }?;
    let parenthesis = between
        .get(separator + 1..)?
        .iter()
        .find(|token| !matches!(token.kind, TokenKind::CommentOrString { .. }));
    Some(parenthesis.map_or(start, |token| token.start))
}

#[cfg(test)]
mod tests {
    use crate::lsp::inlay_hints::tests::check_only;
    use crate::lsp::settings::HintKind;

    #[track_caller]
    fn check_names(expected: &str) {
        check_only(HintKind::ParameterNames, expected);
    }

    #[test]
    fn names() {
        check_names(
            "@init\nfunction f(size, name, o*) (size);\nf({size:}1, {name:}\"a\" \"b\", {o:}p);\nx.f({size:}-a, {name:}#b, {o:}q.r);\n",
        );
        check_names("@init\nfunction f(size) (size);\nf({size:}1);\nf({size:}f({size:}2) + 1);\n");
        // Same name
        check_names(
            "@init\nfunction f(size, name) (size);\nf(SIZE, #name);\nf(o.size, {name:}#o);\n",
        );
        check_names("@init\nf(1, 2);\n");
        // Doesn't explain anything
        check_names(
            "@init\nfunction f(x) (x);\nfunction g(x, y) (x + y);\nf(1);\ng({x:}1, {y:}2);\n",
        );
    }

    #[test]
    fn names_of_builtins() {
        check_names("@gfx\ngfx_rect({x:}1, {y:}2 + 3, w, {h:}4);\n");
        check_names("@gfx\nx = max(1, 2) + sin(3) + atan2(4, 5);\n");
        check_names("@gfx\ngfx_printf({str:}\"%d %d\", 1, 2);\n");
    }

    #[test]
    fn names_before_parentheses() {
        check_names(
            "@gfx\ngfx_lineto({x:}(a + b) * 2, {y:}((1)));\ngfx_lineto( /* (, */ {x:}(1), /* , */\n  {y:}(a; b));\n",
        );
    }

    #[test]
    fn uncertain_or_generated() {
        check_names("@gfx\ngfx_lineto(1, 2;\n");
        check_names("@gfx\n<? printf(\"gfx_lineto(1, 2);\"); ?>\ngfx_lineto({x:}1, {y:}2);\n");
    }
}
