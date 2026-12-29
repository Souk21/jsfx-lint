//! Outline of a document: its sliders, and its sections with their functions

use std::ops::Range;

use lsp_types::{DocumentSymbol, SymbolKind};

use super::code::{Function, Name};
use super::symbol::Document;

pub fn outline(document: &Document) -> Vec<DocumentSymbol> {
    let sliders = document.sliders.iter().map(|slider| {
        let name = document.source.get(slider.range.clone());
        let (_, line) = document.line_at(slider.range.start);
        let detail = Some(slider.description.to_string());
        let kind = SymbolKind::VARIABLE;
        let name = name.unwrap_or_default();
        symbol(document, name, detail, kind, line, slider.range.clone())
    });
    let sections = document.sections.iter().zip(&document.codes);
    let sections = sections.map(|(section, code)| {
        let (header, header_range) = document.line_at(section.header_start);
        let range = section.header_start..section.range.end;
        let functions = code.functions.iter().filter_map(|function| {
            let name = function.name.as_ref()?;
            Some(function_symbol(document, function, name, section.range.end))
        });
        DocumentSymbol {
            children: Some(functions.collect()),
            ..symbol(
                document,
                header.trim_end(),
                None,
                SymbolKind::NAMESPACE,
                range,
                header_range,
            )
        }
    });
    sliders.chain(sections).collect()
}

fn function_symbol(
    document: &Document,
    function: &Function,
    name: &Name,
    section_end: usize,
) -> DocumentSymbol {
    let name_range = name.start..name.start + name.text.len();
    let start = function.start.saturating_sub("function".len());
    // `function.end` is before the closing parenthesis, and the function may not be closed
    let is_closed = document.source.as_bytes().get(function.end) == Some(&b')');
    let end = function.end.saturating_add(usize::from(is_closed));
    let end = end.min(section_end).max(name_range.end);
    symbol(
        document,
        &name.text,
        Some(function.signature()),
        SymbolKind::FUNCTION,
        start..end,
        name_range,
    )
}

/// `selection` must be in `range`, or editors reject the entire outline
#[allow(deprecated)] // `deprecated` has to be set, as there is no `Default`
fn symbol(
    document: &Document,
    name: &str,
    detail: Option<String>,
    kind: SymbolKind,
    range: Range<usize>,
    selection: Range<usize>,
) -> DocumentSymbol {
    DocumentSymbol {
        name: name.to_string(),
        detail,
        kind,
        tags: None,
        deprecated: None,
        range: document.to_range(range),
        selection_range: document.to_range(selection),
        children: None,
    }
}

#[cfg(test)]
mod tests {
    use lsp_types::{DocumentSymbol, Position, Range};

    use super::outline;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    fn symbols(source: &str) -> Vec<DocumentSymbol> {
        fn check_ranges(symbol: &DocumentSymbol) {
            let (range, selection) = (symbol.range, symbol.selection_range);
            assert!(range.start <= selection.start && selection.end <= range.end);
            assert!(!symbol.name.is_empty());
            for child in symbol.children.iter().flatten() {
                assert!(range.start <= child.range.start && child.range.end <= range.end);
                check_ranges(child);
            }
        }
        let builtins = Builtins::new();
        let symbols = outline(&Document::new(source, &Linked::default(), &builtins));
        symbols.iter().for_each(check_ranges);
        symbols
    }

    fn range(start: (u32, u32), end: (u32, u32)) -> Range {
        Range::new(Position::new(start.0, start.1), Position::new(end.0, end.1))
    }

    #[test]
    fn nested_symbols() {
        let source = "desc:a\r\nslider1:foo=0<0,1,1>Foo\r\nslider2:0<0,1,1>Bar\r\n@init\r\n/* é😀 */ function f(a, b*)\r\n(\r\n  a;\r\n);\r\n@gfx 10 20\r\n";
        let symbols = symbols(source);
        let names: Vec<_> = symbols.iter().map(|symbol| symbol.name.as_str()).collect();
        assert_eq!(names, ["foo", "slider2", "@init", "@gfx 10 20"]);
        assert_eq!(symbols[0].detail.as_deref(), Some("Foo"));
        assert_eq!(symbols[0].range, range((1, 0), (1, 23)));
        assert_eq!(symbols[0].selection_range, range((1, 8), (1, 11)));
        assert_eq!(symbols[2].range, range((3, 0), (8, 0)));
        assert_eq!(symbols[2].selection_range, range((3, 0), (3, 5)));
        let functions = symbols[2].children.as_ref().unwrap();
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0].name, "f");
        assert_eq!(functions[0].detail.as_deref(), Some("f(a, b*)"));
        assert_eq!(functions[0].range, range((4, 10), (7, 1)));
        assert_eq!(functions[0].selection_range, range((4, 19), (4, 20)));
    }

    #[test]
    fn unfinished_code() {
        for source in [
            "@",
            "@init",
            "@init\nfunction",
            "@init\nfunction f",
            "@init\nfunction f(",
            "@init\nfunction f() (\n@gfx\n",
            "@init\nfunction f() (\nfunction g() local(\n@gfx\n",
            "@init\nfunction f)",
            "@init\nfunction f()é",
            "slider1:",
            "slider1:=0<",
        ] {
            symbols(source);
        }
    }
}
