//! Shows what `<? ?>` blocks generate. These requests are not a part of the protocol, so clients have to support them.
//!
//! The preprocessor can take seconds, so this must not run on the main thread.

use std::ops::Range;
use std::time::Duration;

use lsp_types::request::Request;
use lsp_types::{Position, TextDocumentIdentifier, TextDocumentPositionParams};

use super::code::{find_position, split_sections};
use crate::file::{File, PreprocessorOutput};
use crate::preprocessor::{TIMEOUT, collect_preprocessor_ranges};

/// Responds with the output of the `<? ?>` block at the cursor, or `null` if there is none
pub enum ExpandBlock {}

impl Request for ExpandBlock {
    type Params = TextDocumentPositionParams;
    type Result = Option<String>;
    const METHOD: &'static str = "jsfx-lint/expandBlock";
}

/// Responds with the preprocessed document, or `null` if it has no `<? ?>` block
pub enum ExpandFile {}

impl Request for ExpandFile {
    type Params = TextDocumentIdentifier;
    type Result = Option<String>;
    const METHOD: &'static str = "jsfx-lint/expandFile";
}

pub fn expand_block(source: &str, position: Position) -> Result<Option<String>, String> {
    expand_block_with_timeout(source, position, TIMEOUT)
}

fn expand_block_with_timeout(
    source: &str,
    position: Position,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let Some((_, cursor)) = find_position(source, position) else {
        return Ok(None);
    };
    let blocks = collect_preprocessor_ranges(source);
    // The cursor can be between two blocks, in which case the one after it is used
    let is_at_cursor = |block: &&Range<usize>| block.start <= cursor && cursor <= block.end;
    let Some(block) = blocks.iter().rev().find(is_at_cursor) else {
        return Ok(None);
    };
    // Blocks can use the variables of the previous ones, so everything before it has to run too
    let run = |end: usize| {
        run_eel_pp(source.get(..end).unwrap_or_default(), timeout)
            .map_err(|error| locate_error(source, &blocks, timeout, error))
    };
    let before = run(block.start)?;
    let processed = run(block.end)?;
    let output = processed.strip_prefix(&before).unwrap_or_default();
    if output.is_empty() {
        return Ok(Some(String::new()));
    }
    // Shows where the code runs, and editors need it to highlight code
    let (_, sections) = split_sections(&before);
    let header = sections.last().and_then(|section| {
        let header = before.get(section.header_start..section.range.start)?;
        Some(format!("{}\n", header.trim_end()))
    });
    Ok(Some(header.unwrap_or_default() + output))
}

pub fn expand_file(source: &str) -> Result<Option<String>, String> {
    expand_file_with_timeout(source, TIMEOUT)
}

fn expand_file_with_timeout(source: &str, timeout: Duration) -> Result<Option<String>, String> {
    let blocks = collect_preprocessor_ranges(source);
    if blocks.is_empty() {
        return Ok(None);
    }
    run_eel_pp(source, timeout)
        .map(Some)
        .map_err(|error| locate_error(source, &blocks, timeout, error))
}

fn run_eel_pp(source: &str, timeout: Duration) -> Result<String, String> {
    let PreprocessorOutput { processed, errors } =
        File::run_eel_pp(source, timeout).map_err(|error| error.to_string())?;
    match errors.trim() {
        "" => Ok(processed),
        errors => Err(errors.to_string()),
    }
}

/// Adds the line of the first block that fails. The lines in the errors of `eel_pp` are wrong after a multiline block.
fn locate_error(source: &str, blocks: &[Range<usize>], timeout: Duration, error: String) -> String {
    let failing = blocks.iter().find_map(|block| {
        let error = run_eel_pp(source.get(..block.end)?, timeout).err()?;
        Some((block, error))
    });
    let Some((block, error)) = failing else {
        return error;
    };
    let before = source.get(..block.start).unwrap_or_default();
    let line = before.matches('\n').count() + 1;
    // "Error: 12: preprocessor: syntax error"
    let message = error
        .strip_prefix("Error: ")
        .and_then(|error| error.split_once(": "))
        .map_or(error.as_str(), |(_, message)| message);
    let message = message.strip_prefix("preprocessor: ").unwrap_or(message);
    format!("`<? ?>` block at line {line}: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` is the cursor
    fn expand(source: &str) -> Result<Option<String>, String> {
        let cursor = source.find('|').unwrap();
        let before = &source[..cursor];
        let line = before.matches('\n').count();
        let line_start = before.rfind('\n').map_or(0, |idx| idx + 1);
        let column = before[line_start..].encode_utf16().count();
        let position = super::super::position(line, column);
        let timeout = Duration::from_secs(1);
        expand_block_with_timeout(&source.replacen('|', "", 1), position, timeout)
    }

    #[track_caller]
    fn check(source: &str, expected: Option<&str>) {
        assert_eq!(expand(source).unwrap().as_deref(), expected, "{source}");
    }

    #[test]
    fn block() {
        check("desc:<? printf(\"|a\"); ?>", Some("a"));
        check(
            "desc:a\n@init\n/* é😀 */ <? x = 1; |printf(\"a;\\nb;\"); ?>\nc;",
            Some("@init\na;\nb;"),
        );
        check(
            "@gfx 10 20\r\n<?|printf(\"a;\"); ?>",
            Some("@gfx 10 20\na;"),
        );
    }

    #[test]
    fn cursor() {
        check("a |<? printf(\"b\"); ?> c", Some("b"));
        check("a <? printf(\"b\"); ?>| c", Some("b"));
        check("<? printf(\"a\"); ?>|<? printf(\"b\"); ?>", Some("b"));
        check("a| <? printf(\"b\"); ?> c", None);
        check("a <? printf(\"b\"); ?> |c", None);
        check("a|", None);
    }

    #[test]
    fn previous_blocks() {
        check(
            "<? x = 3; printf(\"@init\\n\"); ?>a;\n<? |printf(\"%d;\", x); ?>\n<? y(; ?>",
            Some("@init\n3;"),
        );
    }

    #[test]
    fn no_output() {
        check("@init\n<? |x = 1; ?>\na;", Some(""));
        check(
            "@init\n<? _suppress = 1; ?>a;<? |_suppress = 0; ?>",
            Some(""),
        );
        check("<? |printf(\"a\"); _suppress = 1; ?>b", Some("a"));
    }

    #[test]
    fn errors() {
        for source in [
            "a\n<?\n\n?>\n<?\n|x = (; ?>",
            "a\n<?\n\n?>\n<?\nx = (; ?>\n<? | ?>",
        ] {
            let error = expand(source).unwrap_err();
            assert!(
                error.starts_with("`<? ?>` block at line 5: syntax error"),
                "{error}"
            );
        }
        let error = expand("a\n<? while(1) (1;); | ?>").unwrap_err();
        assert!(
            error.contains("line 2") && error.contains("endless loop"),
            "{error}"
        );
    }

    #[test]
    fn file() {
        assert_eq!(expand_file("a\n"), Ok(None));
        assert_eq!(
            expand_file("a\n<? x = 1; ?>b\n<? printf(\"%d\", x); ?>\n"),
            Ok(Some("a\nb\n1\n".to_string()))
        );
        let error = expand_file("<? ?>\n<? x = (; ?>\n").unwrap_err();
        assert!(error.contains("line 2: syntax error"), "{error}");
        assert!(expand_file("<? ?>\n<? x = 1;").is_err());
    }
}
