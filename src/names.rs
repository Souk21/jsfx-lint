//! Rules to find what a name refers to, for the linter and the language server.
//!
//! They are the ones of `nseel-compiler.c`. A name is resolved once, where it is written, to a name that is relative to a
//! namespace (`nseel_resolve_named_symbol`). The name of the global variable that is accessed is only known when the
//! function is called, from the namespaces of the call (`combineNamespaceFields`):
//!
//! ```text
//! function foo(p*) (
//!     p.a = 1;      // `a`, relative to the first parameter
//!     this.b = 2;   // `b`, relative to `this`
//!     this..c = 3;  // `.c`, relative to `this`: each leading dot goes one level up
//! );
//! x.y.foo(z);       // z.a, x.y.b, x.c
//! ```

use crate::rcsubstring::RcSubString;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredAs {
    /// Index of the parameter. `is_namespace` if it's followed by a `*`.
    Param {
        index: usize,
        is_namespace: bool,
    },
    Local,
    Instance,
    /// `is_namespace` if it's followed by a `*`
    Global {
        is_namespace: bool,
    },
}

/// What a function declares, in its parameters and its modifiers
pub trait Declarations {
    fn function_name(&self) -> &str;
    /// Without the `*`
    fn declared(&self) -> impl Iterator<Item = (DeclaredAs, &str)>;
    /// Whether there is a `global()` modifier, even an empty one
    fn restricts_globals(&self) -> bool;
}

/// What a relative name is relative to
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Namespace {
    Global,
    This,
    /// Index of the parameter
    Param(usize),
}

#[derive(Debug, Clone)]
pub struct RelativeName {
    pub namespace: Namespace,
    /// How the namespace is written (e.g. `this`). Empty for globals, and for the names in `instance()`.
    pub alias: RcSubString,
    /// Starts with a dot for each level to go up. Without the `#` of strings.
    pub name: RcSubString,
    pub is_string: bool,
}

#[derive(Debug)]
pub enum Resolution {
    /// Local variable, or parameter that is not a namespace. `declaration` is its index in `Declarations::declared`.
    Own { declaration: usize },
    Relative {
        relative: RelativeName,
        /// Same as in `Own`, if the name is declared
        declaration: Option<usize>,
        /// `false` for globals that are not in the `global()` modifiers
        is_accessible: bool,
    },
}

/// Finds what a variable refers to. `function` is the one that contains it.
pub fn resolve_variable(
    identifier: &RcSubString,
    function: Option<&impl Declarations>,
) -> Resolution {
    let (is_string, name) = split_string(identifier);
    let global = |is_accessible| Resolution::Relative {
        relative: RelativeName::global(name.clone(), is_string),
        declaration: None,
        is_accessible,
    };
    let Some(function) = function else {
        return global(true);
    };
    if !is_string && is_register(&name) {
        // Even if a parameter has the same name
        return global(true);
    }
    if let Some((relative, declaration)) = find_namespace(identifier, false, function) {
        return Resolution::Relative {
            relative,
            declaration,
            is_accessible: true,
        };
    }
    let own = function.declared().position(|(kind, declared)| {
        let is_value = matches!(
            kind,
            DeclaredAs::Local
                | DeclaredAs::Param {
                    is_namespace: false,
                    ..
                }
        );
        is_value && !is_string && declared.eq_ignore_ascii_case(&name)
    });
    if let Some(declaration) = own {
        return Resolution::Own { declaration };
    }
    global(is_global_accessible(identifier, function))
}

/// Same as `resolve_variable`, for the name of a called function. Returns the name to look for with `FunctionSearch`, and
/// its namespace. Once the function is found, `finish_call` must be used.
pub fn resolve_call(
    identifier: &RcSubString,
    function: Option<&impl Declarations>,
) -> RelativeName {
    function
        .and_then(|function| find_namespace(identifier, true, function))
        .map_or_else(
            || RelativeName::global(identifier.clone(), false),
            |(relative, _)| relative,
        )
}

/// To call once the called function is known to be one of the effect. Returns `false` if it's not accessible because of the
/// `global()` modifiers.
pub fn finish_call(call: &mut RelativeName, function: Option<&impl Declarations>) -> bool {
    let Some(function) = function else {
        return true;
    };
    if !matches!(call.namespace, Namespace::Param(_)) {
        // `Foo.bar()` in a function named `Foo.baz` is the same as `this.bar()`
        let own_name = function.function_name();
        let without_common_prefix = own_name
            .rmatch_indices('.')
            .map(|(dot, _)| dot + 1)
            .filter(|len| (2..own_name.len()).contains(len))
            .find(|len| {
                call.name.len() > *len
                    && own_name
                        .get(..*len)
                        .zip(call.name.get(..*len))
                        .is_some_and(|(own, called)| own.eq_ignore_ascii_case(called))
            });
        if let Some(len) = without_common_prefix {
            call.name = call.name.substr(len..);
            call.namespace = Namespace::This;
            if call.alias.is_empty() {
                call.alias = RcSubString::from_str("this");
            }
        }
    }
    call.namespace != Namespace::Global
        || !call.name.contains('.')
        || is_global_accessible(&call.name, function)
}

fn split_string(identifier: &RcSubString) -> (bool, RcSubString) {
    identifier
        .strip_prefix("#")
        .map_or_else(|| (false, identifier.clone()), |name| (true, name))
}

/// `reg00` to `reg99` are shared by all the effects
fn is_register(name: &str) -> bool {
    name.len() == 5
        && name.split_at_checked(3).is_some_and(|(start, digits)| {
            start.eq_ignore_ascii_case("reg") && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Whether `identifier` is `parent`, or starts with `parent.`
pub fn is_same_or_child(identifier: &str, parent: &str) -> bool {
    identifier
        .split_at_checked(parent.len())
        .is_some_and(|(start, rest)| {
            start.eq_ignore_ascii_case(parent) && (rest.is_empty() || rest.starts_with('.'))
        })
}

/// Returns `None` if the name is not relative to `this` or to a parameter
fn find_namespace(
    identifier: &RcSubString,
    is_call: bool,
    function: &impl Declarations,
) -> Option<(RelativeName, Option<usize>)> {
    let (is_string, name) = split_string(identifier);
    let after = |len: usize, namespace| RelativeName {
        namespace,
        alias: name.substr(..len),
        name: name.substr(len + 1..),
        is_string,
    };
    if is_same_or_child(&name, "this") {
        return Some((after("this".len(), Namespace::This), None));
    }
    // Parameters and locals are searched first. The first one wins.
    for (declaration, (kind, declared)) in function.declared().enumerate() {
        match kind {
            DeclaredAs::Param {
                index,
                is_namespace: true,
            } if is_same_or_child(&name, declared) && name.len() != declared.len() + 1 => {
                let relative = after(declared.len(), Namespace::Param(index));
                return Some((relative, Some(declaration)));
            }
            DeclaredAs::Param {
                is_namespace: false,
                ..
            }
            | DeclaredAs::Local
                if !is_string && !is_call && declared.eq_ignore_ascii_case(&name) =>
            {
                // It hides the ones of `instance()`, except for calls
                return None;
            }
            _ => (),
        }
    }
    function
        .declared()
        .enumerate()
        .find(|(_, (kind, declared))| {
            // The `#` of `instance(#string)` counts
            *kind == DeclaredAs::Instance && is_same_or_child(identifier, declared)
        })
        .map(|(declaration, _)| {
            let relative = RelativeName {
                namespace: Namespace::This,
                alias: RcSubString::empty(),
                name: name.clone(),
                is_string,
            };
            (relative, Some(declaration))
        })
}

fn is_global_accessible(identifier: &str, function: &impl Declarations) -> bool {
    !function.restricts_globals()
        || function.declared().any(|(kind, declared)| match kind {
            DeclaredAs::Global { is_namespace } => {
                is_in_global_modifier(identifier, declared, is_namespace)
            }
            _ => false,
        })
}

/// Whether a name in `global()` gives access to `identifier`. `is_namespace` if it's followed by a `*`.
pub fn is_in_global_modifier(identifier: &str, declared: &str, is_namespace: bool) -> bool {
    if is_namespace {
        // Only the children of `foo*`
        is_same_or_child(identifier, declared) && identifier.len() > declared.len()
    } else {
        identifier.eq_ignore_ascii_case(declared)
    }
}

impl RelativeName {
    pub fn global(name: RcSubString, is_string: bool) -> Self {
        Self {
            namespace: Namespace::Global,
            alias: RcSubString::empty(),
            name,
            is_string,
        }
    }

    /// As it can be written in the function
    pub fn to_text(&self) -> RcSubString {
        if self.alias.is_empty() && !self.is_string {
            return self.name.clone();
        }
        let prefix = if self.is_string { "#" } else { "" };
        let dot = if self.alias.is_empty() || self.name.is_empty() {
            ""
        } else {
            "."
        };
        RcSubString::from_str(&format!("{prefix}{}{dot}{}", self.alias, self.name))
    }

    /// `this` in the function that is called with this name. It's only exact with `Namespaces`: the name of the function is
    /// kept if there is nothing before it, which depends on the caller.
    pub fn callee_this(&self) -> Self {
        let (dots, name) = split_leading_dots(&self.name);
        let name = match name.rfind('.') {
            Some(dot) if dot > 0 => name.get(..dot).unwrap_or_default(),
            _ if self.namespace == Namespace::Global => name,
            _ => "",
        };
        self.with_name(&format!("{dots}{name}"))
    }

    /// Name in the calling function of something that is relative to `self` in the called one
    pub fn join(&self, name: &str, is_string: bool) -> Self {
        let (own_dots, own_name) = split_leading_dots(&self.name);
        let (dots, name) = split_leading_dots(name);
        let mut own_name = own_name;
        let mut remaining = dots.len();
        while remaining > 0 && !own_name.is_empty() {
            own_name = parent(own_name);
            remaining -= 1;
        }
        if self.namespace == Namespace::Global {
            remaining = 0;
        }
        let up = own_dots.len() + remaining;
        let mut joined = String::with_capacity(up + own_name.len() + ".".len() + name.len());
        joined.extend(std::iter::repeat_n('.', up));
        joined.push_str(own_name);
        if !own_name.is_empty() && !name.is_empty() {
            joined.push('.');
        }
        joined.push_str(name);
        let is_from_instance = self.namespace == Namespace::This && self.alias.is_empty();
        Self {
            namespace: self.namespace,
            alias: if is_from_instance && own_name.is_empty() {
                // Not a child of the variable in `instance()`
                RcSubString::from_str("this")
            } else {
                self.alias.clone()
            },
            name: RcSubString::from_str(&joined),
            is_string,
        }
    }

    fn with_name(&self, name: &str) -> Self {
        Self {
            name: RcSubString::from_str(name),
            ..self.clone()
        }
    }
}

fn split_leading_dots(name: &str) -> (&str, &str) {
    let rest = name.trim_start_matches('.');
    name.split_at_checked(name.len() - rest.len())
        .unwrap_or_default()
}

/// Empty if there is no dot
fn parent(name: &str) -> &str {
    name.rfind('.')
        .and_then(|dot| name.get(..dot))
        .unwrap_or_default()
}

/// Full names of the namespaces of a function, during a call. `None` for the ones that are not known, because they depend on
/// the call of the calling function.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub struct Namespaces {
    this: Option<String>,
    params: Vec<Option<String>>,
}

impl Namespaces {
    pub const fn new(this: Option<String>, params: Vec<Option<String>>) -> Self {
        Self { this, params }
    }

    /// Only knows the full name of `namespace`
    pub fn only(namespace: Namespace, full_name: &str) -> Self {
        let full_name = Some(full_name.to_string());
        match namespace {
            Namespace::Global => Self::default(),
            Namespace::This => Self {
                this: full_name,
                params: Vec::new(),
            },
            Namespace::Param(index) => {
                let mut params = vec![None; index];
                params.push(full_name);
                Self { this: None, params }
            }
        }
    }

    /// `self` are the ones of the caller, or the default ones if they are not known. `params` are only set for the ones that
    /// are namespaces.
    pub fn enter(&self, call: &RelativeName, params: &[Option<RelativeName>]) -> Self {
        let mut this = self.full_name(call);
        if let Some(this) = &mut this
            // The name of the function is kept if there is nothing before it
            && let Some(dot) = this.rfind('.').filter(|dot| *dot > 0)
        {
            this.truncate(dot);
        }
        Self {
            this,
            params: params
                .iter()
                .map(|param| param.as_ref().and_then(|param| self.full_name(param)))
                .collect(),
        }
    }

    /// Same as `enter`, without the namespaces that don't depend on the ones of the caller
    pub fn enter_relative(&self, call: &RelativeName, params: &[Option<RelativeName>]) -> Self {
        let mut entered = self.enter(call, params);
        if call.namespace == Namespace::Global {
            entered.this = None;
        }
        for (full_name, param) in entered.params.iter_mut().zip(params) {
            if param
                .as_ref()
                .is_some_and(|param| param.namespace == Namespace::Global)
            {
                *full_name = None;
            }
        }
        entered
    }

    /// Forgets the namespaces whose full name is not kept
    pub fn retain(&mut self, is_kept: impl Fn(&str) -> bool) {
        for name in self.params.iter_mut().chain([&mut self.this]) {
            if name.as_ref().is_some_and(|name| !is_kept(name)) {
                *name = None;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.this.is_none() && self.params.iter().all(Option::is_none)
    }

    /// Without the `#` of strings
    pub fn full_name(&self, relative: &RelativeName) -> Option<String> {
        let mut namespace = match relative.namespace {
            Namespace::Global => "",
            Namespace::This => self.this.as_deref()?,
            Namespace::Param(index) => self.params.get(index)?.as_deref()?,
        };
        let (dots, name) = split_leading_dots(&relative.name);
        for _ in 0..dots.len() {
            namespace = parent(namespace);
        }
        if relative.name.is_empty() {
            return Some(namespace.to_string());
        }
        let dot = if namespace.is_empty() { "" } else { "." };
        Some(format!("{namespace}{dot}{name}"))
    }
}

/// Finds the function of the effect that a call refers to
pub struct FunctionSearch<'a, T> {
    /// From `resolve_call`
    called: &'a str,
    /// `foo()` is the same as `foo(0)`
    param_count: usize,
    best: Option<(usize, T)>,
    best_with_other_count: Option<(usize, T)>,
}

pub enum FoundFunction<T> {
    Exact(T),
    /// Builtins can be called instead
    WrongParamCount(T),
    None,
}

impl<'a, T> FunctionSearch<'a, T> {
    pub fn new(called: &'a str, param_count: usize) -> Self {
        Self {
            called,
            param_count: param_count.max(1),
            best: None,
            best_with_other_count: None,
        }
    }

    /// `functions` must start with the last one that is defined before the call, in the same section, and end with the first
    /// one of @init. Each one has a name and a number of parameters.
    pub fn find<'b>(
        mut self,
        functions: impl Iterator<Item = (&'b str, usize, T)>,
    ) -> FoundFunction<T> {
        for (name, param_count, function) in functions {
            let is_method = || {
                self.called
                    .len()
                    .checked_sub(name.len() + 1)
                    .and_then(|dot| self.called.get(dot..))
                    .and_then(|end| end.strip_prefix('.'))
                    .is_some_and(|end| end.eq_ignore_ascii_case(name))
            };
            let is_exact = name.eq_ignore_ascii_case(self.called);
            if !is_exact && !is_method() {
                continue;
            }
            let has_param_count = param_count.max(1) == self.param_count;
            if is_exact && has_param_count {
                return FoundFunction::Exact(function);
            }
            let best = if has_param_count {
                &mut self.best
            } else {
                &mut self.best_with_other_count
            };
            // The longest name wins, then the first one that is found
            if best.as_ref().is_none_or(|(len, _)| name.len() > *len) {
                *best = Some((name.len(), function));
            }
        }
        match (self.best, self.best_with_other_count) {
            (Some((_, function)), _) => FoundFunction::Exact(function),
            (None, Some((_, function))) => FoundFunction::WrongParamCount(function),
            (None, None) => FoundFunction::None,
        }
    }
}
