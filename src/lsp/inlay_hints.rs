//! Shows the value of the variables that never change where they are read, the index of the sliders, and the names of the
//! channels. Also finds the colors that depend on these values.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use lsp_types::{ColorInformation, InlayHint, InlayHintLabel, InlayHintTooltip, Position};

use super::{colors, to_lsp_range};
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

/// Longer numbers are rounded
const MAX_LABEL_LEN: usize = 10;
/// Longer strings are truncated (in chars)
const MAX_STRING_LEN: usize = 20;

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
        let others: BTreeMap<_, _> = other
            .hints
            .iter()
            .map(|hint| (hint.position, label(hint)))
            .collect();
        self.hints
            .retain(|hint| others.get(&hint.position) == Some(&label(hint)));
        self.values
            .retain(|position, value| other.values.get(position) == Some(value));
        self.colors.retain(|color| other.colors.contains(color));
    }
}

/// Hints of a file while they are searched. They are sorted, and without the duplicates of functions that are called
/// several times.
#[derive(Default)]
struct FileHints {
    hints: BTreeMap<Position, InlayHint>,
    values: ConstantValues,
}

/// By file. Only contains the ones to search in.
type HintsByFile = HashMap<*const File, FileHints>;

/// Returns the hints of each one of `files`, which are some of the files of `program`.
/// `issues` contains the ones found while parsing it.
pub fn inlay_hints(program: &Program, issues: &IssueTracker, files: &[Rc<File>]) -> Vec<Hints> {
    let mut found: HintsByFile = files
        .iter()
        .map(|file| (Rc::as_ptr(file), FileHints::default()))
        .collect();
    add_name_hints(program, &mut found);
    let numbers = add_constant_hints(program, issues, &mut found);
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
            let FileHints { hints, values } = found.remove(&Rc::as_ptr(file)).unwrap_or_default();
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
                    .map(|label| (label, None))
                    .or_else(|| pins.label(&info.accessed_as))
            });
        if let Some((label, tooltip)) = label
            && let Some(file) = hints_at_name(info, origin, found)
        {
            let position = to_lsp_range(&info.location).end;
            file.hints
                .insert(position, to_hint(position, label.clone(), tooltip.clone()));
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
            (Some(input), Some(output)) if input.eq_ignore_ascii_case(&output) => truncate(&input),
            (Some(input), Some(output)) => {
                format!("{} / {}", truncate(&input), truncate(&output))
            }
            (Some(input), None) => format!("in: {}", truncate(&input)),
            (None, Some(output)) => format!("out: {}", truncate(&output)),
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

/// Shows the value of the constants where they are read. Returns the ones that are numbers, by the location of the read.
fn add_constant_hints(
    program: &Program,
    issues: &IssueTracker,
    found: &mut HintsByFile,
) -> HashMap<LocationId, f64> {
    let mut numbers = HashMap::new();
    // The code that is missing could write to any variable
    let is_incomplete = [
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
    if is_incomplete || has_ignored_imports {
        return numbers;
    }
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
                let hint = to_hint(position, label.clone(), tooltip.clone());
                file.hints.insert(position, hint);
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

/// Returns the label, and the exact value if it's rounded
fn number_label(value: f64) -> (String, Option<String>) {
    let exact = exact_number(value);
    let is_long = exact.len() > MAX_LABEL_LEN && value.fract() != 0.0;
    let rounded = is_long
        .then(|| format!("{value:.5e}").parse().map(format_number).ok())
        .flatten()
        .filter(|rounded| *rounded != exact);
    match rounded {
        Some(rounded) => (format!("≈ {rounded}"), Some(exact)),
        None => (format!("= {exact}"), None),
    }
}

/// Returns the label, and the entire string if it's truncated
fn string_label(text: &str) -> (String, Option<String>) {
    let one_line = to_one_line(text);
    let truncated = truncate(&one_line);
    let tooltip = (truncated != one_line).then(|| format!("\"{text}\""));
    (format!("= \"{truncated}\""), tooltip)
}

fn truncate(text: &str) -> String {
    match text.char_indices().nth(MAX_STRING_LEN) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_string(),
    }
}

/// Literals can contain line breaks
fn to_one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

fn to_hint(position: Position, label: String, tooltip: Option<String>) -> InlayHint {
    InlayHint {
        position,
        label: InlayHintLabel::String(label),
        kind: None,
        text_edits: None,
        tooltip: tooltip.map(InlayHintTooltip::String),
        padding_left: Some(true),
        padding_right: None,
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
mod tests {
    use super::*;

    fn find(source: &str) -> Vec<InlayHint> {
        let file = Rc::new(File::from_str(source).unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues);
        inlay_hints(&program, &issues, &[file]).remove(0).hints
    }

    /// Inserts the hints in the source (which must be ASCII), as `{value}`
    fn show(source: &str) -> String {
        let mut lines: Vec<_> = source.split('\n').map(String::from).collect();
        for hint in find(source).into_iter().rev() {
            let InlayHintLabel::String(label) = hint.label else {
                panic!("Expected a string");
            };
            let label = label.strip_prefix("= ").unwrap_or(&label);
            let Position { line, character } = hint.position;
            lines[line as usize].insert_str(character as usize, &format!("{{{label}}}"));
        }
        lines.join("\n")
    }

    /// `expected` is the code with its hints
    #[track_caller]
    fn check(expected: &str) {
        let reg = regex::Regex::new(r"\{[^}]*\}").unwrap();
        assert_eq!(show(&reg.replace_all(expected, "")), expected);
    }

    #[test]
    fn written_once() {
        check("@init\nSIZE = 512;\nx = size{512} + spl0[SIZE{512}];\n");
        check("@init\na = 0x10;\nb = -(a{16} + 2) * 3;\n@sample\nspl0 = b{-54};\n");
        check("@init\na = 1;\nb = a{1} ? 2 : 3;\n@block\nc = b{2};\n");
        check("@init\nb = spl0 ? 2 : 3;\n@block\nc = b;\n");
        check("@init\nb = spl0 ? 2 : 2;\n@block\nc = b{2};\n");
        check("@init\na = b = 2;\n@block\nspl0 = a{2} + b{2};\n");
        check("@init\na = $pi;\nx = a{≈ 3.14159};\n");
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
        assert_eq!(string_label("a\nb"), ("= \"a b\"".into(), None));
        assert_eq!(
            string_label("éééééééééééééééééééé+"),
            (
                "= \"éééééééééééééééééééé…\"".into(),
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
            (-0.0, "= 0", None),
            (0.1, "= 0.1", None),
            (123_456_789_012.0, "= 123456789012", None),
            (1.0 / 3.0, "≈ 0.333333", Some("0.3333333333333333")),
            (1e300, "= 1e300", None),
            (1e-9, "= 1e-9", None),
        ] {
            let hint = serde_json::to_value({
                let (label, tooltip) = number_label(value);
                to_hint(Position::new(0, 0), label, tooltip)
            })
            .unwrap();
            assert_eq!(hint["label"], label);
            assert_eq!(hint.get("tooltip").and_then(|text| text.as_str()), tooltip);
        }
    }
}
