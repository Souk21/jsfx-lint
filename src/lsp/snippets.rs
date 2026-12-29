//! Snippets of `data/snippets.toml`

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, Documentation, InsertTextFormat,
    InsertTextMode, MarkupContent, MarkupKind, Range, TextEdit,
};
use regex::Regex;

use crate::SNIPPETS;
use crate::static_regex::static_regex;

pub struct Snippet {
    pub name: &'static str,
    description: &'static str,
    body: &'static str,
    /// Empty if it's suggested in all the sections
    contexts: &'static [&'static str],
}

pub struct Snippets {
    snippets: Vec<Snippet>,
    placeholder: Regex,
}

impl Snippets {
    pub fn new() -> Self {
        let snippets = SNIPPETS
            .iter()
            .map(|&(name, description, body, contexts)| Snippet {
                name,
                description,
                body,
                contexts,
            })
            .collect();
        Self {
            snippets,
            placeholder: static_regex(r"\$\{\d+:([^}]*)\}|\$\d+"),
        }
    }

    /// Snippets for the code of a section, or of any section if it's `None`
    pub fn in_code(&self, section: Option<&str>) -> impl Iterator<Item = &Snippet> {
        self.snippets.iter().filter(move |snippet| {
            let contexts = snippet.contexts;
            match section {
                _ if contexts.is_empty() => true,
                Some(section) => contexts.contains(&section),
                None => !contexts.contains(&"metadata"),
            }
        })
    }

    /// Snippets for the lines before the first section. `next_id` is `None` if no slider can be added.
    pub fn in_metas(&self, next_id: Option<usize>) -> impl Iterator<Item = &Snippet> {
        self.snippets.iter().filter(move |snippet| {
            snippet.contexts.contains(&"metadata")
                && (next_id.is_some() || !snippet.body.contains("{next_id}"))
        })
    }

    pub fn item(
        &self,
        snippet: &Snippet,
        range: Range,
        sort_text: String,
        next_id: Option<usize>,
    ) -> CompletionItem {
        let body = match next_id {
            Some(id) => snippet.body.replace("{next_id}", &id.to_string()),
            None => snippet.body.to_string(),
        };
        CompletionItem {
            label: snippet.name.to_string(),
            kind: Some(CompletionItemKind::SNIPPET),
            detail: Some(snippet.description.to_string()),
            documentation: Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("```jsfx\n{}\n```", self.preview(&body)),
            })),
            sort_text: Some(sort_text),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            insert_text_mode: Some(InsertTextMode::ADJUST_INDENTATION),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, body))),
            ..Default::default()
        }
    }

    /// Replaces the parts to fill in with their default value
    fn preview(&self, body: &str) -> String {
        self.placeholder.replace_all(body, "$1").into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::Snippets;
    use crate::IssueKind;
    use crate::file::File;

    #[test]
    fn snippets_are_valid() {
        let snippets = Snippets::new();
        for snippet in &snippets.snippets {
            // Empty blocks are errors
            let body = snippet
                .body
                .replace("$0", "x += 1;")
                .replace("$2", "x += 1;")
                .replace("{next_id}", "1");
            let text = snippets.preview(&body);
            assert!(!text.contains('$'), "{text}");
            let source = match snippet.contexts.first() {
                Some(&"metadata") => format!("desc:x\n{text}\n"),
                section => {
                    let section = section.unwrap_or(&"init");
                    format!("desc:x\nslider1:/dir:none:File\n@{section}\n{text}\n")
                }
            };
            let (_, issues) = File::lint_with_default_config(&source);
            for kind in [
                IssueKind::ParseError,
                IssueKind::SliderParser,
                IssueKind::SliderLabels,
                IssueKind::SliderOutOfRange,
                IssueKind::UnknownFunction,
                IssueKind::ParamCount,
                IssueKind::WrongContext,
            ] {
                assert!(!issues.has(&kind), "{kind:?} in {source}");
            }
        }
    }
}
