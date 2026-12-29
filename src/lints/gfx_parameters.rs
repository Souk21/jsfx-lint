use crate::location::{LineCol, Location};
use crate::{IssueKind, Program, issue::IssueTracker, section::strip_comment};

/// Warn if @gfx parameters are not number (warning about param count is done somewhere else)
pub fn lint(program: &Program, issues: &mut IssueTracker) {
    let Some(section) = program.sections.get("gfx") else {
        // No @gfx section
        return;
    };
    for chunk in &section.chunks {
        let Some(params) = &chunk.params else {
            continue;
        };
        // Only spaces separate params, but whitespaces (e.g. tabs) before a number are ignored
        let splits = strip_comment(params)
            .split(' ')
            .map(str::trim)
            .filter(|s| !s.is_empty());
        for split in splits {
            let parsed = split.parse::<u64>();
            if parsed.is_err() {
                let location = Location {
                    file: chunk.file.clone(),
                    section: Some(section.kind),
                    line_col: LineCol {
                        start_line: chunk.line_pos,
                        start_column: 1,
                        end_line: chunk.line_pos,
                        end_column: "@gfx".len() + 1,
                    },
                };
                let text = if split.contains('\t') {
                    String::from("@gfx parameters must be separated by spaces, not tabs")
                } else {
                    format!("Expected a number for gfx parameter, found: {split}")
                };
                issues.add(IssueKind::WrongSectionParam, &location, text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    #[test]
    fn gfx_too_many_params() {
        let source = "@gfx 10 20 30";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn gfx_too_few_params() {
        let source = "@gfx 10";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn gfx_non_int_params() {
        let source = "@gfx 10.3 20";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn gfx_without_param() {
        let source = "@gfx";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn gfx_correct() {
        let source = "@gfx 10 20";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn init_with_params() {
        let source = "@init 10";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(issues.has(&IssueKind::WrongSectionParam));
    }
    #[test]
    fn gfx_comment() {
        let source = "@gfx //----------------------------------------------------------------";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::WrongSectionParam));
    }
    #[test]
    fn gfx_comment_after_params() {
        let source = "@gfx 1053 142 // request horizontal/vertical heights (0 means dont care)";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::WrongSectionParam));
    }

    #[test]
    fn tab_after_section_name() {
        for source in [
            "@init\t",
            "@init\t// comment",
            "@gfx\t",
            "@gfx\t10 20",
            "@gfx 10 \t20\t// comment",
        ] {
            // Not only on the first line
            for source in [String::from(source), format!("desc:a\n{source}\nx = 1;")] {
                let (program, issues) = File::lint_with_default_config(&source);
                assert_eq!(program.sections.len(), 1, "{source:?}");
                assert!(!issues.has(&IssueKind::UnknownSection), "{source:?}");
                assert!(!issues.has(&IssueKind::WrongSectionParam), "{source:?}");
            }
        }
    }

    #[test]
    fn section_name_with_suffix() {
        for source in ["@initfoo\nx = 1;", "desc:a\n@initfoo\nx = 1;"] {
            let (program, issues) = File::lint_with_default_config(source);
            assert!(program.sections.is_empty());
            assert!(issues.has(&IssueKind::UnknownSection));
        }
    }

    #[test]
    fn gfx_params_separated_by_tab() {
        // The official implementation ignores the second one
        let (_, issues) = File::lint_with_default_config("@gfx 10\t20");
        assert_eq!(issues.count(&IssueKind::WrongSectionParam), 1);
    }

    #[test]
    fn init_comment() {
        let source = "@init  //comment";
        let (_, issues) = File::lint_with_default_config(source);
        assert!(!issues.has(&IssueKind::WrongSectionParam));
    }
}
