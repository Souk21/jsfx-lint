//! Renames a function: its definition, its calls, and the `global()` modifiers that give access to them.
//!
//! Only the last part of the name is renamed, as the other ones are also an object (`foo` in `foo.bar()`).
//!
//! Each call is searched again with the new name, to check that it still finds the same function on the same object.

use std::ops::Range;
use std::ptr;

use lsp_types::{Position, Range as LspRange};

use super::{
    Edit, ONLY_LAST_PART, Source, check_generated, check_name, is_in_block, params_of, split,
};
use crate::lsp::code::{Call, Code, Function, ListKind, Name, find_position};
use crate::lsp::symbol::{Document, Occurrence, OccurrenceKind, Renamed, Symbol};
use crate::names::{Namespace, RelativeName, finish_call, resolve_call};
use crate::preprocessor::collect_preprocessor_ranges;
use crate::rcsubstring::RcSubString;

pub struct Target<'a> {
    /// Name at the cursor
    occurrence: Occurrence<'a>,
    function: &'a Function,
    /// The one of the function
    name: &'a Name,
    blocks: Vec<Range<usize>>,
}

impl<'a> Target<'a> {
    /// `None` if there is no function at the cursor
    pub fn find(document: &'a Document, position: Position) -> Result<Option<Self>, String> {
        let Some((_, cursor)) = find_position(document.source, position) else {
            return Ok(None);
        };
        let blocks = collect_preprocessor_ranges(document.source);
        let occurrence = document
            .occurrence_at(cursor)
            .filter(|_| !is_in_block(&blocks, cursor));
        let Some(occurrence) = occurrence else {
            return Ok(None);
        };
        let is_definition = matches!(occurrence.kind, OccurrenceKind::Definition);
        if !is_definition && !matches!(occurrence.kind, OccurrenceKind::Call(_)) {
            return Ok(None);
        }
        let text = &occurrence.name.text;
        let part = last_part(text);
        if cursor < occurrence.name.start + part.start {
            // It can be an object
            return if is_definition {
                Err(ONLY_LAST_PART.to_string())
            } else {
                Ok(None)
            };
        }
        let part = text.get(part).unwrap_or_default();
        let (name, function, path) = match document.resolve(&occurrence) {
            Some(Symbol::Function {
                name,
                function,
                path,
            }) => (name, function, path),
            Some(Symbol::BuiltinFunction(_)) => {
                return Err(format!("'{part}' is a builtin function"));
            }
            _ => return Err(format!("'{part}' can't be renamed")),
        };
        if path.is_none() && is_in_block(&blocks, name.start) {
            return Err("The code of `<? ?>` blocks can't be renamed".to_string());
        }
        Ok(Some(Self {
            occurrence,
            function,
            name,
            blocks,
        }))
    }

    /// Range of what would be renamed, and its text
    pub fn prepare(&self, document: &Document) -> (LspRange, String) {
        let Name { text, start, .. } = self.occurrence.name;
        let part = last_part(text);
        let range = document.to_range(start + part.start..start + part.end);
        (range, text.get(part).unwrap_or_default().to_string())
    }

    pub fn rename(&self, document: &Document, new_name: &str) -> Result<Vec<Edit>, String> {
        check_name(new_name)?;
        let old_name = text_of_last_part(&self.name.text);
        let edit = |code: &Code, name: &Name| Edit {
            place: document.place_of(code.path.as_ref(), name),
            text: name.text.clone(),
            part: last_part(&name.text),
            new_text: new_name.to_string(),
            doubt: None,
        };
        check_generated(document, self.blocks.iter(), old_name)?;

        let is_name = |name: &str, other: &str| name.eq_ignore_ascii_case(other);
        // The other ones can't be affected
        let calls = document.occurrences().filter(|occurrence| {
            let name = text_of_last_part(&occurrence.name.text);
            matches!(occurrence.kind, OccurrenceKind::Call(_))
                && (is_name(name, old_name) || is_name(name, new_name))
                && !self.is_generated(document, occurrence)
        });
        let (renamed, others): (Vec<_>, Vec<_>) =
            calls.partition(|call| self.is_function(document.resolve(call).as_ref()));

        let mut edits: Vec<_> = document
            .occurrences()
            .filter(|occurrence| ptr::eq(occurrence.name, self.name))
            .chain(renamed.iter().copied())
            .map(|occurrence| edit(occurrence.code, occurrence.name))
            .collect();
        for (code, name) in listed_calls(document, &renamed)? {
            edits.push(edit(code, name));
        }
        // Otherwise only the casing changes, which is ignored
        if !is_name(old_name, new_name) {
            self.check_definitions(document, new_name)?;
            self.check_calls(document, &renamed, &others, new_name)?;
            self.check_object(document, &renamed, &others, [old_name, new_name])?;
        }
        // Not needed if only the casing of some of them is different
        edits.retain(|edit| edit.text.get(edit.part.clone()) != Some(new_name));
        Ok(edits)
    }

    fn is_function(&self, symbol: Option<&Symbol>) -> bool {
        matches!(symbol, Some(Symbol::Function { function, .. }) if ptr::eq(*function, self.function))
    }

    fn is_generated(&self, document: &Document, occurrence: &Occurrence) -> bool {
        let start = Source::Occurrence(*occurrence).start_in(document);
        start.is_some_and(|start| is_in_block(&self.blocks, start))
    }

    /// Fails if there is already a function with the new name
    fn check_definitions(&self, document: &Document, new_name: &str) -> Result<(), String> {
        let full_name = with_last_part(&self.name.text, new_name);
        if document.builtin_functions(&full_name).next().is_some() {
            return Err(format!("'{new_name}' is a builtin function"));
        }
        let own_code = document
            .all_codes()
            .find(|code| code.functions.iter().any(|fun| ptr::eq(fun, self.function)));
        // `foo()` is the same as `foo(0)`. Others can have the same name.
        let param_count = |function| params_of(function).len().max(1);
        for code in document.all_codes() {
            let is_init = |code: &Code| code.section == Some("init");
            let can_be_hidden = own_code.is_none_or(|own| {
                is_init(own)
                    || is_init(code)
                    || (own.section == code.section && own.path == code.path)
            });
            let is_used = code.functions.iter().any(|function| {
                let name = function.name.as_ref();
                name.is_some_and(|name| name.text.eq_ignore_ascii_case(&full_name))
                    && param_count(function) == param_count(self.function)
            });
            if can_be_hidden && is_used {
                return Err(format!("There is already a function named '{full_name}'"));
            }
        }
        Ok(())
    }

    /// Fails if a call would find another function, or another object
    fn check_calls(
        &self,
        document: &Document,
        renamed: &[Occurrence],
        others: &[Occurrence],
        new_name: &str,
    ) -> Result<(), String> {
        let full_name = with_last_part(&self.name.text, new_name);
        let renaming = Renamed {
            function: self.function,
            name: &full_name,
        };
        for occurrence in renamed {
            let text = with_last_part(&occurrence.name.text, new_name);
            let conflict = || format!("'{text}()' would call another function");
            let new_call = with_text(occurrence, &text).ok_or_else(conflict)?;
            let found = document.resolve_renamed(occurrence, &new_call, &renaming);
            if !self.is_function(found.as_ref()) {
                return Err(conflict());
            }
            // e.g. if the name is also in `instance()`
            let old = relative_name(&occurrence.name.text, occurrence.function);
            let new = relative_name(&text, occurrence.function);
            if old.namespace != new.namespace || old.alias != new.alias {
                return Err(format!("'{text}()' would be called on another object"));
            }
        }
        for occurrence in others {
            let text = &occurrence.name.text;
            let conflict = || format!("'{text}()' would call another function");
            let call = with_text(occurrence, text).ok_or_else(conflict)?;
            let old = document.resolve(occurrence);
            let new = document.resolve_renamed(occurrence, &call, &renaming);
            let is_same = match (&old, &new) {
                (Some(old), Some(new)) => old.includes(new),
                (None, None) => true,
                _ => false,
            };
            if !is_same {
                return Err(conflict());
            }
        }
        Ok(())
    }

    /// Without an object, the name of a function is its object: `set()` accesses `set.a` if it uses `this.a`. So its variables
    /// are renamed too, and nothing else must use them.
    fn check_object(
        &self,
        document: &Document,
        renamed: &[Occurrence],
        others: &[Occurrence],
        names: [&str; 2],
    ) -> Result<(), String> {
        let has_own_object = self.function.uses_instance
            && renamed.iter().any(|call| {
                let relative = relative_name(&call.name.text, call.function);
                // `this..set()` can be the same as `set()`
                relative.name.starts_with('.')
                    || (relative.namespace == Namespace::Global && !relative.name.contains('.'))
            });
        if !has_own_object {
            return Ok(());
        }
        for name in names {
            let is_method = |call: &Occurrence| {
                call.name.text.eq_ignore_ascii_case(name)
                    && matches!(
                        document.resolve(call),
                        Some(Symbol::Function { function, .. }) if function.uses_instance
                    )
            };
            // `this..a` can be the same as `a`
            let is_in_parent = |occurrence: &Occurrence| {
                let text = &occurrence.name.text;
                let after_dots = text.rsplit_once("..").map(|(_, name)| name);
                !matches!(occurrence.kind, OccurrenceKind::Call(_))
                    && after_dots
                        .and_then(|name| name.split('.').next())
                        .is_some_and(|first| first.eq_ignore_ascii_case(name))
            };
            if document.is_known_global(name)
                || document.is_known_global(&format!("#{name}"))
                || others.iter().any(is_method)
                || document.occurrences().any(|other| is_in_parent(&other))
            {
                return Err(format!(
                    "'{name}' is also used as an object. The variables of '{}' depend on its name when it's not called on an object",
                    self.name.text
                ));
            }
        }
        Ok(())
    }
}

/// Without the dot
fn last_part(text: &str) -> Range<usize> {
    split(text).pop().unwrap_or(0..text.len())
}

fn text_of_last_part(text: &str) -> &str {
    text.get(last_part(text)).unwrap_or_default()
}

fn with_last_part(text: &str, new_name: &str) -> String {
    let start = text.get(..last_part(text).start).unwrap_or_default();
    format!("{start}{new_name}")
}

/// Same call, with another name. `None` if it's not a call.
fn with_text(occurrence: &Occurrence, text: &str) -> Option<Call> {
    let OccurrenceKind::Call(call) = occurrence.kind else {
        return None;
    };
    Some(Call {
        name: Name {
            text: text.to_string(),
            start: call.name.start,
            is_assigned: false,
            range: None,
        },
        param_count: call.param_count,
        args: Vec::new(),
    })
}

fn relative_name(text: &str, caller: Option<&Function>) -> RelativeName {
    let mut name = resolve_call(&RcSubString::from_str(text), caller);
    finish_call(&mut name, caller);
    name
}

/// `obj.set()` needs `obj.set` in the `global()` of the function that contains it, if there is one. Returns the ones to
/// rename.
fn listed_calls<'a>(
    document: &'a Document,
    renamed: &[Occurrence<'a>],
) -> Result<Vec<(&'a Code, &'a Name)>, String> {
    let mut found: Vec<(&Code, &Name)> = Vec::new();
    for call in renamed {
        let Some(function) = call.function else {
            continue;
        };
        let text = &call.name.text;
        let relative = relative_name(text, call.function);
        if relative.namespace != Namespace::Global || !relative.name.contains('.') {
            continue;
        }
        let is_same = |name: &Name| name.text.eq_ignore_ascii_case(text);
        let lists = function.lists.iter();
        let listed: Vec<_> = lists
            .filter(|list| list.kind == ListKind::Global)
            .flat_map(|list| &list.names)
            // `global(obj*)` still gives access to it
            .filter(|(name, is_ref)| !is_ref && is_same(name))
            .map(|(name, _)| name)
            .collect();
        if listed.is_empty() {
            continue;
        }
        // It may also be needed by a variable, or by a call of another function
        let is_needed = document.occurrences().any(|other| {
            let is_renamed = || renamed.iter().any(|call| ptr::eq(call.name, other.name));
            let is_listed = matches!(other.kind, OccurrenceKind::Listed(_));
            let container = Source::Occurrence(other).function();
            container.is_some_and(|container| ptr::eq(container, function))
                && !is_listed
                && is_same(other.name)
                && !is_renamed()
        });
        if is_needed {
            return Err(format!(
                "'{text}' is also something else in the global() of '{}'",
                function.name.as_ref().map_or("", |name| &name.text)
            ));
        }
        for name in listed {
            if !found.iter().any(|(_, other)| ptr::eq(*other, name)) {
                found.push((call.code, name));
            }
        }
    }
    Ok(found)
}
