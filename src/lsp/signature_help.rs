//! Parameters of the call that contains the cursor

use std::ops::Range;

use lsp_types::{
    ParameterInformation, ParameterLabel, Position, SignatureHelp, SignatureInformation,
};

use super::code::{Token, TokenKind, find_position, tokenize};
use super::completion::{builtin_signature_and_params, markdown};
use super::symbol::{Document, Symbol};
use crate::get_signature_doc;

pub fn signature_help(document: &Document, position: Position) -> Option<SignatureHelp> {
    let (_, cursor) = find_position(document.source, position)?;
    let section = document
        .sections
        .iter()
        .rfind(|section| section.range.start <= cursor)?;
    // The end of the section is the start of the next one
    let tokens = tokenize(document.source, section.range.start..section.range.end);
    let (name_start, param_idx) = call_at(&tokens, cursor)?;
    let (information, param_idx) = match document.function_called_at(name_start)? {
        Symbol::Function { function, .. } => {
            let (label, params) = function.signature_and_params();
            let params = params.into_iter().map(|range| parameter(range, None));
            (signature(label, None, params.collect()), param_idx)
        }
        Symbol::BuiltinFunction(name) => {
            let fun = document.builtin_functions(name).next()?;
            let (label, ranges) = builtin_signature_and_params(fun);
            let (summary, docs) = get_signature_doc(&fun.name).unzip();
            let docs = docs.unwrap_or_default();
            let params = ranges.into_iter().zip(&fun.args).map(|(range, arg)| {
                let doc = docs.iter().find(|(name, _)| *name == arg.name.as_str());
                parameter(range, doc.map(|(_, doc)| *doc))
            });
            // `...` is all the next parameters
            let is_variadic = fun.args.last().is_some_and(|arg| &*arg.name == "...");
            let param_idx = if is_variadic {
                param_idx.min(fun.args.len() - 1)
            } else {
                param_idx
            };
            (signature(label, summary, params.collect()), param_idx)
        }
        _ => return None,
    };
    Some(SignatureHelp {
        signatures: vec![information],
        active_signature: Some(0),
        active_parameter: u32::try_from(param_idx).ok(),
    })
}

fn signature(
    label: String,
    doc: Option<&str>,
    parameters: Vec<ParameterInformation>,
) -> SignatureInformation {
    SignatureInformation {
        label,
        documentation: doc.map(markdown),
        parameters: Some(parameters),
        active_parameter: None,
    }
}

/// `range` is in the signature, which is always ASCII
fn parameter(range: Range<usize>, doc: Option<&str>) -> ParameterInformation {
    let to_offset = |idx: usize| u32::try_from(idx).unwrap_or(u32::MAX);
    ParameterInformation {
        label: ParameterLabel::LabelOffsets([to_offset(range.start), to_offset(range.end)]),
        documentation: doc.map(|doc| markdown(&capitalize(doc))),
    }
}

/// Descriptions follow the name of the parameter in `data/functions.md`, but they are alone here
fn capitalize(text: &str) -> String {
    let mut text = text.to_string();
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

/// Bracket that is not closed before the cursor
struct Open {
    /// Start of the name of the function, if it's a call
    name_start: Option<usize>,
    commas: usize,
    has_semicolon: bool,
}

/// Returns the start of the name of the innermost call that contains the cursor, and the index of the current parameter
fn call_at(tokens: &[Token], cursor: usize) -> Option<(usize, usize)> {
    let mut open: Vec<Open> = Vec::new();
    let mut previous: Option<&Token> = None;
    let mut is_definition = false;
    let tokens = tokens
        .iter()
        .take_while(|token| token.start < cursor)
        .filter(|token| !matches!(token.kind, TokenKind::CommentOrString { .. }));
    for token in tokens {
        if token.is_word("function") {
            // Functions can't be nested, so the previous brackets are not closed
            open.clear();
        }
        if token.is(b'(') || token.is(b'[') {
            let name = previous.filter(|name| {
                token.is(b'(') && name.kind == TokenKind::Identifier && !is_definition
            });
            open.push(Open {
                name_start: name.map(|name| name.start),
                commas: 0,
                has_semicolon: false,
            });
        } else if token.is(b')') || token.is(b']') {
            open.pop();
        } else if let Some(current) = open.last_mut() {
            current.commas += usize::from(token.is(b','));
            current.has_semicolon |= token.is(b';');
        }
        // Whether this token is the name of a function that is being defined
        is_definition = previous.is_some_and(|previous| previous.is_word("function"));
        previous = Some(token);
    }
    for current in open.iter().rev() {
        // Either a block of code, or a call that is not closed yet, before other statements
        if current.has_semicolon {
            return None;
        }
        if let Some(start) = current.name_start {
            return Some((start, current.commas));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use lsp_types::{Documentation, ParameterLabel, Position};

    use super::signature_help;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    /// Returns the signature, the current parameter, and its description, at the `|`
    fn help(code: &str) -> Option<(String, String, String)> {
        let source = format!("desc:a\n@init\n{code}");
        let (before, after) = source.split_once('|').unwrap();
        let line = before.matches('\n').count();
        let column = before.rsplit('\n').next().unwrap().encode_utf16().count();
        let position = Position::new(line.try_into().unwrap(), column.try_into().unwrap());
        let source = format!("{before}{after}");
        let (linked, builtins) = (Linked::default(), Builtins::new());
        let help = signature_help(&Document::new(&source, &linked, &builtins), position)?;
        let signature = help.signatures.into_iter().next().unwrap();
        let idx = usize::try_from(help.active_parameter.unwrap()).unwrap();
        let param = signature.parameters.unwrap().into_iter().nth(idx);
        let (param, doc) = param.map_or_else(Default::default, |param| {
            let ParameterLabel::LabelOffsets([start, end]) = param.label else {
                panic!("Expected offsets");
            };
            let range = usize::try_from(start).unwrap()..usize::try_from(end).unwrap();
            let doc = match param.documentation {
                Some(Documentation::MarkupContent(doc)) => doc.value,
                _ => String::new(),
            };
            (signature.label[range].to_string(), doc)
        });
        Some((signature.label, param, doc))
    }

    #[track_caller]
    fn check(code: &str, signature: &str, param: &str, doc: &str) {
        let (found_signature, found_param, found_doc) = help(code).unwrap();
        assert_eq!((&*found_signature, &*found_param), (signature, param));
        assert!(found_doc.starts_with(doc), "{found_doc}");
        assert_eq!(found_doc.is_empty(), doc.is_empty(), "{found_doc}");
    }

    #[test]
    fn builtins() {
        check("max(|", "max(x, y)", "x", "Values to compare");
        check("MAX(é, 1|);", "max(x, y)", "y", "Values to compare");
        check("max(1, 2, |", "max(x, y)", "", "");
        let time = "time([v*])";
        check("time(|)", time, "v*", "Also set to the result");
        // Nested lists are a part of the description
        let signature = "str_getchar(#str, offset, [type])";
        let (_, param, doc) = help("str_getchar(#a, 0, |)").unwrap();
        assert_eq!(param, "type");
        assert!(doc.contains("\n- `'d'`: 64-bit float"), "{doc}");
        check("str_getchar(\"a,(\", |)", signature, "offset", "Index");
        // Hidden ones are not always documented
        check("get_bypass(|)", "get_bypass(index)", "index", "");
    }

    #[test]
    fn variadic() {
        let signature = "sprintf(#str*, format, [...])";
        for code in ["sprintf(#a, \"%d\", |", "sprintf(#a, \"%d%d\", 1, 2, |)"] {
            check(code, signature, "...", "Values");
        }
    }

    #[test]
    fn functions_of_the_effect() {
        let code = "function foo(a, b*) (a);\n";
        check(&format!("{code}foo(1, |"), "foo(a, b*)", "b*", "");
        check(&format!("{code}o.foo(|1, 2)"), "foo(a, b*)", "a", "");
        // It has the number of parameters that is typed
        let code = "function foo(a) (a);\nfunction foo(a, b) (a);\n";
        check(&format!("{code}foo(1, |)"), "foo(a, b)", "b", "");
        // Shadows the builtin
        check("function abs(z) (z);\nabs(|)", "abs(z)", "z", "");
    }

    #[test]
    fn nested() {
        check("max(min(1, 2), |", "max(x, y)", "y", "Values");
        check("max(1, min(|", "min(x, y)", "x", "Values");
        check("max((1 + |", "max(x, y)", "x", "Values");
        check("max(1, buf[|", "max(x, y)", "y", "Values");
        check("loop(3, abs(|", "abs(x)", "x", "Any number");
        check("function f() (abs(|", "abs(x)", "x", "Any number");
    }

    #[test]
    fn nothing() {
        for code in [
            "|",
            "abs|(1)",
            "abs(1)|",
            "(|",
            "unknown(|",
            "x = 1; // abs(|",
            "function abs(|",
            "function f() local(|",
            "loop(3, |",
            "while(|",
            // Not closed
            "abs(1;\nx = |",
            "abs((x = 1; |",
            "abs(\nfunction f(a) (|",
            "abs(\n@block\n|",
        ] {
            assert_eq!(help(code), None, "{code}");
        }
        let (linked, builtins) = (Linked::default(), Builtins::new());
        let document = Document::new("desc:abs(", &linked, &builtins);
        assert_eq!(signature_help(&document, Position::new(0, 9)), None);
    }
}
