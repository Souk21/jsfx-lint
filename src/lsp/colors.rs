//! Colors of the code, and the edits that change them. They are found in:
//!
//! - calls to `gfx_set` and `gfx_setpixel`
//! - assignments to `gfx_clear`
//! - consecutive assignments to `gfx_r`, `gfx_g`, `gfx_b`, and optionally `gfx_a`
//!
//! Colors that are written with literals can be edited. They are found from tokens, so this works on code that can't be
//! parsed. The other ones are computed from the AST and the constants of the program, and are only shown.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use lsp_types::{Color, ColorInformation, ColorPresentation, Range as LspRange, TextEdit};
use serde_json::{Value, json};

use super::code::{Token, TokenKind, find_position, split_sections, tokenize};
use super::{position, to_lsp_range};
use crate::arithmetic;
use crate::ast::Ast;
use crate::constants;
use crate::file::File;
use crate::iterators::ast_walk::AstWalk;
use crate::line_table::LineTable;
use crate::located_ast::LocatedAst;
use crate::location::LocationId;
use crate::operators::AssignmentOperator;
use crate::preprocessor::collect_preprocessor_ranges;
use crate::program::Program;

/// Red, green, blue and alpha. The next parameters of `gfx_set` are not a part of the color.
const COMPONENT_COUNT: usize = 4;
/// Same order as the parameters of `gfx_set`
const COMPONENT_VARIABLES: [&str; COMPONENT_COUNT] = ["gfx_r", "gfx_g", "gfx_b", "gfx_a"];
const PACKED_VARIABLE: &str = "gfx_clear";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorFunction {
    /// Every component is optional, except red
    Set,
    /// Red, green and blue
    SetPixel,
}

impl ColorFunction {
    fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("gfx_set") {
            Some(Self::Set)
        } else if name.eq_ignore_ascii_case("gfx_setpixel") {
            Some(Self::SetPixel)
        } else {
            None
        }
    }
    const fn accepts(self, param_count: usize) -> bool {
        match self {
            Self::Set => param_count > 0,
            Self::SetPixel => param_count == 3,
        }
    }
}

/// Response to `textDocument/documentColor`
#[derive(Debug)]
pub struct DocumentColor {
    info: ColorInformation,
    /// Not in the specification. If it's `false`, there is no `ColorPresentation` for this color.
    is_editable: bool,
}

impl DocumentColor {
    pub fn to_json(&self) -> Value {
        let ColorInformation { range, color } = &self.info;
        json!({"range": range, "color": color, "isEditable": self.is_editable})
    }
}

/// Color that is only made of literals
struct LiteralColor {
    /// From the name of the function or of the first variable, to the end of the call or of the last value
    range: Range<usize>,
    color: Color,
    syntax: Syntax,
}

enum Syntax {
    Call {
        function: ColorFunction,
        /// Between 1 and `COMPONENT_COUNT`
        components: Vec<Literal>,
    },
    /// e.g. `gfx_clear = 0x202020`
    Packed(Literal),
    /// `gfx_clear = red + green*256 + blue*65536`
    PackedSum([Literal; 3]),
    /// e.g. `gfx_r = 1; gfx_g = gfx_b = 0`
    Assignments(Vec<ComponentAssignment>),
}

/// Assigns the same value to one or several components, e.g. `gfx_r = gfx_g = 1`
struct ComponentAssignment {
    /// Index in `COMPONENT_VARIABLES`, and position of the name. Never empty.
    variables: Vec<(usize, Range<usize>)>,
    literal: Literal,
}

/// Components set by consecutive assignments
#[derive(Default)]
struct Components([Option<f64>; COMPONENT_COUNT]);

impl Components {
    fn has(&self, idx: usize) -> bool {
        self.0.get(idx).is_some_and(Option::is_some)
    }
    fn set(&mut self, idx: usize, value: f64) {
        if let Some(component) = self.0.get_mut(idx) {
            *component = Some(value);
        }
    }
    /// Returns `None` if a component is missing. Alpha is optional, as it's often set elsewhere.
    fn color(&self) -> Option<Color> {
        let [red, green, blue, alpha] = self.0;
        to_color(&[red?, green?, blue?, alpha.unwrap_or(1.0)])
    }
}

struct Literal {
    range: Range<usize>,
    value: f64,
}

/// `computed` are the colors that were found in the program of the document
pub fn document_colors(source: &str, computed: &[ColorInformation]) -> Vec<DocumentColor> {
    let lines = LineTable::new(source);
    let mut colors: Vec<_> = find_literal_colors(source)
        .into_iter()
        .map(|literal| DocumentColor {
            info: ColorInformation {
                range: range_in(source, &lines, &literal.range),
                color: literal.color,
            },
            is_editable: true,
        })
        .collect();
    // Literals can be computed too. The ranges can be different, e.g. if only alpha is not a literal.
    let is_literal = |info: &ColorInformation| {
        let next = colors.partition_point(|color| color.info.range.start < info.range.end);
        next.checked_sub(1)
            .and_then(|idx| colors.get(idx))
            .is_some_and(|color| info.range.start < color.info.range.end)
    };
    let others: Vec<_> = computed
        .iter()
        .filter(|info| !is_literal(info))
        .map(|info| DocumentColor {
            info: info.clone(),
            is_editable: false,
        })
        .collect();
    colors.extend(others);
    colors.sort_by_key(|color| color.info.range.start);
    colors
}

/// Returns how to write `color` in the code that contains `range`. Empty if it's not made of literals.
pub fn color_presentations(source: &str, range: LspRange, color: Color) -> Vec<ColorPresentation> {
    let offset = |position| find_position(source, position).map(|(_, offset)| offset);
    let (Some(start), Some(end)) = (offset(range.start), offset(range.end)) else {
        return Vec::new();
    };
    let presentation = find_literal_colors(source)
        .into_iter()
        .find(|literal| literal.range.start <= start && end <= literal.range.end)
        .and_then(|literal| present(source, &literal, color));
    presentation.into_iter().collect()
}

/// Never replaces the first name, so the editor keeps the square before it while the color changes
fn present(source: &str, literal: &LiteralColor, color: Color) -> Option<ColorPresentation> {
    let replacements = match &literal.syntax {
        Syntax::Call {
            function,
            components,
        } => edit_call(source, *function, components, color),
        Syntax::Packed(value) => vec![(value.range.clone(), format_packed(source, value, color))],
        Syntax::PackedSum(components) => components
            .iter()
            .zip(to_bytes(color))
            .map(|(literal, byte)| {
                let is_same = to_packed_bytes(literal.value).map(|[low, ..]| low) == Some(byte);
                let new_text = if is_same {
                    text_of(source, &literal.range).to_string()
                } else {
                    byte.to_string()
                };
                (literal.range.clone(), new_text)
            })
            .collect(),
        Syntax::Assignments(assignments) => edit_assignments(source, assignments, color),
    };
    let edited = replacements.first()?.0.start..replacements.last()?.0.end;
    let mut new_text = String::new();
    let mut copied_to = edited.start;
    for (range, replacement) in &replacements {
        // Names, operators, spaces and comments
        new_text += text_of(source, &(copied_to..range.start));
        new_text += replacement;
        copied_to = range.end;
    }
    let before = text_of(source, &(literal.range.start..edited.start));
    let after = text_of(source, &(edited.end..literal.range.end));
    let label = format!("{before}{new_text}{after}");
    let lines = LineTable::new(source);
    Some(ColorPresentation {
        label: label.split_whitespace().collect::<Vec<_>>().join(" "),
        text_edit: Some(TextEdit::new(range_in(source, &lines, &edited), new_text)),
        additional_text_edits: None,
    })
}

/// Text to write instead of some ranges, sorted by position
type Replacements = Vec<(Range<usize>, String)>;

fn edit_call(
    source: &str,
    function: ColorFunction,
    components: &[Literal],
    color: Color,
) -> Replacements {
    let targets = to_components(color);
    let [red, green, blue, alpha] = targets;
    let old_count = components.len();
    // The components that are missing are the same as red, except alpha, which is 1
    let count = if function == ColorFunction::SetPixel {
        old_count
    } else if old_count < 4 && !is_same_component(3, alpha, 1.0) {
        4
    } else if (old_count < 2 && !is_same_component(1, green, red))
        || (old_count < 3 && !is_same_component(2, blue, red))
    {
        3
    } else {
        old_count
    };
    // Follow the style of the call
    let omits_zero = omits_zero(source, components);
    let separator = match components {
        [first, second, ..] if text_of(source, &(first.range.end..second.range.start)) == "," => {
            ","
        }
        _ => ", ",
    };
    let mut replacements: Replacements = components
        .iter()
        .zip(targets)
        .enumerate()
        .map(|(idx, (literal, target))| {
            let new_text = edit_component(source, idx, literal, target, omits_zero);
            (literal.range.clone(), new_text)
        })
        .collect();
    if let Some((_, last)) = replacements.last_mut() {
        for target in targets.into_iter().take(count).skip(old_count) {
            *last += separator;
            *last += &format_component(target, omits_zero);
        }
    }
    replacements
}

/// Alpha is only changed if it's assigned
fn edit_assignments(
    source: &str,
    assignments: &[ComponentAssignment],
    color: Color,
) -> Replacements {
    let targets = to_components(color);
    let target_of = |idx: usize| targets.get(idx).copied().unwrap_or_default();
    let omits_zero = omits_zero(source, assignments.iter().map(|it| &it.literal));
    let edit = |assignment: &ComponentAssignment| {
        let ComponentAssignment { variables, literal } = assignment;
        let (first_idx, first_name) = variables.first()?;
        let is_kept = variables
            .iter()
            .all(|(idx, _)| is_same_component(*idx, literal.value, target_of(*idx)));
        let first_text = format_component(target_of(*first_idx), omits_zero);
        let is_shared = variables
            .iter()
            .all(|(idx, _)| format_component(target_of(*idx), omits_zero) == first_text);
        if is_kept || is_shared {
            let new_text = if is_kept {
                text_of(source, &literal.range).to_string()
            } else {
                first_text
            };
            return Some((literal.range.clone(), new_text));
        }
        // The components are not the same anymore: `gfx_r = gfx_g = 1` becomes `gfx_r = 1; gfx_g = 0`
        let second_name = variables.get(1).map(|(_, name)| name.start);
        let equals = second_name
            .map(|start| text_of(source, &(first_name.end..start)))
            // Not a comment or a line break
            .filter(|text| text.chars().all(|char| matches!(char, ' ' | '=')))
            .unwrap_or(" = ");
        let mut new_text = format!("{equals}{first_text}");
        for (idx, name) in variables.iter().skip(1) {
            new_text += "; ";
            new_text += text_of(source, name);
            new_text += equals;
            new_text += &format_component(target_of(*idx), omits_zero);
        }
        Some((first_name.end..literal.range.end, new_text))
    };
    assignments.iter().filter_map(edit).collect()
}

fn text_of<'a>(source: &'a str, range: &Range<usize>) -> &'a str {
    source.get(range.clone()).unwrap_or_default()
}

/// Is there a number like `.5`?
fn omits_zero<'a>(source: &str, literals: impl IntoIterator<Item = &'a Literal>) -> bool {
    literals
        .into_iter()
        .any(|literal| text_of(source, &literal.range).starts_with('.'))
}

/// Keeps the text of the literal if its value is the same
fn edit_component(
    source: &str,
    idx: usize,
    literal: &Literal,
    target: f64,
    omits_zero: bool,
) -> String {
    if is_same_component(idx, literal.value, target) {
        text_of(source, &literal.range).to_string()
    } else {
        format_component(target, omits_zero)
    }
}

/// Always in hexadecimal, as the components can't be read in a decimal number
fn format_packed(source: &str, literal: &Literal, color: Color) -> String {
    let text = text_of(source, &literal.range);
    let [red, green, blue] = to_bytes(color);
    if to_packed_bytes(literal.value) == Some([red, green, blue]) {
        return text.to_string();
    }
    let prefix = if text.starts_with('$') { "$x" } else { "0x" };
    if text.contains(|char| matches!(char, 'A'..='F')) {
        format!("{prefix}{blue:02X}{green:02X}{red:02X}")
    } else {
        format!("{prefix}{blue:02x}{green:02x}{red:02x}")
    }
}

fn to_components(color: Color) -> [f64; COMPONENT_COUNT] {
    [color.red, color.green, color.blue, color.alpha].map(f64::from)
}

/// Red, green and blue
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn to_bytes(color: Color) -> [u8; 3] {
    [color.red, color.green, color.blue]
        .map(|component| (component.clamp(0.0, 1.0) * 255.0).round() as u8)
}

/// Red, green and blue of a value of `gfx_clear`. Returns `None` if the framebuffer is not cleared, or if the value doesn't
/// fit in an `int`.
#[allow(clippy::cast_possible_truncation)]
fn to_packed_bytes(value: f64) -> Option<[u8; 3]> {
    if value <= -1.0 || value > f64::from(i32::MAX) {
        return None;
    }
    let [red, green, blue, _] = (value as i32).to_le_bytes();
    Some([red, green, blue])
}

fn unpack(value: f64) -> Option<Color> {
    let [red, green, blue] = to_packed_bytes(value)?.map(|byte| f32::from(byte) / 255.0);
    Some(Color {
        red,
        green,
        blue,
        alpha: 1.0,
    })
}

/// Editors use 8 bits for red, green and blue, and 3 decimals for alpha
#[allow(clippy::float_cmp)]
fn is_same_component(idx: usize, a: f64, b: f64) -> bool {
    let steps = if idx == 3 { 1000.0 } else { 255.0 };
    let round = |value: f64| (value.clamp(0.0, 1.0) * steps).round();
    round(a) == round(b)
}

/// 3 decimals are enough to tell apart the 256 values
fn format_component(value: f64, omits_zero: bool) -> String {
    let text = format!("{:.3}", value.clamp(0.0, 1.0));
    let text = text.trim_end_matches('0').trim_end_matches('.');
    match text.strip_prefix('0') {
        Some("") | None => text.to_string(),
        Some(decimals) if omits_zero => decimals.to_string(),
        Some(_) => text.to_string(),
    }
}

/// `values` are the first parameters of the call. The missing ones have the same default as in `gfx_set`.
fn to_color(values: &[f64]) -> Option<Color> {
    let red = *values.first()?;
    let component = |idx: usize, default: f64| {
        #[allow(clippy::cast_possible_truncation)]
        let value = values.get(idx).copied().unwrap_or(default).clamp(0.0, 1.0) as f32;
        value
    };
    Some(Color {
        red: component(0, red),
        green: component(1, red),
        blue: component(2, red),
        alpha: component(3, 1.0),
    })
}

fn range_in(source: &str, lines: &LineTable, range: &Range<usize>) -> LspRange {
    let to_position = |idx| {
        let (line, column) = lines.line_and_utf16_col(source, idx);
        position(line, column)
    };
    LspRange::new(to_position(range.start), to_position(range.end))
}

/// Sorted by position
fn find_literal_colors(source: &str) -> Vec<LiteralColor> {
    let blocks = collect_preprocessor_ranges(source);
    let (_, sections) = split_sections(source);
    let mut colors = Vec::new();
    for section in sections {
        let mut tokens = tokenize(source, section.range);
        tokens.retain(|token| {
            let is_comment = matches!(token.kind, TokenKind::CommentOrString { .. })
                && token.text.starts_with('/');
            !is_comment
        });
        for (idx, token) in tokens.iter().enumerate() {
            let next = tokens.get(idx + 1..).unwrap_or_default();
            if token.is_word(PACKED_VARIABLE) {
                colors.extend(parse_packed(source, token, next));
            } else if token.kind == TokenKind::Identifier
                && let Some(function) = ColorFunction::from_name(token.text)
            {
                colors.extend(parse_literal_call(source, function, token, next));
            }
        }
        colors.extend(find_literal_assignments(source, &tokens));
    }
    // The code may not be the one that is written if some of it is generated
    colors.retain(|color| {
        !blocks
            .iter()
            .any(|block| block.start < color.range.end && color.range.start < block.end)
    });
    colors.sort_by_key(|color| color.range.start);
    colors
}

/// `next` are the tokens after the name, without comments
fn parse_packed(source: &str, name: &Token, next: &[Token]) -> Option<LiteralColor> {
    let is_end = |tokens: &[Token]| {
        tokens
            .first()
            .is_none_or(|token| b";),:]".iter().any(|end| token.is(*end)))
    };
    let (first, rest) = split_literal(source, split_punctuation(next, b'=')?)?;
    if is_end(rest) {
        return Some(LiteralColor {
            range: name.start..first.range.end,
            color: unpack(first.value)?,
            syntax: Syntax::Packed(first),
        });
    }
    let (green, _, rest) = split_scaled(source, rest, 256.0)?;
    let (blue, end, rest) = split_scaled(source, rest, 65536.0)?;
    let components = [first, green, blue];
    // Otherwise, a component would change the other ones
    let is_byte = |value: f64| (0.0..=255.0).contains(&value) && value.fract() == 0.0;
    if !is_end(rest) || !components.iter().all(|literal| is_byte(literal.value)) {
        return None;
    }
    let [red, green, blue] = &components;
    Some(LiteralColor {
        range: name.start..end,
        color: unpack(
            blue.value
                .mul_add(65536.0, green.value.mul_add(256.0, red.value)),
        )?,
        syntax: Syntax::PackedSum(components),
    })
}

fn split_punctuation<'a, 'b>(tokens: &'a [Token<'b>], punctuation: u8) -> Option<&'a [Token<'b>]> {
    let (first, rest) = tokens.split_first()?;
    first.is(punctuation).then_some(rest)
}

/// Returns the literal at the start of `tokens`, and the tokens after it
fn split_literal<'a, 'b>(
    source: &str,
    tokens: &'a [Token<'b>],
) -> Option<(Literal, &'a [Token<'b>])> {
    let first = tokens.first()?;
    // `.5` is made of 2 tokens
    let len = if first.is(b'.') { 2 } else { 1 };
    let last = tokens.get(len - 1)?;
    let literal = parse_literal(source, first.start..last.end())?;
    Some((literal, tokens.get(len..)?))
}

/// Parses `+ literal * scale`. Also returns the end of the scale.
#[allow(clippy::float_cmp)]
fn split_scaled<'a, 'b>(
    source: &str,
    tokens: &'a [Token<'b>],
    scale: f64,
) -> Option<(Literal, usize, &'a [Token<'b>])> {
    let (literal, rest) = split_literal(source, split_punctuation(tokens, b'+')?)?;
    let (factor, rest) = split_literal(source, split_punctuation(rest, b'*')?)?;
    (factor.value == scale).then_some((literal, factor.range.end, rest))
}

/// `tokens` are the ones of a section, without comments
fn find_literal_assignments(source: &str, tokens: &[Token]) -> Vec<LiteralColor> {
    let mut colors = Vec::new();
    let mut run = Vec::new();
    let mut rest = tokens;
    let mut is_statement_start = true;
    while let Some((token, next)) = rest.split_first() {
        let parsed = if is_statement_start {
            parse_assignment(source, rest)
        } else {
            None
        };
        if let Some((assignment, after)) = parsed {
            let is_reassigned = run
                .iter()
                .flat_map(|previous: &ComponentAssignment| &previous.variables)
                .any(|(idx, _)| assignment.variables.iter().any(|(other, _)| other == idx));
            if is_reassigned {
                colors.extend(to_literal_color(std::mem::take(&mut run)));
            }
            run.push(assignment);
            rest = after;
            is_statement_start = false;
            continue;
        }
        if !token.is(b';') {
            colors.extend(to_literal_color(std::mem::take(&mut run)));
        }
        is_statement_start = token.is(b';') || token.is(b'(') || token.is(b',');
        rest = next;
    }
    colors.extend(to_literal_color(run));
    colors
}

/// Parses an entire statement, e.g. `gfx_r = gfx_g = 1`. Also returns the tokens after it.
fn parse_assignment<'a, 'b>(
    source: &str,
    tokens: &'a [Token<'b>],
) -> Option<(ComponentAssignment, &'a [Token<'b>])> {
    let mut variables: Vec<(usize, Range<usize>)> = Vec::new();
    let mut rest = tokens;
    while let Some((name, next)) = rest.split_first()
        && let Some(idx) = component_index(name.text)
    {
        if variables.iter().any(|(other, _)| *other == idx) {
            return None;
        }
        variables.push((idx, name.start..name.end()));
        rest = split_punctuation(next, b'=')?;
    }
    if variables.is_empty() {
        return None;
    }
    let (literal, rest) = split_literal(source, rest)?;
    let is_end = rest
        .first()
        .is_none_or(|token| token.is(b';') || token.is(b')') || token.is(b','));
    is_end.then_some((ComponentAssignment { variables, literal }, rest))
}

fn to_literal_color(assignments: Vec<ComponentAssignment>) -> Option<LiteralColor> {
    let mut components = Components::default();
    for ComponentAssignment { variables, literal } in &assignments {
        for (idx, _) in variables {
            components.set(*idx, literal.value);
        }
    }
    let start = assignments.first()?.variables.first()?.1.start;
    let end = assignments.last()?.literal.range.end;
    Some(LiteralColor {
        range: start..end,
        color: components.color()?,
        syntax: Syntax::Assignments(assignments),
    })
}

fn component_index(name: &str) -> Option<usize> {
    COMPONENT_VARIABLES
        .iter()
        .position(|variable| name.eq_ignore_ascii_case(variable))
}

/// `next` are the tokens after the name, without comments
fn parse_literal_call(
    source: &str,
    function: ColorFunction,
    name: &Token,
    next: &[Token],
) -> Option<LiteralColor> {
    let (_, tokens) = next.split_first().filter(|(first, _)| first.is(b'('))?;
    let mut components = Vec::new();
    // From the first token of the parameter to the last one
    let mut param: Option<Range<usize>> = None;
    let mut depth = 0_usize;
    for token in tokens {
        let is_end = depth == 0 && token.is(b')');
        if is_end || (depth == 0 && token.is(b',')) {
            if components.len() < COMPONENT_COUNT {
                components.push(parse_literal(source, param.take()?)?);
            }
            if is_end {
                if !function.accepts(components.len()) {
                    return None;
                }
                let values: Vec<_> = components.iter().map(|literal| literal.value).collect();
                return Some(LiteralColor {
                    range: name.start..token.end(),
                    color: to_color(&values)?,
                    syntax: Syntax::Call {
                        function,
                        components,
                    },
                });
            }
            continue;
        }
        if token.is(b'(') || token.is(b'[') {
            // Not a literal
            if components.len() < COMPONENT_COUNT {
                return None;
            }
            depth += 1;
        } else if token.is(b')') || token.is(b']') {
            depth = depth.checked_sub(1)?;
        } else if depth == 0 && token.is(b';') {
            // Not closed
            return None;
        }
        let start = param.map_or(token.start, |param| param.start);
        param = Some(start..token.end());
    }
    None
}

fn parse_literal(source: &str, range: Range<usize>) -> Option<Literal> {
    let text = source.get(range.clone())?;
    // Rust also parses `-1`, `inf` and `nan`
    if !text.starts_with(|first: char| first.is_ascii_digit() || first == '.' || first == '$') {
        return None;
    }
    let value = arithmetic::parse_number(text)?;
    Some(Literal { range, value })
}

/// Finds the colors that can be computed, in each one of `files`. `numbers` are the values of the constants, by the
/// location where they are read.
pub fn find_computed(
    program: &Program,
    files: &[Rc<File>],
    numbers: &HashMap<LocationId, f64>,
) -> Vec<Vec<ColorInformation>> {
    files
        .iter()
        .map(|file| colors_in(program, file, numbers))
        .collect()
}

fn colors_in(
    program: &Program,
    file: &Rc<File>,
    numbers: &HashMap<LocationId, f64>,
) -> Vec<ColorInformation> {
    let evaluate = |expression: &LocatedAst| {
        constants::evaluate(expression, &|location| numbers.get(&location.id()).copied())
    };
    let mut colors = Vec::new();
    // The ones that are already a part of a statement
    let mut seen_assignments = HashSet::new();
    for section in program.sections.values() {
        let chunks = section.chunks.iter();
        let roots = chunks
            .filter(|chunk| Rc::ptr_eq(&chunk.file, file))
            .filter_map(|chunk| chunk.ast.as_ref());
        for node in roots.flat_map(AstWalk::new) {
            let color = match &node.ast {
                Ast::FunCall {
                    params: Some(params),
                    uuid,
                    ..
                } => section
                    .uuid_to_fun_calls
                    .get(uuid)
                    .and_then(|call| call.fun.as_ref())
                    .filter(|function| function.is_builtin)
                    .and_then(|function| ColorFunction::from_name(function.name.as_str()))
                    .filter(|function| function.accepts(params.len()))
                    .and_then(|_| {
                        let components = params.iter().take(COMPONENT_COUNT);
                        let values: Option<Vec<_>> = components.map(evaluate).collect();
                        to_color(&values?)
                    }),
                Ast::Compound { expressions, .. } => {
                    colors.extend(computed_assignments(
                        expressions,
                        &evaluate,
                        &mut seen_assignments,
                    ));
                    None
                }
                Ast::Assignment {
                    operator: AssignmentOperator::Assign,
                    lhs,
                    rhs,
                } => {
                    if is_variable(lhs, PACKED_VARIABLE) {
                        evaluate(rhs).and_then(unpack)
                    } else {
                        if !seen_assignments.contains(&node.location.id()) {
                            colors.extend(computed_assignments(
                                std::slice::from_ref(node),
                                &evaluate,
                                &mut seen_assignments,
                            ));
                        }
                        None
                    }
                }
                _ => None,
            };
            if let Some(color) = color
                && !node.location.to_raw_range().in_preprocessor
            {
                let range = to_lsp_range(&node.location);
                colors.push(ColorInformation { range, color });
            }
        }
    }
    colors
}

fn is_variable(ast: &LocatedAst, name: &str) -> bool {
    matches!(&ast.ast, Ast::Identifier { value, .. } if value.eq_ignore_ascii_case(name))
}

/// Finds the colors set by consecutive assignments. Adds the assignments to `seen`, including nested ones.
fn computed_assignments(
    statements: &[LocatedAst],
    evaluate: &impl Fn(&LocatedAst) -> Option<f64>,
    seen: &mut HashSet<LocationId>,
) -> Vec<ColorInformation> {
    let mut colors = Vec::new();
    let mut run: Option<(Components, LspRange)> = None;
    let to_info = |(components, range): (Components, LspRange)| {
        let color = components.color()?;
        Some(ColorInformation { range, color })
    };
    for statement in statements {
        let mut variables = Vec::new();
        let mut value = statement;
        while let Ast::Assignment {
            operator: AssignmentOperator::Assign,
            lhs,
            rhs,
        } = &value.ast
            && let Some(idx) = lhs.ast.identifier().and_then(|name| component_index(name))
        {
            seen.insert(value.location.id());
            variables.push(idx);
            value = rhs;
        }
        let number = if variables.is_empty() || statement.location.to_raw_range().in_preprocessor {
            None
        } else {
            evaluate(value)
        };
        let is_reassigned = run
            .as_ref()
            .is_some_and(|(components, _)| variables.iter().any(|idx| components.has(*idx)));
        if number.is_none() || is_reassigned {
            colors.extend(run.take().and_then(to_info));
        }
        let Some(number) = number else {
            continue;
        };
        let statement_range = to_lsp_range(&statement.location);
        let (components, range) =
            run.get_or_insert_with(|| (Components::default(), statement_range));
        range.end = statement_range.end;
        for idx in variables {
            components.set(idx, number);
        }
    }
    colors.extend(run.and_then(to_info));
    colors
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::*;
    use crate::issue::IssueTracker;
    use crate::lsp::inlay_hints::inlay_hints;
    use crate::lsp::settings::HintSettings;

    /// Colors of the only file of a program, with the code of their calls
    fn find(source: &str) -> Vec<(String, [f32; 4], bool)> {
        let file = Rc::new(File::from_str(source).unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues);
        let hints = inlay_hints(&program, &issues, &[file], &HintSettings::default()).remove(0);
        document_colors(source, &hints.colors)
            .into_iter()
            .map(|DocumentColor { info, is_editable }| {
                let offset = |position| find_position(source, position).unwrap().1;
                let text = &source[offset(info.range.start)..offset(info.range.end)];
                let Color {
                    red,
                    green,
                    blue,
                    alpha,
                } = info.color;
                (text.to_string(), [red, green, blue, alpha], is_editable)
            })
            .collect()
    }

    /// `code` only contains one call
    #[track_caller]
    fn check(code: &str, expected: impl Into<Option<([f32; 4], bool)>>) {
        let found = find(&format!("@gfx\n{code};\n"));
        let found: Vec<_> = found
            .into_iter()
            .map(|(_, color, is_editable)| (color, is_editable))
            .collect();
        assert_eq!(found, Vec::from_iter(expected.into()), "{code}");
    }

    /// Changes the color of the only call of `code`
    fn edit(code: &str, [red, green, blue, alpha]: [f32; 4]) -> String {
        let source = format!("@gfx\n{code}");
        let color = Color {
            red,
            green,
            blue,
            alpha,
        };
        let info = document_colors(&source, &[]).remove(0).info;
        let edit = |source: &str, range| {
            let presentation = color_presentations(source, range, color).remove(0);
            let edit = presentation.text_edit.unwrap();
            let offset = |position| find_position(source, position).unwrap().1;
            let (start, end) = (offset(edit.range.start), offset(edit.range.end));
            let mut edited = source.to_string();
            edited.replace_range(start..end, &edit.new_text);
            let lines = LineTable::new(&edited);
            let new_range = range_in(&edited, &lines, &(start..start + edit.new_text.len()));
            (edited, new_range)
        };
        let (edited, new_range) = edit(&source, info.range);
        // Editors then ask for the range of the previous edit
        assert_eq!(edit(&edited, new_range).0, edited);
        edited.strip_prefix("@gfx\n").unwrap().to_string()
    }

    #[test]
    fn literals() {
        check("gfx_set(1, 0.5, .25, 0.75)", ([1.0, 0.5, 0.25, 0.75], true));
        check("GFX_SET ( 1. , 0, 0x1 )", ([1.0, 0.0, 1.0, 1.0], true));
        // Default values
        check("gfx_set(.5)", ([0.5, 0.5, 0.5, 1.0], true));
        check("gfx_set(.5, 1)", ([0.5, 1.0, 0.5, 1.0], true));
        check("gfx_set(255, 0, 0)", ([1.0, 0.0, 0.0, 1.0], true));
        check(
            "gfx_set(1, // red\n0 /* green, */, 0)",
            ([1.0, 0.0, 0.0, 1.0], true),
        );
        // The other parameters are not a part of the color
        check(
            "gfx_set(1, 0, 0, 1, mode[(1;2)], x)",
            ([1.0, 0.0, 0.0, 1.0], true),
        );
        check("x ? (gfx_set(1))", ([1.0; 4], true));
    }

    #[test]
    fn computed() {
        check("gfx_set(1/2, -1, (0.25))", ([0.5, 0.0, 0.25, 1.0], false));
        check("gfx_set(!0 && 2)", ([1.0; 4], false));
        check(
            "red = 0.5; gfx_set(red, red / 2, 0, RED * 1.5)",
            ([0.5, 0.25, 0.0, 0.75], false),
        );
        check(
            "function f() (gfx_set(red)); red = 0.5; f()",
            ([0.5, 0.5, 0.5, 1.0], false),
        );
        assert_eq!(
            find("@init\nr = 1;\n@gfx\ngfx_set(r, 0, 0); gfx_set(0, 1, 0);\n"),
            [
                ("gfx_set(r, 0, 0)".into(), [1.0, 0.0, 0.0, 1.0], false),
                ("gfx_set(0, 1, 0)".into(), [0.0, 1.0, 0.0, 1.0], true),
            ]
        );
    }

    #[test]
    fn unknown() {
        check("gfx_set(mouse_x)", None);
        check("gfx_set(1, 0, 0, mouse_x)", None);
        check("gfx_set(sin(1))", None);
        check("a = 1; gfx_set(a); a = 0", None);
        check("function f(a) (gfx_set(a)); a = 1; f(a)", None);
        check("function f() (gfx_set(this.a)); o.a = 1; o.f()", None);
        check("function f() local(a) (gfx_set(a)); a = 1; f()", None);
        check("gfx_set()", None);
        check("gfx_set(\"a\")", None);
        check("// gfx_set(1)\n\"gfx_set(1)\"", None);
        check("foo(gfx_set, 1)", None);
    }

    #[test]
    fn code_that_cannot_be_parsed() {
        check("gfx_set(1, 0, 0); a = (", ([1.0, 0.0, 0.0, 1.0], true));
        check("gfx_set(1, 0, 0", None);
        check("gfx_set(1, , 0)", None);
        check("gfx_set(1, 0 0)", None);
        check("gfx_set(1]", None);
        assert!(find("desc:gfx_set(1)\n").is_empty());
    }

    #[test]
    fn generated_code() {
        assert!(find("@gfx\n<? printf(\"gfx_set(1);\") ?>\n").is_empty());
        check(
            "gfx_set(1, <? printf(\"0, 0\") ?>)",
            ([1.0, 0.0, 0.0, 1.0], false),
        );
        check("<? x = 1; ?>gfx_set(1)", ([1.0; 4], true));
    }

    #[test]
    fn positions_are_in_utf16() {
        let source = "@gfx\n/* é😀 */ gfx_set(1);\n";
        let range = document_colors(source, &[]).remove(0).info.range;
        let expected = LspRange::new(Position::new(1, 10), Position::new(1, 20));
        assert_eq!(range, expected);
        assert_eq!(
            color_presentations(source, range, to_color(&[0.0]).unwrap()).len(),
            1
        );
    }

    #[test]
    fn edits() {
        let teal = [0.0, 128.0 / 255.0, 0.5, 1.0];
        assert_eq!(edit("gfx_set(1, 0, 0);", teal), "gfx_set(0, 0.502, 0.5);");
        assert_eq!(edit("gfx_set(.1,.2,.3)", teal), "gfx_set(0,.502,.5)");
        // Only what changed
        assert_eq!(
            edit(
                "gfx_set( 1 /* r */,\n  0.50196, 2, 1.0, x)",
                [0.2, 128.0 / 255.0, 1.0, 1.0]
            ),
            "gfx_set( 0.2 /* r */,\n  0.50196, 2, 1.0, x)"
        );
        assert_eq!(
            edit("gfx_set(1, 1, 1, .5)", [1.0; 4]),
            "gfx_set(1, 1, 1, 1)"
        );
    }

    #[test]
    fn edits_that_add_parameters() {
        let gray = [0.2, 0.2, 0.2, 1.0];
        assert_eq!(edit("gfx_set(1)", gray), "gfx_set(0.2)");
        assert_eq!(edit("gfx_set(1)", [1.0, 0.0, 1.0, 1.0]), "gfx_set(1, 0, 1)");
        assert_eq!(
            edit("gfx_set(.5)", [0.2, 0.2, 0.2, 0.5]),
            "gfx_set(.2, .2, .2, .5)"
        );
        assert_eq!(
            edit("gfx_set(1, 0)", [1.0, 0.2, 1.0, 1.0]),
            "gfx_set(1, 0.2)"
        );
        assert_eq!(
            edit("gfx_set(1,0)", [1.0, 0.0, 0.2, 1.0]),
            "gfx_set(1,0,0.2)"
        );
        assert_eq!(
            edit("gfx_set(1, 0, 0)", [1.0, 0.0, 0.0, 0.25]),
            "gfx_set(1, 0, 0, 0.25)"
        );
    }

    #[test]
    fn set_pixel() {
        check("gfx_setpixel(1, 0.5, 0)", ([1.0, 0.5, 0.0, 1.0], true));
        check("gfx_setpixel(1/2, 0, 0)", ([0.5, 0.0, 0.0, 1.0], false));
        check("gfx_setpixel(gfx_r, gfx_g, gfx_b)", None);
        // There is no alpha
        assert_eq!(
            edit("gfx_setPixel(1, 0, 0)", [0.0, 0.2, 0.0, 0.5]),
            "gfx_setPixel(0, 0.2, 0)"
        );
    }

    #[test]
    fn clear() {
        let color = |red: u8, green: u8, blue: u8| {
            let [red, green, blue] = [red, green, blue].map(|byte| f32::from(byte) / 255.0);
            [red, green, blue, 1.0]
        };
        check("gfx_clear = 0x332211", (color(0x11, 0x22, 0x33), true));
        check("GFX_CLEAR=$xFF", (color(255, 0, 0), true));
        check("gfx_clear = 65280", (color(0, 255, 0), true));
        check("x ? gfx_clear = 0 : 1", (color(0, 0, 0), true));
        check("gfx_clear = 1 + 2*256 + 3 * 65536", (color(1, 2, 3), true));
        // Too big for a component
        check("gfx_clear = 256 + 0*256 + 0*65536", (color(0, 1, 0), false));
        check("gfx_clear = 1 | (2 << 8)", (color(1, 2, 0), false));
        check("bg = 0x332211; gfx_clear = bg", (color(17, 34, 51), false));
        check("gfx_clear = -0.5", (color(0, 0, 0), false));
        // Not cleared
        check("gfx_clear = -1", None);
        check("gfx_clear = 0xffffffff", None);
        check("gfx_clear = mouse_x", None);
        check("gfx_clear == 0", None);
        check("gfx_clear += 1", None);
        check("a.gfx_clear = 1", None);
        assert_eq!(
            find("@init\ngfx_clear = 255"),
            [("gfx_clear = 255".into(), color(255, 0, 0), true)]
        );
    }

    #[test]
    fn clear_edits() {
        let color = [1.0, 0.2, 10.0 / 255.0, 0.5];
        assert_eq!(edit("gfx_clear = 0;", color), "gfx_clear = 0x0a33ff;");
        assert_eq!(edit("gfx_clear=$xABCDEF", color), "gfx_clear=$x0A33FF");
        assert_eq!(edit("gfx_clear = 0", [0.0; 4]), "gfx_clear = 0");
        assert_eq!(
            edit("gfx_clear = 0 + 51*256 + 0 * 65536;", color),
            "gfx_clear = 255 + 51*256 + 10 * 65536;"
        );
    }

    #[test]
    fn assignments() {
        let red = [1.0, 0.0, 0.0, 1.0];
        check("gfx_r = 1; gfx_g = 0; gfx_b = 0", (red, true));
        check(
            "gfx_r = 1;\ngfx_g = gfx_b = 0; // red\ngfx_a = .5",
            ([1.0, 0.0, 0.0, 0.5], true),
        );
        check("gfx_a=gfx_r=gfx_g=gfx_b=1", ([1.0; 4], true));
        check("x ? (gfx_g = gfx_b = 0; gfx_r = 1)", (red, true));
        // Alpha is often computed
        check(
            "gfx_r = 1; gfx_g = 0; gfx_b = 0; gfx_a = mouse_x",
            (red, true),
        );
        check("gfx_a = 1/2; gfx_r = 1; gfx_g = 0; gfx_b = 0", (red, true));

        check("c = 1; gfx_r = c; gfx_g = gfx_b = 0", (red, false));
        check(
            "c = 1; gfx_a = gfx_r = gfx_g = gfx_b = c",
            ([1.0; 4], false),
        );
        check("c = 1; x ? gfx_r = gfx_g = gfx_b = c", ([1.0; 4], false));
        check(
            "gfx_r = gfx_g = gfx_b = 1/2; gfx_a = 1/4",
            ([0.5, 0.5, 0.5, 0.25], false),
        );

        check("gfx_r = 1; gfx_g = 0", None);
        check("gfx_r = 1; gfx_g = 0; gfx_b = mouse_x", None);
        check("gfx_r = 1; gfx_g = 0; foo(); gfx_b = 0", None);
        check("gfx_r = 1; gfx_g = 0; gfx_b += 1", None);
        // Only the first one is conditional
        check("x ? gfx_r = 1; gfx_g = 0; gfx_b = 0", None);
        assert_eq!(
            find("@gfx\ngfx_r=gfx_g=gfx_b=1; gfx_r=gfx_g=gfx_b=0;"),
            [
                ("gfx_r=gfx_g=gfx_b=1".into(), [1.0; 4], true),
                ("gfx_r=gfx_g=gfx_b=0".into(), [0.0, 0.0, 0.0, 1.0], true),
            ]
        );
    }

    #[test]
    fn assignments_edits() {
        let color = [0.2, 0.4, 0.4, 0.5];
        assert_eq!(
            edit("gfx_r = 1;\n gfx_b = 0; /* a */ gfx_g = 0.4;", color),
            "gfx_r = 0.2;\n gfx_b = 0.4; /* a */ gfx_g = 0.4;"
        );
        assert_eq!(
            edit("gfx_r=1; gfx_g=gfx_b=.1; gfx_a=1", color),
            "gfx_r=.2; gfx_g=gfx_b=.4; gfx_a=.5"
        );
        assert_eq!(
            edit("x ? (gfx_r= gfx_g= gfx_b= 1);", color),
            "x ? (gfx_r= 0.2; gfx_g= 0.4; gfx_b= 0.4);"
        );
        assert_eq!(
            edit("gfx_r /* a */ = gfx_g = gfx_b = 1;", color),
            "gfx_r = 0.2; gfx_g = 0.4; gfx_b = 0.4;"
        );
    }

    #[test]
    fn every_edited_value_is_read_back() {
        for value in 0..=255_u8 {
            let expected = f64::from(value) / 255.0;
            let read = arithmetic::parse_number(&format_component(expected, true)).unwrap();
            assert!(is_same_component(0, read, expected), "{value}");
        }
    }

    #[test]
    fn computed_colors_have_no_presentation() {
        let source = "@gfx\ngfx_set(1/2);\n";
        let range = LspRange::new(Position::new(1, 0), Position::new(1, 12));
        let color = to_color(&[1.0]).unwrap();
        assert!(color_presentations(source, range, color).is_empty());
        let outside = LspRange::new(Position::new(9, 0), Position::new(9, 1));
        assert!(color_presentations(source, outside, color).is_empty());
    }
}
