//! Finds which symbol an identifier refers to, from the names found by `code.rs`

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use lsp_types::{Position, Range as LspRange};

use super::code::{
    Call, Code, Function, ListKind, Name, SectionRange, Slider, find_position, parse_code,
    parse_sliders, split_sections, tokenize,
};
use super::position as lsp_position;
use super::program_symbols::Linked;
use super::quick_fixes::is_accessible;
use crate::functions::{Fun, match_arg_count};
use crate::line_table::LineTable;
use crate::names::{
    FoundFunction, FunctionSearch, Namespace, RelativeName, Resolution, is_same_or_child,
    resolve_call, resolve_variable,
};
use crate::options::{OptionInfo, find_option, option_names_in_metas};
use crate::rcsubstring::RcSubString;
use crate::variables::BuiltinVar;
use crate::{BUILTIN_KEYWORDS, get_builtin_funs, get_builtin_vars};

/// Range in the document, or in another file of its program
#[derive(Debug, PartialEq, Eq)]
pub struct Place {
    /// `None` if it's in the document
    pub path: Option<String>,
    pub range: LspRange,
}

/// Returns the name and the signature of `loop` or `while`
fn loop_keyword(name: &str) -> Option<(&'static str, &'static str)> {
    let mut keywords = BUILTIN_KEYWORDS.iter().copied();
    keywords.find(|(keyword, _)| keyword.eq_ignore_ascii_case(name))
}

pub struct Builtins {
    pub functions: Vec<Rc<Fun>>,
    variables: HashMap<String, Rc<BuiltinVar>>,
}

impl Builtins {
    pub fn new() -> Self {
        Self {
            functions: get_builtin_funs(),
            variables: get_builtin_vars(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Symbol<'a> {
    Function {
        path: Option<&'a String>,
        name: &'a Name,
        function: &'a Function,
    },
    /// There can be several ones with the same name
    BuiltinFunction(&'a str),
    /// Parameter or local of a function, or a child of it (e.g. `foo.bar`, if `foo*` is a parameter)
    Own {
        declaration: &'a Name,
        kind: ListKind,
        identifier: &'a str,
    },
    /// Variable of the object on which a function is called
    Member {
        /// Without the `this.`, e.g. `#foo` for `#this.foo`. See `on_this`.
        member: Cow<'a, str>,
        /// If it's from an `instance()` modifier
        declaration: Option<&'a Name>,
        function: &'a Function,
    },
    Slider(&'a Slider<'a>),
    BuiltinVariable(&'a BuiltinVar),
    Global(&'a str),
}

impl Symbol<'_> {
    /// Whether `other` refers to the same thing as `self`, or to one of its children.
    /// Members with the same name are considered the same, as there is no way to know which functions are called on the
    /// same object.
    pub fn includes(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Function { function, .. },
                Self::Function {
                    function: other, ..
                },
            ) => std::ptr::eq(*function, *other),
            (
                Self::Own {
                    declaration,
                    identifier,
                    ..
                },
                Self::Own {
                    declaration: other_declaration,
                    identifier: other_identifier,
                    ..
                },
            ) => {
                std::ptr::eq(*declaration, *other_declaration)
                    && is_same_or_child(other_identifier, identifier)
            }
            (Self::Member { member, .. }, Self::Member { member: other, .. }) => {
                is_same_or_child(other, member)
            }
            (Self::Slider(slider), Self::Slider(other)) => {
                slider.range == other.range && slider.path == other.path
            }
            (Self::BuiltinVariable(variable), Self::BuiltinVariable(other)) => {
                variable.name == other.name
            }
            (Self::BuiltinFunction(name), Self::BuiltinFunction(other))
            | (Self::Global(name), Self::Global(other)) => name.eq_ignore_ascii_case(other),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum OccurrenceKind<'a> {
    /// Name of a function, where it's defined
    Definition,
    /// In the parameters or the modifiers of a function
    Listed(ListKind),
    Variable,
    Call(&'a Call),
}

/// Place where a name is used
#[derive(Debug, Clone, Copy)]
pub struct Occurrence<'a> {
    pub kind: OccurrenceKind<'a>,
    pub name: &'a Name,
    pub code: &'a Code,
    /// The one that contains it. `None` for globals, even if they are used in a function.
    pub function: Option<&'a Function>,
}

pub struct Document<'a> {
    pub source: &'a str,
    pub sections: Vec<SectionRange>,
    pub sliders: Vec<Slider<'a>>,
    /// One for each section
    pub codes: Vec<Code>,
    linked: &'a Linked<'a>,
    /// Sliders of the effect, if the document is one of its imports
    effect_sliders: Vec<Slider<'a>>,
    builtins: &'a Builtins,
    lines: LineTable,
}

impl<'a> Document<'a> {
    /// `linked` are the other files of the program
    pub fn new(source: &'a str, linked: &'a Linked<'a>, builtins: &'a Builtins) -> Self {
        let (metas_end, sections) = split_sections(source);
        let (codes, _) = parse_code(source, &sections, usize::MAX);
        let metas = source.get(..metas_end).unwrap_or_default();
        Self {
            source,
            sections,
            sliders: parse_sliders(metas).collect(),
            codes,
            linked,
            effect_sliders: linked.effect_sliders().collect(),
            builtins,
            lines: LineTable::new(source),
        }
    }

    pub fn to_range(&self, range: Range<usize>) -> LspRange {
        let to_position = |idx: usize| {
            let (line, column) = self.lines.line_and_utf16_col(self.source, idx);
            lsp_position(line, column)
        };
        LspRange::new(to_position(range.start), to_position(range.end))
    }

    /// Returns the line that contains a byte index, and its range
    pub fn line_at(&self, position: usize) -> (&'a str, Range<usize>) {
        let (line_idx, start) = self.lines.line_at(position);
        let line = self.lines.line(self.source, line_idx);
        (line, start..start + line.len())
    }

    /// Where the name of a slider is defined
    pub fn place_of_slider(&self, slider: &Slider) -> Place {
        match (slider.path, self.linked.effect) {
            (Some(path), Some(effect)) => Place {
                path: Some(path.clone()),
                range: effect.to_range(slider.range.clone()),
            },
            _ => self.place_here(slider.range.clone()),
        }
    }

    /// The line where a slider is defined
    pub fn line_of_slider(&self, slider: &Slider) -> &'a str {
        match (slider.path, self.linked.effect) {
            (Some(_), Some(effect)) => effect.line_at(slider.range.start),
            _ => self.line_at(slider.range.start).0,
        }
    }

    fn place_here(&self, range: Range<usize>) -> Place {
        Place {
            path: None,
            range: self.to_range(range),
        }
    }

    pub fn place_of(&self, path: Option<&String>, name: &Name) -> Place {
        let range = name
            .range
            .unwrap_or_else(|| self.to_range(name.start..name.start + name.text.len()));
        Place {
            path: path.cloned(),
            range,
        }
    }

    /// In the order in which they run: the imports of a file are before it
    pub fn all_codes(&self) -> impl Iterator<Item = &Code> {
        let before = self.linked.before.iter().copied();
        let after = self.linked.after.iter().copied();
        before.chain(&self.codes).chain(after)
    }

    pub fn builtin_functions(&self, name: &str) -> impl Iterator<Item = &Fun> {
        let functions = self.builtins.functions.iter();
        functions
            .filter(move |fun| fun.name.eq_ignore_ascii_case(name))
            .map(Rc::as_ref)
    }

    /// Every use of a name, in all the files of the program. Sliders are not included where they are defined.
    pub fn occurrences(&self) -> impl Iterator<Item = Occurrence<'_>> {
        self.all_codes().flat_map(occurrences_in)
    }

    /// Same as `occurrences`, only in the document
    pub fn own_occurrences(&self) -> impl Iterator<Item = Occurrence<'_>> {
        self.codes.iter().flat_map(occurrences_in)
    }

    /// The ones of the document, and of the effect that imports it
    pub fn all_sliders(&self) -> impl Iterator<Item = &Slider<'a>> {
        self.effect_sliders.iter().chain(&self.sliders)
    }

    pub fn is_builtin_variable(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.builtins.variables.contains_key(&name)
    }

    /// Whether a name is a builtin, a slider, or a global variable or object that is used elsewhere. The functions that can't
    /// access it because of their `global()` don't count.
    pub fn is_known_global(&self, name: &str) -> bool {
        !self.is_plain_global(name) || self.uses_of_global(name).next().is_some()
    }

    /// Whether a name would be a global that is not a builtin or a slider
    pub fn is_plain_global(&self, name: &str) -> bool {
        matches!(self.resolve_variable(name, None), Some(Symbol::Global(_)))
    }

    /// Finds the uses of a global variable or object, except by the functions that can't access it
    pub fn uses_of_global<'b>(&'b self, name: &str) -> impl Iterator<Item = Occurrence<'b>> {
        self.occurrences().filter(move |occurrence| {
            let symbol = match occurrence.kind {
                OccurrenceKind::Call(_) => self.resolve_object(occurrence),
                OccurrenceKind::Definition => None,
                OccurrenceKind::Listed(_) => self.resolve(occurrence),
                OccurrenceKind::Variable => {
                    let function = occurrence.code.function_containing(occurrence.name.start);
                    is_accessible(&occurrence.name.text, function)
                        .then(|| self.resolve(occurrence))
                        .flatten()
                }
            };
            matches!(symbol, Some(Symbol::Global(other)) if is_same_or_child(other, name))
        })
    }

    /// Symbol at the cursor, and the range of its name
    pub fn symbol_at(&self, position: Position) -> Option<(LspRange, Symbol<'_>)> {
        let (_, cursor) = find_position(self.source, position)?;
        let touches = |range: &Range<usize>| range.start <= cursor && cursor <= range.end;
        if let Some(slider) = self.sliders.iter().find(|slider| touches(&slider.range)) {
            return Some((self.to_range(slider.range.clone()), Symbol::Slider(slider)));
        }
        let occurrence = self.occurrence_at(cursor)?;
        let symbol = self.resolve(&occurrence)?;
        Some((self.place_of(None, occurrence.name).range, symbol))
    }

    /// Function that contains the cursor
    pub fn function_at(&self, position: Position) -> Option<&Function> {
        let (_, cursor) = find_position(self.source, position)?;
        let mut functions = self.codes.iter().flat_map(|code| &code.functions);
        functions.find(|function| (function.start..=function.end).contains(&cursor))
    }

    /// Range of the `this` at the cursor, if it's alone, and the function that contains it
    pub fn this_at(&self, position: Position) -> Option<(LspRange, &Function)> {
        let function = self.function_at(position)?;
        let (_, cursor) = find_position(self.source, position)?;
        let sections = self.sections.iter();
        let section = sections
            .rev()
            .find(|section| section.range.start <= cursor)?;
        let tokens = tokenize(self.source, section.range.clone());
        let this = tokens
            .iter()
            .find(|token| token.is_word("this") && (token.start..=token.end()).contains(&cursor))?;
        Some((self.to_range(this.start..this.end()), function))
    }

    /// Whether the name at the cursor is followed by `[`
    pub fn is_indexed_at(&self, position: Position) -> bool {
        let next = || {
            let (_, cursor) = find_position(self.source, position)?;
            let name = self.occurrence_at(cursor)?.name;
            let rest = self.source.get(name.start + name.text.len()..)?;
            Some(rest.trim_start().starts_with('['))
        };
        next() == Some(true)
    }

    /// Code between the `[]` after the name at the cursor, if they are closed
    pub fn index_at(&self, position: Position) -> Option<&'a str> {
        let (_, cursor) = find_position(self.source, position)?;
        let name = self.occurrence_at(cursor)?.name;
        let mut sections = self.sections.iter();
        let section = sections.find(|section| section.range.contains(&name.start))?;
        let tokens = tokenize(self.source, name.start + name.text.len()..section.range.end);
        let mut start = None;
        let mut depth = 0_usize;
        for token in &tokens {
            if token.is(b'[') {
                depth += 1;
                start = start.or(Some(token.end()));
            } else if token.is(b']') {
                depth = depth.saturating_sub(1);
            }
            if depth == 0 {
                // The first one can be something else than `[`
                return self.source.get(start?..token.start);
            }
        }
        None
    }

    /// Range, name and signature of the `loop` or `while` at the cursor. They are not symbols, as they are part of the syntax.
    pub fn loop_at(&self, position: Position) -> Option<(LspRange, &'static str, &'static str)> {
        let (_, cursor) = find_position(self.source, position)?;
        let occurrence = self.occurrence_at(cursor)?;
        let is_call = matches!(occurrence.kind, OccurrenceKind::Call(_));
        let (name, signature) = loop_keyword(&occurrence.name.text).filter(|_| is_call)?;
        Some((self.place_of(None, occurrence.name).range, name, signature))
    }

    /// Range of the option at the cursor, in an `options:` line
    pub fn option_at(&self, position: Position) -> Option<(LspRange, &'static OptionInfo)> {
        let (_, cursor) = find_position(self.source, position)?;
        let metas_end = self.sections.first().map(|section| section.header_start);
        let metas = self.source.get(..metas_end.unwrap_or(self.source.len()))?;
        let range = option_names_in_metas(metas)
            .into_iter()
            .find(|range| range.start <= cursor && cursor <= range.end)?;
        let option = find_option(metas.get(range.clone())?)?;
        Some((self.to_range(range), option))
    }

    /// Function called by the name that starts at a byte index
    pub fn function_called_at(&self, start: usize) -> Option<Symbol<'_>> {
        let call = self.own_occurrences().find(|occurrence| {
            matches!(occurrence.kind, OccurrenceKind::Call(_)) && occurrence.name.start == start
        })?;
        self.resolve(&call)
    }

    pub fn occurrence_at(&self, cursor: usize) -> Option<Occurrence<'_>> {
        // Two names can touch each other (e.g. `a#b`)
        self.own_occurrences()
            .filter(|occurrence| occurrence.name.touches(cursor))
            .max_by_key(|occurrence| occurrence.name.start)
    }

    pub fn resolve<'b>(&'b self, occurrence: &Occurrence<'b>) -> Option<Symbol<'b>> {
        let Occurrence {
            kind,
            name,
            code,
            function,
        } = *occurrence;
        match kind {
            OccurrenceKind::Definition => function.map(|function| Symbol::Function {
                path: code.path.as_ref(),
                name,
                function,
            }),
            OccurrenceKind::Listed(kind) if kind != ListKind::Global => {
                Some(own_symbol(&name.text, name, kind, function?))
            }
            OccurrenceKind::Listed(_) => self.resolve_variable(&name.text, None),
            OccurrenceKind::Variable => self.resolve_variable(&name.text, function),
            OccurrenceKind::Call(call) => self.find_function(call, code, function, None),
        }
    }

    /// Finds what `call` would refer to in place of `occurrence`, if a function was renamed
    pub fn resolve_renamed(
        &self,
        occurrence: &Occurrence,
        call: &Call,
        renamed: &Renamed,
    ) -> Option<Symbol<'_>> {
        self.find_function(call, occurrence.code, occurrence.function, Some(renamed))
    }

    /// Finds the variable on which a method is called, e.g. `foo` in `foo.bar()`
    pub fn resolve_object<'b>(&'b self, call: &Occurrence<'b>) -> Option<Symbol<'b>> {
        let (object, _) = call.name.text.rsplit_once('.')?;
        self.resolve_variable(object, call.function)
    }

    fn resolve_variable<'b>(
        &'b self,
        identifier: &'b str,
        function: Option<&'b Function>,
    ) -> Option<Symbol<'b>> {
        if let Some(function) = function {
            let string = identifier.strip_prefix('#');
            if is_same_or_child(string.unwrap_or(identifier), "this") {
                let member = match string {
                    // `#this` is a string too
                    Some(name) => {
                        let name = name.get("this.".len()..).unwrap_or_default();
                        Cow::Owned(format!("#{name}"))
                    }
                    None => Cow::Borrowed(identifier.get("this.".len()..)?),
                };
                return Some(Symbol::Member {
                    member,
                    declaration: None,
                    function,
                });
            }
            if let Some((declaration, kind)) = function.declaration(identifier) {
                return Some(own_symbol(identifier, declaration, kind, function));
            }
        }
        let id = slider_id(identifier);
        // The sliders of an import are ignored when an effect uses it
        let slider = self
            .effect_sliders
            .iter()
            .chain(&self.sliders)
            .find(|slider| {
                let is_identifier = slider
                    .identifier
                    .is_some_and(|name| name.eq_ignore_ascii_case(identifier));
                is_identifier || (id.is_some() && id == slider.id.parse().ok())
            });
        if let Some(slider) = slider {
            return Some(Symbol::Slider(slider));
        }
        let lowercase = identifier.to_ascii_lowercase();
        // `regNN` are builtins, but they are only written by effects
        let builtin = self.builtins.variables.get(&lowercase);
        Some(match builtin.filter(|_| !lowercase.starts_with("reg")) {
            Some(variable) => Symbol::BuiltinVariable(variable),
            None => Symbol::Global(identifier),
        })
    }

    /// `caller` is the function that contains the call
    fn find_function<'b>(
        &'b self,
        call: &Call,
        code: &Code,
        caller: Option<&Function>,
        renamed: Option<&Renamed>,
    ) -> Option<Symbol<'b>> {
        let called = call.name.text.as_str();
        if loop_keyword(called).is_some() {
            return None;
        }
        let to_symbol = |(code, name, function): Candidate<'b>| Symbol::Function {
            path: code.path.as_ref(),
            name,
            function,
        };
        let codes: Vec<_> = self.all_codes().collect();
        let builtin = |any_count: bool| {
            self.builtin_functions(called)
                .find(|fun| any_count || match_arg_count(call.param_count, &fun.args))
                .map(|fun| Symbol::BuiltinFunction(&fun.name))
        };
        let with_wrong_count = match find_callable_renamed(&codes, call, code, caller, renamed) {
            FoundFunction::Exact(found) => return Some(to_symbol(found)),
            FoundFunction::WrongParamCount(found) => Some(found),
            FoundFunction::None => None,
        };
        builtin(false)
            .or_else(|| with_wrong_count.map(to_symbol))
            .or_else(|| builtin(true))
            .or_else(|| {
                // It can't be called from here, which is an error, but it's still useful to find it
                let codes = self.codes.iter().chain(self.linked.codes());
                match search(call, caller, codes.flat_map(functions_of), renamed) {
                    FoundFunction::Exact(found) | FoundFunction::WrongParamCount(found) => {
                        Some(to_symbol(found))
                    }
                    FoundFunction::None => None,
                }
            })
    }
}

/// How the member of a `Symbol::Member` can be written in any function, e.g. `#this.foo` for `#foo`
pub fn on_this(member: &str) -> String {
    match member.strip_prefix('#') {
        Some("") => "#this".to_string(),
        Some(name) => format!("#this.{name}"),
        None => format!("this.{member}"),
    }
}

/// Function that is searched with another name than its own
pub struct Renamed<'a> {
    pub function: &'a Function,
    pub name: &'a str,
}

/// Function of the effect, and the code that contains it
type Candidate<'a> = (&'a Code, &'a Name, &'a Function);

/// The last definition shadows the previous ones
fn functions_of(code: &Code) -> impl Iterator<Item = Candidate<'_>> {
    let functions = code.functions.iter().rev();
    functions.filter_map(move |function| Some((code, function.name.as_ref()?, function)))
}

fn search<'a>(
    call: &Call,
    caller: Option<&Function>,
    candidates: impl Iterator<Item = Candidate<'a>>,
    renamed: Option<&Renamed>,
) -> FoundFunction<Candidate<'a>> {
    let target = resolve_call(&RcSubString::from_str(&call.name.text), caller).name;
    let functions = candidates.map(|candidate| {
        let (_, name, function) = candidate;
        let renamed = renamed.filter(|renamed| std::ptr::eq(renamed.function, function));
        let name = renamed.map_or(name.text.as_str(), |renamed| renamed.name);
        (name, params_of(function).len(), candidate)
    });
    FunctionSearch::new(&target, call.param_count).find(functions)
}

/// Finds the function of the effect that is called. `codes` are all the ones of the program, `code` is the one that contains
/// the call, and `caller` is the function that contains it.
pub fn find_callable<'a>(
    codes: &[&'a Code],
    call: &Call,
    code: &Code,
    caller: Option<&Function>,
) -> FoundFunction<Candidate<'a>> {
    find_callable_renamed(codes, call, code, caller, None)
}

fn find_callable_renamed<'a>(
    codes: &[&'a Code],
    call: &Call,
    code: &Code,
    caller: Option<&Function>,
    renamed: Option<&Renamed>,
) -> FoundFunction<Candidate<'a>> {
    // Functions can only call the ones that are defined before them, in the same section or in @init
    let Some(code_idx) = codes.iter().position(|other| std::ptr::eq(*other, code)) else {
        return FoundFunction::None;
    };
    let is_init = |code: &Code| code.section == Some("init");
    // Only the @init sections of different files are merged
    let is_same_section =
        |other: &Code| other.section == code.section && (is_init(code) || other.path == code.path);
    let same_section = codes
        .iter()
        .enumerate()
        .take(code_idx + 1)
        .rev()
        .filter(|(_, other)| is_same_section(other))
        .flat_map(|(idx, other)| {
            functions_of(other)
                .filter(move |(_, _, function)| idx < code_idx || function.end < call.name.start)
        });
    let init = codes
        .iter()
        .rev()
        .filter(|other| is_init(other) && !is_init(code))
        .flat_map(|other| functions_of(other));
    search(call, caller, same_section.chain(init), renamed)
}

pub fn params_of(function: &Function) -> &[(Name, bool)] {
    let mut lists = function.lists.iter();
    lists
        .find(|list| list.kind == ListKind::Params)
        .map_or(&[], |list| &list.names)
}

/// What a parameter of a call refers to, if it can be used as a namespace by the called function. `arg` is from `Call::args`.
pub fn resolve_namespace_arg(arg: &str, caller: Option<&Function>) -> Option<RelativeName> {
    match resolve_variable(&RcSubString::from_str(arg), caller) {
        // Global strings are not namespaces
        Resolution::Relative { relative, .. }
            if !relative.is_string || relative.namespace != Namespace::Global =>
        {
            Some(relative)
        }
        _ => None,
    }
}

fn occurrences_in(code: &Code) -> impl Iterator<Item = Occurrence<'_>> {
    let occurrence = move |kind, name, function| Occurrence {
        kind,
        name,
        code,
        function,
    };
    let in_functions = code.functions.iter().flat_map(move |function| {
        let function_name = function
            .name
            .iter()
            .map(move |name| occurrence(OccurrenceKind::Definition, name, Some(function)));
        let listed = function.lists.iter().flat_map(move |list| {
            let kind = OccurrenceKind::Listed(list.kind);
            let names = list.names.iter();
            names.map(move |(name, _)| occurrence(kind, name, Some(function)))
        });
        let members = function
            .members
            .iter()
            .map(move |name| occurrence(OccurrenceKind::Variable, name, Some(function)));
        let calls = function
            .calls
            .iter()
            .map(move |other| occurrence(OccurrenceKind::Call(other), &other.name, Some(function)));
        function_name.chain(listed).chain(members).chain(calls)
    });
    let globals = code
        .globals
        .iter()
        .map(move |name| occurrence(OccurrenceKind::Variable, name, None));
    let calls = code
        .calls
        .iter()
        .map(move |other| occurrence(OccurrenceKind::Call(other), &other.name, None));
    in_functions.chain(globals).chain(calls)
}

/// `declaration` is in the parameters or the modifiers of `function`
fn own_symbol<'a>(
    identifier: &'a str,
    declaration: &'a Name,
    kind: ListKind,
    function: &'a Function,
) -> Symbol<'a> {
    if kind == ListKind::Instance {
        // Same as `this.identifier`
        return Symbol::Member {
            member: Cow::Borrowed(identifier),
            declaration: Some(declaration),
            function,
        };
    }
    Symbol::Own {
        declaration,
        kind,
        identifier,
    }
}

/// Returns the `N` of `sliderN`
fn slider_id(name: &str) -> Option<usize> {
    let (prefix, id) = name.split_at_checked("slider".len())?;
    let is_slider = prefix.eq_ignore_ascii_case("slider");
    (is_slider && id.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| id.parse().ok())
        .flatten()
}
