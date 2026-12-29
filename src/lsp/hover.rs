//! Description of the symbol at the cursor

use std::path::Path;

use lsp_types::{Hover, HoverContents, MarkupContent, MarkupKind, Position};

use super::code::ListKind;
use super::completion::{builtin_doc, builtin_signature};
use super::definition::find_global;
use super::inlay_hints::ConstantValues;
use super::symbol::{Document, Symbol};
use crate::context::{Context, MaybeContext};

/// `values` are the constants of the document, if they are known
pub fn hover(
    document: &Document,
    position: Position,
    values: Option<&ConstantValues>,
) -> Option<Hover> {
    let (range, (code, details)) = match document.symbol_at(position) {
        Some((range, symbol)) => {
            let (mut code, details) = describe(document, &symbol);
            // The code of a slider is its entire line
            if !matches!(symbol, Symbol::Slider(_))
                && let Some(value) = values.and_then(|values| values.get(&range.end))
            {
                code.push_str(" = ");
                code.push_str(value);
            }
            (range, (code, details))
        }
        None => {
            if let Some((range, option)) = document.option_at(position) {
                (range, (option.declaration(), vec![option.doc.to_string()]))
            } else {
                let (range, name, signature) = document.loop_at(position)?;
                let doc = builtin_doc(name).map(String::from);
                (range, (signature.to_string(), doc.into_iter().collect()))
            }
        }
    };
    let mut value = format!("```jsfx\n{code}\n```");
    for detail in details {
        value.push_str("\n\n");
        value.push_str(&detail);
    }
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(range),
    })
}

/// Returns code, and paragraphs to show under it
fn describe(document: &Document, symbol: &Symbol) -> (String, Vec<String>) {
    match symbol {
        Symbol::Function { path, function, .. } => (
            format!("function {}", function.signature()),
            defined_in(*path).into_iter().collect(),
        ),
        Symbol::BuiltinFunction(name) => {
            let mut signatures = Vec::new();
            let mut details = vec!["Builtin function".to_string()];
            for fun in document.builtin_functions(name) {
                signatures.push(builtin_signature(fun));
                if let MaybeContext::Some(context) = &fun.context {
                    details.extend(available_in(context));
                }
            }
            details.dedup();
            details.extend(builtin_doc(name).map(String::from));
            (signatures.join("\n"), details)
        }
        Symbol::Own {
            kind, identifier, ..
        } => {
            let kind = match kind {
                ListKind::Params => "Parameter",
                _ => "Local variable",
            };
            ((*identifier).to_string(), vec![kind.to_string()])
        }
        Symbol::Member { member, .. } => (
            format!("this.{member}"),
            vec!["Instance variable".to_string()],
        ),
        Symbol::Slider(slider) => {
            // The entire line
            let line = document.line_of_slider(slider);
            (line.to_string(), vec!["Slider".to_string()])
        }
        Symbol::BuiltinVariable(variable) => {
            let access = match (variable.readable, variable.writable) {
                (true, false) => "Builtin variable (read-only)",
                (false, true) => "Builtin variable (write-only)",
                _ => "Builtin variable",
            };
            let context = variable.context.as_ref().and_then(available_in);
            let doc = builtin_doc(&variable.name).map(String::from);
            let details = [Some(access.to_string()), context, doc];
            (
                variable.name.clone(),
                details.into_iter().flatten().collect(),
            )
        }
        Symbol::Global(name) => {
            let path = find_global(name, document).and_then(|(path, _)| path);
            // `regNN`
            let doc = builtin_doc(name).filter(|_| document.is_builtin_variable(name));
            let details = [
                Some("Global variable".to_string()),
                defined_in(path),
                doc.map(String::from),
            ];
            ((*name).to_string(), details.into_iter().flatten().collect())
        }
    }
}

fn defined_in(path: Option<&String>) -> Option<String> {
    let name = Path::new(path?).file_name()?.to_string_lossy();
    Some(format!("Defined in `{name}`"))
}

fn available_in(context: &Context) -> Option<String> {
    (!context.is_compatible_with_all()).then(|| format!("Only available in {context}"))
}

#[cfg(test)]
mod tests {
    use lsp_types::{HoverContents, Position, Range};

    use super::hover;
    use crate::lsp::code::{Code, tokenize};
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    /// Hovers the last occurrence of `name`, on the last line
    fn hover_last(source: &str, name: &str) -> Option<(String, Range)> {
        let import = "function imported(a, b*) (glob = 1);";
        let mut import = Code::new(Some("init"), &tokenize(import, 0..import.len()));
        import.path = Some("/dir/lib.jsfx-inc".to_string());
        let linked = Linked {
            before: vec![&import],
            ..Default::default()
        };
        let builtins = Builtins::new();
        let line = source.matches('\n').count();
        let column = source.lines().last().unwrap().rfind(name).unwrap();
        let position = Position::new(line.try_into().unwrap(), column.try_into().unwrap());
        let document = Document::new(source, &linked, &builtins);
        let hover = hover(&document, position, None)?;
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("Expected markdown");
        };
        Some((markup.value, hover.range.unwrap()))
    }

    /// `details` don't include the documentation of builtins
    #[track_caller]
    fn check_builtin(source: &str, name: &str, code: &str, details: &[&str], doc: &str) {
        let (value, range) = hover_last(source, name).unwrap();
        let details: String = details.iter().map(|text| format!("\n\n{text}")).collect();
        let start = format!("```jsfx\n{code}\n```{details}\n\n");
        let found = value.strip_prefix(&start);
        assert!(found.is_some_and(|text| text.starts_with(doc)), "{value}");
        let len = range.end.character - range.start.character;
        assert_eq!(usize::try_from(len).unwrap(), name.len());
    }

    #[track_caller]
    fn check(source: &str, name: &str, code: &str, details: &[&str]) {
        let (value, range) = hover_last(source, name).unwrap();
        let details: String = details.iter().map(|text| format!("\n\n{text}")).collect();
        assert_eq!(value, format!("```jsfx\n{code}\n```{details}"));
        let len = range.end.character - range.start.character;
        assert_eq!(usize::try_from(len).unwrap(), name.len());
    }

    #[test]
    fn functions() {
        let source = "@init\nfunction foo(a, b*) local(c) (c);\no.foo(1, 2)";
        check(source, "o.foo", "function foo(a, b*)", &[]);
        let details = ["Defined in `lib.jsfx-inc`"];
        let code = "function imported(a, b*)";
        check("@gfx\nimported(1, 2)", "imported", code, &details);
        let details = ["Builtin function"];
        let doc = "Returns a pseudorandom number";
        check_builtin("@init\nRAND()", "RAND", "rand([x])", &details, doc);
        // Hidden ones are still described
        let code = "set_bypass(index, value)";
        let source = "@init\nset_bypass(0, 1)";
        check_builtin(source, "set_bypass", code, &details, "**Obsolete**");
        let details = ["Builtin function", "Only available in @block, @sample"];
        let code = "midisend_str(offset, #str)";
        let doc = "Sends a MIDI message from a string";
        check_builtin("@block\nmidisend_str(", "midisend_str", code, &details, doc);
    }

    #[test]
    fn variables() {
        let function = "@init\nfunction f(par*) local(loc) instance(ins) (par.a; loc; ins; this.b)";
        check(function, "par.a", "par.a", &["Parameter"]);
        check(function, "loc", "loc", &["Local variable"]);
        check(function, "ins", "this.ins", &["Instance variable"]);
        check(function, "this.b", "this.b", &["Instance variable"]);
        check("@init\na = 1", "a", "a", &["Global variable"]);
        let details = ["Global variable", "Defined in `lib.jsfx-inc`"];
        check("@init\nglob", "glob", "glob", &details);
        let details = ["Builtin variable (read-only)"];
        check_builtin("@init\nsrate", "srate", "srate", &details, "Sample rate");
        let details = ["Global variable"];
        check_builtin("@init\nreg01", "reg01", "reg01", &details, "Shared by");
        let details = ["Builtin variable", "Only available in @gfx"];
        let doc = "Destination of drawing functions";
        check_builtin("@gfx\ngfx_dest", "gfx_dest", "gfx_dest", &details, doc);
    }

    #[test]
    fn loops() {
        let code = "while(condition) (code)";
        check_builtin("@init\nWhile (1) (", "While", code, &[], "Evaluates `code`");
        let code = "loop(count, code)";
        check_builtin("@init\nloop(1, 2)", "loop", code, &[], "Evaluates `code`");
    }

    #[test]
    fn sliders() {
        let slider = "slider1:foo=0<0,1,1>Foo";
        let source = format!("{slider}\r\n@init\r\nfoo");
        check(&source, "foo", slider, &["Slider"]);
        check(slider, "foo", slider, &["Slider"]);
    }

    #[test]
    fn options() {
        let source = "desc:é\r\noptions:no_meter, GMEM = a";
        check_builtin(source, "GMEM", "gmem=name", &[], "Shares `gmem[]`");
        check_builtin(source, "no_meter", "no_meter", &[], "Hides the meters");
        assert_eq!(hover_last("options:unknown", "unknown"), None);
        assert_eq!(hover_last("options:gmem=gfx_idle", "gfx_idle"), None);
        assert_eq!(hover_last("desc:no_meter", "no_meter"), None);
    }

    #[test]
    fn nothing() {
        assert_eq!(hover_last("@init\n1 + 1", "+"), None);
        assert_eq!(hover_last("@init\nunknown()", "unknown"), None);
    }
}
