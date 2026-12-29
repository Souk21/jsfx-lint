//! Highlighting that depends on what each name refers to. Editors apply it on top of their own syntax highlighting, so names
//! that can't be resolved are left out.

use std::ops::Range;

use lsp_types::{
    Position, SemanticToken, SemanticTokenModifier, SemanticTokenType, SemanticTokensLegend,
};

use super::code::ListKind;
use super::symbol::{Document, Occurrence, OccurrenceKind, Symbol};

/// The discriminant is the index in `TYPES`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type {
    Variable,
    Parameter,
    Property,
    Function,
}

const TYPES: [SemanticTokenType; 4] = [
    SemanticTokenType::VARIABLE,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::FUNCTION,
];

/// Not in the specification. The VS Code extension gives them a color.
const GLOBAL_MODIFIER: SemanticTokenModifier = SemanticTokenModifier::new("global");
const SLIDER_MODIFIER: SemanticTokenModifier = SemanticTokenModifier::new("slider");

const MODIFIERS: [SemanticTokenModifier; 3] = [
    SemanticTokenModifier::DEFAULT_LIBRARY,
    GLOBAL_MODIFIER,
    SLIDER_MODIFIER,
];

/// Bits, in the same order as `MODIFIERS`
const NO_MODIFIER: u32 = 0;
const BUILTIN: u32 = 1;
const GLOBAL: u32 = 1 << 1;
const SLIDER: u32 = 1 << 2;

type Highlight = (Type, u32);

pub fn legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: TYPES.to_vec(),
        token_modifiers: MODIFIERS.to_vec(),
    }
}

pub fn semantic_tokens(document: &Document) -> Vec<SemanticToken> {
    encode(document, highlights(document))
}

/// Sorted by position
fn highlights(document: &Document) -> Vec<(Range<usize>, Highlight)> {
    // `sliderN` is a keyword where the slider is defined
    let sliders = document
        .sliders
        .iter()
        .filter(|slider| slider.identifier.is_some())
        .map(|slider| (slider.range.clone(), (Type::Variable, SLIDER)));
    let mut highlights: Vec<_> = sliders.collect();
    for occurrence in document.own_occurrences() {
        let start = occurrence.name.start;
        let end = start + occurrence.name.text.len();
        if matches!(occurrence.kind, OccurrenceKind::Call(_)) {
            highlight_call(document, &occurrence, &mut highlights);
        } else if let Some(symbol) = document.resolve(&occurrence) {
            let start = start + this_len(&symbol);
            highlights.push((start..end, highlight(document, &symbol)));
        }
    }
    highlights.sort_by_key(|(range, _)| range.start);
    highlights
}

/// In `foo.bar()`, `foo` is a variable if the function is `bar`
fn highlight_call<'a>(
    document: &'a Document,
    call: &Occurrence<'a>,
    highlights: &mut Vec<(Range<usize>, Highlight)>,
) {
    let name = &call.name.text;
    let end = call.name.start + name.len();
    let function = document.resolve(call);
    let function_len = match &function {
        Some(Symbol::Function { name, .. }) => name.text.len(),
        Some(_) => name.len(),
        // Its import may not be known yet
        None => name.rsplit('.').next().map_or(0, str::len),
    };
    let function_start = end.saturating_sub(function_len);
    if let Some(function) = &function {
        highlights.push((function_start..end, highlight(document, function)));
    }
    if function_start > call.name.start
        && let Some(object) = document.resolve_object(call)
    {
        // Without the `.`
        let range = call.name.start + this_len(&object)..function_start - 1;
        highlights.push((range, highlight(document, &object)));
    }
}

/// Length of the `this.` before the name of a variable, as `this` is a keyword
fn this_len(symbol: &Symbol) -> usize {
    match symbol {
        // `#this`
        Symbol::Member { member, .. } if member == "#" => 0,
        Symbol::Member {
            member,
            declaration: None,
            ..
        } if member.starts_with('#') => "#this.".len(),
        Symbol::Member {
            declaration: None, ..
        } => "this.".len(),
        _ => 0,
    }
}

fn highlight(document: &Document, symbol: &Symbol) -> Highlight {
    match symbol {
        Symbol::Function { .. } => (Type::Function, NO_MODIFIER),
        Symbol::BuiltinFunction(_) => (Type::Function, BUILTIN),
        Symbol::Own {
            kind: ListKind::Params,
            ..
        } => (Type::Parameter, NO_MODIFIER),
        Symbol::Own { .. } => (Type::Variable, NO_MODIFIER),
        Symbol::Member { .. } => (Type::Property, NO_MODIFIER),
        Symbol::Slider(_) => (Type::Variable, SLIDER),
        Symbol::BuiltinVariable(_) => (Type::Variable, BUILTIN),
        // `regNN`
        Symbol::Global(name) if document.is_builtin_variable(name) => (Type::Variable, BUILTIN),
        Symbol::Global(_) => (Type::Variable, GLOBAL),
    }
}

/// Each position is relative to the previous one
fn encode(document: &Document, highlights: Vec<(Range<usize>, Highlight)>) -> Vec<SemanticToken> {
    let mut previous = Position::default();
    let mut previous_end = 0;
    let mut tokens = Vec::new();
    for (range, (token_type, modifiers)) in highlights {
        // Tokens can't overlap or be empty
        if range.start < previous_end || range.is_empty() {
            continue;
        }
        previous_end = range.end;
        let range = document.to_range(range);
        let (start, end) = (range.start, range.end);
        let delta_line = start.line.saturating_sub(previous.line);
        let line_start = if delta_line == 0 {
            previous.character
        } else {
            0
        };
        tokens.push(SemanticToken {
            delta_line,
            delta_start: start.character.saturating_sub(line_start),
            length: end.character.saturating_sub(start.character),
            token_type: token_type as u32,
            token_modifiers_bitset: modifiers,
        });
        previous = start;
    }
    tokens
}

#[cfg(test)]
mod tests {
    use lsp_types::SemanticToken;

    use super::{MODIFIERS, TYPES, semantic_tokens};
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    /// Decodes the tokens, as `text:type.modifier`
    fn tokens(source: &str) -> Vec<String> {
        let builtins = Builtins::new();
        let tokens = semantic_tokens(&Document::new(source, &Linked::default(), &builtins));
        let lines: Vec<Vec<u16>> = source
            .split('\n')
            .map(|line| line.encode_utf16().collect())
            .collect();
        let index = |value: u32| usize::try_from(value).unwrap();
        let (mut line, mut column) = (0, 0);
        let mut decoded = Vec::new();
        for token in tokens {
            if token.delta_line > 0 {
                column = 0;
            }
            line += index(token.delta_line);
            column += index(token.delta_start);
            let text = &lines[line][column..column + index(token.length)];
            let mut text = String::from_utf16(text).unwrap();
            text.push(':');
            text.push_str(TYPES[index(token.token_type)].as_str());
            for (idx, modifier) in MODIFIERS.iter().enumerate() {
                if token.token_modifiers_bitset & (1 << idx) != 0 {
                    text.push('.');
                    text.push_str(modifier.as_str());
                }
            }
            decoded.push(text);
        }
        decoded
    }

    #[track_caller]
    fn check(source: &str, expected: &str) {
        let expected: Vec<_> = expected.split_whitespace().collect();
        assert_eq!(tokens(source), expected, "{source}");
    }

    #[test]
    fn variables() {
        check(
            "@init\n/* é😀 */ a = SRATE + spl0 + reg01;\r\n\r\n#s = \"a\"; x.y; // a",
            "a:variable.global SRATE:variable.defaultLibrary spl0:variable.defaultLibrary \
             reg01:variable.defaultLibrary #s:variable.global x.y:variable.global",
        );
    }

    #[test]
    fn function_scope() {
        check(
            "@init\nfunction f(a*) local(b) static(c) instance(d) global(e) (a.x; b; c; d; e; this.g; g);\nb;",
            "f:function a:parameter b:variable c:variable d:property e:variable.global \
             a.x:parameter b:variable c:variable d:property e:variable.global g:property \
             g:variable.global b:variable.global",
        );
    }

    #[test]
    fn calls() {
        check(
            "@init\nfunction f() (this.o.f(); this.f());\nfunction a.g(p*) (p.f());\nf(); o.f(); o.a.g(1); a.g(1); abs(1);",
            "f:function o:property f:function f:function \
             a.g:function p:parameter p:parameter f:function \
             f:function o:variable.global f:function o:variable.global a.g:function a.g:function \
             abs:function.defaultLibrary",
        );
        // The function may be in an import
        check("@init\no.unknown(); unknown();", "o:variable.global");
        check("@init\nwhile(1) (loop(1, a));", "a:variable.global");
    }

    #[test]
    fn sliders() {
        check(
            "slider1:foo=0<0,1,1>Foo\nslider2:0<0,1,1>Bar\n@init\nfoo; slider2; slider3;",
            "foo:variable.slider foo:variable.slider slider2:variable.slider \
             slider3:variable.defaultLibrary",
        );
    }

    #[test]
    fn unfinished_code() {
        check(
            "@init\nfunction f(a) (\na = (b",
            "f:function a:parameter a:parameter b:variable.global",
        );
        for source in [
            "",
            "desc:a",
            "@",
            "@init\nthis.",
            "@init\nthis..(",
            "@init\n.a()",
        ] {
            let tokens: Vec<_> = tokens(source);
            assert!(tokens.iter().all(|token| !token.starts_with(':')));
        }
    }

    #[test]
    fn positions_are_relative() {
        let builtins = Builtins::new();
        let tokens = semantic_tokens(&Document::new(
            "@init\na; b;\n c;",
            &Linked::default(),
            &builtins,
        ));
        let deltas: Vec<_> = tokens
            .iter()
            .map(
                |SemanticToken {
                     delta_line,
                     delta_start,
                     ..
                 }| (*delta_line, *delta_start),
            )
            .collect();
        assert_eq!(deltas, [(1, 0), (0, 3), (1, 1)]);
    }
}
