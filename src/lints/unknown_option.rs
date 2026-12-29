use crate::{IssueKind, issue::IssueTracker, meta::Meta, options::find_option, program::Program};

pub fn lint(program: &Program, issues: &mut IssueTracker) {
    for meta in &program.metas {
        if let Meta::Option { name, location } = meta
            && find_option(name).is_none()
        {
            issues.add(
                IssueKind::UnknownOption,
                location,
                format!("Unknown option '{name}', it is ignored"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{IssueKind, file::File};

    fn unknown(source: &str) -> Vec<String> {
        let (_, issues) = File::lint_with_default_config(source);
        let issues = issues.into_issues().into_iter();
        issues
            .filter(|issue| issue.kind == IssueKind::UnknownOption)
            .map(|issue| {
                let range = issue.location.to_raw_range().range;
                source[range].to_string()
            })
            .collect()
    }

    #[test]
    fn known_options() {
        for options in [
            "gmem=a, maxmem=33554432, gfx_idle=1",
            " maxmem=1 no_meter gfx_idle prealloc=*",
            "GFX_HZ = 60;want_all_kb",
            "",
        ] {
            let source = format!("desc:a\noptions:{options}\n@init\n");
            assert!(unknown(&source).is_empty(), "{options}");
        }
    }

    #[test]
    fn unknown_options() {
        let source = "desc:a\r\noptions:/* é */ foo=bar, no_meter no_meters\r\n@init\n";
        assert_eq!(unknown(source), ["foo", "no_meters"]);
        // The name is only `a`
        assert_eq!(unknown("options:gmem=a b"), ["b"]);
    }
}
