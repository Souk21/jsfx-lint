use crate::location::Location;
use crate::rcsubstring::RcSubString;
use crate::value::Value;
use crate::{
    IssueKind, Program, access,
    access::{Info, TopLevel},
    issue::IssueTracker,
    meta::Meta,
    variables::MaybeBoundToSlider,
};

/// Report out-of-range slider assignment
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for variable in program.scope.variables.values() {
        let MaybeBoundToSlider::Some(Meta::Slider {
            min,
            max,
            identifier,
            id,
            ..
        }) = crate::variables::is_bound_to_slider(&program.metas, variable.name.as_str())
        else {
            continue;
        };
        // Sliders can be reversed, e.g. `<1,0,1>`
        let (min, max) = (min.min(*max), min.max(*max));
        for access in &variable.accesses {
            let TopLevel {
                info:
                    Info {
                        kind: access::Kind::Write { value, .. },
                        location,
                        ..
                    },
                ..
            } = access
            else {
                continue;
            };
            let Value::Number(number) = value else {
                continue;
            };
            check_min(issues, identifier, id, location, *number, min);
            check_max(issues, identifier, id, location, *number, max);
        }
    }
}

fn check_max(
    issues: &mut IssueTracker,
    identifier: &Option<RcSubString>,
    id: &RcSubString,
    location: &Location,
    number: f64,
    max: f64,
) {
    if number <= max {
        return;
    }
    let text = identifier.as_ref().map_or_else(
        || format!("slider{id}"),
        |identifier| format!("{identifier} (slider{id})"),
    );
    issues.add(
        IssueKind::SliderOutOfRange,
        location,
        format!("Setting {text} to a value above its maximum (maximum is {max}, got {number})"),
    );
}

fn check_min(
    issues: &mut IssueTracker,
    identifier: &Option<RcSubString>,
    id: &RcSubString,
    location: &Location,
    number: f64,
    min: f64,
) {
    if number >= min {
        return;
    }
    let text = identifier.as_ref().map_or_else(
        || format!("slider{id}"),
        |identifier| format!("{identifier} (slider{id})"),
    );
    issues.add(
        IssueKind::SliderOutOfRange,
        location,
        format!("Setting {text} to a value below its minimum (minimum is {min}, got {number})"),
    );
}

#[cfg(test)]
mod tests {
    use crate::*;
    use indoc::indoc;
    #[test]
    fn slider_n_above_max() {
        let source = indoc! {"
            slider1:0<0,1,1>Slider1
            @init
            slider1 = 2;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderOutOfRange));
    }
    #[test]
    fn slider_n_below_min() {
        let source = indoc! {"
            slider1:0<0,1,1>Slider1
            @init
            slider1 = -2;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderOutOfRange));
    }
    #[test]
    fn slider_id_above_max() {
        let source = indoc! {"
            slider1:foo=0<0,1,1>Slider1
            @init
            foo = 2;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderOutOfRange));
    }
    #[test]
    fn slider_id_below_min() {
        let source = indoc! {"
            slider1:foo=0<0,1,1>Slider1
            @init
            foo = -2;
        "};
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::SliderOutOfRange));
    }

    #[test]
    fn reversed_slider() {
        for (value, expected) in [
            ("0.5", false),
            ("0", false),
            ("1", false),
            ("2", true),
            ("-1", true),
        ] {
            let source = format!("slider1:coucou=1.0<1,0,1> Hello\n@init\ncoucou = {value};\n");
            let (_, issues) = File::lint_with_default_config(&source);
            assert_eq!(
                issues.has(&IssueKind::SliderOutOfRange),
                expected,
                "{value}"
            );
        }
    }

    #[track_caller]
    fn assert_out_of_range(code: &str, expected: bool) {
        let source = format!("slider1:foo=0<0,1,1>Slider1\n@init\n{code}\n");
        let (_, issues) = File::lint_with_default_config(&source);
        assert_eq!(issues.has(&IssueKind::SliderOutOfRange), expected, "{code}");
    }

    #[test]
    fn value_modified_conditionally() {
        // `a` may still be 2 or 0
        assert_out_of_range("a = 2; foo = a;", true);
        assert_out_of_range("a = 0; b && (a = 2); foo = a;", false);
        assert_out_of_range("a = 0; b || (a = 2); foo = a;", false);
        assert_out_of_range("a = 0; loop(b, a = 2); foo = a;", false);
        assert_out_of_range("a = 0; while (b) (a = 2;); foo = a;", false);
        // The left side always runs, and values are known inside of the code that may not run
        assert_out_of_range("(a = 2) && b; foo = a;", true);
        assert_out_of_range("a = 2; b && (foo = a);", true);
        assert_out_of_range("while (a = 2; b); foo = a;", true);
    }

    #[test]
    fn value_modified_by_builtin() {
        assert_out_of_range("a = 2; atomic_set(a, 1); foo = a;", false);
        assert_out_of_range("a = 2; stack_pop(a); foo = a;", false);
        assert_out_of_range("a = 2; match(\"%4{a}d\", #s); foo = a;", false);
    }

    #[test]
    fn integer_operators_truncate() {
        // This would be 3 if operands were rounded
        assert_out_of_range("a = 1.7; a |= 1; foo = a;", false);
        assert_out_of_range("a = 1.7; a |= 2; foo = a;", true);
    }
}
