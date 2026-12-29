//! Go to definition, from the symbols found by `symbol.rs`.
//!
//! EEL2 variables are not declared, so the definition of a global is the first place where it's assigned.

use std::collections::HashSet;

use lsp_types::Position;

use super::code::{Code, Function, ListKind, Name, find_position, split_sections};
use super::members::{assignments_on_objects, members_of};
use super::symbol::{Document, Place, Symbol, on_this};

/// Name found in the document, or in the file that has this path
type Found<'a> = (Option<&'a String>, &'a Name);

/// Returns the path of the `import` on the line of the cursor, as it's written
pub fn import_at(source: &str, position: Position) -> Option<&str> {
    let (line_start, _) = find_position(source, position)?;
    let (metas_end, _) = split_sections(source);
    let line = source.get(line_start..metas_end)?.lines().next()?;
    // Same as in `meta.rs`: a tab before the path is a part of it
    let path = line.strip_prefix("import")?;
    let path = path.starts_with([' ', '\t']).then_some(path)?;
    let path = path.trim_start_matches(' ').trim_end_matches([' ', '\t']);
    (!path.is_empty()).then_some(path)
}

/// Finds the definition of the identifier at the cursor. There can be several candidates for `this.foo`.
/// Builtins don't have a definition.
pub fn find(document: &Document, position: Position) -> Vec<Place> {
    let Some((_, symbol)) = document.symbol_at(position) else {
        return Vec::new();
    };
    let found = match symbol {
        Symbol::Function { path, name, .. } => vec![(path, name)],
        Symbol::Own { declaration, .. }
        | Symbol::Member {
            declaration: Some(declaration),
            ..
        } => vec![(None, declaration)],
        Symbol::Member {
            member, function, ..
        } => find_member(&member, function, document),
        Symbol::Slider(slider) => return vec![document.place_of_slider(slider)],
        Symbol::Global(name) => match find_global(name, document) {
            Some((_, found)) if !found.is_assigned => {
                let by_methods = assigned_by_methods(name, None, document);
                if by_methods.is_empty() {
                    find_global(name, document).into_iter().collect()
                } else {
                    by_methods
                }
            }
            found => found.into_iter().collect(),
        },
        Symbol::BuiltinFunction(_) | Symbol::BuiltinVariable(_) => Vec::new(),
    };
    found
        .into_iter()
        .map(|(path, name)| document.place_of(path, name))
        .collect()
}

pub fn find_global<'a>(name: &str, document: &'a Document) -> Option<Found<'a>> {
    let globals = in_execution_order(document)
        .flat_map(|code| code.globals.iter().map(|name| (code.path.as_ref(), name)));
    first_assignment(name, globals, true)
}

/// `@init` runs first, and the one of the imports is before the one of the document
fn in_execution_order<'a>(document: &'a Document) -> impl Iterator<Item = &'a Code> {
    let is_init = |code: &&Code| code.section == Some("init");
    document
        .all_codes()
        .filter(is_init)
        .chain(document.all_codes().filter(move |code| !is_init(code)))
}

/// If the variable is never assigned, it may be written by a function that receives it, or by a method. So if
/// `or_first_access` is `true`, this returns the first access instead.
fn first_assignment<'a>(
    variable: &str,
    names: impl Iterator<Item = Found<'a>>,
    or_first_access: bool,
) -> Option<Found<'a>> {
    let mut first_access = None;
    for (path, name) in names {
        if !name.text.eq_ignore_ascii_case(variable) {
            continue;
        }
        if name.is_assigned {
            return Some((path, name));
        }
        first_access = first_access.or(Some((path, name)));
    }
    first_access.filter(|_| or_first_access)
}

/// Finds where `this.foo` is assigned: in the same function, or else in all the other ones, as there is no way to know
/// which ones are called on the same object.
fn find_member<'a>(member: &str, function: &'a Function, document: &'a Document) -> Vec<Found<'a>> {
    let this_member = on_this(member);
    // `foo` is the same as `this.foo` if it's in `instance()`
    let is_member = |function: &Function, name: &Name| {
        name.text.eq_ignore_ascii_case(&this_member)
            || (name.text.eq_ignore_ascii_case(member)
                && matches!(
                    function.declaration(&name.text),
                    Some((_, ListKind::Instance))
                ))
    };
    let assignment = |path: Option<&'a String>, function: &'a Function| {
        let mut members = function.members.iter();
        let found = members.find(|name| name.is_assigned && is_member(function, name))?;
        Some((path, found))
    };
    if let Some(found) = assignment(None, function) {
        return vec![found];
    }
    let functions = || {
        in_execution_order(document).flat_map(|code| {
            let functions = code.functions.iter();
            functions.map(|function| (code.path.as_ref(), function))
        })
    };
    let mut found: Vec<_> = functions()
        .filter_map(|(path, function)| assignment(path, function))
        .collect();
    if found.is_empty() {
        found = assigned_by_methods(&this_member, Some(function), document);
    }
    if found.is_empty() {
        let codes: Vec<_> = document.all_codes().collect();
        found = assignments_on_objects(member, function, &codes)
            .into_iter()
            .map(|(code, name)| (code.path.as_ref(), name))
            .collect();
    }
    if found.is_empty() {
        // Never assigned, but it can be declared
        found = functions()
            .filter_map(|(path, function)| {
                let (declared, _) = function.own_names().find(|(name, kind)| {
                    *kind == ListKind::Instance && name.text.eq_ignore_ascii_case(member)
                })?;
                Some((path, declared))
            })
            .collect();
    }
    found
}

/// Finds where `foo.bar` is assigned by the methods that are called on `foo`. `function` is the one that contains it.
fn assigned_by_methods<'a>(
    variable: &str,
    function: Option<&Function>,
    document: &'a Document,
) -> Vec<Found<'a>> {
    let Some((object, member)) = variable.rsplit_once('.') else {
        return Vec::new();
    };
    let codes: Vec<_> = document.all_codes().collect();
    let mut seen = HashSet::new();
    members_of(object, function, &codes)
        .into_iter()
        .filter(|(_, name, found)| name.is_assigned && found.eq_ignore_ascii_case(member))
        // A method can be called several times
        .filter(|(_, name, _)| seen.insert(std::ptr::from_ref(*name)))
        .map(|(code, name, _)| (code.path.as_ref(), name))
        .collect()
}

#[cfg(test)]
mod tests {
    use lsp_types::Position;

    use super::{find, import_at};
    use crate::line_table::LineTable;
    use crate::lsp::program_symbols::Linked;
    use crate::lsp::symbol::{Builtins, Document};

    /// Position of the `|`, and the source without it
    fn cursor(source: &str) -> (String, Position) {
        let (before, after) = source.split_once('|').unwrap();
        let source = format!("{before}{after}");
        let line = before.matches('\n').count();
        let column = before.rsplit('\n').next().unwrap().encode_utf16().count();
        let position = Position::new(line.try_into().unwrap(), column.try_into().unwrap());
        (source, position)
    }

    /// The cursor is at the `|`, and the definitions start at each `^`
    #[track_caller]
    fn check(source: &str) {
        let (expected, _) = cursor(source);
        let expected: Vec<_> = expected
            .match_indices('^')
            .enumerate()
            .map(|(count, (idx, _))| idx - count)
            .collect();
        let (source, position) = cursor(&source.replace('^', ""));
        let lines = LineTable::new(&source);
        let builtins = Builtins::new();
        let found: Vec<_> = find(
            &Document::new(&source, &Linked::default(), &builtins),
            position,
        )
        .into_iter()
        .map(|definition| {
            assert_eq!(definition.path, None);
            definition.range.start
        })
        .collect();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|idx| {
                let (line, column) = lines.line_and_utf16_col(&source, idx);
                crate::lsp::position(line, column)
            })
            .collect();
        assert_eq!(found, expected, "{source}");
    }

    #[test]
    fn variables() {
        check("@init\nb = a == 1; ^a = 2; a = 3;\n@gfx\nA| + 1;");
        check("@gfx\na = 1; |a;\n@init\n/* é😀 */ ^a = 2;");
        check("@init\n^a.b = 1; a = 2; a.|b;");
        check("@init\n^#s = \"a\"; strcpy(|#s, \"b\");");
        // Never assigned
        check("@init\nfoo(^a);\n@gfx\n|a;");
        check("@init\n^reg01 = 1; re|g01;");
        // End of the identifier, in code that can't be parsed
        check("@init\n^a = 1; ((a|");
    }

    #[test]
    fn no_definition() {
        for code in [
            "srate = 1; sra|te;",
            "abs(1); ab|s(1);",
            "a = 1; // a|",
            "a = 1; b = \"a|\";",
            "a = 1; | b;",
            "wh|ile(1) (1);",
            "# = 1; #|;",
            "unknown|();",
            "slider1| = 1;",
            "function f() lo|cal(a) (a);",
            "function f() (thi|s);",
        ] {
            check(&format!("@init\n{code}"));
        }
        check("desc:a|\n@init\na = 1;");
        check("|");
    }

    #[test]
    fn sliders() {
        let metas = "desc:é😀\r\nslider1: ^foo=0<0,1,1>Foo\r\nslider2:0<0,1,1>Bar\r\n@init\r\n";
        check(&format!("{metas}foo = 1; F|oo;"));
        check(&format!("{metas}|slider1;"));
        let metas = metas.replace('^', "").replace("slider2", "^slider2");
        check(&format!("{metas}slider2 = 1; |slider2;"));
    }

    #[test]
    fn function_scope() {
        let lists = "f(par, ref*) local(var) instance(own) global(glo)";
        for (name, code) in [
            ("par", "pa|r = 1;"),
            ("ref", "|ref.a = 1;"),
            ("var", "|VAR = 1;"),
            ("own", "|own.a = 1;"),
        ] {
            let lists = lists.replace(name, &format!("^{name}"));
            check(&format!("@init\n{name} = 0;\nfunction {lists} ({code});"));
        }
        check("@init\n^a = 1;\nfunction f() (a = 2; |a);");
        check("@init\n^a = 1;\nfunction f() global(|a) (a);");
        check("@init\n^a = 1;\nfunction f(a) (a);\n|a;");
        // Only the children of refs and instance variables belong to the function
        check("@init\n^a.b = 1;\nfunction f(a) (a.|b);");
        check("@init\nfunction f(^a|) (a);");
    }

    #[test]
    fn members() {
        check("@init\nfunction f() (this.a = 1);\nfunction g() (^this.a = 2; this.|a);");
        check(
            "@init\nfunction f() (^this.a = 1; this.a = 2);\nfunction g() (this.|a);\nfunction h() (^this.a = 1);",
        );
    }

    #[test]
    fn members_of_instance_modifier() {
        check("@init\nfunction f() instance(a) (^a = 1);\nfunction g() (this.|a);");
        check("@init\nfunction f() instance(a) (^a.b = 1);\nfunction g() (this.a.|b);");
        check("@init\nfunction f() instance(a) (^A = 1; this.|a);");
        // Not the same variable
        check("@init\nfunction f(a) (a = 1);\nfunction g() (this.|a);");
        // Never assigned
        check("@init\nfunction f() instance(^a) (foo(a));\nfunction g() (this.|a);");
    }

    #[test]
    fn members_set_by_methods() {
        let set = "@init\nfunction set() (^this.a = 1);\n";
        check(&format!("{set}o.set(); o.set(); o.|a;"));
        check(&format!("{set}o.p.set(); o.p.|a;"));
        check(&format!("{set}function f() (this.p.set(); this.p.|a);"));
        check(&format!(
            "{set}function f() (this.set());\no.f();\n@gfx\no.|a;"
        ));
        // Assigned directly
        let set = set.replace('^', "");
        check(&format!("{set}o.set(); ^o.a = 1; o.|a;"));
        // Another object
        check(&format!("{set}p.set(); ^o.|a;"));
    }

    #[test]
    fn members_set_through_a_parameter() {
        let set = "@init\nfunction set(v, p*) (^p.a = v);\n";
        check(&format!("{set}set(1, o); o.|a;"));
        check(&format!("{set}set(1, (o.b)); o.b.|a;"));
        check(&format!("{set}function f() (set(1, this.b); this.b.|a);"));
        check(&format!("{set}function f(q*) (set(1, q));\nf(o); o.|a;"));
        check(&format!(
            "{set}function f() (set(1, this.b));\no.f(); o.b.|a;"
        ));
        let set = set.replace('^', "");
        // Not the same object, not a namespace, or not a name
        check(&format!("{set}set(1, b); ^o.|a;"));
        check(&format!("{set}set(o, b); ^o.|a;"));
        check(&format!("{set}set(1, o + 1); ^o.|a;"));
        // Called on the parameter
        check("@init\nfunction set() (^this.a = 1);\nfunction f(p*) (p.set());\nf(o); o.|a;");
        check("@init\nfunction get() (this.|a);\nfunction f(p*) (p.get());\n^o.a = 1; f(o);");
    }

    #[test]
    fn members_that_are_strings() {
        check("@init\nfunction f() (^#this.a = \"\");\nfunction g() (#this.|a);");
        check("@init\nfunction f() instance(#a) (^#a = \"\");\nfunction g() (#this.|a);");
        check("@init\nfunction get() (#this.|a);\no.a = 1; ^#o.a = \"\"; o.get();");
        check("@init\nfunction set() (^#this.a = \"\");\no.set(); #o.|a;");
        // Not the same variable
        check("@init\nfunction f() (this.a = 1; ^#this.a = \"\"; #this.|a);");
    }

    #[test]
    fn members_set_on_the_object() {
        check("@init\nfunction get() (this.|a);\np.a = 1; ^o.a = 1; o.a = 2; o.get();");
        check(
            "@init\nfunction get() (this.|a);\nfunction f() (^this.p.a = 1; this.p.get());\no.f();",
        );
        check("@init\nfunction get() (this.|a);\no.a = 1;");
    }

    #[test]
    fn functions() {
        check("@init\nfunction f() (0);\nfunction ^f() (1);\nF|();\nfunction f() (2);");
        check("@init\nfunction f() (0);\n@block\nfunction ^f() (0);\n@block\n|f();");
        check("@block\n|f();\n@init\nfunction ^f() (0);");
        // A variable has the same name
        check("@init\nf = 1;\nfunction ^f() (0);\nf| /* a */ ();");
        check("@init\nfunction ^|f() (0);");
        // Not callable
        check("@init\n|f();\nfunction ^f() (0);");
    }

    #[test]
    fn functions_with_the_same_name() {
        let source = "@init\nfunction f() (0);\nfunction f(a) (0);\nfunction f(a, b) (0);\n";
        for (params, call) in [
            ("a", "|f(\"a,b\")"),
            ("a, b", "|f(g(1, 2), a[(1, 2)])"),
            ("a, b", "|f(1, 2, 3)"),
        ] {
            let source = source.replace(&format!("f({params})"), &format!("^f({params})"));
            check(&format!("{source}{call};"));
        }
        // Overloads a builtin
        let source = "@init\nfunction ^abs(a, b) (0);\n";
        check(&format!("{source}|abs(1, 2);"));
        check(&format!("{}|abs(1);", source.replace('^', "")));
    }

    #[test]
    fn methods() {
        let source = "@init\nfunction set(a) (0);\nfunction b.set(a) (0);\n";
        check(&format!(
            "{}obj.s|et(1);",
            source.replacen("set", "^set", 1)
        ));
        check(&format!(
            "{}a.b.s|et(1);",
            source.replace("b.set", "^b.set")
        ));
        check("@init\nfunction ^set() (0);\nfunction f() (this.|set());");
        // `b` is the parameter, so it's not the start of the name of the function
        let source = source.replacen("set", "^set", 1);
        check(&format!("{source}function f(b*) (b.s|et(1));"));
    }

    #[test]
    fn imports() {
        let import = |source: &str| {
            let (source, position) = cursor(source);
            import_at(&source, position).map(str::to_string)
        };
        let expected = Some("a b.jsfx-inc".to_string());
        assert_eq!(
            import("desc:a\nimport  a b|.jsfx-inc \r\n@init\n"),
            expected
        );
        assert_eq!(import("|import a b.jsfx-inc"), expected);
        assert_eq!(import("important|"), None);
        assert_eq!(import("import |"), None);
        assert_eq!(import("@init\nimport a|"), None);
    }
}
