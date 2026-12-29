//! Shows the value of the variables that never change where they are read, the index of the sliders, the names of the
//! channels, the meaning of some numbers (`magic_numbers.rs`), the names of the parameters in calls
//! (`call_hints.rs`), and what ends at a parenthesis (`block_ends.rs`). Also finds the colors that depend on these values.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use lsp_types::{
    ColorInformation, InlayHint, InlayHintKind, InlayHintLabel, InlayHintTooltip, Position,
};

use super::settings::{HintKind, HintSettings};
use super::{block_ends, call_hints, colors, magic_numbers, to_lsp_range};
use crate::IssueKind;
use crate::access::var_kind::VarKind;
use crate::access::{Info, Origin};
use crate::constants::{self, Constant};
use crate::file::File;
use crate::issue::IssueTracker;
use crate::location::LocationId;
use crate::meta::Meta;
use crate::program::Program;
use crate::value::Value;
use crate::variables::{MaybeBoundToSlider, is_bound_to_slider};

/// Longer numbers are truncated, if they have decimals
const MAX_LABEL_LEN: usize = 10;
/// Significant digits of the numbers that are truncated
const MAX_DIGITS: usize = 6;
/// Longer strings are truncated (in chars)
const MAX_STRING_LEN: usize = 20;
/// Same, for what is at the start of a block
const MAX_BLOCK_LEN: usize = 40;

/// Exact value of the constants, by the position of the end of their name, where they are read
pub type ConstantValues = BTreeMap<Position, String>;

#[derive(Debug, Default, Clone)]
pub struct Hints {
    pub hints: Vec<InlayHint>,
    /// For hover
    pub values: ConstantValues,
    /// Colors of the calls that only depend on constants and literals
    pub colors: Vec<ColorInformation>,
}

impl Hints {
    /// Whether the editor would show the same hints. Ignores the values and the colors.
    pub fn has_same_hints(&self, other: &Self) -> bool {
        // They don't implement `PartialEq`
        let to_json = |hints: &Self| serde_json::to_value(&hints.hints).ok();
        to_json(self) == to_json(other)
    }

    /// Removes the hints that are not in `other`, which is about the same text
    pub fn retain_common(&mut self, other: &Self) {
        let label = |hint: &InlayHint| match &hint.label {
            InlayHintLabel::String(label) => Some(label.clone()),
            InlayHintLabel::LabelParts(_) => None,
        };
        // There can be several ones at the same position
        let key = |hint: &InlayHint| {
            let Position { line, character } = hint.position;
            (line, character, label(hint))
        };
        let others: HashSet<_> = other.hints.iter().map(key).collect();
        self.hints.retain(|hint| others.contains(&key(hint)));
        self.values
            .retain(|position, value| other.values.get(position) == Some(value));
        self.colors.retain(|color| other.colors.contains(color));
    }
}

/// Hints of a file while they are searched. They are sorted, and without the duplicates of functions that are called
/// several times.
#[derive(Default)]
struct FileHints {
    settings: HintSettings,
    hints: BTreeMap<(Position, HintKind), InlayHint>,
    /// Even if the hints are disabled
    values: ConstantValues,
}

impl FileHints {
    fn add(&mut self, kind: HintKind, position: Position, label: String, tooltip: Option<String>) {
        if self.settings.is_enabled(kind) {
            let hint = to_hint(kind, position, label, tooltip);
            self.hints.insert((position, kind), hint);
        }
    }
}

/// By file. Only contains the ones to search in.
type HintsByFile = HashMap<*const File, FileHints>;

/// Returns the hints of each one of `files`, which are some of the files of `program`.
/// `issues` contains the ones found while parsing it.
pub fn inlay_hints(
    program: &Program,
    issues: &IssueTracker,
    files: &[Rc<File>],
    settings: &HintSettings,
) -> Vec<Hints> {
    let mut found: HintsByFile = files
        .iter()
        .map(|file| {
            let hints = FileHints {
                settings: settings.clone(),
                ..Default::default()
            };
            (Rc::as_ptr(file), hints)
        })
        .collect();
    add_name_hints(program, &mut found);
    let is_complete = is_complete(program, issues);
    if settings.is_enabled(HintKind::MagicNumbers) {
        add_magic_number_hints(program, is_complete, &mut found);
    }
    if settings.is_enabled(HintKind::ParameterNames) {
        add_parameter_hints(program, files, &mut found);
    }
    if settings.is_enabled(HintKind::BlockEnds) {
        add_block_end_hints(files, &mut found);
    }
    let numbers = if is_complete {
        add_constant_hints(program, &mut found)
    } else {
        HashMap::new()
    };
    // The parser guesses what is missing, so the parameters may not be the ones that are written
    let colors = if issues.has(&IssueKind::ParseError) {
        vec![Vec::new(); files.len()]
    } else {
        colors::find_computed(program, files, &numbers)
    };
    files
        .iter()
        .zip(colors)
        .map(|(file, colors)| {
            let FileHints { hints, values, .. } =
                found.remove(&Rc::as_ptr(file)).unwrap_or_default();
            Hints {
                hints: hints.into_values().collect(),
                values,
                colors,
            }
        })
        .collect()
}

/// Shows `sliderN` next to the variables that are bound to a slider, and the names of the pins next to `splN`
fn add_name_hints(program: &Program, found: &mut HintsByFile) {
    let top_level = program
        .scope
        .variables
        .values()
        .flat_map(|variable| &variable.accesses)
        .map(|access| (&access.info, &access.origin));
    // Includes the functions that are never called
    let in_functions = program
        .sections
        .values()
        .flat_map(|section| &section.fun_defs)
        .flat_map(|fun| &fun.scope.accesses)
        .filter(|access| matches!(access.var_kind, VarKind::Global { .. }))
        .map(|access| (&access.info, &access.origin));
    let pins = Pins::new(&program.metas);
    // There can be many accesses, but few names
    let mut labels = HashMap::new();
    for (info, origin) in top_level.chain(in_functions) {
        let label = labels
            .entry(info.accessed_as.to_lower())
            .or_insert_with(|| {
                slider_label(&program.metas, &info.accessed_as)
                    .map(|label| (HintKind::Sliders, label, None))
                    .or_else(|| {
                        let (label, tooltip) = pins.label(&info.accessed_as)?;
                        Some((HintKind::Pins, label, tooltip))
                    })
            });
        if let Some((kind, label, tooltip)) = label
            && let Some(file) = hints_at_name(info, origin, found)
        {
            let position = to_lsp_range(&info.location).end;
            file.add(*kind, position, label.clone(), tooltip.clone());
        }
    }
}

/// Returns `None` if the variable is not bound to a slider, or if it's already named `sliderN`
fn slider_label(metas: &[Meta], name: &str) -> Option<String> {
    match is_bound_to_slider(metas, name) {
        MaybeBoundToSlider::Some(Meta::Slider {
            id,
            identifier: Some(_),
            ..
        }) => Some(format!("slider{id}")),
        _ => None,
    }
}

/// Names of the channels, from `in_pin` and `out_pin`
struct Pins<'a> {
    inputs: Vec<&'a str>,
    outputs: Vec<&'a str>,
}

impl<'a> Pins<'a> {
    fn new(metas: &'a [Meta]) -> Self {
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for meta in metas {
            match meta {
                Meta::InPin(name) => inputs.push(name.as_str()),
                Meta::OutPin(name) => outputs.push(name.as_str()),
                _ => {}
            }
        }
        // Means that there are no inputs or outputs, only if it's alone
        for pins in [&mut inputs, &mut outputs] {
            if let [name] = pins.as_slice()
                && (*name == "-" || name.eq_ignore_ascii_case("none"))
            {
                pins.clear();
            }
        }
        Self { inputs, outputs }
    }

    /// Returns the label and the tooltip of `splN`, if its input or its output has a name.
    /// `input / output` if they are different. Both are always shown, whether it's read or written: reading it after a write returns the output.
    fn label(&self, variable: &str) -> Option<(String, Option<String>)> {
        let (prefix, channel) = variable.split_at_checked("spl".len())?;
        let idx = channel.parse::<usize>().ok()?;
        // `spl01` is not a channel
        if !prefix.eq_ignore_ascii_case("spl") || idx.to_string() != channel {
            return None;
        }
        let find = |pins: &[&'a str]| {
            let name = pins.get(idx)?.trim();
            (!name.is_empty()).then_some(name)
        };
        let input = find(&self.inputs);
        let output = find(&self.outputs);
        let short_input = input.map(|name| short_pin_name(name, ["in", "input"]));
        let short_output = output.map(|name| short_pin_name(name, ["out", "output"]));
        let label = match (short_input, short_output) {
            (Some(input), Some(output)) if input.eq_ignore_ascii_case(&output) => {
                truncate(&input, MAX_STRING_LEN)
            }
            (Some(input), Some(output)) => {
                format!(
                    "{} / {}",
                    truncate(&input, MAX_STRING_LEN),
                    truncate(&output, MAX_STRING_LEN)
                )
            }
            (Some(input), None) => format!("in: {}", truncate(&input, MAX_STRING_LEN)),
            (None, Some(output)) => format!("out: {}", truncate(&output, MAX_STRING_LEN)),
            (None, None) => return None,
        };
        let input = input.map(|name| format!("in_pin: {name}"));
        let output = output.map(|name| format!("out_pin: {name}"));
        let lines: Vec<_> = input.into_iter().chain(output).collect();
        Some((label, Some(lines.join("\n"))))
    }
}

/// Removes the direction: pins are usually named `left input` and `left output`, which are the same channel
fn short_pin_name(name: &str, directions: [&str; 2]) -> String {
    let is_direction = |word: &&str| {
        directions
            .iter()
            .any(|other| word.eq_ignore_ascii_case(other))
    };
    let words: Vec<_> = name
        .split_whitespace()
        .filter(|word| !is_direction(word))
        .collect();
    if words.is_empty() {
        name.to_string()
    } else {
        words.join(" ")
    }
}

/// Whether all the code is known. Otherwise, the code that is missing could write to any variable.
fn is_complete(program: &Program, issues: &IssueTracker) -> bool {
    let has_missing_code = [
        IssueKind::ParseError,
        IssueKind::ImportNotFound,
        IssueKind::ImportUnreadable,
        IssueKind::UnknownSection,
    ]
    .iter()
    .any(|kind| issues.has(kind));
    // Imports are not followed if the file has no path, e.g. if it's not saved yet
    let has_ignored_imports = program.metas.iter().any(
        |meta| matches!(meta, Meta::Import { location, .. } if location.file.full_path.is_none()),
    );
    !has_missing_code && !has_ignored_imports
}

fn add_magic_number_hints(program: &Program, is_complete: bool, found: &mut HintsByFile) {
    for number in magic_numbers::find(program, is_complete) {
        let location = number.location;
        if let Some(file) = found.get_mut(&Rc::as_ptr(&location.file))
            && !location.to_raw_range().in_preprocessor
        {
            let position = to_lsp_range(location).end;
            let (label, tooltip) = (number.label, Some(number.tooltip));
            file.add(HintKind::MagicNumbers, position, label, tooltip);
        }
    }
}

fn add_parameter_hints(program: &Program, files: &[Rc<File>], found: &mut HintsByFile) {
    for call_hints::ParameterName {
        file,
        position,
        name,
    } in call_hints::parameter_names(program, files)
    {
        if let Some(hints) = found.get_mut(&Rc::as_ptr(file)) {
            let position = raw_position(file, position);
            hints.add(HintKind::ParameterNames, position, format!("{name}:"), None);
        }
    }
}

fn add_block_end_hints(files: &[Rc<File>], found: &mut HintsByFile) {
    for file in files {
        let Some(hints) = found.get_mut(&Rc::as_ptr(file)) else {
            continue;
        };
        // If several ones end on the same line, the outermost one is the last one
        for block_ends::BlockEnd { position, label } in block_ends::find(file) {
            let position = raw_position(file, position);
            let truncated = truncate(&label, MAX_BLOCK_LEN);
            let tooltip = (truncated != label).then_some(label);
            hints.add(HintKind::BlockEnds, position, truncated, tooltip);
        }
    }
}

/// Converts a byte index in the raw source
fn raw_position(file: &File, idx: usize) -> Position {
    let (line, column) = file.raw_lines.line_and_utf16_col(&file.raw, idx);
    super::position(line, column)
}

/// Shows the value of the constants where they are read. Returns the ones that are numbers, by the location of the read.
fn add_constant_hints(program: &Program, found: &mut HintsByFile) -> HashMap<LocationId, f64> {
    let mut numbers = HashMap::new();
    for Constant { value, reads } in constants::find(program) {
        let number = match value {
            Value::Number(number) => Some(number),
            _ => None,
        };
        let (exact, (label, tooltip)) = match value {
            Value::Number(value) => (exact_number(value), number_label(value)),
            Value::String(text) => (format!("\"{}\"", to_one_line(&text)), string_label(&text)),
            Value::Expression(_) | Value::Unknown => continue,
        };
        for read in reads {
            if let Some(file) = hints_at_name(&read.info, &read.origin, found) {
                let position = to_lsp_range(&read.info.location).end;
                file.add(
                    HintKind::Constants,
                    position,
                    label.clone(),
                    tooltip.clone(),
                );
                file.values.insert(position, exact.clone());
                if let Some(number) = number {
                    numbers.insert(read.info.location.id(), number);
                }
            }
        }
    }
    numbers
}

/// Returns the hints of the file that contains the access, if its location is the name of the variable. Otherwise, it can be
/// in generated code, or be a call to a function that accesses the variable through `this`, a reference or a format string.
fn hints_at_name<'a>(
    info: &Info,
    origin: &Origin,
    found: &'a mut HintsByFile,
) -> Option<&'a mut FileHints> {
    let location = &info.location;
    let hints = found.get_mut(&Rc::as_ptr(&location.file))?;
    if origin.get_uuid().is_some() {
        return None;
    }
    let raw_range = location.to_raw_range();
    let text = location.file.raw.get(raw_range.range).unwrap_or_default();
    let is_name =
        !raw_range.in_preprocessor && text.eq_ignore_ascii_case(info.accessed_as.as_str());
    is_name.then_some(hints)
}

/// Returns the label, and the exact value if it's different
fn number_label(value: f64) -> (String, Option<String>) {
    let exact = exact_number(value);
    if exact.len() <= MAX_LABEL_LEN || value.fract() == 0.0 {
        return (exact, None);
    }
    // Only a rounding error, e.g. 0.30000000000000004
    let rounded = format!("{value:.11e}").parse().map(format_number);
    let label = rounded
        .ok()
        .filter(|rounded| rounded.len() <= MAX_LABEL_LEN)
        .unwrap_or_else(|| truncate_number(&exact));
    (label, Some(exact))
}

/// Keeps the integer part, at least one decimal, and `MAX_DIGITS` significant digits if possible
fn truncate_number(number: &str) -> String {
    let (digits, exponent) = match number.find('e') {
        Some(idx) => number.split_at_checked(idx).unwrap_or((number, "")),
        None => (number, ""),
    };
    let mut label = String::new();
    let mut significant = 0;
    let mut decimals = None;
    for char in digits.chars() {
        if significant >= MAX_DIGITS && decimals.is_some_and(|count| count > 0) {
            return format!("{label}…{exponent}");
        }
        label.push(char);
        if char == '.' {
            decimals = Some(0);
        } else if char.is_ascii_digit() {
            if significant > 0 || char != '0' {
                significant += 1;
            }
            decimals = decimals.map(|count| count + 1);
        }
    }
    number.to_string()
}

/// Returns the label, and the entire string if it's truncated
fn string_label(text: &str) -> (String, Option<String>) {
    let one_line = to_one_line(text);
    let truncated = truncate(&one_line, MAX_STRING_LEN);
    let tooltip = (truncated != one_line).then(|| format!("\"{text}\""));
    (format!("\"{truncated}\""), tooltip)
}

/// `max_len` is in chars
fn truncate(text: &str, max_len: usize) -> String {
    match text.char_indices().nth(max_len) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_string(),
    }
}

/// Literals can contain line breaks
fn to_one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn to_hint(
    kind: HintKind,
    position: Position,
    label: String,
    tooltip: Option<String>,
) -> InlayHint {
    // The other ones are after the code that they describe
    let is_before = kind == HintKind::ParameterNames;
    InlayHint {
        position,
        label: InlayHintLabel::String(label),
        kind: is_before.then_some(InlayHintKind::PARAMETER),
        text_edits: None,
        tooltip: tooltip.map(InlayHintTooltip::String),
        padding_left: Some(!is_before),
        padding_right: Some(is_before),
        data: None,
    }
}

fn exact_number(value: f64) -> String {
    // Never show `-0`
    format_number(value + 0.0)
}

fn format_number(value: f64) -> String {
    if value != 0.0 && !(1e-5..1e15).contains(&value.abs()) {
        format!("{value:e}")
    } else {
        value.to_string()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// The other ones have their own tests
    const KINDS: [HintKind; 4] = [
        HintKind::Constants,
        HintKind::Sliders,
        HintKind::Pins,
        HintKind::MagicNumbers,
    ];

    fn find(source: &str) -> Vec<InlayHint> {
        find_kinds(source, &KINDS)
    }

    fn find_kinds(source: &str, kinds: &[HintKind]) -> Vec<InlayHint> {
        let file = Rc::new(File::from_str(source).unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues);
        let settings = HintSettings::only(kinds);
        inlay_hints(&program, &issues, &[file], &settings)
            .remove(0)
            .hints
    }

    /// Inserts the hints in the source (which must be ASCII), as `{value}`
    fn show(source: &str, kinds: &[HintKind]) -> String {
        let mut lines: Vec<_> = source.split('\n').map(String::from).collect();
        for hint in find_kinds(source, kinds).into_iter().rev() {
            let InlayHintLabel::String(label) = hint.label else {
                panic!("Expected a string");
            };
            let Position { line, character } = hint.position;
            lines[line as usize].insert_str(character as usize, &format!("{{{label}}}"));
        }
        lines.join("\n")
    }

    /// `expected` is the code with its hints
    #[track_caller]
    fn check(expected: &str) {
        check_kinds(&KINDS, expected);
    }

    /// Same as `check`, with a single kind of hints
    #[track_caller]
    pub fn check_only(kind: HintKind, expected: &str) {
        check_kinds(&[kind], expected);
    }

    #[track_caller]
    fn check_kinds(kinds: &[HintKind], expected: &str) {
        let reg = regex::Regex::new(r"\{[^}]*\}").unwrap();
        assert_eq!(show(&reg.replace_all(expected, ""), kinds), expected);
    }

    #[test]
    fn disabled_kinds() {
        let source = "slider1:foo=0<0,1,1>A\nin_pin:a\n@init\na = 1;\nx = a + foo + spl0 + (mouse_cap & 1);\n";
        let labels = |kinds: &[HintKind]| show(source, kinds).matches('{').count();
        assert_eq!(labels(&KINDS), 4);
        assert_eq!(labels(&[]), 0);
        for kind in KINDS {
            assert_eq!(labels(&[kind]), 1, "{kind:?}");
        }
        // Still needed for hover and colors
        let file = Rc::new(File::from_str("@gfx\na = 1;\ngfx_set(a, 0, 0);\n").unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues);
        let hints = inlay_hints(&program, &issues, &[file], &HintSettings::only(&[])).remove(0);
        assert!(hints.hints.is_empty());
        assert_eq!((hints.values.len(), hints.colors.len()), (1, 1));
    }

    #[test]
    fn same_position() {
        let source = format!("@init\na = 1;\nx = b ? (0{}) : a", "\n".repeat(10));
        let hints = find_kinds(&source, &[HintKind::Constants, HintKind::BlockEnds]);
        let hints = serde_json::to_value(hints).unwrap();
        let labels: Vec<_> = (0..3).map(|idx| &hints[idx]["label"]).collect();
        assert_eq!(labels, ["0", "1", "x = b ?"]);
        assert_eq!(hints[1]["position"], hints[2]["position"]);
    }

    #[test]
    fn written_once() {
        check("@init\nSIZE = 512;\nx = size{512} + spl0[SIZE{512}];\n");
        check("@init\na = 0x10;\nb = -(a{16} + 2) * 3;\n@sample\nspl0 = b{-54};\n");
        check("@init\na = 1;\nb = a{1} ? 2 : 3;\n@block\nc = b{2};\n");
        check("@init\nb = spl0 ? 2 : 3;\n@block\nc = b;\n");
        check("@init\nb = spl0 ? 2 : 2;\n@block\nc = b{2};\n");
        check("@init\na = b = 2;\n@block\nspl0 = a{2} + b{2};\n");
        check("@init\na = $pi;\nx = a{3.14159…};\n");
        check("@init\na = 1 / 0;\nx = a;\n");
        check("@init\na = sin(1);\nx = a;\n");
    }

    #[test]
    fn never_written() {
        check("@init\nx = a{0};\n@sample\nx = a{0} + 1;\n");
        // Written by a function that is never called
        check("@init\nfunction f() (a = 1);\nx = a{0};\n");
    }

    #[test]
    fn written_several_times() {
        check("@init\na = 1;\nx = a;\na = 2;\n");
        check("@init\na = 1;\nx = a;\n@block\na += 1;\n");
        check("@init\na += 1;\nx = a;\n");
        check("@init\nstack_pop(a);\nx = a;\n");
        check("@init\nmatch(\"%d %d\", #s, a, b);\nx = a + b;\n");
        check("@init\nmem_get_values(100, a, b, c);\nx = a + b + c;\n");
        // `check` would remove `{a}`
        assert!(find("@init\nmatch(\"%{a}d\", #s);\nx = a;\n").is_empty());
    }

    #[test]
    fn may_not_be_written() {
        check("@init\nspl0 ? a = 1;\nx = a;\n");
        check("@init\nspl0 && (a = 1);\nx = a;\n");
        check("@init\nloop(spl0, a = 1);\nx = a;\n");
        // The value depends on the branch
        check("@init\na = 1 + (spl0 ? 5);\nx = a;\n");
        check("@init\na = -(spl0 ? 5);\nx = a;\n");
    }

    #[test]
    fn repeated_conditions() {
        check("@init\nb = 0;\nwhile (a = b; b += 1; b < 5);\nx = a + b;\n");
        check("@init\nwhile (a = 3; b += 1; b < 5);\nx = a{3} + b;\n");
    }

    #[test]
    fn read_before_the_write() {
        check("@init\nx = a;\na = 1;\nx = a{1};\n");
        // Other sections run repeatedly
        check("@sample\nx = a{1};\na = 1;\nx = a{1};\n");
        // Called before and after
        check("@init\nfunction f() (a);\nx = f();\na = 1;\nx = f() + a{1};\n");
        check(
            "@init\nw = a;\n@slider\nz = a{1};\n@block\na = 1;\n@sample\nx = a{1};\n@gfx\ny = a{1};\n",
        );
    }

    #[test]
    fn depends_on_other_sections() {
        check(
            "@init\nSIZE = 4;\n@slider\nx = SIZE{4} * 2;\n@block\ny = -x{8} + 1;\n@sample\nspl0 = y{-7};\n",
        );
        // In the opposite order
        check("@slider\nx = y{3} + 1;\n@block\ny = z{2} + 1;\n@sample\nz = 2;\nspl0 = x{4};\n");
        check("@init\na = 1;\n@slider\nspl0 ? b = a{1};\nx = b;\n");
        check("@init\nx = never{0} + 1;\n@block\ny = x{1};\n");
        // The value is not known yet when it's used
        check("@init\nx = a + 1;\n@block\na = 1;\ny = x;\n");
        check("@init\nx = a;\na = 1;\ny = x;\n");
        // Not constant
        check("@init\na = 1;\n@slider\na = 2;\n@block\nx = a;\n@sample\ny = x;\n");
        check(
            "slider1:0<0,1,1>A\n@slider\nx = slider1 * 2;\n@block\ny = x + srate;\nz = y;\n@gfx\nw = z;\n",
        );
        // Depends on itself
        check("@slider\na = a + 1;\nx = a;\n");
        check("@slider\na = b;\n@block\nb = a;\nx = b;\n");
    }

    #[test]
    fn functions_depend_on_other_sections() {
        check(
            "@init\nfunction f() (SIZE{4} * 2);\nSIZE = 4;\n@slider\nx = f();\n@block\ny = x{8};\n",
        );
        check("@init\nfunction f() (x = SIZE{4} * 2);\nSIZE = 4;\n@slider\nf();\ny = x{8};\n");
        check("@init\nSIZE = 4;\nfunction f() (this.x = SIZE{4});\no.f();\ny = o.x{4};\n");
        // These are not the global `a`
        check("@init\na = 4;\nfunction f(a) (a * 2);\nx = f(1);\ny = x;\n");
        check("@init\na = 4;\nfunction f() local(a) (x = a);\nf();\ny = x;\n");
        check("@init\na = 4;\nfunction f() instance(a) (x = a);\no.f();\ny = x;\n");
        // Still the global one, when called from a function with a local variable that has the same name
        check(
            "@init\na = 4;\nfunction f() (x = a{4});\nfunction g() local(a) (f());\ng();\ny = x{4};\n",
        );
    }

    #[test]
    fn long_dependencies() {
        let mut source = String::from("@init\n");
        for idx in 0..500 {
            let next = idx + 1;
            source += &format!("function f{idx}() (a{idx} = a{next} + a{next});\nf{idx}();\n");
        }
        find(&source);
        find(&source.replace("@init", "@slider"));
        let doubled = format!(
            "@slider\nb = a;\n{}@init\na = 1;\n",
            "c = b + b;\nb = c + c;\n".repeat(500)
        );
        find(&doubled);
    }

    #[test]
    fn strings_and_chars() {
        check("@init\ns = \"abc\";\nstrlen(s{\"abc\"});\n@gfx\ngfx_drawstr(s{\"abc\"});\n");
        check("@init\ns = \"a\" \"b\";\n@slider\nt = s{\"ab\"};\n@gfx\ngfx_drawstr(t{\"ab\"});\n");
        check("@init\nc = 'a';\nx = c{97} + 1;\n@gfx\ny = x{98};\n");
        // Strings are numbers, but they're not known
        check("@init\ns = \"a\" + 1;\nx = s;\n");
        check("@init\ns = spl0 ? \"a\" : \"b\";\nx = s;\n");
        check("@init\ns = #a;\nx = s;\n");
        assert_eq!(string_label("a\nb"), ("\"a b\"".into(), None));
        assert_eq!(
            string_label("éééééééééééééééééééé+"),
            (
                "\"éééééééééééééééééééé…\"".into(),
                Some("\"éééééééééééééééééééé+\"".into())
            )
        );
    }

    #[test]
    fn sliders() {
        let slider = "slider3:foo=0<0,1,1>Foo\nslider2:0<0,1,1>Bar\n";
        check(&format!(
            "{slider}@init\nx = foo{{slider3}} + slider2 + slider3{{0}};\n"
        ));
        check(&format!(
            "{slider}@slider\nFOO{{slider3}} = 1;\nfoo{{slider3}} += 1;\nslider_automate(foo{{slider3}});\n"
        ));
        check(&format!(
            "{slider}@init\nfunction unused() (foo{{slider3}});\nfunction f(foo) (foo);\nfunction g() local(foo) (foo);\n"
        ));
        // Only the names
        check(&format!(
            "{slider}@init\nfunction f(r*) (r = 1);\nf(foo{{slider3}});\n"
        ));
        // The other hints would not be reliable
        check(&format!(
            "{slider}@init\na = 1;\nx = a + foo{{slider3}};\n@block\na = (2\n"
        ));
    }

    #[test]
    fn pins() {
        let stereo =
            "in_pin:left input\nin_pin:right input\nout_pin:left output\nout_pin:Right Output\n";
        check(&format!(
            "{stereo}@sample\nspl0{{left}} = SPL1{{right}} + spl2 + spl01{{0}};\nspl1{{right}} *= 2;\n"
        ));
        check(&format!(
            "{stereo}@init\nfunction unused() (spl0{{left}});\n"
        ));
        check(
            "in_pin:Main\nin_pin:key in\nout_pin:Low\n@sample\nspl0{Main / Low} = spl1{in: key};\n",
        );
        check("in_pin:none\nout_pin:output\n@sample\nspl0{out: output} = 0;\n");
        check("in_pin:-\nout_pin:NONE\n@sample\nspl0 = 0;\n");
        // It's only a name if there are others. Pins without a name are still channels.
        check("in_pin:none\nin_pin:\nin_pin:c\n@sample\nspl0{in: none} = spl1 + spl2{in: c};\n");
        check("slider1:spl0=0<0,1,1>A\nin_pin:a\n@sample\nspl0{slider1} = 0;\n");
    }

    #[test]
    fn pin_tooltip() {
        let hints = find("in_pin:left input\nout_pin:left output\n@sample\nspl0 = 0;\n");
        let Some(InlayHintTooltip::String(tooltip)) = &hints[0].tooltip else {
            panic!("Expected a tooltip");
        };
        assert_eq!(tooltip, "in_pin: left input\nout_pin: left output");
    }

    #[test]
    fn functions() {
        check("@init\nfunction f() (a = 1);\nf();\nx = a{1};\n@slider\nf();\nx = a{1};\n");
        check("@init\na = 1;\nfunction f() (a{1} + 1);\nx = f() + f();\n");
        check("@init\nfunction f() (this.a = 1);\no.f();\nx = o.a{1};\n");
        check("@init\nfunction f(r*) (r = 1);\nf(a);\nx = a{1};\n");
        check("@init\nfunction f(r*) (r += 1);\nf(a);\nx = a;\n");
        check("@init\nfunction f(r*) (r.b = 1; r.b + 1);\nx = f(a) + f(c);\ny = a.b{1};\n");
        // Arguments and local variables are not the global ones
        check("@init\na = 1;\nfunction f(a) local(b) (a + b);\nx = f(a{1});\n");
    }

    #[test]
    fn modified_from_outside() {
        check("slider1:foo=0<0,1,1>Foo\nslider2:0<0,1,1>Bar\n@init\nx = foo{slider1} + slider2;\n");
        check("@init\nx = srate + reg01 + _global.a;\n#s = \"a\"; x = #s;\n");
    }

    #[test]
    fn magic_numbers_of_variables() {
        check("@gfx\nmouse_cap & 1{L. Click} ? x = 1;\nx = (MOUSE_CAP & 5) == 5{Ctrl+L. Click};\n");
        check("@gfx\nx = 64{M. Click} & mouse_cap;\nx = mouse_cap != 0x18{Shift+Alt};\n");
        check(
            "@gfx\nx = mouse_cap & (1{L. Click}|2{R. Click});\nx = mouse_cap & 128;\nx = mouse_cap > 1;\n",
        );
        check("@gfx\nx = mouse_cap & 5{Ctrl|L. Click};\n");
        // Not repeated if it's compared with the mask
        check("@gfx\nx = mouse_cap != spl0 && mouse_cap & 1 == 1{L. Click};\n");
        check("@gfx\nx = 1{L. Click} == (mouse_cap & (1));\nx = (1 & mouse_cap) != 1{L. Click};\n");
        check(
            "@gfx\nx = (mouse_cap & 5{Ctrl|L. Click}) == 1{L. Click};\nx = mouse_cap & 1{L. Click} == 0;\n",
        );
        check("@block\nx = play_state == 0{stopped} || play_state == 5{recording};\n");
        check("@block\nx = play_state & 4{recording};\nx = (play_state & 1{playing}) == 0;\n");
        check("@block\nx = play_state & 5{playing|recording};\nplay_state = 1;\n");
        check("@gfx\ngfx_mode = 1{add};\ngfx_mode |= 6{no-alpha no-filter};\ngfx_mode = 0;\n");
        check(
            "@gfx\ngfx_mode = spl0 ? 1{add} : (4{no-filter});\ngfx_mode = 1{add} + 2{no-alpha};\n",
        );
        check("@init\ngfx_clear = -1{no clear};\ngfx_clear = 255;\n");
        check(
            "@init\next_tail_size = -1{auto};\next_tail_size = -2{no tail};\next_tail_size = 2;\n",
        );
        // Not the builtins
        check("@gfx\nfunction f(mouse_cap) (mouse_cap & 1);\nx = f(2) + x.mouse_cap{0};\n");
        check("slider1:gfx_mode=0<0,1,1>A\n@slider\ngfx_mode{slider1} = 1;\n");
    }

    #[test]
    fn magic_numbers_of_functions() {
        check(
            "@gfx\ngfx_drawstr(\"a\", 5{center}, 9, 9);\ngfx_drawstr(\"a\", 1{center-x}|4{center-y}, 1, 2);\n",
        );
        check(
            "@gfx\ngfx_drawstr(\"a\", 262{right center-y noclip}, 9, 9);\ngfx_drawstr(\"a\", 9{center-x bottom}, 1, 2);\n",
        );
        check(
            "@gfx\ngfx_drawstr(\"a\", 0, 9, 9);\ngfx_drawstr(\"a\", 17, 9, 9);\ngfx_drawstr(\"a\");\n",
        );
        check("@gfx\nx = gfx_getchar() == 27{Esc};\nx = gfx_getchar(27{Esc}) == 1;\n");
        check(
            "@gfx\nx = gfx_getchar(0) == 8{Backspace};\nx = gfx_getchar(65536{window info}) & 2{focused};\n",
        );
        // Not the builtin
        check(
            "@gfx\nfunction gfx_drawstr(a, b, c, d) (a + b + c + d);\ngfx_drawstr(1, 5, 9, 9);\n",
        );
    }

    #[test]
    fn keys() {
        check(
            "@gfx\nx = gfx_getchar();\ny = x == 1{Ctrl+A} || x == 13{Enter} || x == 32{Space} || x == 65{'A'};\n",
        );
        check(
            "@gfx\nx = gfx_getchar();\ny = x == 257{Ctrl+Alt+A} || x == 346{Alt+Z} || x == 1818584692{Left};\n",
        );
        check(
            "@gfx\nx = gfx_getchar();\ny = x == 'a' || x == 30064{Up} || x == 26161{F1} || x == 200 || x == -1;\n",
        );
    }

    #[test]
    fn magic_numbers_through_variables() {
        check("@init\nc = 0;\n@gfx\nc = gfx_getchar();\nc == 27{Esc} ? x = 1;\n");
        check("@gfx\nwhile ((c = gfx_getchar()) > 0) (c == 27{Esc} ? x = 1);\n");
        check("@gfx\n(c = gfx_getchar()) == 27{Esc} ? x = 1;\n");
        check(
            "@gfx\nfunction f() local(c) (c = gfx_getchar(); c == 27{Esc});\nc = 2;\nx = c{2} == 27;\n",
        );
        check("@gfx\nfunction unused() (c = gfx_getchar(); c == 27{Esc});\n");
        check("@gfx\nx = mouse_cap & 1{L. Click} && !(last & 1{L. Click});\nlast = mouse_cap;\n");
        // Written with something else
        check("@gfx\nc = gfx_getchar();\nx = c == 27;\nc += 1;\n");
        check("@gfx\nc = gfx_getchar();\nx = c == 27;\n@block\nc = spl0;\n");
        check("@gfx\nc = gfx_getchar();\nx = c == 27;\nspl0 ? c = mouse_cap;\n");
        check("@gfx\nfunction f(r*) (r = spl0);\nc = gfx_getchar();\nx = c == 27;\nf(c);\n");
        check("@gfx\nc = gfx_getchar();\nx = c == 27;\nstack_pop(c);\n");
        // Not followed
        check("@gfx\nc = gfx_getchar();\nd = c;\nx = d == 27;\n");
        check("@gfx\nfunction f(c) (c == 27);\nx = f(gfx_getchar());\n");
        // The code that is missing could write to it
        check(
            "@gfx\nc = gfx_getchar();\nx = c == 27;\nx = mouse_cap & 1{L. Click};\n@block\na = (2\n",
        );
    }

    #[test]
    fn magic_numbers_in_generated_code() {
        check("@gfx\n<? printf(\"x = mouse_cap & 1;\"); ?>\nx = mouse_cap & 1{L. Click};\n");
    }

    #[test]
    fn magic_number_tooltip() {
        let hints = find("@gfx\ngfx_drawstr(\"a\", 6, 9, 9);\n");
        let Some(InlayHintTooltip::String(tooltip)) = &hints[0].tooltip else {
            panic!("Expected a tooltip");
        };
        assert_eq!(tooltip, "align to the right, center vertically");
    }

    #[test]
    fn incomplete_code() {
        check("@init\na = 1;\nx = a;\n@block\na = (2\n");
        check("import unknown.jsfx-inc\n@init\nx = a;\n");
    }

    #[test]
    fn generated_code() {
        check("@init\n<? printf(\"a = 1; x = a;\"); ?>\nx = a{1};\n");
    }

    #[test]
    fn positions_are_in_utf16() {
        let hints = find("@init\na = 1;\n/* é😀 */ x = a;\n");
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].position, Position::new(2, 15));
    }

    #[test]
    fn labels() {
        for (value, label, tooltip) in [
            (-0.0, "0", None),
            (0.1, "0.1", None),
            (123_456_789_012.0, "123456789012", None),
            (1.0 / 3.0, "0.333333…", Some("0.3333333333333333")),
            (-2.0 / 3.0, "-0.666666…", Some("-0.6666666666666666")),
            (0.000_123_456_789, "0.000123456…", Some("0.000123456789")),
            (123_456_789.123, "123456789.1…", Some("123456789.123")),
            (1.234_567_891e-9, "1.23456…e-9", Some("1.234567891e-9")),
            (0.1 + 0.2, "0.3", Some("0.30000000000000004")),
            (1e300, "1e300", None),
            (1e-9, "1e-9", None),
        ] {
            let hint = serde_json::to_value({
                let (label, tooltip) = number_label(value);
                to_hint(HintKind::Constants, Position::new(0, 0), label, tooltip)
            })
            .unwrap();
            assert_eq!(hint["label"], label);
            assert_eq!(hint.get("tooltip").and_then(|text| text.as_str()), tooltip);
        }
    }
}
