//! Meaning of the numbers that are used with some builtins, e.g. `mouse_cap & 1` is the left button.
//!
//! Only the numbers that have this meaning for sure are found: the builtin is in the same expression, or in a variable that
//! is only written with it.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;

use crate::access::var_kind::VarKind;
use crate::access::{Info, Kind as AccessKind, Origin};
use crate::ast::Ast;
use crate::constants;
use crate::iterators::ast_walk::AstWalk;
use crate::located_ast::LocatedAst;
use crate::location::{Location, LocationId};
use crate::operators::{AndOrOperator, AssignmentOperator, CmpOperator};
use crate::program::Program;
use crate::section::Section;
use crate::value::Value;
use crate::variables::IsBuiltin;

/// Parameter of `gfx_getchar` that returns information about the window
const WINDOW_INFO: f64 = 65536.0;

pub struct MagicNumber<'a> {
    pub location: &'a Location,
    pub label: String,
    pub tooltip: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    MouseCap,
    PlayState,
    GfxMode,
    GfxClear,
    TailSize,
    TextFlags,
    /// Returned by `gfx_getchar()`, or its parameter
    Key,
    /// Returned by `gfx_getchar(65536)`
    WindowInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Meaning {
    kind: Kind,
    /// Whether some bits were removed, so a combination doesn't have its usual meaning (e.g. `play_state & 5`)
    is_masked: bool,
    /// Whether it's what the bits are tested with: `mouse_cap & 3` is true if any of these buttons is down, not only both
    is_mask: bool,
}

/// Value, label and description
type Entry = (u32, &'static str, &'static str);

const MOUSE_CAP: &[Entry] = &[
    (4, "Ctrl", "Control (Command on macOS)"),
    (8, "Shift", "Shift"),
    (16, "Alt", "Alt (Option on macOS)"),
    (32, "Win", "Windows (Control on macOS)"),
    (1, "L. Click", "left button"),
    (2, "R. Click", "right button"),
    (64, "M. Click", "middle button"),
];
const PLAY_STATE: &[Entry] = &[
    (0, "stopped", "stopped"),
    (5, "recording", "recording"),
    (6, "recording paused", "recording is paused"),
    (1, "playing", "playing"),
    (2, "paused", "paused"),
    (4, "recording", "recording"),
];
const GFX_MODE: &[Entry] = &[
    (
        1,
        "add",
        "additive blending (subtractive if `gfx_a` is negative)",
    ),
    (
        2,
        "no-alpha",
        "ignore the alpha of the source in `gfx_blit()`",
    ),
    (4, "no-filter", "disable filtering in `gfx_blit()`"),
];
const TEXT_FLAGS: &[Entry] = &[
    (5, "center", "center horizontally and vertically"),
    (1, "center-x", "center horizontally"),
    (2, "right", "align to the right"),
    (4, "center-y", "center vertically"),
    (8, "bottom", "align to the bottom"),
    (256, "noclip", "don't clip the text to the rectangle"),
];
const WINDOW_FLAGS: &[Entry] = &[
    (1, "supported", "supported"),
    (2, "focused", "focused"),
    (4, "visible", "visible"),
];

/// Keys that are not a character. The names are the ones of the multi-character literals, e.g. `'left'`.
const NAMED_KEYS: &[(&str, &str)] = &[
    ("home", "Home"),
    ("end", "End"),
    ("up", "Up"),
    ("down", "Down"),
    ("left", "Left"),
    ("rght", "Right"),
    ("pgup", "Page Up"),
    ("pgdn", "Page Down"),
    ("ins", "Insert"),
    ("del", "Delete"),
    ("f1", "F1"),
    ("f2", "F2"),
    ("f3", "F3"),
    ("f4", "F4"),
    ("f5", "F5"),
    ("f6", "F6"),
    ("f7", "F7"),
    ("f8", "F8"),
    ("f9", "F9"),
    ("f10", "F10"),
    ("f11", "F11"),
    ("f12", "F12"),
];

impl Kind {
    fn of_variable(name: &str) -> Option<Self> {
        Some(match name {
            "mouse_cap" => Self::MouseCap,
            "play_state" => Self::PlayState,
            "gfx_mode" => Self::GfxMode,
            "gfx_clear" => Self::GfxClear,
            "ext_tail_size" => Self::TailSize,
            _ => return None,
        })
    }

    /// The flags, and what separates their labels. `None` if it's not a bitmask.
    /// Combinations are before the flags they contain.
    const fn flags(self) -> Option<(&'static [Entry], &'static str)> {
        match self {
            Self::MouseCap => Some((MOUSE_CAP, "+")),
            Self::PlayState => Some((PLAY_STATE, " ")),
            Self::GfxMode => Some((GFX_MODE, " ")),
            Self::TextFlags => Some((TEXT_FLAGS, " ")),
            Self::WindowInfo => Some((WINDOW_FLAGS, " ")),
            Self::GfxClear | Self::TailSize | Self::Key => None,
        }
    }
}

impl Meaning {
    const fn new(kind: Kind) -> Self {
        Self {
            kind,
            is_masked: false,
            is_mask: false,
        }
    }

    /// Meaning of the other operand of `&`
    fn mask(self) -> Option<Self> {
        self.masked().map(|meaning| Self {
            is_mask: true,
            ..meaning
        })
    }

    /// Meaning of a number that only has some of the bits, e.g. the result of `&`
    fn masked(self) -> Option<Self> {
        self.kind.flags().is_some().then_some(Self {
            is_masked: true,
            ..self
        })
    }

    /// Returns the label and the tooltip. `None` if a part of the number is not known.
    fn describe(self, value: f64) -> Option<(String, String)> {
        let special = match self.kind {
            Kind::GfxClear if value == -1.0 => Some(("no clear", "don't clear the framebuffer")),
            Kind::TailSize if value == -1.0 => {
                Some(("auto", "automatically detect when the output is silent"))
            }
            Kind::TailSize if value == -2.0 => Some((
                "no tail",
                "no tail, and no state that depends on previous samples",
            )),
            _ => None,
        };
        if let Some((label, tooltip)) = special {
            return Some((label.to_string(), tooltip.to_string()));
        }
        if value.fract() != 0.0 || !(0.0..=f64::from(u32::MAX)).contains(&value) {
            return None;
        }
        let value = value as u32;
        if self.kind == Kind::Key {
            return describe_key(value);
        }
        let (entries, separator) = self.kind.flags()?;
        let entries = entries
            .iter()
            .filter(|(bits, ..)| !self.is_masked || bits.is_power_of_two());
        let mut remaining = value;
        let mut labels = Vec::new();
        let mut descriptions = Vec::new();
        for (bits, label, description) in entries {
            let is_set = if *bits == 0 {
                value == 0
            } else {
                remaining & bits == *bits
            };
            if is_set {
                remaining &= !bits;
                labels.push(*label);
                descriptions.push(*description);
            }
        }
        (remaining == 0 && !labels.is_empty()).then(|| {
            let (separator, conjunction) = if self.is_mask {
                ("|", " or ")
            } else {
                (separator, ", ")
            };
            (labels.join(separator), descriptions.join(conjunction))
        })
    }
}

fn describe_key(value: u32) -> Option<(String, String)> {
    let same = |label: &str| Some((label.to_string(), label.to_string()));
    // Codes of the letters, starting from 1
    let letter = |index: u32| char::from_u32(index.checked_add(64)?);
    match value {
        8 => Some(("Backspace".into(), "Backspace, or Ctrl/Cmd+H".into())),
        9 => Some(("Tab".into(), "Tab, or Ctrl/Cmd+I".into())),
        13 => Some(("Enter".into(), "Enter, or Ctrl/Cmd+M".into())),
        1..=26 => {
            let letter = letter(value)?;
            Some((format!("Ctrl+{letter}"), format!("Ctrl/Cmd+{letter}")))
        }
        27 => Some(("Esc".into(), "Escape".into())),
        32 => same("Space"),
        33..=126 => same(&format!("'{}'", char::from_u32(value)?)),
        257..=282 => {
            let letter = letter(value.checked_sub(256)?)?;
            Some((
                format!("Ctrl+Alt+{letter}"),
                format!("Ctrl/Cmd+Alt+{letter}"),
            ))
        }
        321..=346 => same(&format!("Alt+{}", letter(value.checked_sub(320)?)?)),
        65536 => Some((
            "window info".into(),
            "information about the window: 1 if supported, 2 if focused, 4 if visible".into(),
        )),
        _ => {
            let (_, label) = NAMED_KEYS.iter().find(|(name, _)| {
                let code = name
                    .bytes()
                    .fold(0, |code, byte| (code << 8) | u32::from(byte));
                code == value
            })?;
            same(label)
        }
    }
}

/// `is_complete` is whether all the code is known. Otherwise, the code that is missing could write to any variable.
pub fn find(program: &Program, is_complete: bool) -> Vec<MagicNumber<'_>> {
    let mut finder = Finder {
        meanings: find_builtins(program),
        found: Vec::new(),
        repeated: HashSet::new(),
    };
    if is_complete {
        let variables = finder.find_variables(program);
        finder.meanings.extend(variables);
    }
    for (section, node) in nodes(program) {
        finder.visit(section, node);
    }
    let Finder {
        mut found,
        repeated,
        ..
    } = finder;
    found.retain(|number| !repeated.contains(&number.location.id()));
    found
}

fn nodes(program: &Program) -> impl Iterator<Item = (&Section, &LocatedAst)> {
    program.sections.values().flat_map(|section| {
        let roots = section.chunks.iter().filter_map(|chunk| chunk.ast.as_ref());
        roots
            .flat_map(AstWalk::new)
            .map(move |node| (section, node))
    })
}

/// Identifies a variable: the function it's local to, if any, and its name in lowercase
type VariableKey<'a> = (Option<Uuid>, &'a str);

/// Accesses of the global and local variables. The same one can be returned several times.
fn accesses(program: &Program) -> impl Iterator<Item = (VariableKey<'_>, &Info, &Origin)> {
    let top_level = program.scope.variables.values().flat_map(|variable| {
        variable.accesses.iter().map(|access| {
            let name = access.info.accessed_as.to_lower();
            ((None, name), &access.info, &access.origin)
        })
    });
    // Includes the functions that are never called
    let functions = program
        .sections
        .values()
        .flat_map(|section| &section.fun_defs);
    let in_functions = functions.flat_map(|fun| {
        fun.scope.accesses.iter().filter_map(|access| {
            let scope = match access.var_kind {
                VarKind::Global { .. } => None,
                VarKind::Local => Some(fun.uuid),
                _ => return None,
            };
            let name = access.info.accessed_as.to_lower();
            Some(((scope, name), &access.info, &access.origin))
        })
    });
    top_level.chain(in_functions)
}

/// Where the builtin variables are used
fn find_builtins(program: &Program) -> HashMap<LocationId, Meaning> {
    accesses(program)
        .filter_map(|((scope, name), info, _)| {
            let kind = Kind::of_variable(name).filter(|_| scope.is_none())?;
            // Not a slider that has the same name
            let builtin = program.scope.is_builtin(name, &program.metas);
            matches!(builtin, IsBuiltin::BuiltIn(_))
                .then(|| (info.location.id(), Meaning::new(kind)))
        })
        .collect()
}

struct Finder<'a> {
    /// Meaning of the variables, by the location of their name
    meanings: HashMap<LocationId, Meaning>,
    found: Vec<MagicNumber<'a>>,
    /// Masks that are compared with the same number, which is enough to explain both, e.g. `mouse_cap & 1 == 1`
    repeated: HashSet<LocationId>,
}

impl<'a> Finder<'a> {
    /// Finds where the variables that are only written with the same builtin are read, e.g. `key` if there is only
    /// `key = gfx_getchar()`. They can also be initialized to 0 or -1.
    fn find_variables(&self, program: &Program) -> HashMap<LocationId, Meaning> {
        let written: HashMap<_, _> = nodes(program)
            .filter_map(|(section, node)| match &node.ast {
                Ast::Assignment {
                    operator: AssignmentOperator::Assign,
                    lhs,
                    rhs,
                } if matches!(lhs.ast, Ast::Identifier { .. }) => {
                    Some((lhs.location.id(), self.meaning_of(section, rhs)?))
                }
                _ => None,
            })
            .collect();
        if written.is_empty() {
            return HashMap::new();
        }
        let mut variables: HashMap<VariableKey, Meaning> = HashMap::new();
        let mut excluded: HashSet<VariableKey> = HashSet::new();
        for (key, info, _) in accesses(program) {
            let value = match &info.kind {
                AccessKind::Read => continue,
                AccessKind::Write { value, .. } => Some(value),
                AccessKind::PassedByRef => None,
            };
            if let Some(meaning) = written.get(&info.location.id()) {
                let known = variables.entry(key).or_insert(*meaning);
                known.is_masked |= meaning.is_masked;
                if known.kind != meaning.kind {
                    excluded.insert(key);
                }
            } else if !matches!(value, Some(Value::Number(number)) if [0.0, -1.0].contains(number))
            {
                excluded.insert(key);
            }
        }
        accesses(program)
            // Otherwise, the same code can access several variables
            .filter(|(_, info, origin)| info.is_read() && origin.get_uuid().is_none())
            .filter(|(key, ..)| !excluded.contains(key))
            .filter_map(|(key, info, _)| Some((info.location.id(), *variables.get(&key)?)))
            .collect()
    }

    fn meaning_of(&self, section: &Section, expression: &LocatedAst) -> Option<Meaning> {
        match &expression.ast {
            Ast::Identifier { .. } => self.meanings.get(&expression.location.id()).copied(),
            Ast::Compound { expressions, .. } => self.meaning_of(section, expressions.last()?),
            // Returns the variable
            Ast::Assignment {
                operator: AssignmentOperator::Assign,
                lhs,
                rhs,
            } => self
                .meaning_of(section, lhs)
                .or_else(|| self.meaning_of(section, rhs)),
            Ast::AndOr {
                operator: AndOrOperator::And,
                lhs,
                rhs,
            } => self
                .meaning_of(section, lhs)
                .or_else(|| self.meaning_of(section, rhs))?
                .masked(),
            Ast::FunCall { params, .. } if is_call_to(section, expression, "gfx_getchar") => {
                let Some(param) = params.iter().flatten().next() else {
                    return Some(Meaning::new(Kind::Key));
                };
                let value = constants::evaluate(param, &|_| None)?;
                if value == 0.0 {
                    Some(Meaning::new(Kind::Key))
                } else if value == WINDOW_INFO {
                    Some(Meaning::new(Kind::WindowInfo))
                } else {
                    // Whether the key is down
                    None
                }
            }
            _ => None,
        }
    }

    fn visit(&mut self, section: &Section, node: &'a LocatedAst) {
        match &node.ast {
            Ast::Cmp {
                operator:
                    CmpOperator::Eq | CmpOperator::Ne | CmpOperator::ExactEq | CmpOperator::ExactNe,
                lhs,
                rhs,
            } => {
                for (operand, other) in [(lhs, rhs), (rhs, lhs)] {
                    if let Some(meaning) = self.meaning_of(section, operand) {
                        self.add(meaning, other);
                        self.repeated.extend(repeated_mask(operand, other));
                    }
                }
            }
            Ast::AndOr {
                operator: AndOrOperator::And,
                lhs,
                rhs,
            } => {
                for (operand, other) in [(lhs, rhs), (rhs, lhs)] {
                    let meaning = self.meaning_of(section, operand);
                    if let Some(meaning) = meaning.and_then(Meaning::mask) {
                        self.add(meaning, other);
                    }
                }
            }
            Ast::Assignment { operator, lhs, rhs } => {
                let Some(meaning) = self.meaning_of(section, lhs) else {
                    return;
                };
                let meaning = match operator {
                    // Read-only
                    _ if matches!(meaning.kind, Kind::MouseCap | Kind::PlayState) => None,
                    AssignmentOperator::Assign => Some(meaning),
                    AssignmentOperator::Add
                    | AssignmentOperator::Sub
                    | AssignmentOperator::Or
                    | AssignmentOperator::And
                    | AssignmentOperator::Xor => meaning.masked(),
                    _ => None,
                };
                if let Some(meaning) = meaning {
                    self.add(meaning, rhs);
                }
            }
            Ast::FunCall {
                params: Some(params),
                has_uncertain_params: false,
                ..
            } => {
                if is_call_to(section, node, "gfx_drawstr") {
                    if let Some(flags) = params.get(1) {
                        self.add(Meaning::new(Kind::TextFlags), flags);
                    }
                } else if is_call_to(section, node, "gfx_getchar")
                    && let Some(key) = params.first()
                {
                    self.add(Meaning::new(Kind::Key), key);
                }
            }
            _ => (),
        }
    }

    /// Adds the numbers that `expression` can return, or that it combines
    fn add(&mut self, meaning: Meaning, expression: &'a LocatedAst) {
        match &expression.ast {
            Ast::Number(_) | Ast::Unary { .. } => {
                let is_number = match &expression.ast {
                    Ast::Unary { operand, .. } => matches!(operand.ast, Ast::Number(_)),
                    _ => true,
                };
                let value = is_number
                    .then(|| constants::evaluate(expression, &|_| None))
                    .flatten();
                if let Some((label, tooltip)) = value.and_then(|value| meaning.describe(value)) {
                    self.found.push(MagicNumber {
                        location: &expression.location,
                        label,
                        tooltip,
                    });
                }
            }
            Ast::Compound { expressions, .. } => {
                if let Some(last) = expressions.last() {
                    self.add(meaning, last);
                }
            }
            Ast::If { yes, no, .. } => {
                for branch in [yes, no].into_iter().flatten() {
                    self.add(meaning, branch);
                }
            }
            Ast::Assignment {
                operator: AssignmentOperator::Assign,
                rhs,
                ..
            } => self.add(meaning, rhs),
            Ast::AndOr {
                operator: AndOrOperator::Or,
                lhs,
                rhs,
            }
            | Ast::Add { lhs, rhs } => {
                // Each number is only a part of the value
                if let Some(meaning) = meaning.masked() {
                    self.add(meaning, lhs);
                    self.add(meaning, rhs);
                }
            }
            _ => (),
        }
    }
}

/// Returns the location of the mask of `operand`, if it's the number that `operand` is compared with
fn repeated_mask(operand: &LocatedAst, compared_with: &LocatedAst) -> Option<LocationId> {
    let Ast::AndOr {
        operator: AndOrOperator::And,
        lhs,
        rhs,
    } = &without_parentheses(operand).ast
    else {
        return None;
    };
    let number = |expression: &LocatedAst| {
        matches!(expression.ast, Ast::Number(_))
            .then(|| constants::evaluate(expression, &|_| None))
            .flatten()
    };
    let value = number(without_parentheses(compared_with))?;
    [lhs, rhs]
        .into_iter()
        .map(|side| without_parentheses(side))
        .find(|side| number(side) == Some(value))
        .map(|mask| mask.location.id())
}

/// Returns the expression whose value is returned by `(a; b)`
fn without_parentheses(mut expression: &LocatedAst) -> &LocatedAst {
    while let Ast::Compound { expressions, .. } = &expression.ast
        && let Some(last) = expressions.last()
    {
        expression = last;
    }
    expression
}

/// Is it a call to this builtin, and not to a function of the effect that has the same name?
fn is_call_to(section: &Section, node: &LocatedAst, name: &str) -> bool {
    let Ast::FunCall { uuid, .. } = &node.ast else {
        return false;
    };
    section
        .uuid_to_fun_calls
        .get(uuid)
        .and_then(|call| call.fun.as_ref())
        .is_some_and(|fun| fun.is_builtin && fun.name.as_str().eq_ignore_ascii_case(name))
}
