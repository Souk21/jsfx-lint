use crate::issue_kind_to_string;
use crate::rcsubstring::floor_char_boundary;
use crate::{IssueKind, Severity, get_default_config, location::Location};
use colored::{ColoredString, Colorize};
use std::io::Write;
use std::{collections::HashMap, io::BufWriter};

pub struct Issue {
    pub location: Location,
    pub text: String,
    pub kind: IssueKind,
    pub severity: Severity,
}

pub struct IssueTracker {
    issues: Vec<Issue>,
    config: HashMap<IssueKind, Severity>,
}

impl IssueTracker {
    /// Issue kinds that are not in `config` use their default severity
    pub fn new_with_config(config: HashMap<IssueKind, Severity>) -> Self {
        let mut merged = get_default_config();
        merged.extend(config);
        Self {
            issues: Vec::new(),
            config: merged,
        }
    }

    pub fn new() -> Self {
        Self {
            issues: Vec::new(),
            config: get_default_config(),
        }
    }

    pub fn has(&self, kind: &IssueKind) -> bool {
        self.issues.iter().any(|issue| issue.kind == *kind)
    }

    pub fn count(&self, kind: &IssueKind) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.kind == *kind)
            .count()
    }

    /// Add an issue. `location` can be a `&Location` or an `Option<&Location>`.
    /// Only builtins have no location, and they are not linted, so `None` is not expected.
    pub fn add<'a>(
        &mut self,
        issue_kind: IssueKind,
        location: impl Into<Option<&'a Location>>,
        text: String,
    ) {
        let Some(location) = location.into() else {
            unexpected!("Issue without location: {text}");
            return;
        };
        let severity = self.config.get(&issue_kind).cloned().unwrap_or_else(|| {
            unexpected!("{issue_kind:?} has no default severity");
            Severity::Warning
        });
        self.issues.push(Issue {
            location: location.clone(),
            severity,
            text,
            kind: issue_kind,
        });
    }

    pub fn sort(&mut self) {
        self.issues.sort_by(|a, b| {
            if a.severity != b.severity {
                return a.severity.cmp(&b.severity);
            }
            a.location.compare(&b.location)
        });
    }

    pub fn report(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.write_report(&mut BufWriter::new(std::io::stdout()))
    }

    pub fn write_report(
        &mut self,
        writer: &mut impl Write,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.sort();
        for Issue {
            location,
            text,
            severity,
            kind,
        } in &self.issues
        {
            let (color_fn, severity_str): (fn(&str) -> ColoredString, _) = match severity {
                Severity::Warning => (|s| s.yellow(), "warning"),
                Severity::Error => (|s| s.red(), "error"),
                Severity::Style => (|s| s.blue(), "style"),
                Severity::Silent => continue,
            };

            let printable = location.to_printable()?;
            if printable.in_preprocessor && severity != &Severity::Error {
                // Skip preprocessor style issues and warnings
                continue;
            }

            write!(writer, "{}: ", color_fn(severity_str).bold())?;
            writeln!(writer, "{}", text.bold())?;
            let line_idx = if printable.in_preprocessor {
                String::new()
            } else {
                // Lines are displayed 1-based
                (printable.shown_line_col.start_line + 1).to_string()
            };
            let line_col = &printable.shown_line_col;
            let left_padding_size = line_idx.len() + 1;
            let left_padding = " ".repeat(left_padding_size);
            let arrow_padding = " ".repeat(left_padding_size.saturating_sub(1));
            let point_at = line_col.start_column;
            let mut pointer_padding = " ".repeat(point_at.saturating_sub(1));
            let pointer_end = line_col.end_column;
            // At least 1, for issues at the end of the source
            let mut pointer_len = pointer_end.saturating_sub(point_at).max(1);
            let arrow = "-->".blue().bold();
            writeln!(
                writer,
                "{arrow_padding}{arrow} {} ({})",
                printable.location_text,
                issue_kind_to_string(kind).italic()
            )?;
            let mut line = printable.line;
            let max_len = 120;
            if line.len() > max_len {
                let start = line_col.start_column.saturating_sub(max_len / 2);
                let start = floor_char_boundary(line, start);
                let end = line_col.start_column.saturating_add(max_len / 2);
                let end = floor_char_boundary(line, end).max(start);
                line = line.get(start..end).unwrap_or_default();
                pointer_padding = " ".repeat(point_at.saturating_sub(1 + start));
                let pointer_end = line_col.end_column.clamp(start, end);
                pointer_len = pointer_end.saturating_sub(point_at);
            }
            let pointer = color_fn(&"^".repeat(pointer_len)).bold();
            let separator = "|".blue().bold();
            writeln!(writer, "{left_padding}{separator}")?;
            writeln!(writer, "{line_idx} {separator} {line}")?;
            writeln!(
                writer,
                "{left_padding}{separator} {pointer_padding}{pointer}"
            )?;
            // New line for readability
            writeln!(writer)?;
        }
        Ok(())
    }
}

impl Default for IssueTracker {
    fn default() -> Self {
        Self::new()
    }
}
