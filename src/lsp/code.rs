//! Symbols of the code being typed, for all the requests of the editor. This code often can't be parsed, so this doesn't use
//! the AST: it only splits the text into tokens, and looks for function definitions and variables in them.

use std::ops::Range;

use lsp_types::{Position, Range as LspRange};

use super::to_lsp_range;
use crate::first_pass::section_kind;
use crate::iterators::lines::Lines;
use crate::lexer::is_word_byte;
use crate::line_table::LineTable;
use crate::location::{LineCol, Location};
use crate::names::{
    Declarations, DeclaredAs, Namespace, Resolution, is_same_or_child, resolve_variable,
};
use crate::program::Program;
use crate::rcsubstring::RcSubString;
use crate::section::Chunk;
use crate::slider_line::{self, SliderId, SliderValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Including `#strings`
    Identifier,
    Number,
    /// Text in which nothing should be completed
    CommentOrString {
        /// Text typed right after it would be a part of it (e.g. after a line comment)
        is_open: bool,
    },
    Punctuation(u8),
}

#[derive(Debug, Clone, Copy)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub text: &'a str,
    /// Byte index in the file
    pub start: usize,
}

impl Token<'_> {
    pub const fn end(&self) -> usize {
        self.start + self.text.len()
    }
    pub fn is(&self, punctuation: u8) -> bool {
        self.kind == TokenKind::Punctuation(punctuation)
    }
    pub fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Identifier && self.text.eq_ignore_ascii_case(word)
    }
}

/// Simpler than `lexer.rs`: comments are kept, and operators like `+=` are split
pub fn tokenize(source: &str, range: Range<usize>) -> Vec<Token<'_>> {
    let source = source.get(..range.end).unwrap_or_default();
    let bytes = source.as_bytes();
    let byte = |idx: usize| bytes.get(idx).copied().unwrap_or_default();
    let skip_while = |mut idx: usize, matches: fn(u8) -> bool| {
        while bytes.get(idx).is_some_and(|byte| matches(*byte)) {
            idx += 1;
        }
        idx
    };
    let find = |from: usize, pattern: &str| {
        let rest = source.get(from..)?;
        rest.find(pattern).map(|idx| from + idx)
    };
    let mut tokens = Vec::new();
    let mut start = range.start;
    while let Some(&first) = bytes.get(start) {
        let (kind, end) = match first {
            b' ' | b'\t' | b'\r' | b'\n' => {
                start += 1;
                continue;
            }
            b'/' if byte(start + 1) == b'/' => (
                TokenKind::CommentOrString { is_open: true },
                skip_while(start, |byte| byte != b'\n'),
            ),
            b'/' if byte(start + 1) == b'*' => {
                let end = find(start + 2, "*/").map(|end| end + 2);
                let is_open = end.is_none();
                (
                    TokenKind::CommentOrString { is_open },
                    end.unwrap_or(source.len()),
                )
            }
            b'"' | b'\'' => {
                let end = string_end(bytes, start);
                let is_open = end.is_none();
                (
                    TokenKind::CommentOrString { is_open },
                    end.unwrap_or_else(|| skip_while(start, |byte| byte != b'\n')),
                )
            }
            // `$'c'`: the string is the next token
            b'$' => (TokenKind::Number, skip_while(start + 1, is_word_byte)),
            b'0'..=b'9' => (TokenKind::Number, skip_while(start, is_word_byte)),
            b'#' => (TokenKind::Identifier, skip_while(start + 1, is_word_byte)),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                (TokenKind::Identifier, skip_while(start, is_word_byte))
            }
            _ => {
                let len = source
                    .get(start..)
                    .and_then(|rest| rest.chars().next())
                    .map_or(1, char::len_utf8);
                (TokenKind::Punctuation(first), start + len)
            }
        };
        let text = source.get(start..end).unwrap_or_default();
        tokens.push(Token { kind, text, start });
        start = end;
    }
    tokens
}

/// Returns `None` if the string that starts at `start` is not closed
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes.get(start)?;
    let mut idx = start + 1;
    loop {
        let byte = bytes.get(idx)?;
        if byte == quote {
            return Some(idx + 1);
        }
        idx += if *byte == b'\\' { 2 } else { 1 };
    }
}

#[derive(Debug)]
pub struct Name {
    pub text: String,
    pub start: usize,
    /// Followed by `=`
    pub is_assigned: bool,
    /// Position in the raw source. Only set for the other files of the program, as `start` is relative to their processed source.
    pub range: Option<LspRange>,
}

impl Name {
    pub fn new(token: &Token) -> Self {
        Self {
            text: token.text.to_string(),
            start: token.start,
            is_assigned: false,
            range: None,
        }
    }
    /// `next` are the tokens after it
    fn access(token: &Token, next: &[&Token]) -> Self {
        let is_assigned = match next {
            [equal, after, ..] if equal.is(b'=') => {
                // Not `==`
                !(after.is(b'=') && after.start == equal.end())
            }
            [equal] => equal.is(b'='),
            _ => false,
        };
        Self {
            is_assigned,
            ..Self::new(token)
        }
    }
    pub fn touches(&self, position: usize) -> bool {
        (self.start..=self.start + self.text.len()).contains(&position)
    }
}

#[derive(Debug)]
pub struct Call {
    pub name: Name,
    pub param_count: usize,
    /// The parameters that are only a name, which can be used as namespaces. `None` for the other ones.
    pub args: Vec<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Params,
    Local,
    Instance,
    Global,
}

impl ListKind {
    pub fn from_modifier(token: &Token) -> Option<Self> {
        match token.text.to_ascii_lowercase().as_str() {
            "local" | "static" => Some(Self::Local),
            "instance" => Some(Self::Instance),
            "global" | "globals" => Some(Self::Global),
            _ => None,
        }
    }
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Params => "parameter",
            Self::Local => "local",
            Self::Instance => "instance",
            Self::Global => "global",
        }
    }
}

/// Parameters, or arguments of a modifier
#[derive(Debug)]
pub struct List {
    pub kind: ListKind,
    /// The `bool` is `true` if the name is followed by a `*`
    pub names: Vec<(Name, bool)>,
    /// Between the parentheses
    pub range: Range<usize>,
}

#[derive(Debug)]
pub struct Function {
    /// `None` if it's not typed yet
    pub name: Option<Name>,
    pub lists: Vec<List>,
    /// End of the `function` keyword
    pub start: usize,
    /// End of the name, or of the parameters if there are any. Modifiers are after it.
    pub signature_end: usize,
    /// Start of the body, or of the first token that can't be in a definition
    pub header_end: usize,
    pub end: usize,
    /// Accesses to `this`, parameters, locals and instance variables, including their children (e.g. `this.foo` and
    /// `#this.foo`)
    pub members: Vec<Name>,
    pub calls: Vec<Call>,
    pub uses_instance: bool,
}

impl Function {
    /// Names that are not global in the body
    pub fn own_names(&self) -> impl Iterator<Item = (&Name, ListKind)> {
        self.lists
            .iter()
            .filter(|list| list.kind != ListKind::Global)
            .flat_map(|list| list.names.iter().map(|(name, _)| (name, list.kind)))
    }

    /// Finds the parameter, local or instance variable that an identifier refers to, maybe through one of its children
    /// (e.g. `foo.bar` refers to the parameter `foo*`)
    pub fn declaration(&self, identifier: &str) -> Option<(&Name, ListKind)> {
        let (Resolution::Own { declaration }
        | Resolution::Relative {
            declaration: Some(declaration),
            ..
        }) = resolve_variable(&RcSubString::from_str(identifier), Some(self))
        else {
            return None;
        };
        self.all_names()
            .nth(declaration)
            .map(|(name, _, kind)| (name, kind))
    }

    /// Including the ones of `global()`. The `bool` is `true` if the name is followed by a `*`.
    fn all_names(&self) -> impl Iterator<Item = (&Name, bool, ListKind)> {
        self.lists.iter().flat_map(|list| {
            let names = list.names.iter();
            names.map(move |(name, is_ref)| (name, *is_ref, list.kind))
        })
    }

    /// Whether an identifier is relative to `this`, or is a parameter, a local, an instance variable, or one of their children
    pub fn owns(&self, identifier: &str) -> bool {
        match resolve_variable(&RcSubString::from_str(identifier), Some(self)) {
            Resolution::Own { .. } => true,
            Resolution::Relative { relative, .. } => relative.namespace != Namespace::Global,
        }
    }

    pub fn signature(&self) -> String {
        self.signature_and_params().0
    }

    /// Also returns the range of each parameter in the signature
    pub fn signature_and_params(&self) -> (String, Vec<Range<usize>>) {
        let names = self
            .lists
            .iter()
            .filter(|list| list.kind == ListKind::Params)
            .flat_map(|list| &list.names);
        let mut signature = format!("{}(", self.function_name());
        let mut params = Vec::new();
        for (idx, (name, is_ref)) in names.enumerate() {
            if idx > 0 {
                signature.push_str(", ");
            }
            let start = signature.len();
            signature.push_str(&name.text);
            if *is_ref {
                signature.push('*');
            }
            params.push(start..signature.len());
        }
        signature.push(')');
        (signature, params)
    }
}

impl Declarations for Function {
    fn function_name(&self) -> &str {
        self.name.as_ref().map_or("", |name| &name.text)
    }

    fn declared(&self) -> impl Iterator<Item = (DeclaredAs, &str)> {
        // Parameters are always the first ones
        self.all_names()
            .enumerate()
            .map(|(index, (name, is_namespace, kind))| {
                let kind = match kind {
                    ListKind::Params => DeclaredAs::Param {
                        index,
                        is_namespace,
                    },
                    ListKind::Local => DeclaredAs::Local,
                    ListKind::Instance => DeclaredAs::Instance,
                    ListKind::Global => DeclaredAs::Global { is_namespace },
                };
                (kind, name.text.as_str())
            })
    }

    fn restricts_globals(&self) -> bool {
        self.lists.iter().any(|list| list.kind == ListKind::Global)
    }
}

/// Symbols found in the code of a section
#[derive(Debug)]
pub struct Code {
    /// `None` if the section is unknown (e.g. it's being typed)
    pub section: Option<&'static str>,
    pub functions: Vec<Function>,
    /// Each access to a variable that doesn't belong to a function
    pub globals: Vec<Name>,
    /// Calls that are not in a function
    pub calls: Vec<Call>,
    /// Path of the file. `None` if it's the document.
    pub path: Option<String>,
}

impl Code {
    pub fn new(section: Option<&'static str>, all_tokens: &[Token]) -> Self {
        let tokens: Vec<_> = all_tokens
            .iter()
            .filter(|token| !matches!(token.kind, TokenKind::CommentOrString { .. }))
            .collect();
        let mut code = Self {
            section,
            functions: Vec::new(),
            globals: Vec::new(),
            calls: Vec::new(),
            path: None,
        };
        let mut idx = 0;
        // Definition that contains the current token, and the number of parentheses to close before its end
        let mut current: Option<(Function, usize)> = None;
        while let Some(token) = tokens.get(idx) {
            idx += 1;
            if token.is_word("function") {
                // Functions can't be nested, so the previous one is not finished
                if let Some((mut function, _)) = current.take() {
                    function.end = token.start;
                    code.functions.push(function);
                }
                let (function, has_body) = parse_header(&tokens, &mut idx);
                if has_body {
                    current = Some((function, 1));
                } else {
                    code.functions.push(function);
                }
                continue;
            }
            if let Some((function, depth)) = &mut current {
                if token.is(b'(') {
                    *depth += 1;
                } else if token.is(b')') {
                    *depth -= 1;
                    if *depth == 0 {
                        function.end = token.start;
                        code.functions.extend(current.take().map(|(fun, _)| fun));
                        continue;
                    }
                }
            }
            if token.kind != TokenKind::Identifier || token.text == "#" {
                continue;
            }
            let next = tokens.get(idx..).unwrap_or_default();
            let is_call = next.first().is_some_and(|next| next.is(b'('));
            if is_call {
                // Strings are parameters too
                let after = all_tokens.partition_point(|other| other.start <= token.start);
                let (param_count, args) = parse_args(all_tokens.get(after..).unwrap_or_default());
                let call = Call {
                    name: Name::new(token),
                    param_count,
                    args,
                };
                match &mut current {
                    Some((function, _)) => function.calls.push(call),
                    None => code.calls.push(call),
                }
            }
            match &mut current {
                Some((function, _)) if function.owns(token.text) => {
                    let is_this = token.is_word("this");
                    let name = token.text.strip_prefix('#').unwrap_or(token.text);
                    function.uses_instance |= is_same_or_child(name, "this");
                    if !is_call && !is_this {
                        function.members.push(Name::access(token, next));
                    }
                }
                _ if is_call => {}
                _ => code.globals.push(Name::access(token, next)),
            }
        }
        if let Some((mut function, _)) = current {
            function.end = usize::MAX;
            code.functions.push(function);
        }
        code
    }

    /// Function whose body contains a byte index
    pub fn function_containing(&self, position: usize) -> Option<&Function> {
        let mut functions = self.functions.iter();
        functions.find(|function| (function.header_end..function.end).contains(&position))
    }

    /// Symbols of all the files of `program`, in the order in which it runs them
    pub fn from_program(program: &Program) -> Vec<Self> {
        program
            .sections
            .values()
            .flat_map(|section| section.chunks.iter().map(|chunk| (section.kind, chunk)))
            .map(|(kind, chunk)| {
                let source = chunk.source.as_str();
                let mut code = Self::new(Some(kind), &tokenize(source, 0..source.len()));
                code.path.clone_from(&chunk.file.full_path);
                code.locate_names(chunk);
                code
            })
            .collect()
    }

    /// Finds the position of each name in the raw source of the file
    fn locate_names(&mut self, chunk: &Chunk) {
        let lines = LineTable::new(&chunk.source);
        let functions = self.functions.iter_mut().flat_map(|function| {
            let listed = function.lists.iter_mut().flat_map(|list| &mut list.names);
            let names = function.name.iter_mut().chain(&mut function.members);
            let calls = function.calls.iter_mut().map(|call| &mut call.name);
            names.chain(listed.map(|(name, _)| name)).chain(calls)
        });
        let calls = self.calls.iter_mut().map(|call| &mut call.name);
        for name in functions.chain(&mut self.globals).chain(calls) {
            let (line_idx, line_start) = lines.line_at(name.start);
            // The code starts on the line after the `@section`
            let line = chunk.line_pos + 1 + line_idx;
            let start_column = name.start - line_start + 1;
            let location = Location {
                file: chunk.file.clone(),
                section: None,
                line_col: LineCol {
                    start_line: line,
                    end_line: line,
                    start_column,
                    end_column: start_column + name.text.len(),
                },
            };
            name.range = Some(to_lsp_range(&location));
        }
    }
}

/// Returns the number of parameters of a call, and the ones that are only a name. `tokens` start after the name of the function.
fn parse_args(tokens: &[Token]) -> (usize, Vec<Option<String>>) {
    /// What was found in the current parameter
    enum Arg<'a> {
        Empty,
        Name(&'a str),
        Other,
    }
    let to_name = |arg: &Arg| match arg {
        Arg::Name(name) => Some((*name).to_string()),
        Arg::Empty | Arg::Other => None,
    };
    let mut args = Vec::new();
    let mut arg = Arg::Empty;
    let is_comment = |token: &Token| {
        matches!(token.kind, TokenKind::CommentOrString { .. }) && token.text.starts_with('/')
    };
    let mut depth = 0_usize;
    let mut commas = 0;
    let mut is_empty = true;
    for token in tokens.iter().filter(|token| !is_comment(token)) {
        if token.is(b'(') || token.is(b'[') {
            depth += 1;
            if depth == 1 {
                continue;
            }
        } else if token.is(b')') || token.is(b']') {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                break;
            }
        } else if token.is(b',') && depth == 1 {
            commas += 1;
            args.push(to_name(&arg));
            arg = Arg::Empty;
            is_empty = false;
            continue;
        }
        is_empty = false;
        arg = match arg {
            Arg::Empty if token.kind == TokenKind::Identifier => Arg::Name(token.text),
            // `(name)` is the same as `name`
            Arg::Empty if token.is(b'(') => Arg::Empty,
            Arg::Name(name) if token.is(b')') => Arg::Name(name),
            _ => Arg::Other,
        };
    }
    if is_empty {
        return (0, args);
    }
    args.push(to_name(&arg));
    (commas + 1, args)
}

/// Parses what follows the `function` keyword, which is right before `idx`. Also returns whether the body was reached.
pub fn parse_header(tokens: &[&Token], idx: &mut usize) -> (Function, bool) {
    let start = idx
        .checked_sub(1)
        .and_then(|idx| tokens.get(idx))
        .map_or(0, |token| token.end());
    let name = tokens
        .get(*idx)
        .filter(|token| token.kind == TokenKind::Identifier && !token.is_word("function"));
    let mut function = Function {
        name: name.map(|token| Name::new(token)),
        lists: Vec::new(),
        start,
        signature_end: name.map_or(usize::MAX, |token| token.end()),
        header_end: usize::MAX,
        end: usize::MAX,
        members: Vec::new(),
        calls: Vec::new(),
        uses_instance: false,
    };
    if name.is_some() {
        *idx += 1;
        if tokens.get(*idx).is_some_and(|token| token.is(b'(')) {
            let list = parse_list(ListKind::Params, tokens, idx);
            function.signature_end = list.range.end.saturating_add(1);
            function.lists.push(list);
        }
        while let Some(token) = tokens.get(*idx) {
            if token.is(b'(') {
                *idx += 1;
                function.header_end = token.start;
                return (function, true);
            }
            if token.kind != TokenKind::Identifier || token.is_word("function") {
                break;
            }
            *idx += 1;
            let kind = ListKind::from_modifier(token);
            let has_list = tokens.get(*idx).is_some_and(|token| token.is(b'('));
            // Otherwise it's a modifier that is being typed
            if let (Some(kind), true) = (kind, has_list) {
                function.uses_instance |= kind == ListKind::Instance;
                function.lists.push(parse_list(kind, tokens, idx));
            }
        }
    }
    function.header_end = tokens.get(*idx).map_or(usize::MAX, |token| token.start);
    function.end = function.header_end;
    (function, false)
}

/// Parses a list, from its opening parenthesis at `idx`
fn parse_list(kind: ListKind, tokens: &[&Token], idx: &mut usize) -> List {
    let start = tokens.get(*idx).map_or(0, |token| token.end());
    *idx += 1;
    let mut names: Vec<(Name, bool)> = Vec::new();
    let mut end = usize::MAX;
    while let Some(token) = tokens.get(*idx) {
        if token.is(b'(') || token.is(b';') || token.is_word("function") {
            // Not closed
            end = token.start;
            break;
        }
        *idx += 1;
        if token.is(b')') {
            end = token.start;
            break;
        }
        if token.kind == TokenKind::Identifier {
            names.push((Name::new(token), false));
        } else if token.is(b'*')
            && let Some((_, is_ref)) = names.last_mut()
        {
            *is_ref = true;
        }
    }
    List {
        kind,
        names,
        range: start..end,
    }
}

pub struct SectionRange {
    pub kind: Option<&'static str>,
    /// Start of the line of the `@section`
    pub header_start: usize,
    /// Without the line of the `@section`
    pub range: Range<usize>,
}

/// Returns where the metadata ends, and the sections
pub fn split_sections(source: &str) -> (usize, Vec<SectionRange>) {
    let mut metas_end = source.len();
    let mut sections: Vec<SectionRange> = Vec::new();
    let mut line_start = 0;
    for (line, line_len) in Lines::new(source) {
        let line_end = (line_start + line_len).min(source.len());
        if line.starts_with('@') {
            match sections.last_mut() {
                Some(previous) => previous.range.end = line_start,
                None => metas_end = line_start,
            }
            sections.push(SectionRange {
                kind: section_kind(line),
                header_start: line_start,
                range: line_end..source.len(),
            });
        }
        line_start = line_end;
    }
    (metas_end, sections)
}

#[derive(Debug)]
pub struct Slider<'a> {
    pub id: &'a str,
    /// The variable is `sliderN` if there is none
    pub identifier: Option<&'a str>,
    pub description: &'a str,
    /// Byte range of the identifier, or of `sliderN` if there is none
    pub range: Range<usize>,
    /// Path of the effect, if the document is one of its imports. `None` if it's in the document.
    pub path: Option<&'a String>,
}

/// Also returns the sliders that are not complete yet
pub fn parse_sliders(metas: &str) -> impl Iterator<Item = Slider<'_>> {
    let mut next_start = 0;
    Lines::new(metas).filter_map(move |(line, line_len)| {
        let line_start = next_start;
        next_start += line_len;
        let SliderId::Valid(id) = slider_line::parse_id(line)? else {
            return None;
        };
        let default_name = 0..id.end;
        let (identifier, description) = match slider_line::parse_value(line, id.end + ":".len()) {
            SliderValue::Path { description, .. } => (None, Some(description)),
            SliderValue::IncompletePath => (None, None),
            SliderValue::Params(params) => (params.identifier, params.description),
        };
        // Spaces before the `=` are a mistake reported by the linter, but it's still the name that was intended
        let identifier = identifier
            .and_then(|range| {
                let len = line.get(range.clone())?.trim_end().len();
                Some(range.start..range.start + len)
            })
            .filter(|range| !range.is_empty());
        let name = identifier.clone().unwrap_or(default_name);
        Some(Slider {
            id: line.get(id)?,
            identifier: identifier.and_then(|range| line.get(range)),
            description: description
                .and_then(|range| line.get(range))
                .unwrap_or_default()
                .trim(),
            range: line_start + name.start..line_start + name.end,
            path: None,
        })
    })
}

/// Parses each section. Also returns the index of the one that contains the cursor, and its tokens.
pub fn parse_code<'a>(
    source: &'a str,
    sections: &[SectionRange],
    cursor: usize,
) -> (Vec<Code>, Option<(usize, Vec<Token<'a>>)>) {
    let mut codes = Vec::new();
    let mut current = None;
    for section in sections {
        let Range { start, end } = section.range;
        let tokens = tokenize(source, start..end);
        let code = Code::new(section.kind, &tokens);
        // The end is the start of the next `@section`
        if (start..end).contains(&cursor) || (cursor == end && end == source.len()) {
            current = Some((codes.len(), tokens));
        }
        codes.push(code);
    }
    (codes, current)
}

/// Returns the byte index of the start of the line, and of the position
pub fn find_position(source: &str, position: Position) -> Option<(usize, usize)> {
    let line_idx = usize::try_from(position.line).ok()?;
    let column = usize::try_from(position.character).ok()?;
    let line_start = match line_idx.checked_sub(1) {
        Some(idx) => source.match_indices('\n').nth(idx)?.0 + 1,
        None => 0,
    };
    let line = source.get(line_start..)?.lines().next().unwrap_or_default();
    let mut utf16_column = 0;
    for (idx, char) in line.char_indices() {
        if utf16_column >= column {
            return Some((line_start, line_start + idx));
        }
        utf16_column += char.len_utf16();
    }
    Some((line_start, line_start + line.len()))
}
