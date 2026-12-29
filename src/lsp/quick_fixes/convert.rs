//! Changes what a variable of a function belongs to: the function (`local()`), its object (`instance()`), or nothing (global).
//!
//! In a dotted name, it's about the object: `foo` in `foo.bar()`.
//!
//! The function is analyzed again after the change, to check that this variable is the only one that is different. Otherwise
//! the change is not suggested (e.g. the children of a local are not local).

use std::cell::OnceCell;
use std::ops::Range;

use super::{
    Edit, Fix, Listed, Modifier, add_to_modifier, has_params, parse_modifiers, remove_from_modifier,
};
use crate::lsp::code::{Code, Function, ListKind, Token, TokenKind, tokenize};
use crate::lsp::rename::{OtherUse, other_use_of_instance};
use crate::lsp::symbol::{Document, OccurrenceKind, Symbol};
use crate::names::{
    Namespace, Resolution, finish_call, is_same_or_child, resolve_call, resolve_variable,
};
use crate::rcsubstring::RcSubString;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// Parameter or local
    Own(ListKind),
    Relative(Namespace),
}

impl Owner {
    /// `None` if a variable can't be moved from or to it
    const fn kind(self) -> Option<ListKind> {
        match self {
            Self::Own(ListKind::Local) => Some(ListKind::Local),
            Self::Relative(Namespace::This) => Some(ListKind::Instance),
            Self::Relative(Namespace::Global) => Some(ListKind::Global),
            _ => None,
        }
    }

    const fn from_kind(kind: ListKind) -> Self {
        match kind {
            ListKind::Instance => Self::Relative(Namespace::This),
            ListKind::Global => Self::Relative(Namespace::Global),
            ListKind::Params | ListKind::Local => Self::Own(kind),
        }
    }
}

/// What a name refers to in a function
#[derive(Debug, Clone, PartialEq, Eq)]
struct Meaning {
    owner: Owner,
    /// Relative to the owner, in lowercase, without the `#` of strings
    name: String,
    is_string: bool,
    is_accessible: bool,
}

impl Meaning {
    fn new(text: &str, is_call: bool, function: &Function) -> Option<Self> {
        let identifier = RcSubString::from_str(text);
        let (relative, is_accessible) = if is_call {
            let mut name = resolve_call(&identifier, Some(function));
            let is_accessible = finish_call(&mut name, Some(function));
            (name, is_accessible)
        } else {
            match resolve_variable(&identifier, Some(function)) {
                Resolution::Own { .. } => {
                    let (declaration, kind) = function.declaration(text)?;
                    return Some(Self {
                        owner: Owner::Own(kind),
                        name: declaration.text.to_ascii_lowercase(),
                        is_string: false,
                        is_accessible: true,
                    });
                }
                Resolution::Relative {
                    relative,
                    is_accessible,
                    ..
                } => (relative, is_accessible),
            }
        };
        Some(Self {
            owner: Owner::Relative(relative.namespace),
            name: relative.name.to_ascii_lowercase(),
            is_string: relative.is_string,
            is_accessible,
        })
    }

    /// Empty if it's relative to the parent of `this`
    fn object(&self) -> &str {
        self.name.split('.').next().unwrap_or_default()
    }
}

struct Use<'a> {
    token: Token<'a>,
    is_call: bool,
    meaning: Meaning,
}

/// Every name in the body of a function
fn uses_in<'a>(source: &'a str, function: &Function) -> Option<Vec<Use<'a>>> {
    let tokens: Vec<_> = tokenize(source, function.header_end..function.end)
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::CommentOrString { .. }))
        .collect();
    let mut uses = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Identifier && token.text != "#" {
            let is_call = tokens.get(idx + 1).is_some_and(|next| next.is(b'('));
            uses.push(Use {
                token: *token,
                is_call,
                meaning: Meaning::new(token.text, is_call, function)?,
            });
        }
    }
    Some(uses)
}

struct Variable<'a> {
    function: &'a Function,
    /// As it's written, with the `#` of strings but without `this`
    text: String,
    /// Without the `#`, in lowercase
    name: String,
    is_string: bool,
    owner: Owner,
    kind: ListKind,
    /// All the names of the function
    uses: Vec<Use<'a>>,
    /// Only searched once, as it follows the calls of the whole program
    other_use: OnceCell<Option<OtherUse>>,
}

impl<'a> Variable<'a> {
    fn find(document: &'a Document, range: &Range<usize>) -> Option<Self> {
        let occurrence = document
            .occurrence_at(range.start)
            .filter(|occurrence| occurrence.name.touches(range.end))?;
        let start = occurrence.name.start;
        let function = occurrence
            .function
            .or_else(|| occurrence.code.function_containing(start))?;
        // The code that is generated by the preprocessor is unknown. The end is not known if it's not closed.
        let code = document.source.get(function.start..function.end)?;
        if code.contains("<?") {
            return None;
        }
        let written = occurrence.name.text.as_str();
        let (hash, without_hash) = match written.strip_prefix('#') {
            Some(name) => ("#", name),
            None => ("", written),
        };
        let (owner, object) = match occurrence.kind {
            OccurrenceKind::Definition | OccurrenceKind::Listed(ListKind::Params) => return None,
            OccurrenceKind::Listed(kind) => {
                // `global(foo*)` is not `foo`
                if Listed::find(document, start)?.is_ref || written.contains('.') {
                    return None;
                }
                (Owner::from_kind(kind), without_hash)
            }
            OccurrenceKind::Variable | OccurrenceKind::Call(_) => {
                let is_call = matches!(occurrence.kind, OccurrenceKind::Call(_));
                let meaning = Meaning::new(written, is_call, function)?;
                // There is already a fix for the variables that are not accessible
                if !meaning.is_accessible || (is_call && !meaning.name.contains('.')) {
                    return None;
                }
                let name_start = without_hash.len().checked_sub(meaning.name.len())?;
                let name = without_hash.get(name_start..)?;
                let object = match meaning.owner {
                    Owner::Own(_) => name,
                    Owner::Relative(_) => name.split('.').next()?,
                };
                (meaning.owner, object)
            }
        };
        if object.is_empty() || object.contains('.') {
            return None;
        }
        let text = format!("{hash}{object}");
        let kind = owner.kind()?;
        // Builtins and sliders are always global
        if kind == ListKind::Global && !document.is_plain_global(&text) {
            return None;
        }
        let variable = Self {
            function,
            name: object.to_ascii_lowercase(),
            text,
            is_string: !hash.is_empty(),
            owner,
            kind,
            uses: uses_in(document.source, function)?,
            other_use: OnceCell::new(),
        };
        (!variable.is_partly_function(document) && !variable.has_other_children())
            .then_some(variable)
    }

    /// Whether it's this variable, or one of its children
    fn includes(&self, other: &Use) -> bool {
        self.would_include(other, self.owner)
    }

    /// Same as `includes`, if this variable belonged to `owner`
    fn would_include(&self, other: &Use, owner: Owner) -> bool {
        other.meaning.owner == owner
            && other.meaning.is_string == self.is_string
            && other.meaning.object() == self.name
            // `foo()` is not a variable
            && (!other.is_call || other.meaning.name.contains('.'))
    }

    /// Whether the object is a part of the name of a function, e.g. `foo` if `foo.bar()` calls `function foo.bar()`
    fn is_partly_function(&self, document: &Document) -> bool {
        let calls = self.uses.iter().filter(|other| other.is_call);
        calls.filter(|call| self.includes(call)).any(|call| {
            let Some(Symbol::Function { name, .. }) = document.function_called_at(call.token.start)
            else {
                return false;
            };
            name.text.split('.').count() >= call.meaning.name.split('.').count()
        })
    }

    /// `foo.a` and `#foo.b` are in the same object, but they need different names in `instance()`
    fn has_other_children(&self) -> bool {
        let has_children = |is_string: bool| {
            self.uses.iter().any(|other| {
                other.meaning.owner == self.owner
                    && other.meaning.is_string == is_string
                    && other.meaning.object() == self.name
                    && other.meaning.name.contains('.')
            })
        };
        has_children(true) && has_children(false)
    }

    /// Whether the global that has this name is used outside of the function
    fn is_global_used_elsewhere(&self, document: &Document) -> bool {
        document.uses_of_global(&self.text).any(|other| {
            let function = other
                .function
                .or_else(|| other.code.function_containing(other.name.start));
            !function.is_some_and(|function| std::ptr::eq(function, self.function))
        })
    }

    fn convert(&self, document: &Document, kind: ListKind) -> Option<Fix> {
        let source = document.source;
        if kind == ListKind::Global && !document.is_plain_global(&self.text) {
            return None;
        }
        let modifiers = parse_modifiers(source, self.function)?;
        let mut edits = self.edit_modifiers(document, &modifiers, kind)?;
        if kind != ListKind::Instance {
            // `this.foo` to `foo`
            for other in self.uses.iter().filter(|other| self.includes(other)) {
                let hash_len = usize::from(self.is_string);
                let name = other.token.text.get(hash_len..)?;
                if is_same_or_child(name, "this") {
                    let start = other.token.start + hash_len;
                    edits.push((start..start + "this.".len(), String::new()));
                }
            }
        }
        edits.sort_by_key(|(range, _)| (range.start, range.end));
        let ends = edits.iter().map(|(range, _)| range.end);
        let starts = edits.iter().skip(1).map(|(range, _)| range.start);
        if ends.zip(starts).any(|(end, start)| end > start)
            || !self.is_valid(source, &edits, Owner::from_kind(kind))
        {
            return None;
        }

        let text = &self.text;
        let mut title = format!("Make '{text}' {}", kind.detail());
        let notes: Vec<_> = [
            self.note_on_target(document, kind),
            self.note_on_current(document),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !notes.is_empty() {
            title.push_str(&format!(" ({})", notes.join(", ")));
        }
        Some(Fix::new(title, edits))
    }

    /// Whether the variable that it would become is already used outside of the function
    fn note_on_target(&self, document: &Document, kind: ListKind) -> Option<String> {
        let note = match kind {
            ListKind::Global if self.is_global_used_elsewhere(document) => "it already exists",
            ListKind::Instance => match self.other_use_of_instance(document)? {
                OtherUse::Global(name) => return Some(format!("it already exists as '{name}'")),
                OtherUse::Function => "it already exists",
                OtherUse::Possible => "it may already exist",
            },
            _ => return None,
        };
        Some(note.to_string())
    }

    /// Whether the current variable is also used outside of the function, which is not changed
    fn note_on_current(&self, document: &Document) -> Option<String> {
        let note = match self.kind {
            ListKind::Global if self.is_global_used_elsewhere(document) => {
                "the global is also used elsewhere"
            }
            ListKind::Instance => match self.other_use_of_instance(document)? {
                OtherUse::Global(name) => return Some(format!("also used as '{name}'")),
                OtherUse::Function => "also used by other functions",
                OtherUse::Possible => "may also be used by other functions",
            },
            _ => return None,
        };
        Some(note.to_string())
    }

    fn other_use_of_instance(&self, document: &Document) -> Option<OtherUse> {
        let find = || {
            // `#foo` in `#foo.bar` is an object, not a string
            let has_children = self
                .uses
                .iter()
                .any(|other| self.includes(other) && other.meaning.name.contains('.'));
            let is_string = self.is_string && !has_children;
            other_use_of_instance(document, self.function, &self.name, is_string)
        };
        self.other_use.get_or_init(find).clone()
    }

    /// Moves the name to the right modifier
    fn edit_modifiers(
        &self,
        document: &Document,
        modifiers: &[Modifier],
        kind: ListKind,
    ) -> Option<Vec<Edit>> {
        let source = document.source;
        // Only `global()` changes something without any name in it
        let is_needed = kind != ListKind::Global
            || modifiers
                .iter()
                .any(|modifier| modifier.kind == ListKind::Global);
        let has_target = modifiers.iter().any(|modifier| modifier.kind == kind);
        let mut edits = Vec::new();
        let mut is_listed = false;
        for modifier in modifiers {
            for name in &modifier.names {
                let listed = Listed::find(document, name.start)?;
                if !listed.name.text.eq_ignore_ascii_case(&self.text) {
                    continue;
                }
                if modifier.kind == kind {
                    is_listed |= !listed.is_ref;
                } else if modifier.kind != self.kind {
                    // Declared twice
                    return None;
                } else if is_needed
                    && !has_target
                    && !is_listed
                    && modifier.names.len() == 1
                    && modifier.kind != ListKind::Global
                {
                    edits.push((modifier.keyword.clone(), kind.detail().to_string()));
                    is_listed = true;
                } else {
                    edits.extend(remove_from_modifier(source, &listed, modifier)?);
                }
            }
        }
        if is_needed && !is_listed {
            edits.push(if modifiers.is_empty() {
                if !has_params(self.function) {
                    return None;
                }
                let end = self.function.signature_end;
                (end..end, format!(" {}({})", kind.detail(), self.text))
            } else {
                add_to_modifier(source, modifiers, kind, &[&self.text])?
            });
        }
        Some(edits)
    }

    /// Whether the names of the function still have the same meaning, except this variable
    fn is_valid(&self, source: &str, edits: &[Edit], owner: Owner) -> bool {
        let check = || {
            // The parenthesis at the end is needed
            let start = self.function.start.checked_sub("function".len())?;
            let end = self.function.end + ")".len();
            let mut code = source.get(start..end)?.to_string();
            for (range, new_text) in edits.iter().rev() {
                let range = range.start.checked_sub(start)?..range.end.checked_sub(start)?;
                code.get(range.clone())?;
                code.replace_range(range, new_text);
            }
            let parsed = Code::new(None, &tokenize(&code, 0..code.len()));
            let [function] = parsed.functions.as_slice() else {
                return None;
            };
            let uses = uses_in(&code, function)?;
            let is_same = uses.len() == self.uses.len()
                && self.uses.iter().zip(&uses).all(|(old, new)| {
                    let mut expected = old.meaning.clone();
                    if self.includes(old) {
                        expected.owner = owner;
                    } else if self.would_include(old, owner) {
                        // They would become the same variable
                        return false;
                    }
                    expected == new.meaning
                });
            Some(is_same)
        };
        check().unwrap_or(false)
    }
}

/// `range` is the selection of the editor
pub(super) fn find(document: &Document, range: &Range<usize>) -> Vec<Fix> {
    let Some(variable) = Variable::find(document, range) else {
        return Vec::new();
    };
    [ListKind::Local, ListKind::Instance, ListKind::Global]
        .into_iter()
        // Strings can't be local
        .filter(|kind| *kind != variable.kind && !(variable.is_string && *kind == ListKind::Local))
        .filter_map(|kind| variable.convert(document, kind))
        .collect()
}

#[cfg(test)]
mod tests {
    use lsp_types::Url;

    use super::super::{conversions, tests::apply};
    use crate::File;
    use crate::IssueKind;
    use crate::line_table::LineTable;
    use crate::lsp::position;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    /// Title and result of each change for what is at the `|`. The code is in @init.
    fn convert(marked: &str) -> Vec<(String, String)> {
        let marked = format!("desc:é\n@init\n/* é😀 */ {marked}\n");
        let cursor = marked.find('|').unwrap();
        let source = marked.replacen('|', "", 1);
        let (line, column) = LineTable::new(&source).line_and_utf16_col(&source, cursor);
        let position = position(line, column);
        let builtins = Builtins::new();
        let linked = Linked::default();
        let document = Document::new(&source, &linked, &builtins);
        let uri = Url::parse("untitled:a").unwrap();
        conversions(&document, &uri, lsp_types::Range::new(position, position))
            .into_iter()
            .map(|action| {
                let title = action.title.clone();
                let changed = apply(&source, action, &uri);
                let (_, issues) = File::lint_with_default_config(&changed);
                assert!(!issues.has(&IssueKind::ParseError), "{changed}");
                assert!(!issues.has(&IssueKind::InaccessibleGlobal), "{changed}");
                let changed = changed.strip_prefix("desc:é\n@init\n/* é😀 */ ").unwrap();
                (title, changed.trim_end().to_string())
            })
            .collect()
    }

    #[track_caller]
    fn check(marked: &str, expected: &[(&str, &str)]) {
        let found = convert(marked);
        let found: Vec<_> = found
            .iter()
            .map(|(title, code)| (title.as_str(), code.as_str()))
            .collect();
        assert_eq!(found, expected, "{marked}");
    }

    const LOCAL: &str = "Make 'a' local";
    const INSTANCE: &str = "Make 'a' instance";
    const GLOBAL: &str = "Make 'a' global";

    #[test]
    fn from_global() {
        check(
            "function f(x)\n(\n  |a = A + x + b;\n);",
            &[
                (LOCAL, "function f(x) local(a)\n(\n  a = A + x + b;\n);"),
                (
                    INSTANCE,
                    "function f(x) instance(a)\n(\n  a = A + x + b;\n);",
                ),
            ],
        );
        check(
            "function f() global(a, b) local(c) (a| = b = c = 1);",
            &[
                (LOCAL, "function f() global(b) local(c, a) (a = b = c = 1);"),
                (
                    INSTANCE,
                    "function f() global(b) local(c) instance(a) (a = b = c = 1);",
                ),
            ],
        );
        // The other globals are still not accessible
        check(
            "function f() global(|a) (a = 1);",
            &[
                (LOCAL, "function f() global() local(a) (a = 1);"),
                (INSTANCE, "function f() global() instance(a) (a = 1);"),
            ],
        );
        let code = |modifier: &str| format!("a = 1; function f(){modifier} (a = 1);");
        check(
            &code("").replace("(a", "(a|"),
            &[
                (
                    "Make 'a' local (the global is also used elsewhere)",
                    &code(" local(a)"),
                ),
                (
                    "Make 'a' instance (the global is also used elsewhere)",
                    &code(" instance(a)"),
                ),
            ],
        );
    }

    #[test]
    fn from_local() {
        check(
            "function f() local(a, b) (a| = b = 1);",
            &[
                (INSTANCE, "function f() local(b) instance(a) (a = b = 1);"),
                (GLOBAL, "function f() local(b) (a = b = 1);"),
            ],
        );
        check(
            "function f() local(|a) (a = 1);",
            &[
                (INSTANCE, "function f() instance(a) (a = 1);"),
                (GLOBAL, "function f() (a = 1);"),
            ],
        );
        check(
            "function f() local(a) global() (a| = 1); a;",
            &[
                (INSTANCE, "function f() instance(a) global() (a = 1); a;"),
                (
                    "Make 'a' global (it already exists)",
                    "function f() global(a) (a = 1); a;",
                ),
            ],
        );
    }

    #[test]
    fn from_instance() {
        check(
            "function f() instance(a, b) (|a = this.a + b);",
            &[
                (LOCAL, "function f() instance(b) local(a) (a = a + b);"),
                (GLOBAL, "function f() instance(b) (a = a + b);"),
            ],
        );
        check(
            "function f() (this.|a = This.A + this.b);",
            &[
                (LOCAL, "function f() local(a) (a = A + this.b);"),
                (GLOBAL, "function f() (a = A + this.b);"),
            ],
        );
    }

    /// Only checks the titles
    #[track_caller]
    fn check_titles(marked: &str, expected: &[&str]) {
        let found = convert(marked);
        let found: Vec<_> = found.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(found, expected, "{marked}");
    }

    #[test]
    fn instance_used_elsewhere() {
        let get = "function get() (this.a);";
        check_titles(
            "function set() (this.a| = 1); obj.set(); x = Obj.a;",
            &[
                "Make 'a' local (also used as 'Obj.a')",
                "Make 'a' global (also used as 'Obj.a')",
            ],
        );
        check_titles(
            &format!("{get} function set() instance(a) (a| = 1); obj.set(); obj.get();"),
            &[
                "Make 'a' local (also used by other functions)",
                "Make 'a' global (also used by other functions)",
            ],
        );
        // Through a parameter
        check_titles(
            "function get(p*) (p.a); function set() (this.a| = 1); obj.set(); get(obj);",
            &[
                "Make 'a' local (also used by other functions)",
                "Make 'a' global (also used by other functions)",
            ],
        );
        // Never called, but always on the same object
        check_titles(
            &format!("{get} function set() (this.a| = 1; this.get(););"),
            &[
                "Make 'a' local (also used by other functions)",
                "Make 'a' global (also used by other functions)",
            ],
        );
        check_titles(
            &format!("{get} function set() (this.a| = 1);"),
            &[
                "Make 'a' local (may also be used by other functions)",
                "Make 'a' global (may also be used by other functions)",
            ],
        );
        // Other objects
        check_titles(
            &format!("{get} function set() (this.a| = 1); foo.set(); bar.get(); bar.a;"),
            &[LOCAL, GLOBAL],
        );
        check_titles(
            "function set() (this.a| = 1); obj.set(); obj.a; a = 1;",
            &[
                "Make 'a' local (also used as 'obj.a')",
                "Make 'a' global (it already exists, also used as 'obj.a')",
            ],
        );
        // Strings are other variables
        check_titles(
            "function set() (#this.a| = \"\"); obj.set(); obj.a;",
            &["Make '#a' global"],
        );
        check_titles(
            "function set() (#this.a| = \"\"); obj.set(); #obj.a;",
            &["Make '#a' global (also used as '#obj.a')"],
        );
        check_titles(
            "function set() (this.a|.x = 1); obj.set(); obj.a.y;",
            &["Make 'a' global (also used as 'obj.a')"],
        );
        check_titles(
            "function set() (#this.a|.x = \"\"); obj.set(); #obj.a.x;",
            &["Make '#a' global (also used as 'obj.a')"],
        );
    }

    #[test]
    fn instance_already_exists() {
        let get = "function get() (this.a);";
        check_titles(
            "function set() local(a) (a| = 1); obj.set(); obj.a;",
            &["Make 'a' instance (it already exists as 'obj.a')", GLOBAL],
        );
        check_titles(
            &format!("{get} function set() (a| = 1); obj.set(); obj.get();"),
            &[LOCAL, "Make 'a' instance (it already exists)"],
        );
        check_titles(
            &format!("{get} function set() (a| = 1);"),
            &[LOCAL, "Make 'a' instance (it may already exist)"],
        );
    }

    #[test]
    fn objects() {
        let set = "function set() (this.x = 1); function f()";
        // The children of a local are not local
        check(
            &format!("{set} (a.|x = 1; a.set(););"),
            &[(INSTANCE, &format!("{set} instance(a) (a.x = 1; a.set(););"))],
        );
        check(
            &format!("{set} (this.a.x = 1; this.a.set|(););"),
            &[(GLOBAL, &format!("{set} (a.x = 1; a.set(););"))],
        );
        // `global(a)` doesn't give access to them
        check(&format!("{set} instance(a) global() (a|.x = 1);"), &[]);
        // It's in the name of the function
        check(
            "function a.set() (this.x = 1); function f() (a|.set());",
            &[],
        );
        check("function f() (a|.x = 1; #a.y = \"\");", &[]);
    }

    #[test]
    fn strings() {
        check(
            "function f() (#a| = \"a\");",
            &[(
                "Make '#a' instance",
                "function f() instance(#a) (#a = \"a\");",
            )],
        );
        check(
            "function f() (#this.a| = \"a\"; this.a);",
            &[("Make '#a' global", "function f() (#a = \"a\"; this.a);")],
        );
    }

    #[test]
    fn conflicts() {
        // `a` is another variable
        check("function f(a) (this.a| = a);", &[]);
        check("function f() (this.a| = a);", &[]);
        check(
            "function f() local(a) (this.a = |a);",
            &[(GLOBAL, "function f() (this.a = a);")],
        );
        // `instance(a)` also changes the object of the call
        check(
            "function a() (this.x); function f() (a| = a());",
            &[(
                LOCAL,
                "function a() (this.x); function f() local(a) (a = a());",
            )],
        );
        // `srate` would be the builtin
        check(
            "function f() local(srate) (srate| = 1);",
            &[(
                "Make 'srate' instance",
                "function f() instance(srate) (srate = 1);",
            )],
        );
    }

    #[test]
    fn ignored() {
        for code in [
            "a| = 1;",
            "function f(a) (a| = 1);",
            "function f(|a) (a = 1);",
            "function f(p*) (p.a| = 1);",
            "function f() (thi|s; x);",
            "function f() (srat|e);",
            "function f() (slider1|);",
            "function f() (reg01|);",
            "function f() (this..a|);",
            "function |f() (a = 1);",
            "function f() (0); function g() (f|());",
            "function f() (<? printf(\"a\") ?>; a|);",
            // There are other fixes for it
            "function f() global() (a|);",
            // Not closed
            "function f() (a| = 1;",
        ] {
            check(code, &[]);
        }
    }
}
