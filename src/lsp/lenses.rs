//! Shows the number of references above each function. The editor asks for the functions first, then for the references of
//! the ones that are visible, as finding them can be slow.

use lsp_types::{
    CodeLens, Command, Location, TextDocumentIdentifier, TextDocumentPositionParams, Url,
};
use serde_json::json;

use super::symbol::Document;

/// Shows locations in the editor. Not in the protocol, so clients have to implement it.
const SHOW_REFERENCES: &str = "jsfx-lint.showReferences";

/// Returns a lens without its text for each function. Its data is the position of the function.
pub fn find(document: &Document, uri: &Url) -> Vec<CodeLens> {
    let functions = document.codes.iter().flat_map(|code| &code.functions);
    functions
        .filter_map(|function| {
            let range = document.place_of(None, function.name.as_ref()?).range;
            let target = TextDocumentPositionParams::new(
                TextDocumentIdentifier::new(uri.clone()),
                range.start,
            );
            Some(CodeLens {
                range,
                command: None,
                data: serde_json::to_value(target).ok(),
            })
        })
        .collect()
}

/// Text of a lens, which shows the references when it's clicked if the client supports it
pub fn command(
    target: &TextDocumentPositionParams,
    references: &[Location],
    can_show: bool,
) -> Command {
    let count = references.len();
    let plural = if count == 1 { "" } else { "s" };
    let title = format!("{count} reference{plural}");
    if can_show && count > 0 {
        let arguments = vec![
            json!(target.text_document.uri),
            json!(target.position),
            json!(references),
        ];
        Command::new(title, SHOW_REFERENCES.to_string(), Some(arguments))
    } else {
        // Only a text
        Command::new(title, String::new(), None)
    }
}
