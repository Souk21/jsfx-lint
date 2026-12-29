//! Finds which function was meant by the name of an unknown one

use std::rc::Rc;

use super::Fun;
use crate::BUILTIN_KEYWORDS;
use crate::section::Section;

/// Returns what to write instead of `called`, including the object it's called on. Only suggests functions that can be called
/// there: `section` contains the ones that are defined before the call.
pub fn find(
    called: &str,
    section: &Section,
    init_section: &Option<Section>,
    builtins: &[Rc<Fun>],
) -> Option<String> {
    let init_functions = init_section
        .iter()
        .flat_map(|init| init.fun_defs.iter().rev());
    let functions = section.fun_defs.iter().rev().chain(init_functions);
    let own = functions.filter_map(|fun| {
        let (object, name) = split_object(called, &fun.name)?;
        Some((object, name, fun.name.as_str()))
    });
    let builtins = builtins
        .iter()
        .filter(|fun| !fun.is_hidden)
        .map(|fun| fun.name.as_str());
    let keywords = BUILTIN_KEYWORDS.iter().map(|(name, _)| *name);
    let builtins = builtins.chain(keywords).map(|name| ("", called, name));
    // The first one wins if several ones are as close
    let (_, object, name) = own
        .chain(builtins)
        .filter_map(|(object, called, name)| {
            let distance = distance(called, name, max_distance(name))?;
            // Swapped letters are more likely than another one: `strcyp` is `strcpy`, not `strcmp`
            let has_other_letters = sorted_letters(called) != sorted_letters(name);
            Some(((distance, has_other_letters), object, name))
        })
        .min_by_key(|(score, ..)| *score)?;
    Some(format!("{object}{name}"))
}

/// Splits `called` before the part that could be `name`, which has the same number of dots.
/// e.g. `a.b.` and `set` if `name` has none
fn split_object<'a>(called: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let dots = name.matches('.').count();
    let start = called
        .rmatch_indices('.')
        .nth(dots)
        .map_or(0, |(dot, _)| dot + 1);
    called.split_at_checked(start)
}

fn sorted_letters(name: &str) -> Vec<u8> {
    let mut letters = name.to_ascii_lowercase().into_bytes();
    letters.sort_unstable();
    letters
}

/// Short names have too many similar ones
fn max_distance(name: &str) -> usize {
    match name.len() {
        0..=2 => 0,
        3..=5 => 1,
        _ => 2,
    }
}

/// Number of bytes to insert, remove, replace or swap with the next one, to go from `a` to `b`. Ignores the case. `None` if
/// it's more than `max`.
fn distance(a: &str, b: &str, max: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let mut before_previous: Vec<usize> = Vec::new();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut last_a = None;
    for (row, byte_a) in a.bytes().enumerate() {
        let mut current = vec![row + 1];
        let mut left = row + 1;
        let mut last_b = None;
        for (column, byte_b) in b.bytes().enumerate() {
            let at = |row: &[usize], idx: usize| row.get(idx).copied().unwrap_or(usize::MAX - 1);
            let is_same = byte_a.eq_ignore_ascii_case(&byte_b);
            let mut best = (at(&previous, column) + usize::from(!is_same))
                .min(at(&previous, column + 1) + 1)
                .min(left + 1);
            let is_swap = |last: Option<u8>, byte: u8| {
                last.is_some_and(|last| last.eq_ignore_ascii_case(&byte))
            };
            if is_swap(last_a, byte_b)
                && is_swap(last_b, byte_a)
                && let Some(column) = column.checked_sub(1)
            {
                best = best.min(at(&before_previous, column) + 1);
            }
            current.push(best);
            left = best;
            last_b = Some(byte_b);
        }
        before_previous = std::mem::replace(&mut previous, current);
        last_a = Some(byte_a);
    }
    previous.last().copied().filter(|distance| *distance <= max)
}

#[cfg(test)]
mod tests {
    use super::distance;

    #[test]
    fn distances() {
        for (a, b, expected) in [
            ("", "", 0),
            ("", "ab", 2),
            ("Foo", "fOO", 0),
            ("foo", "fo", 1),
            ("fo", "foo", 1),
            ("foo", "fao", 1),
            ("strcyp", "strcpy", 1),
            ("ba", "ab", 1),
            ("kitten", "sitting", 3),
        ] {
            assert_eq!(distance(a, b, 10), Some(expected), "{a} {b}");
        }
        assert_eq!(distance("kitten", "sitting", 2), None);
    }
}
