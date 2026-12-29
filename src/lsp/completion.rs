//! Completion, from the symbols found by `code.rs`

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, InsertTextFormat,
    MarkupContent, MarkupKind, Position, Range as LspRange, TextEdit,
};

use super::code::{
    Code, Function, ListKind, Token, TokenKind, find_position, parse_code, parse_sliders,
    split_sections,
};
use super::members::members_of;
use super::program_symbols::Linked;
use super::snippets::{Snippet, Snippets};
use crate::context::MaybeContext;
use crate::functions::Fun;
use crate::lexer::is_word_byte;
use crate::options::{option_names_in_metas, strip_options_prefix};
use crate::variables::BuiltinVar;
use crate::{
    BUILTIN_KEYWORDS, OPTIONS, SECTION_KINDS, get_builtin_doc, get_builtin_funs, get_builtin_vars,
};

/// Lines before the first section, except sliders. The text is inserted as is.
const METAS: [(&str, &str); 7] = [
    ("desc:", "Name of the effect"),
    ("tags:", "Space-delimited list of tags"),
    ("import ", "Import another file"),
    ("options:", "List of options"),
    ("in_pin:", "Name of an input"),
    ("out_pin:", "Name of an output"),
    ("filename:", "File used by the effect: index,path"),
];

const MODIFIERS: [(&str, &str); 3] = [
    ("local", "local(variables)"),
    ("instance", "instance(variables)"),
    ("global", "global(variables)"),
];

/// Items with a lower priority are listed first
const LOCAL: u8 = 0;
const USER: u8 = 1;
const BUILTIN: u8 = 2;

/// Collects the items that can replace the word before the cursor
struct Items {
    items: Vec<CompletionItem>,
    /// Lowercase names, and whether they are functions
    seen: HashSet<(String, bool)>,
    range: LspRange,
    /// Lowercase start of the word, up to its last `.`. Items must start with it.
    namespace: String,
    is_string: bool,
    /// Add parentheses after functions
    add_parens: bool,
}

/// Parentheses to insert after a name
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parens {
    None,
    /// The cursor goes after them
    Empty,
    /// The cursor goes between them
    WithParams,
}

impl Items {
    fn new(word: &str, position: Position, add_parens: bool) -> Self {
        // Words are on a single line
        let len = u32::try_from(word.encode_utf16().count()).unwrap_or(u32::MAX);
        let start = Position::new(position.line, position.character.saturating_sub(len));
        let namespace = word.rfind('.').and_then(|dot| word.get(..=dot));
        Self {
            items: Vec::new(),
            seen: HashSet::new(),
            range: LspRange::new(start, position),
            namespace: namespace.unwrap_or_default().to_ascii_lowercase(),
            is_string: word.starts_with('#'),
            add_parens,
        }
    }

    /// Does nothing if there is already one with the same name, so the ones that shadow the others must be added first
    fn add(&mut self, label: &str, kind: CompletionItemKind, detail: String, priority: u8) {
        self.add_with_parens(label, kind, detail, priority, Parens::None);
    }

    fn function(&mut self, label: &str, signature: String, priority: u8, has_params: bool) {
        let parens = if has_params {
            Parens::WithParams
        } else {
            Parens::Empty
        };
        let kind = CompletionItemKind::FUNCTION;
        self.add_with_parens(label, kind, signature, priority, parens);
    }

    /// Same as `add`
    fn add_with_parens(
        &mut self,
        label: &str,
        kind: CompletionItemKind,
        detail: String,
        priority: u8,
        parens: Parens,
    ) {
        let lowercase = label.to_ascii_lowercase();
        if !lowercase.starts_with(&self.namespace) || label.starts_with('#') != self.is_string {
            return;
        }
        let is_function = kind == CompletionItemKind::FUNCTION;
        let sort_text = format!("{priority}{lowercase}");
        if !self.seen.insert((lowercase, is_function)) {
            return;
        }
        // Names can't contain characters that have a meaning in snippets
        let snippet = match parens {
            _ if !self.add_parens => None,
            Parens::None => None,
            Parens::Empty => Some(format!("{label}()$0")),
            Parens::WithParams => Some(format!("{label}($1)$0")),
        };
        self.items.push(CompletionItem {
            insert_text_format: snippet.as_ref().map(|_| InsertTextFormat::SNIPPET),
            label: label.to_string(),
            kind: Some(kind),
            detail: Some(detail),
            sort_text: Some(sort_text),
            // For `resolve`
            data: (priority == BUILTIN && builtin_doc(label).is_some()).then(|| label.into()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                self.range,
                snippet.unwrap_or_else(|| label.to_string()),
            ))),
            ..Default::default()
        });
    }

    /// Keyword that is always followed by parentheses
    fn keyword_with_parens(&mut self, label: &str, detail: &str) {
        self.add_with_parens(
            label,
            CompletionItemKind::KEYWORD,
            detail.to_string(),
            BUILTIN,
            Parens::WithParams,
        );
    }

    fn keyword(&mut self, label: &str, detail: &str) {
        self.add(
            label,
            CompletionItemKind::KEYWORD,
            detail.to_string(),
            BUILTIN,
        );
    }

    /// `next_id` is the slider to insert, if any
    fn snippet(&mut self, snippets: &Snippets, snippet: &Snippet, next_id: Option<usize>) {
        // After the names of the user, but before the keywords that have the same name, such as `while`
        let sort_text = format!("{USER}~{}", snippet.name);
        let item = snippets.item(snippet, self.range, sort_text, next_id);
        self.items.push(item);
    }
}

pub struct Completer {
    /// Whether the editor supports snippets, which are also needed to put the cursor between parentheses
    has_snippets: bool,
    snippets: Snippets,
    functions: Vec<Rc<Fun>>,
    variables: Vec<Rc<BuiltinVar>>,
}

impl Completer {
    pub fn new(has_snippets: bool) -> Self {
        let variables = get_builtin_vars().into_values();
        Self {
            has_snippets,
            snippets: Snippets::new(),
            functions: get_builtin_funs()
                .into_iter()
                .filter(|fun| !fun.is_hidden)
                .collect(),
            variables: variables.filter(|var| !is_numbered(&var.name)).collect(),
        }
    }

    /// `linked` are the other files of the program
    pub fn complete(
        &self,
        source: &str,
        position: Position,
        linked: &Linked,
    ) -> Vec<CompletionItem> {
        let Some((line_start, cursor)) = find_position(source, position) else {
            return Vec::new();
        };
        let before_cursor = source.get(line_start..cursor).unwrap_or_default();
        let (metas_end, sections) = split_sections(source);
        let metas = source.get(..metas_end).unwrap_or_default();

        if let Some(name) = before_cursor.strip_prefix('@') {
            let mut items = Items::new(before_cursor, position, false);
            if name.bytes().all(is_word_byte) {
                for kind in SECTION_KINDS {
                    items.keyword(&format!("@{kind}"), "section");
                }
            }
            return items.items;
        }
        if cursor < metas_end || sections.is_empty() {
            if let Some((options, _)) = strip_options_prefix(before_cursor) {
                return complete_options(metas, options, cursor, position);
            }
            return self.complete_meta(metas, before_cursor, position);
        }

        let (codes, current) = parse_code(source, &sections, cursor);
        let Some((current_idx, tokens)) = current else {
            return Vec::new();
        };
        let Some(word) = word_before(&tokens, cursor) else {
            return Vec::new();
        };
        let mut items = Items::new(
            word,
            position,
            self.has_snippets && !is_before_paren(source, cursor),
        );
        self.complete_code(&mut items, cursor, metas, &codes, current_idx, linked);
        items.items
    }

    fn complete_code(
        &self,
        items: &mut Items,
        cursor: usize,
        metas: &str,
        codes: &[Code],
        current_idx: usize,
        linked: &Linked,
    ) {
        let Some(code) = codes.get(current_idx) else {
            return;
        };
        let function = code
            .functions
            .iter()
            .find(|function| function.start < cursor && cursor <= function.end);
        if let Some(function) = function.filter(|function| cursor <= function.header_end) {
            let list = function
                .lists
                .iter()
                .find(|list| list.range.start <= cursor && cursor <= list.range.end);
            match list {
                Some(list) if list.kind == ListKind::Global => {
                    self.add_globals(items, cursor, metas, codes, linked, None);
                }
                None if cursor > function.signature_end => {
                    for (name, detail) in MODIFIERS {
                        items.keyword_with_parens(name, detail);
                    }
                }
                // New names
                _ => {}
            }
            return;
        }

        if let Some(function) = function {
            add_function_variables(items, cursor, function);
        } else {
            items.keyword("function", "function name(parameters) (code)");
        }
        add_members(items, cursor, function, codes, linked);
        // Functions can only call the ones that are defined before them, in the same section or in @init
        let callable = codes
            .iter()
            .rev()
            .filter(|other| other.section == code.section || other.section == Some("init"))
            .flat_map(|other| {
                let is_same_section = other.section == code.section;
                let functions = other.functions.iter().rev();
                functions.filter(move |function| !is_same_section || function.end < cursor)
            });
        // The rest of the effect runs after the @init of its imports
        let after = linked.after.iter().filter(|_| code.section != Some("init"));
        let others = after
            .rev()
            .chain(linked.before.iter().rev())
            .filter(|other| other.section == Some("init"))
            .flat_map(|other| other.functions.iter().rev());
        for function in callable.chain(others) {
            let Some(name) = &function.name else {
                continue;
            };
            let signature = function.signature();
            let has_params = function
                .lists
                .iter()
                .any(|list| list.kind == ListKind::Params && !list.names.is_empty());
            if !items.namespace.is_empty() && function.uses_instance {
                let method = format!("{}{}", items.namespace, name.text);
                items.function(&method, signature.clone(), USER, has_params);
            }
            items.function(&name.text, signature, USER, has_params);
        }

        // Functions can be called from other sections, so they can use anything
        let section = code.section.filter(|_| function.is_none());
        self.add_globals(items, cursor, metas, codes, linked, section);
        for (name, signature) in BUILTIN_KEYWORDS {
            items.keyword_with_parens(name, signature);
        }
        for fun in &self.functions {
            if let (MaybeContext::Some(context), Some(section)) = (&fun.context, section)
                && !context.is_compatible_in_section(section)
            {
                continue;
            }
            let has_params = !fun.args.is_empty();
            items.function(&fun.name, builtin_signature(fun), BUILTIN, has_params);
        }
        // Parentheses are not added if there is already one, and a snippet would not fit either
        if items.add_parens && items.namespace.is_empty() && !items.is_string {
            for snippet in self.snippets.in_code(section) {
                if function.is_none() || snippet.name != "function" {
                    items.snippet(&self.snippets, snippet, None);
                }
            }
        }
    }

    fn complete_meta(
        &self,
        metas: &str,
        before_cursor: &str,
        position: Position,
    ) -> Vec<CompletionItem> {
        let mut items = Items::new(before_cursor, position, false);
        // Only complete the start of a line
        if before_cursor.bytes().all(is_word_byte) {
            for (name, detail) in METAS {
                items.keyword(name, detail);
            }
            let last_id = parse_sliders(metas)
                .filter_map(|slider| slider.id.parse::<usize>().ok())
                .max();
            let next_id = last_id.unwrap_or(0).saturating_add(1);
            let next_id = (next_id <= crate::MAX_SLIDER_COUNT).then_some(next_id);
            if let Some(id) = next_id {
                items.keyword(
                    &format!("slider{id}:"),
                    "sliderN:variable=default<min,max,step>description",
                );
            }
            for kind in SECTION_KINDS {
                items.keyword(&format!("@{kind}"), "section");
            }
            if self.has_snippets {
                for snippet in self.snippets.in_metas(next_id) {
                    items.snippet(&self.snippets, snippet, next_id);
                }
            }
        }
        items.items
    }

    /// Adds sliders and variables. Builtins that are not available in `section` are skipped.
    fn add_globals(
        &self,
        items: &mut Items,
        cursor: usize,
        metas: &str,
        codes: &[Code],
        linked: &Linked,
        section: Option<&str>,
    ) {
        let kind = CompletionItemKind::VARIABLE;
        for slider in linked.effect_sliders().chain(parse_sliders(metas)) {
            let default_name = format!("slider{}", slider.id);
            let detail = format!("{default_name}: {}", slider.description);
            items.add(
                slider.identifier.unwrap_or(&default_name),
                kind,
                detail,
                USER,
            );
        }
        for var in &self.variables {
            if let (Some(context), Some(section)) = (&var.context, section)
                && !context.is_compatible_in_section(section)
            {
                continue;
            }
            let detail = if var.writable {
                "builtin"
            } else {
                "builtin (read-only)"
            };
            items.add(&var.name, kind, detail.to_string(), BUILTIN);
        }
        let globals = codes
            .iter()
            .flat_map(|code| &code.globals)
            // The word being typed is not a variable yet
            .filter(|name| !name.touches(cursor))
            .chain(linked.codes().flat_map(|other| &other.globals));
        for name in globals {
            items.add(&name.text, kind, "variable".to_string(), USER);
        }
    }
}

fn add_function_variables(items: &mut Items, cursor: usize, function: &Function) {
    let kind = CompletionItemKind::VARIABLE;
    items.keyword("this", "instance");
    for (name, list_kind) in function.own_names() {
        items.add(&name.text, kind, list_kind.detail().to_string(), LOCAL);
    }
    for name in &function.members {
        if !name.touches(cursor) {
            items.add(&name.text, kind, "variable".to_string(), LOCAL);
        }
    }
}

/// Adds the variables of the object before the `.` that are used by its methods. For `this`, they are the ones of every
/// function, as they are often called on the same object.
fn add_members(
    items: &mut Items,
    cursor: usize,
    function: Option<&Function>,
    codes: &[Code],
    linked: &Linked,
) {
    let Some(object) = items.namespace.strip_suffix('.') else {
        return;
    };
    let before = linked.before.iter().copied();
    let all_codes: Vec<_> = before
        .chain(codes)
        .chain(linked.after.iter().copied())
        .collect();
    for (_, name, member) in members_of(object, function, &all_codes) {
        // Positions in other files are not relative to the document
        let is_being_typed = name.range.is_none() && name.touches(cursor);
        if !is_being_typed {
            let label = format!("{}{member}", items.namespace);
            let kind = CompletionItemKind::VARIABLE;
            items.add(&label, kind, "variable".to_string(), USER);
        }
    }
}

/// Completes the name of an option, except the ones that are already used
fn complete_options(
    metas: &str,
    before_cursor: &str,
    cursor: usize,
    position: Position,
) -> Vec<CompletionItem> {
    let before_word = before_cursor.trim_end_matches(is_word);
    let word = before_cursor.get(before_word.len()..).unwrap_or_default();
    let is_value = before_word.trim_end().ends_with('=');
    if is_value || before_word.contains("//") {
        return Vec::new();
    }

    let used: Vec<_> = option_names_in_metas(metas)
        .into_iter()
        // The one being typed can be replaced by itself
        .filter(|range| !(range.start < cursor && cursor <= range.end))
        .filter_map(|range| metas.get(range))
        .collect();

    let after_word = metas
        .get(cursor..)
        .unwrap_or_default()
        .trim_start_matches(is_word);
    let has_value = after_word.trim_start_matches([' ', '\t']).starts_with('=');
    let mut items = Items::new(word, position, false);
    for option in OPTIONS {
        if used
            .iter()
            .any(|name| name.eq_ignore_ascii_case(option.name))
        {
            continue;
        }
        let (label, detail) = match option.value {
            Some(value) if has_value => (option.name.to_string(), value),
            Some(value) => (format!("{}=", option.name), value),
            None => (option.name.to_string(), "flag"),
        };
        items.add(
            &label,
            CompletionItemKind::PROPERTY,
            detail.to_string(),
            USER,
        );
        if let Some(item) = items.items.last_mut() {
            item.documentation = Some(markdown(option.doc));
        }
    }
    items.items
}

const fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn markdown(text: &str) -> Documentation {
    Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value: text.to_string(),
    })
}

/// Returns the part of the identifier that is before the cursor (maybe empty), or `None` if nothing can be completed there
fn word_before<'a>(tokens: &[Token<'a>], cursor: usize) -> Option<&'a str> {
    let Some(token) = tokens.iter().rfind(|token| token.start < cursor) else {
        return Some("");
    };
    if cursor > token.end() {
        return Some("");
    }
    match token.kind {
        TokenKind::Identifier => token.text.get(..cursor - token.start),
        TokenKind::Number => None,
        TokenKind::CommentOrString { is_open } => (cursor == token.end() && !is_open).then_some(""),
        // These trigger the completion, but only mean something at the start of a line or in an identifier
        TokenKind::Punctuation(b'.' | b'@') => None,
        TokenKind::Punctuation(_) => Some(""),
    }
}

/// Whether the identifier at the cursor is already followed by a parenthesis, on the same line
fn is_before_paren(source: &str, cursor: usize) -> bool {
    source
        .get(cursor..)
        .unwrap_or_default()
        .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        .trim_start_matches([' ', '\t'])
        .starts_with('(')
}

/// `sliderN`, `regN`, and `splN` after the second channel. There are hundreds of them, so they are only suggested if
/// they are already used in the code (or defined, for sliders).
fn is_numbered(name: &str) -> bool {
    numbered_prefix(name).is_some() && !matches!(name, "spl0" | "spl1")
}

/// Returns `spl` for `spl12`
fn numbered_prefix(name: &str) -> Option<&'static str> {
    let is_number = |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
    ["slider", "reg", "spl"]
        .into_iter()
        .find(|prefix| name.strip_prefix(prefix).is_some_and(is_number))
}

/// Markdown documentation of a builtin function or variable, from `data/`
pub fn builtin_doc(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    match numbered_prefix(&name) {
        Some(prefix) => get_builtin_doc(&format!("{prefix}N")),
        None => get_builtin_doc(&name),
    }
}

/// Adds the documentation of a suggested item, when the editor shows it. It's not in the list of items, as they are all
/// sent each time.
pub fn resolve(mut item: CompletionItem) -> CompletionItem {
    let name = item.data.as_ref().and_then(serde_json::Value::as_str);
    if let Some(doc) = name.and_then(builtin_doc) {
        item.documentation = Some(markdown(doc));
    }
    item
}

/// Same syntax as in `data/functions.md`, e.g. `foo(a, b*, [c, d])`
pub fn builtin_signature(fun: &Fun) -> String {
    builtin_signature_and_params(fun).0
}

/// Also returns the range of each parameter in the signature
pub fn builtin_signature_and_params(fun: &Fun) -> (String, Vec<Range<usize>>) {
    let mut signature = format!("{}(", fun.name);
    let mut params = Vec::new();
    let mut is_optional = false;
    for (idx, arg) in fun.args.iter().enumerate() {
        if idx > 0 {
            signature.push_str(", ");
        }
        if arg.optional && !is_optional {
            signature.push('[');
            is_optional = true;
        }
        let start = signature.len();
        signature.push_str(&arg.name);
        if arg.is_ref {
            signature.push('*');
        }
        params.push(start..signature.len());
    }
    signature.push_str(if is_optional { "])" } else { ")" });
    (signature, params)
}

#[cfg(test)]
mod tests {
    use lsp_types::{
        CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, InsertTextFormat,
        Position,
    };

    use super::{Completer, resolve};
    use crate::lsp::code::{Code, tokenize};
    use crate::lsp::program_symbols::Linked;

    /// Completes at the `|`
    fn complete_linked(source: &str, linked: &Linked) -> Vec<CompletionItem> {
        let (before, after) = source.split_once('|').unwrap();
        let line = before.matches('\n').count();
        let column = before.lines().last().unwrap_or_default();
        let column = if before.ends_with('\n') { "" } else { column };
        let position = Position::new(
            u32::try_from(line).unwrap(),
            u32::try_from(column.encode_utf16().count()).unwrap(),
        );
        Completer::new(true).complete(&format!("{before}{after}"), position, linked)
    }

    fn complete(source: &str) -> Vec<String> {
        let items = complete_linked(source, &Linked::default());
        items.into_iter().map(|item| item.label).collect()
    }

    #[track_caller]
    fn check(source: &str, present: &[&str], absent: &[&str]) {
        let labels = complete(source);
        for label in present {
            let count = labels.iter().filter(|other| other == label).count();
            assert_eq!(count, 1, "{label} in {labels:?}");
        }
        for label in absent {
            assert!(!labels.iter().any(|other| other == label), "{label}");
        }
    }

    #[test]
    fn metas() {
        let source = "desc:a\nslider3:0<0,1,1>a\n|\n@init\n";
        check(source, &["slider4:", "import ", "@init"], &["desc", "abs"]);
        check("de|", &["desc:"], &[]);
        assert!(complete("desc:|\n@init\n").is_empty());
    }

    #[test]
    fn options() {
        let all = ["gmem=", "no_meter", "maxmem=", "gfx_idle", "gfx_idle_only"];
        for source in ["options:|", "desc:a\noptions: g|\n@init\n", "options:|\n"] {
            check(source, &all, &["gmem", "desc:", "abs"]);
        }
        // Already used, maybe on another line
        check(
            "options:GMEM=a, |no_meter;\noptions:maxmem=1\n@init\n",
            &["gfx_idle", "want_all_kb"],
            &["gmem=", "no_meter", "maxmem="],
        );
        check("options:gfx_idle g|", &["gfx_idle_only"], &["gfx_idle"]);
        // Replaces the current one
        check("options:no_|meter", &["no_meter"], &[]);
        check("options:gm|em =a", &["gmem"], &["gmem="]);
        for source in [
            "options:gmem=|",
            "options:gmem = a|",
            "options:no_meter // |",
        ] {
            assert!(complete(source).is_empty(), "{source}");
        }
        let items = complete_linked("options:no_meter, gm|", &Linked::default());
        let item = items.iter().find(|item| item.label == "gmem=").unwrap();
        assert!(item.documentation.is_some());
        let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit else {
            panic!("Expected an edit");
        };
        assert_eq!(edit.range.start, Position::new(0, 18));
        assert_eq!(edit.range.end, Position::new(0, 20));
    }

    #[test]
    fn sections() {
        for source in ["@|", "desc:a\n@|", "@init\na = 1;\n@g|\nb = 2;\n"] {
            check(source, &["@init", "@gfx"], &["abs"]);
        }
        assert!(complete("@gfx |\n").is_empty());
        assert!(complete("@init\na = @|\n").is_empty());
    }

    #[test]
    fn variables() {
        check(
            "slider1:foo=0<0,1,1>Foo\nslider2:0<0,1,1>Bar\n@init\nused = 1; o.x = 2; call();\nus|\n@gfx\nlater = 1; USED = 1;\n",
            &["foo", "slider2", "used", "o.x", "later", "srate", "abs"],
            &["us", "slider1", "slider3", "USED", "call", "reg00", "this"],
        );
    }

    #[test]
    fn builtins_of_other_sections() {
        check("@init\n|", &["srate"], &["gfx_rect", "spl0", "tempo"]);
        check("@gfx\n|", &["gfx_rect", "tempo"], &["spl0", "midirecv"]);
        check("@sample\n|", &["spl0", "midirecv"], &["gfx_rect"]);
        check(
            "@init\nfunction f() ( | );",
            &["gfx_rect", "spl0", "this"],
            &["function"],
        );
    }

    #[test]
    fn function_scope() {
        let source = "@init\nfunction f(par*, #s) local(loc) instance(ins) global(glo) (\n  par.x = loc; this.y = 1; CURSOR\n);\nCURSOR\n";
        let own = ["par", "loc", "ins", "par.x", "this.y"];
        check(&source.replacen("CURSOR", "|", 1), &own, &["f", "#s"]);
        check(&source.replacen("CURSOR", "#|", 1), &["#s"], &["par"]);
        let outside = source.replacen("CURSOR", "", 1).replace("CURSOR", "|");
        check(&outside, &["f"], &own);
        // The body is not closed
        check(
            "@init\nfunction f(a) (\n  (|\nfunction g(b) ( b );",
            &["a"],
            &["b"],
        );
    }

    #[test]
    fn function_definitions() {
        for source in [
            "function |",
            "function fo|",
            "function f(a|) (a);",
            "function f(a) local(|) (a);",
        ] {
            assert!(complete(&format!("@init\n{source}")).is_empty(), "{source}");
        }
        for source in ["function f(a) |", "function f(a) lo|\n(\n  a\n);"] {
            check(
                &format!("@init\n{source}"),
                &["local", "instance"],
                &["abs"],
            );
        }
        check(
            "@init\nx = 1;\nfunction f() global(|) (0);",
            &["x"],
            &["abs"],
        );
    }

    #[test]
    fn functions_that_can_be_called() {
        let source = "@init\nfunction a() (0);\n1\nfunction b() (0);\n@block\nfunction c() (0);\n2\n@gfx\n3\n";
        check(&source.replace("\n1\n", "\n|\n"), &["a"], &["b", "c"]);
        check(&source.replace("\n2\n", "\n|\n"), &["a", "b", "c"], &[]);
        check(&source.replace("\n3\n", "\n|\n"), &["a", "b"], &["c"]);
    }

    #[test]
    fn methods() {
        let source =
            "@init\nfunction set(x) ( this.val = x; );\nfunction free() (0);\nobj.a = 1;\n";
        check(
            &format!("{source}Obj.s|"),
            &["obj.a", "obj.set"],
            &["obj.free", "set", "abs"],
        );
        let in_function = format!("{source}function get() ( this.| );");
        check(&in_function, &["this.val", "this.set"], &["this", "obj.a"]);
    }

    #[test]
    fn members_set_through_a_parameter() {
        let source = "@init\nfunction init(o*, v) ( o.a = v; o.b.c = 1; #o.s = \"\"; );\ninit(obj, other);\n";
        check(
            &format!("{source}obj.|"),
            &["obj.a", "obj.b.c"],
            &["obj.s", "o.a"],
        );
        check(&format!("{source}obj.b.|"), &["obj.b.c"], &["obj.b.a"]);
        check(&format!("{source}#obj.|"), &["#obj.s"], &["#obj.a"]);
        check(&format!("{source}other.|"), &[], &["other.a"]);
        check(
            &format!("{source}function f() ( init(this.p, 1); this.p.| );"),
            &["this.p.a"],
            &["this.a"],
        );
    }

    #[test]
    fn strings_of_an_object() {
        let source = "@init\nfunction f() ( #this.s = \"\"; this.a = 1; );\no.f();\n";
        check(&format!("{source}#|"), &[], &["#this.s"]);
        check(&format!("{source}#o.|"), &["#o.s"], &["#o.a"]);
        check(
            &format!("{source}function g() ( #this.| );"),
            &["#this.s"],
            &["#this.a"],
        );
    }

    #[test]
    fn members_set_by_methods() {
        let source = "@init\nfunction set(x) ( this.val = x; );\nfunction init() instance(osc) ( osc.set(1); osc.phase = 0; this.set(2); );\nobj.init(); other.set(1);\n";
        check(
            &format!("{source}Obj.|"),
            &["obj.val", "obj.osc.val", "obj.osc.phase"],
            &["obj.", "obj.osc", "this.val"],
        );
        check(
            &format!("{source}@gfx\nobj.osc.p|"),
            &["obj.osc.val", "obj.osc.phase"],
            &["obj.val"],
        );
        check(
            &format!("{source}other.|"),
            &["other.val"],
            &["other.osc.val", "other.osc.phase"],
        );
        check(&format!("{source}unknown.|"), &[], &["unknown.val"]);
        // In a function
        check(
            &format!("{source}function f() ( this.| );"),
            &["this.val", "this.osc.phase"],
            // Only the direct members of the other functions
            &["obj.val", "this.osc.val"],
        );
        check(
            &format!("{source}function f() ( this.osc.| );"),
            &["this.osc.val", "this.osc.phase"],
            &["this.val"],
        );
        check(
            &format!("{source}function f() ( this.init(); this.a.init(); this.| );"),
            &["this.val", "this.osc.val", "this.a.val", "this.a.osc.val"],
            &[],
        );
        check(
            &format!("{source}function f() instance(osc) ( osc.| );"),
            &["osc.val", "osc.phase"],
            &[],
        );
        check(
            &format!("{source}function f(obj*) ( obj.set(1); obj.| );"),
            &["obj.val"],
            &["obj.osc.val"],
        );
        check(
            &format!("{source}function f() ( obj.| );"),
            &["obj.val", "obj.osc.val"],
            &[],
        );
    }

    #[test]
    fn many_objects() {
        let mut source = "@init\nfunction f0() ( this.x = 1; );\n".to_string();
        for idx in 1..40 {
            let previous = idx - 1;
            source +=
                &format!("function f{idx}() ( this.a.f{previous}(); this.b.f{previous}(); );\n");
        }
        // Calls itself, which is an error
        source += "function g() ( this.a.g(); this.y = 1; );\n";
        check(
            &format!("{source}o.f39(); o.f0(); o.g(); o.|"),
            &["o.x", "o.y"],
            &[],
        );
    }

    #[test]
    fn nothing_to_complete() {
        for code in [
            "// a|",
            "/* a| */",
            "/* a|",
            "x = \"a|\";",
            "x = \"a \\\" |\";",
            "x = \"a|",
            "x = 1.|",
            "x = $x|",
            "x = foo().|",
        ] {
            assert!(complete(&format!("@init\n{code}")).is_empty(), "{code}");
        }
        for code in ["/* a */|", "x = \"a\"; |", "// it's\n|", "x = \"a\n|"] {
            check(&format!("@init\n{code}"), &["abs"], &[]);
        }
    }

    #[test]
    fn details_and_range() {
        let source = "@init\nfunction foo(a, b*) (0);\r\n/* é😀 */ fo|o\r\n";
        let items = complete_linked(source, &Linked::default());
        let find = |label| items.iter().find(|item| item.label == label).unwrap();
        assert_eq!(find("foo").detail.as_deref(), Some("foo(a, b*)"));
        assert_eq!(find("rand").detail.as_deref(), Some("rand([x])"));
        let Some(CompletionTextEdit::Edit(edit)) = &find("foo").text_edit else {
            panic!("Expected an edit");
        };
        assert_eq!(edit.range.start, Position::new(2, 10));
        assert_eq!(edit.range.end, Position::new(2, 12));
    }

    #[test]
    fn hidden_builtins() {
        let hidden = ["set_bypass", "get_slider", "midisyx", "__denormal_likely"];
        check("@block\n|", &["midisend_buf", "slider"], &hidden);
    }

    #[test]
    fn documentation() {
        let doc = |source: &str, label: &str| {
            let items = complete_linked(source, &Linked::default());
            let item = items.into_iter().find(|item| item.label == label).unwrap();
            assert_eq!(item.documentation, None);
            match resolve(item).documentation? {
                Documentation::MarkupContent(markup) => Some(markup.value),
                Documentation::String(_) => panic!("Expected markdown"),
            }
        };
        for (label, expected) in [
            ("abs", "absolute value"),
            ("while", "condition"),
            ("spl1", "Current sample"),
            ("srate", "Sample rate"),
        ] {
            let doc = doc("@sample\n|", label).unwrap();
            assert!(doc.contains(expected), "{label}: {doc}");
        }
        assert_eq!(doc("@init\n|", "function"), None);
        // Shadows the builtin
        assert_eq!(doc("@init\nfunction abs(x) (x);\n|", "abs"), None);
    }

    #[test]
    fn parentheses() {
        let inserted = |source: &str, label: &str| {
            let items = complete_linked(source, &Linked::default());
            let item = items.into_iter().find(|item| item.label == label).unwrap();
            let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
                panic!("Expected an edit");
            };
            let is_snippet = item.insert_text_format == Some(InsertTextFormat::SNIPPET);
            assert_eq!(is_snippet, edit.new_text.contains('$'));
            edit.new_text
        };
        let source = "@init\nfunction a() (this.x);\nfunction b(c) (c);\n";
        for (code, label, expected) in [
            ("|", "a", "a()$0"),
            ("|", "b", "b($1)$0"),
            ("|\n(1);", "b", "b($1)$0"),
            ("o.|", "o.a", "o.a()$0"),
            ("|", "abs", "abs($1)$0"),
            ("|", "get_host_numchan", "get_host_numchan()$0"),
            ("|", "while", "while($1)$0"),
            ("|", "srate", "srate"),
            ("|", "function", "function"),
            ("function d() |", "local", "local($1)$0"),
            // There is already one
            ("ab|(1);", "abs", "abs"),
            ("a|bs (1);", "abs", "abs"),
        ] {
            assert_eq!(inserted(&format!("{source}{code}"), label), expected);
        }
        // Not supported by the editor
        for (source, line) in [("@init\n", 1), ("", 0)] {
            let position = Position::new(line, 0);
            let items = Completer::new(false).complete(source, position, &Linked::default());
            assert!(items.iter().all(|item| item.insert_text_format.is_none()));
        }
    }

    #[test]
    fn snippets() {
        let snippets = |source: &str| -> Vec<CompletionItem> {
            let mut items = complete_linked(source, &Linked::default());
            items.retain(|item| item.kind == Some(CompletionItemKind::SNIPPET));
            items
        };
        let check = |source: &str, present: &[&str], absent: &[&str]| {
            let items = snippets(source);
            let has = |name: &&str| items.iter().any(|item| item.label == *name);
            assert!(present.iter().all(has), "{source}: {items:?}");
            assert!(!absent.iter().any(has), "{source}: {items:?}");
        };
        let sliders = ["slider", "sliderlog", "sliderlist", "sliderfile"];
        check("|", &sliders, &["while", "midi"]);
        check("desc:a\n|", &sliders, &["while"]);
        check("|\n@init\n", &sliders, &["while"]);
        let code = ["while", "loop", "if", "function"];
        check("@init\n|", &code, &["slider", "midi", "click"]);
        check("@init\n|", &["file"], &[]);
        check("@serialize\n|", &code, &["file"]);
        check("@block\n|", &["midi"], &["click"]);
        check("@gfx\n|", &["click"], &["midi"]);
        check(
            "@init\nfunction f() ( | );",
            &["while", "midi", "click"],
            &["function", "slider"],
        );
        for source in [
            "desc:|",
            "options:|",
            "@|",
            "@init\no.|",
            "@init\n#|",
            "@init\n// |",
            "@init\nwhi|(1)",
            "@init\nfunction f(|)",
        ] {
            assert!(snippets(source).is_empty(), "{source}");
        }

        // The number of the slider is the next one
        let source = "slider2:0<0,1,1>a\nslider7:0<0,1,1>b\nsli|\n@init\n";
        let items = snippets(source);
        assert_eq!(items.len(), sliders.len());
        for item in items {
            let Some(CompletionTextEdit::Edit(edit)) = item.text_edit else {
                panic!("Expected an edit");
            };
            assert!(edit.new_text.starts_with("slider8:"), "{}", edit.new_text);
            assert_eq!(edit.range.start, Position::new(2, 0));
        }
        assert!(snippets("slider256:0<0,1,1>a\n|\n@init\n").is_empty());

        // Before the keyword that has the same name
        let mut items = complete_linked("@init\nwhile|", &Linked::default());
        items.retain(|item| item.label == "while");
        items.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
        let kinds: Vec<_> = items.iter().filter_map(|item| item.kind).collect();
        assert_eq!(
            kinds,
            [CompletionItemKind::SNIPPET, CompletionItemKind::KEYWORD]
        );
    }

    #[test]
    fn imported_symbols() {
        let source = "function imported(a) ( b = 1; );";
        let import = Code::new(Some("init"), &tokenize(source, 0..source.len()));
        let linked = Linked {
            before: vec![&import],
            ..Default::default()
        };
        let items = complete_linked("@gfx\n|", &linked);
        for (label, detail) in [("imported", "imported(a)"), ("b", "variable")] {
            let item = items.iter().find(|item| item.label == label).unwrap();
            assert_eq!(item.detail.as_deref(), Some(detail));
        }
    }
}
