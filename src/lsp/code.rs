//! Symbols of the code being typed, for all the requests of the editor. This code often can't be parsed, so this doesn't use
//! the AST: it only splits the text into tokens, and looks for function definitions and variables in them.

use std::ops::Range;

use lsp_types::{Position, Range as LspRange};

use super::to_lsp_range;
use crate::SECTION_KINDS;
use crate::iterators::lines::Lines;
use crate::line_table::LineTable;
use crate::location::{LineCol, Location};
use crate::program::Program;
use crate::section::Chunk;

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

/// Follows `eel2.l`, except that strings that are not closed end with their line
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

pub const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.'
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Params,
    Local,
    Instance,
    Global,
}

impl ListKind {
    fn from_modifier(token: &Token) -> Option<Self> {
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
    /// Accesses to `this`, parameters, locals and instance variables, including their children (e.g. `this.foo`)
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
        self.lists
            .iter()
            .filter(|list| list.kind != ListKind::Global)
            .flat_map(|list| {
                list.names
                    .iter()
                    .map(move |(name, is_ref)| (list, name, is_ref))
            })
            .find(|(list, name, is_ref)| {
                // The children of other names are global
                let has_children =
                    list.kind == ListKind::Instance || (list.kind == ListKind::Params && **is_ref);
                name.text.eq_ignore_ascii_case(identifier)
                    || (has_children && is_same_or_child(identifier, &name.text))
            })
            .map(|(list, name, _)| (name, list.kind))
    }

    fn owns(&self, identifier: &str) -> bool {
        is_same_or_child(identifier, "this") || self.declaration(identifier).is_some()
    }

    pub fn signature(&self) -> String {
        let params: Vec<_> = self
            .lists
            .iter()
            .filter(|list| list.kind == ListKind::Params)
            .flat_map(|list| &list.names)
            .map(|(name, is_ref)| format!("{}{}", name.text, if *is_ref { "*" } else { "" }))
            .collect();
        let name = self.name.as_ref().map_or("", |name| &name.text);
        format!("{name}({})", params.join(", "))
    }
}

/// Whether `identifier` is `parent`, or starts with `parent.`
pub fn is_same_or_child(identifier: &str, parent: &str) -> bool {
    identifier
        .split_at_checked(parent.len())
        .is_some_and(|(start, rest)| {
            start.eq_ignore_ascii_case(parent) && (rest.is_empty() || rest.starts_with('.'))
        })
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
                let call = Call {
                    name: Name::new(token),
                    param_count: count_params(all_tokens.get(after..).unwrap_or_default()),
                };
                match &mut current {
                    Some((function, _)) => function.calls.push(call),
                    None => code.calls.push(call),
                }
            }
            match &mut current {
                Some((function, _)) if function.owns(token.text) => {
                    let is_this = token.is_word("this");
                    function.uses_instance |=
                        is_this || token.text.to_ascii_lowercase().starts_with("this.");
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

/// Returns the number of parameters of a call. `tokens` start after the name of the function.
fn count_params(tokens: &[Token]) -> usize {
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
        }
        is_empty = false;
    }
    if is_empty { 0 } else { commas + 1 }
}

/// Parses what follows the `function` keyword, which is right before `idx`. Also returns whether the body was reached.
fn parse_header(tokens: &[&Token], idx: &mut usize) -> (Function, bool) {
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
        if let Some(header) = line.strip_prefix('@') {
            match sections.last_mut() {
                Some(previous) => previous.range.end = line_start,
                None => metas_end = line_start,
            }
            let name = header
                .split([' ', '\t', '\x0B', '\x0C', '\r'])
                .next()
                .unwrap_or_default();
            sections.push(SectionRange {
                kind: SECTION_KINDS.into_iter().find(|kind| *kind == name),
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

pub fn parse_sliders(metas: &str) -> impl Iterator<Item = Slider<'_>> {
    let mut next_start = 0;
    Lines::new(metas).filter_map(move |(line, line_len)| {
        let line_start = next_start;
        next_start += line_len;
        let (id, value) = line.strip_prefix("slider")?.split_once(':')?;
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let (identifier, description) = if value.trim_start().starts_with('/') {
            (None, value.rsplit(':').next())
        } else if let Some((before, params)) = value.split_once('<') {
            let identifier = before.split_once('=').map(|(identifier, _)| identifier);
            (identifier, params.split_once('>').map(|(_, desc)| desc))
        } else {
            (None, value.split_once(',').map(|(_, desc)| desc))
        };
        let identifier = identifier.map(str::trim).filter(|name| !name.is_empty());
        let default_name_len = "slider".len() + id.len();
        let range = identifier.map_or(line_start..line_start + default_name_len, |identifier| {
            let spaces = value.len() - value.trim_start().len();
            let start = line_start + default_name_len + ":".len() + spaces;
            start..start + identifier.len()
        });
        Some(Slider {
            id,
            identifier,
            description: description.unwrap_or_default().trim(),
            range,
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
