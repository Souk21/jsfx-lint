//! Fixes for the issues that the editor shows. They are found from the tokens, so issues that don't match the code anymore
//! are ignored. So are definitions that are not well formed, instead of guessing where to add or remove a name.
//!
//! `convert.rs` and `extract.rs` also suggest changes that are not related to an issue.

use std::collections::HashMap;
use std::ops::Range;

use lsp_types::{
    CodeAction, CodeActionKind, Command, Diagnostic, NumberOrString, Range as LspRange, TextEdit,
    Url, WorkspaceEdit,
};
use serde_json::json;

use super::code::{Function, ListKind, Name, TokenKind, find_position, tokenize};
use super::position as lsp_position;
use super::symbol::{Document, OccurrenceKind};
use crate::line_table::LineTable;
use crate::names::{Resolution, is_in_global_modifier, is_same_or_child, resolve_variable};
use crate::rcsubstring::RcSubString;
use crate::{IssueKind, string_to_issue_kind};

mod convert;
mod extract;

/// Lets the user rename the variable at a position. Not in the protocol, so clients have to implement it.
const RENAME: &str = "jsfx-lint.rename";

/// Range to replace in the source, and its new text
type Edit = (Range<usize>, String);

struct Fix {
    title: String,
    /// They can't overlap
    edits: Vec<Edit>,
}

impl Fix {
    fn new(title: String, edits: Vec<Edit>) -> Self {
        Self { title, edits }
    }
}

/// `diagnostics` are the ones for which the editor wants fixes. They can be outdated.
pub fn find(document: &Document, uri: &Url, diagnostics: &[Diagnostic]) -> Vec<CodeAction> {
    let mut actions: Vec<CodeAction> = Vec::new();
    // Keeping a string is more likely than removing it, even if it's also reported as unused
    let is_string =
        |diagnostic: &&Diagnostic| has_kind(diagnostic, &IssueKind::StringArgInLocalMod);
    let strings = diagnostics.iter().filter(is_string);
    let others = diagnostics
        .iter()
        .filter(|diagnostic| !is_string(diagnostic));
    for diagnostic in strings.chain(others) {
        let fixes = fixes_for(document, diagnostic).unwrap_or_default();
        for (idx, Fix { title, edits }) in fixes.into_iter().enumerate() {
            let edit = Some(to_workspace_edit(document, uri, edits));
            // The same variable can be reported several times in the selection
            let same = actions.iter_mut().find(|other| other.edit == edit);
            match same.and_then(|same| same.diagnostics.as_mut()) {
                Some(fixed) => fixed.push(diagnostic.clone()),
                None => actions.push(CodeAction {
                    title,
                    kind: Some(CodeActionKind::QUICKFIX),
                    diagnostics: Some(vec![diagnostic.clone()]),
                    edit,
                    is_preferred: Some(idx == 0),
                    ..Default::default()
                }),
            }
        }
    }
    actions
}

/// Suggests to make the variable at the cursor local, instance or global. `range` is the selection.
pub fn conversions(document: &Document, uri: &Url, range: LspRange) -> Vec<CodeAction> {
    let position = |position| Some(find_position(document.source, position)?.1);
    let (Some(start), Some(end)) = (position(range.start), position(range.end)) else {
        return Vec::new();
    };
    convert::find(document, &(start..end))
        .into_iter()
        .map(|Fix { title, edits }| CodeAction {
            title,
            kind: Some(CodeActionKind::REFACTOR_REWRITE),
            edit: Some(to_workspace_edit(document, uri, edits)),
            ..Default::default()
        })
        .collect()
}

/// Suggests to move the selected expression to a new variable. If `can_rename`, the user can then choose its name.
pub fn extractions(
    document: &Document,
    uri: &Url,
    range: LspRange,
    can_rename: bool,
) -> Vec<CodeAction> {
    let position = |position| Some(find_position(document.source, position)?.1);
    let (Some(start), Some(end)) = (position(range.start), position(range.end)) else {
        return Vec::new();
    };
    extract::find(document, &(start..end))
        .into_iter()
        .map(|extraction| {
            let source = extraction.new_source.as_str();
            let command = can_rename.then(|| {
                let (line, column) =
                    LineTable::new(source).line_and_utf16_col(source, extraction.name_start);
                let arguments = vec![json!(uri), json!(lsp_position(line, column))];
                Command::new("Rename".to_string(), RENAME.to_string(), Some(arguments))
            });
            let Fix { title, edits } = extraction.fix;
            CodeAction {
                title,
                kind: Some(CodeActionKind::REFACTOR_EXTRACT),
                edit: Some(to_workspace_edit(document, uri, edits)),
                command,
                ..Default::default()
            }
        })
        .collect()
}

fn to_workspace_edit(document: &Document, uri: &Url, edits: Vec<Edit>) -> WorkspaceEdit {
    let edits = edits
        .into_iter()
        .map(|(range, new_text)| TextEdit::new(document.to_range(range), new_text))
        .collect();
    WorkspaceEdit::new(HashMap::from([(uri.clone(), edits)]))
}

fn has_kind(diagnostic: &Diagnostic, kind: &IssueKind) -> bool {
    matches!(&diagnostic.code, Some(NumberOrString::String(code)) if code == kind.name())
}

/// The most likely one is the first one
fn fixes_for(document: &Document, diagnostic: &Diagnostic) -> Option<Vec<Fix>> {
    let Some(NumberOrString::String(code)) = &diagnostic.code else {
        return None;
    };
    let (_, start) = find_position(document.source, diagnostic.range.start)?;
    let (_, end) = find_position(document.source, diagnostic.range.end)?;
    let range = start..end;
    let fix = match string_to_issue_kind(code)? {
        IssueKind::InaccessibleGlobal => return declare_variable(document, range),
        IssueKind::StringArgInLocalMod => return move_string(document, start),
        IssueKind::UnnecessaryComma => remove_separators(document.source, range, ',', "comma"),
        IssueKind::UnnecessarySemicolon => {
            remove_separators(document.source, range, ';', "semicolon")
        }
        IssueKind::ImplicitParens => add_parens(document, start),
        IssueKind::RefArgInIncompatibleModifier | IssueKind::UselessRefArg => {
            remove_star(document, start)
        }
        IssueKind::UnusedModifierArg => remove_unused(document, start),
        IssueKind::DuplicateArgument => remove_duplicate(document, start),
        kind @ (IssueKind::InconsistentCasing | IssueKind::UnknownFunction) => {
            replace_name(document, range, &kind, diagnostic.data.as_ref()?.as_str()?)
        }
        IssueKind::DuplicateModifier => merge_modifiers(document, start),
        _ => None,
    };
    fix.map(|fix| vec![fix])
}

/// Adds an inaccessible variable to each kind of modifier
fn declare_variable(document: &Document, range: Range<usize>) -> Option<Vec<Fix>> {
    let start = range.start;
    // Functions that are called are not in the globals
    let (code, name) = document.codes.iter().find_map(|code| {
        let mut names = code.globals.iter();
        Some((code, names.find(|name| name.start == start)?))
    })?;
    let text = name.text.as_str();
    if text.contains('.') || start + text.len() != range.end {
        return None;
    }
    let function = code.function_containing(start)?;
    if is_accessible(text, Some(function)) {
        // Already fixed
        return None;
    }
    let modifiers = parse_modifiers(document.source, function)?;
    let mut kinds = if document.is_known_global(text) {
        vec![ListKind::Global, ListKind::Local, ListKind::Instance]
    } else {
        vec![ListKind::Local, ListKind::Global, ListKind::Instance]
    };
    if text.starts_with('#') {
        // Strings can't be local
        kinds.retain(|kind| *kind != ListKind::Local);
    }
    let fixes = kinds.into_iter().filter_map(|kind| {
        let edit = add_to_modifier(document.source, &modifiers, kind, &[text])?;
        let title = format!("Add '{text}' to {}()", kind.detail());
        Some(Fix::new(title, vec![edit]))
    });
    Some(fixes.collect())
}

/// Moves a string out of `local()`
fn move_string(document: &Document, start: usize) -> Option<Vec<Fix>> {
    let source = document.source;
    let listed = Listed::find(document, start)?;
    let text = listed.name.text.as_str();
    if listed.kind != ListKind::Local || !text.starts_with('#') {
        return None;
    }
    let modifiers = parse_modifiers(source, listed.function)?;
    let current = modifiers.iter().find(|other| other.contains(start))?;
    let has_modifier = |kind| modifiers.iter().any(|other| other.kind == kind);
    let is_listed = modifiers.iter().any(|other| {
        let mut names = other
            .names
            .iter()
            .filter_map(|name| source.get(name.clone()));
        other.kind != ListKind::Local && names.any(|name| name.eq_ignore_ascii_case(text))
    });
    let mut kinds = Vec::new();
    if !is_listed {
        kinds.push(ListKind::Instance);
        // Adding `global()` would make the other globals inaccessible
        if has_modifier(ListKind::Global) || !uses_other_globals(document, listed.function, text) {
            kinds.push(ListKind::Global);
        }
    }
    let mut fixes = Vec::new();
    for kind in kinds {
        let edits = if !has_modifier(kind) && current.names.len() == 1 {
            vec![(current.keyword.clone(), kind.detail().to_string())]
        } else {
            let mut edits = remove_from_modifier(source, &listed, current)?;
            edits.push(add_to_modifier(source, &modifiers, kind, &[text])?);
            edits
        };
        let title = format!("Move '{text}' to {}()", kind.detail());
        fixes.push(Fix::new(title, edits));
    }
    // The last one, as it's more likely that the string is useful
    let edits = remove_from_modifier(source, &listed, current)?;
    fixes.push(Fix::new(format!("Remove '{text}' from local()"), edits));
    Some(fixes)
}

/// Whether adding `global(name)` to a function would make some of its variables or calls inaccessible
fn uses_other_globals(document: &Document, function: &Function, name: &str) -> bool {
    let body = function.header_end..function.end;
    let mut globals = document.codes.iter().flat_map(|code| &code.globals);
    globals.any(|other| body.contains(&other.start) && !other.text.eq_ignore_ascii_case(name))
        || function
            .calls
            .iter()
            .any(|call| call.name.text.contains('.'))
}

/// Moves the names of all the modifiers of one kind to the first one. `start` is in one of the other ones.
fn merge_modifiers(document: &Document, start: usize) -> Option<Fix> {
    let source = document.source;
    let mut functions = document.codes.iter().flat_map(|code| &code.functions);
    let function = functions.find(|function| {
        // The modifiers are before the body
        (function.signature_end..function.header_end).contains(&start)
    })?;
    let modifiers = parse_modifiers(source, function)?;
    let kind = modifiers
        .iter()
        .find(|modifier| (modifier.keyword.start..=modifier.inside.end).contains(&start))?
        .kind;
    let mut same_kind = modifiers.iter().filter(|modifier| modifier.kind == kind);
    let first = same_kind.next()?;
    let text_of = |name: &Range<usize>| source.get(name.clone());
    let mut merged: Vec<&str> = first.names.iter().filter_map(text_of).collect();
    let first_count = merged.len();
    let mut removed: Vec<Range<usize>> = Vec::new();
    for modifier in same_kind {
        let inside = modifier.keyword.end..modifier.inside.end;
        let mut tokens = tokenize(source, inside).into_iter();
        if tokens.any(|token| matches!(token.kind, TokenKind::CommentOrString { .. })) {
            // The comment would be lost
            return None;
        }
        for name in modifier.names.iter().filter_map(text_of) {
            if !merged.iter().any(|other| is_same_name(other, name)) {
                merged.push(name);
            }
        }
        let range = removal_range(source, modifier)?;
        match removed.last_mut() {
            // Both include the spaces between them
            Some(last) if range.start <= last.end => last.end = range.end,
            _ => removed.push(range),
        }
    }
    if removed.is_empty() {
        return None;
    }
    let mut edits: Vec<Edit> = Vec::new();
    let added = merged.get(first_count..)?;
    if !added.is_empty() {
        edits.push(add_to_names(source, first, added)?);
    }
    edits.extend(removed.into_iter().map(|range| (range, String::new())));
    let title = format!("Merge the {}() modifiers", kind.detail());
    Some(Fix::new(title, edits))
}

/// Ignores the spaces before the `*`
fn is_same_name(name: &str, other: &str) -> bool {
    let chars = |name: &str| -> String { name.split_whitespace().collect() };
    chars(name).eq_ignore_ascii_case(&chars(other))
}

/// `range` is the one of consecutive commas or semicolons
fn remove_separators(
    source: &str,
    range: Range<usize>,
    separator: char,
    name: &str,
) -> Option<Fix> {
    let text = source.get(range.clone())?;
    let count = text.matches(separator).count();
    // There can be a comment between them
    if count == 0 || !is_separator(text, separator) {
        return None;
    }
    let plural = if count > 1 { "s" } else { "" };
    let title = format!("Remove unnecessary {name}{plural}");
    Some(Fix::new(title, vec![(range, String::new())]))
}

/// `start` is the one of the definition
fn add_parens(document: &Document, start: usize) -> Option<Fix> {
    let mut functions = document.codes.iter().flat_map(|code| &code.functions);
    let function = functions.find(|function| function.start == start + "function".len())?;
    let name = function.name.as_ref()?;
    if has_params(function) {
        return None;
    }
    let end = name.start + name.text.len();
    let title = format!("Add '()' after '{}'", name.text);
    Some(Fix::new(title, vec![(end..end, "()".to_string())]))
}

/// Removes the `*` after a parameter, or a name in a modifier
fn remove_star(document: &Document, start: usize) -> Option<Fix> {
    let Listed {
        name,
        is_ref,
        kind,
        function,
    } = Listed::find(document, start)?;
    if !is_ref || kind == ListKind::Global {
        return None;
    }
    let end = name.start + name.text.len();
    let star = tokenize(document.source, end..function.header_end)
        .into_iter()
        .find(|token| !matches!(token.kind, TokenKind::CommentOrString { .. }))
        .filter(|token| token.is(b'*'))?;
    let is_blank = document.source.get(end..star.start)?.trim().is_empty();
    let from = if is_blank { end } else { star.start };
    let title = format!("Remove the '*' after '{}'", name.text);
    Some(Fix::new(title, vec![(from..star.end(), String::new())]))
}

/// Only if the name is not in the body: locals that are never read or never written are also reported, but they would become
/// globals.
fn remove_unused(document: &Document, start: usize) -> Option<Fix> {
    let listed = Listed::find(document, start)?;
    let function = listed.function;
    let body = function.header_end..function.end.min(document.source.len());
    // The code that is generated by the preprocessor is unknown
    if document.source.get(body.clone())?.contains("<?") {
        return None;
    }
    let name = listed.name.text.as_str();
    let is_used = tokenize(document.source, body).iter().any(|token| {
        token.kind == TokenKind::Identifier
            && if listed.kind == ListKind::Global {
                is_in_global_modifier(token.text, name, listed.is_ref)
            } else {
                let without_hash = |name: &'_ str| name.trim_start_matches('#').to_string();
                is_same_or_child(&without_hash(token.text), &without_hash(name))
            }
    });
    if is_used {
        return None;
    }
    remove_listed(document, &listed)
}

/// Not for parameters, as the calls would have to be changed too
fn remove_duplicate(document: &Document, start: usize) -> Option<Fix> {
    let listed = Listed::find(document, start)?;
    let same_kind = listed.function.lists.iter();
    let is_duplicate = same_kind
        .filter(|list| list.kind == listed.kind)
        .flat_map(|list| &list.names)
        .any(|(name, is_ref)| {
            name.start < start
                && *is_ref == listed.is_ref
                && name.text.eq_ignore_ascii_case(&listed.name.text)
        });
    if !is_duplicate {
        return None;
    }
    remove_listed(document, &listed)
}

fn remove_listed(document: &Document, listed: &Listed) -> Option<Fix> {
    let modifiers = parse_modifiers(document.source, listed.function)?;
    let start = listed.name.start;
    let modifier = modifiers.iter().find(|other| other.contains(start))?;
    let edits = remove_from_modifier(document.source, listed, modifier)?;
    let (name, kind) = (&listed.name.text, listed.kind.detail());
    Some(Fix::new(format!("Remove '{name}' from {kind}()"), edits))
}

/// `replacement` is the one that the linter found
fn replace_name(
    document: &Document,
    range: Range<usize>,
    kind: &IssueKind,
    replacement: &str,
) -> Option<Fix> {
    let current = document.source.get(range.clone())?;
    let is_relevant = if *kind == IssueKind::InconsistentCasing {
        current.eq_ignore_ascii_case(replacement)
    } else {
        document.own_occurrences().any(|occurrence| {
            matches!(occurrence.kind, OccurrenceKind::Call(_))
                && occurrence.name.start == range.start
                && occurrence.name.text == current
        })
    };
    if !is_relevant || current == replacement {
        return None;
    }
    let mut title = format!("Replace with '{replacement}'");
    let mut edits = vec![(range.clone(), replacement.to_string())];
    if *kind == IssueKind::InconsistentCasing
        && let Some(names) = uses_of_listed_global(document, range.start, current)
    {
        let wrong = names
            .into_iter()
            .filter(|name| name.start != range.start && name.text != replacement);
        edits.extend(wrong.map(|name| {
            let end = name.start + name.text.len();
            (name.start..end, replacement.to_string())
        }));
        if edits.len() > 1 {
            title.push_str(" in the function");
        }
        // The same fix can be found from each of them
        edits.sort_by_key(|(range, _)| range.start);
    }
    Some(Fix::new(title, edits))
}

/// Finds a global variable in the `global()` and in the body of a function. `start` is the position of one of them.
/// Returns `None` if the variable is not in `global()`.
fn uses_of_listed_global<'a>(
    document: &'a Document,
    start: usize,
    variable: &str,
) -> Option<Vec<&'a Name>> {
    let is_variable = |name: &&Name| name.text.eq_ignore_ascii_case(variable);
    let (code, function) = document.codes.iter().find_map(|code| {
        let function = code.functions.iter().find(|function| {
            // The modifiers are between the signature and the body
            (function.signature_end..function.end).contains(&start)
        })?;
        Some((code, function))
    })?;
    let listed: Vec<_> = function
        .lists
        .iter()
        .filter(|list| list.kind == ListKind::Global)
        .flat_map(|list| &list.names)
        // `global(foo*)` is only for the children of `foo`
        .filter(|(name, is_ref)| !is_ref && is_variable(&name))
        .map(|(name, _)| name)
        .collect();
    let body = function.header_end..function.end;
    let used: Vec<_> = code
        .globals
        .iter()
        .filter(|name| body.contains(&name.start) && is_variable(name))
        .collect();
    let mut all = listed.iter().chain(&used);
    // Otherwise, it's a parameter or a local that has the same name
    let is_found = !listed.is_empty() && all.any(|name| name.start == start);
    is_found.then(|| [listed, used].concat())
}

/// Name in the parameters or the modifiers of a function
struct Listed<'a> {
    name: &'a Name,
    /// Followed by a `*`
    is_ref: bool,
    kind: ListKind,
    function: &'a Function,
}

impl<'a> Listed<'a> {
    fn find(document: &'a Document, start: usize) -> Option<Self> {
        let functions = document.codes.iter().flat_map(|code| &code.functions);
        functions
            .flat_map(|function| function.lists.iter().map(move |list| (function, list)))
            .find_map(|(function, list)| {
                let mut names = list.names.iter();
                let (name, is_ref) = names.find(|(name, _)| name.start == start)?;
                Some(Self {
                    name,
                    is_ref: *is_ref,
                    kind: list.kind,
                    function,
                })
            })
    }
}

fn has_params(function: &Function) -> bool {
    let mut lists = function.lists.iter();
    lists.any(|list| list.kind == ListKind::Params)
}

fn is_separator(text: &str, separator: char) -> bool {
    text.chars()
        .all(|char| char == separator || char.is_whitespace())
}

/// Whether the `global()` modifiers of the function that contains a variable, if any, let it be used
pub fn is_accessible(variable: &str, function: Option<&Function>) -> bool {
    !matches!(
        resolve_variable(&RcSubString::from_str(variable), function),
        Resolution::Relative {
            is_accessible: false,
            ..
        }
    )
}

struct Modifier {
    kind: ListKind,
    keyword: Range<usize>,
    /// Between the parentheses
    inside: Range<usize>,
    /// Including the `*`
    names: Vec<Range<usize>>,
}

impl Modifier {
    fn contains(&self, position: usize) -> bool {
        self.inside.contains(&position)
    }
}

/// Returns `None` if there is anything unexpected before the body
fn parse_modifiers(source: &str, function: &Function) -> Option<Vec<Modifier>> {
    let mut tokens = tokenize(source, function.signature_end..function.header_end)
        .into_iter()
        .filter(|token| {
            let is_text = matches!(token.kind, TokenKind::CommentOrString { .. });
            !(is_text && token.text.starts_with('/'))
        });
    let mut modifiers = Vec::new();
    while let Some(keyword) = tokens.next() {
        let kind = ListKind::from_modifier(&keyword)?;
        let open = tokens.next().filter(|token| token.is(b'('))?;
        let mut names: Vec<Range<usize>> = Vec::new();
        let mut is_after_name = false;
        let close = loop {
            let token = tokens.next()?;
            if token.kind == TokenKind::Identifier {
                names.push(token.start..token.end());
                is_after_name = true;
            } else if token.is(b'*') && is_after_name {
                names.last_mut()?.end = token.end();
            } else if token.is(b',') && is_after_name {
                is_after_name = false;
            } else if token.is(b')') && (is_after_name || names.is_empty()) {
                break token;
            } else {
                return None;
            }
        };
        modifiers.push(Modifier {
            kind,
            keyword: keyword.start..keyword.end(),
            inside: open.end()..close.start,
            names,
        });
    }
    Some(modifiers)
}

/// Adds a name to a modifier, which is created if it doesn't exist
fn declare(
    source: &str,
    function: &Function,
    modifiers: &[Modifier],
    kind: ListKind,
    name: &str,
) -> Option<Edit> {
    if !modifiers.is_empty() {
        return add_to_modifier(source, modifiers, kind, &[name]);
    }
    if !has_params(function) {
        return None;
    }
    let end = function.signature_end;
    Some((end..end, format!(" {}({name})", kind.detail())))
}

/// The modifier is added after the other ones if it doesn't exist.
fn add_to_modifier(
    source: &str,
    modifiers: &[Modifier],
    kind: ListKind,
    names: &[&str],
) -> Option<Edit> {
    let mut same_kind = modifiers.iter().rev();
    let Some(modifier) = same_kind.find(|modifier| modifier.kind == kind) else {
        let last = modifiers.last()?;
        let end = last.inside.end + ")".len();
        // On its own line if the last one is
        let before = source.get(..last.keyword.start)?;
        let space = before.get(before.trim_end().len()..)?;
        let space = if space.contains('\n') { space } else { " " };
        let names = names.join(", ");
        return Some((end..end, format!("{space}{}({names})", kind.detail())));
    };
    add_to_names(source, modifier, names)
}

fn add_to_names(source: &str, modifier: &Modifier, names: &[&str]) -> Option<Edit> {
    let Some(last) = modifier.names.last() else {
        let inside = modifier.inside.clone();
        let is_blank = source.get(inside.clone())?.trim().is_empty();
        let end = if is_blank { inside.end } else { inside.start };
        return Some((inside.start..end, names.join(", ")));
    };
    // Same separator as the one before the last name, unless there is a comment in it
    let previous = modifier.names.iter().rev().nth(1);
    let separator = previous
        .and_then(|previous| source.get(previous.end..last.start))
        .filter(|text| !text.is_empty() && is_separator(text, ','))
        .unwrap_or(", ");
    let added = names.iter().flat_map(|name| [separator, *name]).collect();
    Some((last.end..last.end, added))
}

/// Also removes the modifier if it would be empty, unless it has an effect
fn remove_from_modifier(source: &str, listed: &Listed, modifier: &Modifier) -> Option<Vec<Edit>> {
    let start = listed.name.start;
    let remove = |range: Range<usize>| (range, String::new());
    let idx = modifier.names.iter().position(|name| name.start == start)?;
    let name = modifier.names.get(idx)?.clone();
    let previous = idx.checked_sub(1).and_then(|idx| modifier.names.get(idx));
    if let Some(next) = modifier.names.get(idx + 1) {
        let after = source.get(name.end..next.start)?;
        if is_separator(after, ',') {
            return Some(vec![remove(name.start..next.start)]);
        }
        // Keep the comment, which can be about any of them
        let comma = find_comma(source, name.end..next.start);
        return Some(
            [Some(name), comma]
                .into_iter()
                .flatten()
                .map(remove)
                .collect(),
        );
    }
    if let Some(previous) = previous {
        let before = source.get(previous.end..name.start)?;
        if is_separator(before, ',') {
            return Some(vec![remove(previous.end..name.end)]);
        }
        let comma = find_comma(source, previous.end..name.start);
        return Some(
            [comma, Some(name)]
                .into_iter()
                .flatten()
                .map(remove)
                .collect(),
        );
    }
    let inside = source.get(modifier.inside.clone())?;
    let is_alone = inside.trim() == source.get(name.clone())?;
    // An empty `global()` makes all the globals inaccessible. Without parameters, the body would be after the name of the
    // function, so it would be parsed as parameters.
    if modifier.kind == ListKind::Global || !has_params(listed.function) || !is_alone {
        return Some(vec![remove(name)]);
    }
    Some(vec![remove(removal_range(source, modifier)?)])
}

/// Range of a modifier, and of the spaces that are not needed without it
fn removal_range(source: &str, modifier: &Modifier) -> Option<Range<usize>> {
    let end = modifier.inside.end + ")".len();
    let before = source.get(..modifier.keyword.start)?;
    let before_len = before.trim_end().len();
    let after = source.get(end..)?;
    let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
    let is_line_end = after
        .trim_start_matches([' ', '\t', '\r'])
        .starts_with('\n');
    Some(
        if before.get(before_len..)?.contains('\n') && !is_line_end {
            // What follows can't go on the previous line, as it can end with a comment
            modifier.keyword.start..end + spaces
        } else {
            before_len..end
        },
    )
}

fn find_comma(source: &str, range: Range<usize>) -> Option<Range<usize>> {
    let mut tokens = tokenize(source, range).into_iter();
    let comma = tokens.find(|token| token.is(b','))?;
    Some(comma.start..comma.end())
}

#[cfg(test)]
mod tests {
    use lsp_types::{CodeAction, Diagnostic, NumberOrString, Url};

    use super::find;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};
    use crate::lsp::worker::diagnostics_in;
    use crate::{File, IssueKind};

    pub fn apply(source: &str, action: CodeAction, uri: &Url) -> String {
        let to_index = |position| super::find_position(source, position).unwrap().1;
        let edits = action.edit.unwrap().changes.unwrap().remove(uri).unwrap();
        let mut edits: Vec<_> = edits
            .into_iter()
            .map(|edit| {
                let range = to_index(edit.range.start)..to_index(edit.range.end);
                (range, edit.new_text)
            })
            .collect();
        edits.sort_by_key(|(range, _)| range.start);
        let ends = edits.iter().map(|(range, _)| range.end);
        let starts = edits.iter().skip(1).map(|(range, _)| range.start);
        assert!(ends.zip(starts).all(|(end, start)| end <= start));
        let mut fixed = source.to_string();
        for (range, new_text) in edits.into_iter().rev() {
            fixed.replace_range(range, &new_text);
        }
        fixed
    }

    /// Lints the code, and returns the title and the result of each fix for the issues of one kind
    fn lint_and_fix(kind: &IssueKind, code: &str) -> Vec<(String, String)> {
        let source = format!("desc:é\n@init\n{code}\n");
        let (program, issues) = File::lint_with_default_config(&source);
        let mut issues = issues.into_issues();
        issues.retain(|issue| issue.kind == *kind);
        assert!(!issues.is_empty(), "{code}");
        let file = program.files.iter().find(|file| file.is_entry).unwrap();
        let diagnostics = diagnostics_in(file, &issues);
        let builtins = Builtins::new();
        let linked = Linked::default();
        let document = Document::new(&source, &linked, &builtins);
        let uri = Url::parse("untitled:a").unwrap();
        find(&document, &uri, &diagnostics)
            .into_iter()
            .map(|action| {
                let title = action.title.clone();
                let fixed = apply(&source, action, &uri);
                let fixed = fixed.strip_prefix("desc:é\n@init\n").unwrap();
                (title, fixed.trim_end().to_string())
            })
            .collect()
    }

    /// Checks the title and the result of each fix, and that applying one doesn't add errors or the same issue again
    #[track_caller]
    fn check_lint(kind: &IssueKind, code: &str, expected: &[(&str, &str)]) {
        let fixes = lint_and_fix(kind, code);
        let found: Vec<_> = fixes
            .iter()
            .map(|(title, fixed)| (title.as_str(), fixed.as_str()))
            .collect();
        assert_eq!(found, expected, "{code}");
        let count = |code: &str| {
            let (_, issues) = File::lint_with_default_config(&format!("desc:é\n@init\n{code}\n"));
            assert!(!issues.has(&IssueKind::ParseError), "{code}");
            issues.count(kind)
        };
        for (_, fixed) in found {
            assert!(count(fixed) < count(code), "{fixed}");
        }
    }

    #[test]
    fn separators() {
        let comma = "Remove unnecessary comma";
        let commas = "Remove unnecessary commas";
        for (list, title, fixed) in [
            ("a,,b", comma, "a,b"),
            ("a,, , b", commas, "a, b"),
            ("a,,\n  b", comma, "a,\n  b"),
            // None of them are needed
            (",a", comma, "a"),
            ("a,", comma, "a"),
            (",,a", commas, "a"),
            ("a,,", commas, "a"),
            (",", comma, ""),
            (",,", commas, ""),
        ] {
            let kind = IssueKind::UnnecessaryComma;
            let params = |list: &str| format!("function f({list}) (1);");
            check_lint(&kind, &params(list), &[(title, &params(fixed))]);
            let local = |list: &str| format!("function f() local({list}) (1);");
            check_lint(&kind, &local(list), &[(title, &local(fixed))]);
        }
        let kind = IssueKind::UnnecessarySemicolon;
        check_lint(
            &kind,
            "x = 1;;\ny = 2;",
            &[("Remove unnecessary semicolon", "x = 1;\ny = 2;")],
        );
        check_lint(
            &kind,
            "x = 1;;;",
            &[("Remove unnecessary semicolons", "x = 1;")],
        );
    }

    #[test]
    fn implicit_parens() {
        let title = "Add '()' after 'foo'";
        for (code, fixed) in [
            (
                "function foo local(a) (a = 1);",
                "function foo() local(a) (a = 1);",
            ),
            (
                "function foo // é\n  local(a) (a = 1);",
                "function foo() // é\n  local(a) (a = 1);",
            ),
        ] {
            check_lint(&IssueKind::ImplicitParens, code, &[(title, fixed)]);
        }
    }

    #[test]
    fn stars() {
        let fix = "Remove the '*' after 'a'";
        check_lint(
            &IssueKind::UselessRefArg,
            "function f(b, a*) (a + b);",
            &[(fix, "function f(b, a) (a + b);")],
        );
        for kind in ["local", "instance"] {
            let code = |star: &str| format!("function f() {kind}(b, a{star}) (a = b = 1);");
            for star in ["*", " *"] {
                check_lint(
                    &IssueKind::RefArgInIncompatibleModifier,
                    &code(star),
                    &[(fix, &code(""))],
                );
            }
        }
    }

    #[test]
    fn unused_names() {
        for (modifiers, title, fixed) in [
            (" local(a, x)", "local", " local(x)"),
            (" local(x, a)", "local", " local(x)"),
            (" local(x a y)", "local", " local(x y)"),
            (" instance(a)", "instance", ""),
            (" local(a) instance(x)", "local", " instance(x)"),
            (" local( /* é */ a)", "local", " local( /* é */ )"),
            // The other variables would be accessible
            (" global(a)", "global", " global()"),
            (" global(a*)", "global", " global()"),
            (" global(x*, a*)", "global", " global(x*)"),
            // Comments are kept
            (
                "\n  local(\n    a, // 1\n    x // 2\n  )\n ",
                "local",
                "\n  local(\n     // 1\n    x // 2\n  )\n ",
            ),
            (
                "\n  local(\n    x, // 1\n    a // 2\n  )\n ",
                "local",
                "\n  local(\n    x // 1\n     // 2\n  )\n ",
            ),
            // The body would be in the comment
            (" // 1\n  local(a)", "local", " // 1\n "),
            (" // 1\n  local(a) // 2\n", "local", " // 1\n  // 2\n"),
            (" // 1\n  local(a)\n", "local", " // 1\n"),
        ] {
            let code = |modifiers: &str| format!("function f(){modifiers} (1);");
            let fixes = lint_and_fix(&IssueKind::UnusedModifierArg, &code(modifiers));
            let expected = (format!("Remove 'a' from {title}()"), code(fixed));
            let found = fixes.iter().find(|(title, _)| title.contains("'a'"));
            assert_eq!(found, Some(&expected));
            let (_, issues) = File::lint_with_default_config(&format!("@init\n{}", expected.1));
            assert!(!issues.has(&IssueKind::ParseError), "{}", expected.1);
        }
        // The body would be the parameters
        check_lint(
            &IssueKind::UnusedModifierArg,
            "function f local(a) (1);",
            &[("Remove 'a' from local()", "function f local() (1);")],
        );
        // They would become global
        for code in [
            "function f() local(a) (a = 1; 0);",
            "function f() local(a) (a + 1);",
        ] {
            check_lint(&IssueKind::UnusedModifierArg, code, &[]);
        }
    }

    #[test]
    fn duplicate_names() {
        let kind = IssueKind::DuplicateArgument;
        check_lint(
            &kind,
            "function f() local(a, A) (a = 1; a);",
            &[(
                "Remove 'A' from local()",
                "function f() local(a) (a = 1; a);",
            )],
        );
        check_lint(
            &kind,
            "function f() global(a) global(a) (a = 1; a);",
            &[(
                "Remove 'a' from global()",
                "function f() global(a) global() (a = 1; a);",
            )],
        );
        check_lint(
            &kind,
            "function f() local(a) local(a) (a = 1; a);",
            &[(
                "Remove 'a' from local()",
                "function f() local(a) (a = 1; a);",
            )],
        );
        // The calls would have to be changed
        check_lint(&kind, "function f(a, a) (a);", &[]);
    }

    #[test]
    fn strings_in_local() {
        let to_instance = "Move '#s' to instance()";
        let to_global = "Move '#s' to global()";
        let remove = "Remove '#s' from local()";
        for (modifiers, expected) in [
            (
                "local(#s)",
                vec![
                    (to_instance, "instance(#s)"),
                    (to_global, "global(#s)"),
                    (remove, ""),
                ],
            ),
            (
                "local(a, #s)",
                vec![
                    (to_instance, "local(a) instance(#s)"),
                    (to_global, "local(a) global(#s)"),
                    (remove, "local(a)"),
                ],
            ),
            (
                "local(#s) global()",
                vec![
                    (to_instance, "instance(#s) global()"),
                    (to_global, "global(#s)"),
                    (remove, "global()"),
                ],
            ),
            (
                "instance(b) local(#s, a) global(c)",
                vec![
                    (to_instance, "instance(b, #s) local(a) global(c)"),
                    (to_global, "instance(b) local(a) global(c, #s)"),
                    (remove, "instance(b) local(a) global(c)"),
                ],
            ),
            // It's already there
            ("local(#s) instance(#S)", vec![(remove, "instance(#S)")]),
        ] {
            let code = |modifiers: &str| {
                let space = if modifiers.is_empty() { "" } else { " " };
                format!("function f(){space}{modifiers} (strcpy(#s, \"é\"));")
            };
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(title, modifiers)| (title, code(modifiers)))
                .collect();
            let expected: Vec<_> = expected
                .iter()
                .map(|(title, code)| (*title, code.as_str()))
                .collect();
            check_lint(&IssueKind::StringArgInLocalMod, &code(modifiers), &expected);
        }
        // `global()` would make the other ones inaccessible
        for body in ["strcpy(#s, #t)", "x = strlen(#s)", "strlen(#s); o.g()"] {
            let code = |modifiers: &str| {
                format!("function g() (this.a = 1); function f(){modifiers} ({body});")
            };
            check_lint(
                &IssueKind::StringArgInLocalMod,
                &code(" local(#s)"),
                &[(to_instance, &code(" instance(#s)")), (remove, &code(""))],
            );
        }
    }

    #[test]
    fn unused_string_is_moved_first() {
        let source = "@init\nfunction f() local(#s) (1);\n";
        let builtins = Builtins::new();
        let linked = Linked::default();
        let document = Document::new(source, &linked, &builtins);
        let diagnostics = ["unused_modifier_arg", "string_arg_in_local_mod"].map(|kind| {
            let start = source.find('#').unwrap();
            Diagnostic {
                range: document.to_range(start..start + 2),
                code: Some(NumberOrString::String(kind.to_string())),
                ..Default::default()
            }
        });
        let uri = Url::parse("untitled:a").unwrap();
        let actions = find(&document, &uri, &diagnostics);
        let found: Vec<_> = actions
            .iter()
            .map(|action| (action.title.as_str(), action.is_preferred.unwrap()))
            .collect();
        assert_eq!(
            found,
            [
                ("Move '#s' to instance()", true),
                ("Move '#s' to global()", false),
                ("Remove '#s' from local()", false),
            ]
        );
    }

    #[test]
    fn duplicate_modifiers() {
        for (modifiers, title, fixed) in [
            (" local(a) local(b)", "local", " local(a, b)"),
            (" static(a,b) local(c d)", "local", " static(a,b,c,d)"),
            (" local() local(a)", "local", " local(a)"),
            (" local(a) local()", "local", " local(a)"),
            (" local(a) local(A, b)", "local", " local(a, b)"),
            (
                " global(a*) local(b) global(a *, a) global(c)",
                "global",
                " global(a*, a, c) local(b)",
            ),
            (
                "\n  local(a) // 1\n  local(b)\n  instance(c)\n  local(d)\n",
                "local",
                "\n  local(a, b, d) // 1\n  instance(c)\n",
            ),
            // The body can't go in the comment
            (
                "\n  local(a) // 1\n  local(b) local(c)",
                "local",
                "\n  local(a, b, c) // 1\n  ",
            ),
        ] {
            let code = |modifiers: &str| format!("function f(){modifiers}(1);");
            let title = format!("Merge the {title}() modifiers");
            check_lint(
                &IssueKind::DuplicateModifier,
                &code(modifiers),
                &[(&title, &code(fixed))],
            );
        }
        check_lint(
            &IssueKind::DuplicateModifier,
            "function f local(a) local(b) (1);",
            &[("Merge the local() modifiers", "function f local(a, b) (1);")],
        );
        // The comment would be lost
        check_lint(
            &IssueKind::DuplicateModifier,
            "function f() local(a) local(b /* é */) (1);",
            &[],
        );
    }

    #[test]
    fn casing_in_global() {
        let kind = IssueKind::InconsistentCasing;
        let code = |listed: &str, name: &str| {
            format!("Foo = 1; function f() global(b, {listed}) ({name} + 1); x = f();")
        };
        let one = "Replace with 'Foo'";
        let all = "Replace with 'Foo' in the function";
        let fixed = code("Foo", "Foo");
        // The same fix for both
        check_lint(&kind, &code("foo", "fOO"), &[(all, &fixed)]);
        check_lint(&kind, &code("foo", "Foo"), &[(one, &fixed)]);
        check_lint(&kind, &code("Foo", "foo"), &[(one, &fixed)]);
        check_lint(
            &kind,
            &code("foo", "foo + Foo + FOO + foo.a"),
            &[(all, &code("Foo", "Foo + Foo + Foo + foo.a"))],
        );
        // Only in this function
        let other = |name: &str| format!("{} y = {name};", code("Foo", "Foo"));
        check_lint(&kind, &other("foo"), &[(one, &other("Foo"))]);
        // Another variable
        let code =
            |name: &str| format!("function f(Foo) global(foo) ({name} + 1); foo = 1; x = f(foo);");
        check_lint(&kind, &code("foo"), &[(one, &code("Foo"))]);
    }

    #[test]
    fn casing() {
        for (code, name, fixed) in [
            ("Foo = 1; x = foo;", "Foo", "Foo = 1; x = Foo;"),
            ("function f(Foo) (foo);", "Foo", "function f(Foo) (Foo);"),
            (
                "function f(Foo*) (foo.a = 1);",
                "Foo.a",
                "function f(Foo*) (Foo.a = 1);",
            ),
            (
                "function f(Foo*) (strcpy(#foo.a, \"\"));",
                "#Foo.a",
                "function f(Foo*) (strcpy(#Foo.a, \"\"));",
            ),
            (
                "function f() instance(Foo) (foo.a = 1);",
                "Foo.a",
                "function f() instance(Foo) (Foo.a = 1);",
            ),
            (
                "function f() local(Foo) (foo = 1);",
                "Foo",
                "function f() local(Foo) (Foo = 1);",
            ),
            (
                "function setA() (this.a = 1); o.p.seta();",
                "o.p.setA",
                "function setA() (this.a = 1); o.p.setA();",
            ),
        ] {
            let title = format!("Replace with '{name}'");
            check_lint(&IssueKind::InconsistentCasing, code, &[(&title, fixed)]);
        }
    }

    #[test]
    fn similar_functions() {
        check_lint(
            &IssueKind::UnknownFunction,
            "x = \"é\"; strcyp(#a, x);",
            &[("Replace with 'strcpy'", "x = \"é\"; strcpy(#a, x);")],
        );
        check_lint(&IssueKind::UnknownFunction, "something_else();", &[]);
    }

    #[test]
    fn ignores_generated_code() {
        let fixes = lint_and_fix(
            &IssueKind::UnknownFunction,
            "<? printf(\"strcyp(1, 2);\") ?>",
        );
        assert_eq!(fixes, []);
        // The preprocessor could use it
        let code = "function f() local(a) (<? printf(\"a + 1\") ?>);";
        assert_eq!(lint_and_fix(&IssueKind::UnusedModifierArg, code), []);
    }

    /// Title and result of each fix for the name between `^`s
    fn fixes(marked: &str) -> Vec<(String, String)> {
        let start = marked.find('^').unwrap();
        let end = marked.rfind('^').unwrap() - 1;
        let source = marked.replace('^', "");
        let builtins = Builtins::new();
        let linked = Linked::default();
        let document = Document::new(&source, &linked, &builtins);
        let uri = Url::parse("untitled:a").unwrap();
        let diagnostic = Diagnostic {
            range: document.to_range(start..end),
            code: Some(NumberOrString::String("inaccessible_global".to_string())),
            ..Default::default()
        };
        // The second one is merged
        let actions = find(&document, &uri, &[diagnostic.clone(), diagnostic]);
        actions
            .into_iter()
            .enumerate()
            .map(|(idx, action)| {
                assert_eq!(action.is_preferred, Some(idx == 0));
                assert_eq!(action.diagnostics.as_ref().unwrap().len(), 2);
                (action.title.clone(), apply(&source, action, &uri))
            })
            .collect()
    }

    /// `expected` are the modifiers after adding `foo` to `local()`, `global()` and `instance()`
    #[track_caller]
    fn check(modifiers: &str, expected: [&str; 3]) {
        let source = |modifiers: &str, name: &str| {
            format!("desc:é\n@init\n/* é😀 */ function f(a) {modifiers} (\n  {name} = 1;\n);\n")
        };
        let titles = ["local", "global", "instance"].map(|kind| format!("Add 'foo' to {kind}()"));
        let expected = expected.map(|modifiers| source(modifiers, "foo"));
        let expected: Vec<_> = titles.into_iter().zip(expected).collect();
        assert_eq!(fixes(&source(modifiers, "^foo^")), expected);
    }

    /// Titles of the fixes, without the name
    fn kinds(marked: &str) -> Vec<String> {
        let fixes = fixes(marked).into_iter();
        fixes
            .filter_map(|(title, _)| Some(title.rsplit_once(' ')?.1.to_string()))
            .collect()
    }

    const LOCAL_FIRST: [&str; 3] = ["local()", "global()", "instance()"];
    const GLOBAL_FIRST: [&str; 3] = ["global()", "local()", "instance()"];

    #[test]
    fn adds_to_modifiers() {
        check(
            "global()",
            [
                "global() local(foo)",
                "global(foo)",
                "global() instance(foo)",
            ],
        );
        check(
            "STATIC(a b) globals( ) instance(c*, d)",
            [
                "STATIC(a b foo) globals( ) instance(c*, d)",
                "STATIC(a b) globals(foo) instance(c*, d)",
                "STATIC(a b) globals( ) instance(c*, d, foo)",
            ],
        );
        // The last one is used
        check(
            "local(a) global(b*) local(c,d)",
            [
                "local(a) global(b*) local(c,d,foo)",
                "local(a) global(b*, foo) local(c,d)",
                "local(a) global(b*) local(c,d) instance(foo)",
            ],
        );
    }

    #[test]
    fn keeps_the_layout() {
        check(
            "\n  local(\n    a,\n    b // c\n  )\n  global(/* none */) // d\n",
            [
                "\n  local(\n    a,\n    b,\n    foo // c\n  )\n  global(/* none */) // d\n",
                "\n  local(\n    a,\n    b // c\n  )\n  global(foo/* none */) // d\n",
                "\n  local(\n    a,\n    b // c\n  )\n  global(/* none */)\n  instance(foo) // d\n",
            ],
        );
    }

    #[test]
    fn global_first_if_it_exists() {
        let function = "function f() global() ( ^foo^ = 1; );\n";
        assert_eq!(kinds(&format!("@init\n{function}")), LOCAL_FIRST);
        for other in [
            "FOO = 1;",
            "foo.a = 1;",
            "foo.g();",
            "function g() (foo);",
            "function g() global(foo) (foo);",
        ] {
            let source = format!("@init\n{function}@block\n{other}\n");
            assert_eq!(kinds(&source), GLOBAL_FIRST, "{other}");
        }
        for other in [
            "function g() local(foo) (foo);",
            "function g(foo) (foo);",
            "function g() (this.foo);",
            // Not accessible either
            "function g() global() (foo);",
            "food = 1;",
        ] {
            let source = format!("@init\n{function}@block\n{other}\n");
            assert_eq!(kinds(&source), LOCAL_FIRST, "{other}");
        }
        let source = format!("slider1:foo=1<0,1>a\n@init\n{function}");
        assert_eq!(kinds(&source), GLOBAL_FIRST);
        for builtin in ["gfx_x", "SRATE", "slider3", "spl0"] {
            let source = format!("@init\nfunction f() global() ( ^{builtin}^ );\n");
            assert_eq!(kinds(&source), GLOBAL_FIRST, "{builtin}");
        }
    }

    #[test]
    fn strings_are_never_local() {
        let source = "@init\nfunction f() global() ( strcpy(^#foo^, \"a\") );\n";
        assert_eq!(kinds(source), ["global()", "instance()"]);
    }

    #[test]
    fn ignored() {
        for source in [
            "function f() global() ( ^foo.a^ = 1; );",
            "function f() global() ( ^foo.a^(); );",
            "function f() global() ( ^foo^(); );",
            // Already fixed
            "function f() global(foo) ( ^foo^ = 1; );",
            "function f() global() local(foo) ( ^foo^ = 1; );",
            "function f() ( ^foo^ = 1; );",
            "^foo^ = 1;",
            // Outdated
            "function f() global() ( ^fo^o = 1; );",
            // Not well formed
            "function f() global(a,) ( ^foo^ = 1; );",
            "function f() global(a,,b) ( ^foo^ = 1; );",
            "function f() global(1) ( ^foo^ = 1; );",
            "function f() global() what ( ^foo^ = 1; );",
            "function f() global() what() ( ^foo^ = 1; );",
            "function f() global(a ( ^foo^ = 1; );",
            "function f(a global() ( ^foo^ = 1; );",
            "function f() global(<? printf(\"a\"); ?>) ( ^foo^ = 1; );",
        ] {
            assert_eq!(fixes(&format!("@init\n{source}\n")), [], "{source}");
        }
    }
}
