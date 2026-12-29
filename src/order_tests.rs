//! Linting the same source must always give the same issues, otherwise diagnostics would flicker in an editor.

use indoc::indoc;

use crate::file::File;
use crate::issue::write_report;

/// Sections are deliberately not in the order of `SECTION_KINDS`, and some have several chunks
const SOURCE: &str = indoc! {"
    desc:order
    @gfx
    CASED = 1; unused = 1; g1 = 1;
    @sample
    cased = 2; unused = 2; s1 = 1;
    @block
    Cased = 3; unused = 3;
    @init
    i1 = 1;
    function f(a) local(A, l1) global(A, g) instance(A, i) local() global() instance() (a);
    @slider
    cAsed = 4; unused = 4; f(1);
    @init
    i2 = 1;
    @sample
    s2 = 1;
    @serialize
    caSed = 5; unused = 5;
    @gfx
    g2 = 1;
    @init
    i3 = 1;
    @sample
    s3 = 1;
"};

#[test]
fn same_report_every_time() {
    let report = || {
        let (_, issues) = File::lint_with_default_config(SOURCE);
        let mut output = Vec::new();
        write_report(&issues.into_issues(), &mut output).unwrap();
        String::from_utf8(output).unwrap()
    };
    let expected = report();
    assert!(expected.contains("originally declared as `cased`"));
    // Each `HashMap` has its own random order, even within a process
    for _ in 0..20 {
        assert_eq!(report(), expected);
    }
}

#[test]
fn sections_are_ordered_with_init_first() {
    let (program, _) = File::lint_with_default_config(SOURCE);
    let kinds: Vec<_> = program.sections.keys().copied().collect();
    assert_eq!(kinds, crate::SECTION_KINDS);
}

#[test]
fn chunks_stay_in_source_order() {
    let (program, _) = File::lint_with_default_config(SOURCE);
    let lines = |kind: &str| -> Vec<usize> {
        let chunks = &program.sections[kind].chunks;
        chunks.iter().map(|chunk| chunk.line_pos).collect()
    };
    assert_eq!(lines("init"), [7, 12, 20]);
    assert_eq!(lines("sample"), [3, 14, 22]);
    assert_eq!(lines("gfx"), [1, 18]);
}

#[test]
fn variables_are_in_order_of_first_access() {
    let (program, _) = File::lint_with_default_config(SOURCE);
    let names: Vec<_> = program
        .scope
        .variables
        .values()
        .map(|variable| variable.name.as_str())
        .collect();
    // @init, then @sample, @block, @slider, @serialize and @gfx
    assert_eq!(
        names,
        [
            "i1", "i2", "i3", "cased", "unused", "s1", "s2", "s3", "g1", "g2"
        ]
    );
}
