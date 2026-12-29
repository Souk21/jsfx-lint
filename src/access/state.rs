//! Values of the variables, at the point of the code that is being analyzed

use std::collections::HashMap;
use std::rc::Rc;

use crate::names::{Namespace, RelativeName};
use crate::value::Value;

/// Identifies a variable, in the function that contains the code
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// Local, or parameter that is not a namespace. Index in `Declarations::declared`.
    Own(usize),
    Relative {
        namespace: Namespace,
        /// Lowercase
        name: Rc<str>,
        is_string: bool,
    },
}

impl From<&RelativeName> for Key {
    fn from(relative: &RelativeName) -> Self {
        Self::Relative {
            namespace: relative.namespace,
            name: Rc::from(relative.name.to_ascii_lowercase()),
            is_string: relative.is_string,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Known {
    pub value: Value,
    /// Whether nothing else can change it: other effects, REAPER, or the same variable accessed with another name.
    /// Conditions are only considered to be always true or false if their value is certain.
    pub is_certain: bool,
}

impl Known {
    pub const UNKNOWN: Self = Self::uncertain(Value::Unknown);

    pub const fn uncertain(value: Value) -> Self {
        Self {
            value,
            is_certain: false,
        }
    }

    pub const fn certain_number(&self) -> Option<f64> {
        match self {
            Self {
                value: Value::Number(number),
                is_certain: true,
            } => Some(*number),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct Entry {
    known: Known,
    /// Position of the write, among all of them
    order: usize,
}

/// Start of some code that may not run, or that may run several times. Must be given back to `State::rollback`.
#[must_use]
pub struct Branch {
    changes: usize,
    /// The one of the branch that contains this one
    parent_start: Option<usize>,
}

/// Only contains the variables that were written
#[derive(Debug, Default)]
pub struct State {
    entries: HashMap<Key, Entry>,
    /// Previous values of the variables modified since the start of the outermost branch
    changes: Vec<(Key, Option<Entry>)>,
    writes: usize,
    /// Value of `writes` at the start of the current branch
    branch_start: Option<usize>,
}

impl State {
    pub fn get(&self, key: &Key) -> Option<&Known> {
        self.entries.get(key).map(|entry| &entry.known)
    }

    pub fn set(&mut self, key: Key, known: Known) {
        let order = self.writes;
        self.writes += 1;
        let entry = Entry { known, order };
        let Some(branch_start) = self.branch_start else {
            self.entries.insert(key, entry);
            return;
        };
        let previous = self.entries.insert(key.clone(), entry);
        // If it was already modified in this branch, the value to restore is known
        if previous
            .as_ref()
            .is_none_or(|previous| previous.order < branch_start)
        {
            self.changes.push((key, previous));
        }
    }

    pub fn forget(&mut self, keys: Vec<Key>) {
        for key in keys {
            self.set(key, Known::UNKNOWN);
        }
    }

    /// To call when anything could have been modified
    pub fn make_uncertain(&mut self) {
        let certain = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.known.is_certain);
        let mut certain: Vec<_> = certain
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        certain.sort_unstable_by_key(|(_, entry)| entry.order);
        for (key, entry) in certain {
            self.set(key, Known::uncertain(entry.known.value));
        }
    }

    /// Number of writes so far, to know if some code modifies anything
    pub const fn writes(&self) -> usize {
        self.writes
    }

    pub const fn start_branch(&mut self) -> Branch {
        Branch {
            changes: self.changes.len(),
            parent_start: self.branch_start.replace(self.writes),
        }
    }

    /// Restores the values from before the branch. Returns the variables it modified.
    pub fn rollback(&mut self, branch: Branch) -> Vec<Key> {
        let mut keys = Vec::new();
        while self.changes.len() > branch.changes {
            let Some((key, previous)) = self.changes.pop() else {
                break;
            };
            match previous {
                Some(previous) => self.entries.insert(key.clone(), previous),
                None => self.entries.remove(&key),
            };
            keys.push(key);
        }
        self.branch_start = branch.parent_start;
        keys
    }

    /// The written variables with their last value, in the order of the last writes
    pub fn into_last_writes(self) -> Vec<(Key, Value)> {
        let mut entries: Vec<_> = self.entries.into_iter().collect();
        entries.sort_unstable_by_key(|(_, entry)| entry.order);
        entries
            .into_iter()
            .map(|(key, entry)| (key, entry.known.value))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(state: &State, key: usize) -> Option<f64> {
        state.get(&Key::Own(key)).and_then(Known::certain_number)
    }

    fn set(state: &mut State, key: usize, value: f64) {
        let known = Known {
            value: Value::Number(value),
            is_certain: true,
        };
        state.set(Key::Own(key), known);
    }

    #[test]
    fn nested_branches() {
        let mut state = State::default();
        set(&mut state, 0, 1.0);
        let outer = state.start_branch();
        set(&mut state, 0, 2.0);
        set(&mut state, 0, 3.0);
        let inner = state.start_branch();
        set(&mut state, 0, 4.0);
        set(&mut state, 1, 4.0);
        assert_eq!(state.rollback(inner).len(), 2);
        assert_eq!(number(&state, 0), Some(3.0));
        assert_eq!(number(&state, 1), None);
        set(&mut state, 1, 5.0);
        assert_eq!(state.rollback(outer).len(), 2);
        assert_eq!(number(&state, 0), Some(1.0));
        assert!(state.get(&Key::Own(1)).is_none());
    }

    #[test]
    fn last_writes() {
        let mut state = State::default();
        set(&mut state, 0, 1.0);
        set(&mut state, 1, 2.0);
        set(&mut state, 0, 3.0);
        let keys: Vec<_> = state.into_last_writes().into_iter().map(|w| w.0).collect();
        assert_eq!(keys, [Key::Own(1), Key::Own(0)]);
    }
}
