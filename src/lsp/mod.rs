//! Language server, over stdin and stdout. It publishes diagnostics, completes code, describes, finds and highlights symbols,
//! and shows the value of constant variables.
//!
//! The main thread receives messages, and forwards document changes to a worker thread, which does the linting.
//! A `Program` can't be sent between threads (it uses `Rc`), so it never leaves the worker.
//! Linting can take seconds, so requests are answered by the main thread, from the text and the symbols that the worker found
//! in the other files of the program. Hover also shows the values that the worker found, if the text hasn't changed since. Inlay hints need the `Program`, so the worker answers these requests, once the document is linted.

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Notification as _,
};
use lsp_types::request::{
    Completion, DocumentSymbolRequest, GotoDefinition, HoverRequest, InlayHintRequest, References,
    Request as _, ResolveCompletionItem, SemanticTokensFullRequest,
};
use lsp_types::{
    CompletionItem, CompletionOptions, CompletionParams, DidChangeTextDocumentParams,
    DidCloseTextDocumentParams, DidOpenTextDocumentParams, DocumentSymbol, DocumentSymbolParams,
    GotoDefinitionParams, Hover, HoverParams, InlayHintParams, Location, OneOf, Position, Range,
    ReferenceParams, SemanticTokens, SemanticTokensFullOptions, SemanticTokensOptions,
    SemanticTokensParams, ServerCapabilities, TextDocumentIdentifier, TextDocumentPositionParams,
    TextDocumentSyncKind, Url,
};

use crate::file::{File, FindImportRealPathResult};
use crate::{IssueKind, Severity, config, get_default_config};
use completion::Completer;
use expand::{ExpandBlock, ExpandFile};
use inlay_hints::ConstantValues;
use program_symbols::{Linked, ProgramSymbols, Programs, importers_of};
use symbol::{Builtins, Document, Place};
use worker::{Event, Worker};

mod code;
pub(crate) mod completion;
pub(crate) mod definition;
mod expand;
pub(crate) mod hover;
pub(crate) mod inlay_hints;
pub(crate) mod outline;
pub(crate) mod program_symbols;
pub(crate) mod references;
pub(crate) mod semantic_tokens;
pub(crate) mod symbol;
#[cfg(test)]
mod tests;
mod worker;

/// Symbols of the program of each open document (with its imports), the last time it was linted
type LintedPrograms = Arc<Mutex<Programs>>;

/// Constants of each open document, the last time it was linted (or the ones that import it)
type LintedConstants = Arc<Mutex<HashMap<Url, Constants>>>;

struct Constants {
    /// The one that was linted. Positions are wrong in any other text.
    text: String,
    values: ConstantValues,
}

/// Runs the server until the client disconnects. Nothing else can write to stdout, so errors are logged to stderr.
pub fn run_stdio() -> Result<(), Box<dyn Error>> {
    let config = config::load().unwrap_or_else(|error| {
        eprintln!("Using the default config: {error}");
        get_default_config()
    });
    let (connection, io_threads) = Connection::stdio();
    run(connection, config)?;
    io_threads.join()?;
    Ok(())
}

fn run(connection: Connection, config: HashMap<IssueKind, Severity>) -> Result<(), Box<dyn Error>> {
    let capabilities = ServerCapabilities {
        // Clients send the entire text on each change
        text_document_sync: Some(TextDocumentSyncKind::FULL.into()),
        completion_provider: Some(CompletionOptions {
            // Clients already ask for completion when a word is typed
            trigger_characters: Some([".", "#", "@"].map(String::from).to_vec()),
            resolve_provider: Some(true),
            ..Default::default()
        }),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        hover_provider: Some(true.into()),
        document_symbol_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        semantic_tokens_provider: Some(
            SemanticTokensOptions {
                legend: semantic_tokens::legend(),
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    };
    let params = connection.initialize(serde_json::to_value(capabilities)?)?;
    let has_snippets = params
        .pointer("/capabilities/textDocument/completion/completionItem/snippetSupport")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    let (events, received_events) = mpsc::channel();
    let programs = LintedPrograms::default();
    let constants = LintedConstants::default();
    let worker = Worker::new(
        config,
        connection.sender.clone(),
        programs.clone(),
        constants.clone(),
    );
    let worker = thread::spawn(move || worker.run(&received_events));
    // Drops `events` when it returns, which stops the worker
    let completer = Completer::new(has_snippets);
    let builtins = Builtins::new();
    let result = handle_messages(
        &connection,
        events,
        &programs,
        &constants,
        &completer,
        &builtins,
    );
    worker.join().map_err(|_| "the worker thread panicked")?;
    result
}

fn handle_messages(
    connection: &Connection,
    events: Sender<Event>,
    programs: &LintedPrograms,
    constants: &LintedConstants,
    completer: &Completer,
    builtins: &Builtins,
) -> Result<(), Box<dyn Error>> {
    // Text of the open documents
    let mut documents = HashMap::new();
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    return Ok(());
                }
                if matches!(
                    request.method.as_str(),
                    ExpandBlock::METHOD | ExpandFile::METHOD
                ) {
                    expand(request, &documents, connection.sender.clone());
                    continue;
                }
                if request.method == InlayHintRequest::METHOD {
                    match serde_json::from_value(request.params) {
                        Ok(InlayHintParams {
                            text_document,
                            range,
                            ..
                        }) => events.send(Event::InlayHints {
                            id: request.id,
                            uri: text_document.uri,
                            range,
                        })?,
                        Err(error) => {
                            let code = ErrorCode::InvalidParams as i32;
                            let response = Response::new_err(request.id, code, error.to_string());
                            connection.sender.send(response.into())?;
                        }
                    }
                    continue;
                }
                let response = match request.method.as_str() {
                    Completion::METHOD => respond::<Completion>(request, |params| {
                        Some(complete(params, completer, &documents, programs).into())
                    }),
                    ResolveCompletionItem::METHOD => {
                        respond::<ResolveCompletionItem>(request, completion::resolve)
                    }
                    GotoDefinition::METHOD => respond::<GotoDefinition>(request, |params| {
                        Some(go_to_definition(params, builtins, &documents, programs).into())
                    }),
                    References::METHOD => respond::<References>(request, |params| {
                        Some(find_references(params, builtins, &documents, programs))
                    }),
                    HoverRequest::METHOD => respond::<HoverRequest>(request, |params| {
                        hover(params, builtins, &documents, programs, constants)
                    }),
                    DocumentSymbolRequest::METHOD => {
                        respond::<DocumentSymbolRequest>(request, |params| {
                            Some(outline(&params, builtins, &documents).into())
                        })
                    }
                    SemanticTokensFullRequest::METHOD => {
                        respond::<SemanticTokensFullRequest>(request, |params| {
                            Some(highlight(&params, builtins, &documents, programs).into())
                        })
                    }
                    _ => Response::new_err(
                        request.id,
                        ErrorCode::MethodNotFound as i32,
                        format!("Unsupported request: {}", request.method),
                    ),
                };
                connection.sender.send(response.into())?;
            }
            Message::Notification(notification) => match to_event(notification) {
                Ok(Some(event)) => {
                    match &event {
                        Event::Changed { uri, text, .. } => {
                            documents.insert(uri.clone(), text.clone());
                        }
                        Event::Closed { uri } => {
                            documents.remove(uri);
                        }
                        Event::InlayHints { .. } => {}
                    }
                    events.send(event)?;
                }
                Ok(None) => {}
                Err(error) => eprintln!("Invalid notification: {error}"),
            },
            // The server doesn't send requests
            Message::Response(_) => {}
        }
    }
    Ok(())
}

/// Parses the parameters of a request, and responds with what `handle` returns
fn respond<R: lsp_types::request::Request>(
    request: Request,
    handle: impl FnOnce(R::Params) -> R::Result,
) -> Response {
    match serde_json::from_value(request.params) {
        Ok(params) => Response::new_ok(request.id, handle(params)),
        Err(error) => {
            let code = ErrorCode::InvalidParams as i32;
            Response::new_err(request.id, code, error.to_string())
        }
    }
}

/// Responds from another thread, as the preprocessor can take seconds
fn expand(
    request: Request,
    documents: &HashMap<Url, String>,
    client: crossbeam_channel::Sender<Message>,
) {
    let Request { id, method, params } = request;
    let params = if method == ExpandBlock::METHOD {
        serde_json::from_value(params).map(|params: TextDocumentPositionParams| {
            (params.text_document.uri, Some(params.position))
        })
    } else {
        serde_json::from_value(params).map(|params: TextDocumentIdentifier| (params.uri, None))
    };
    let (uri, position) = match params {
        Ok(params) => params,
        Err(error) => {
            let code = ErrorCode::InvalidParams as i32;
            let _ = client.send(Response::new_err(id, code, error.to_string()).into());
            return;
        }
    };
    let text = documents.get(&uri).cloned().unwrap_or_default();
    thread::spawn(move || {
        let expanded = match position {
            Some(position) => expand::expand_block(&text, position),
            None => expand::expand_file(&text),
        };
        let response = match expanded {
            Ok(expanded) => Response::new_ok(id, expanded),
            Err(error) => Response::new_err(id, ErrorCode::RequestFailed as i32, error),
        };
        // This fails if the client disconnected
        let _ = client.send(response.into());
    });
}

/// A program that contains a document
struct Context {
    /// `None` if the document isn't linted yet
    program: Option<Arc<ProgramSymbols>>,
    /// Canonical path of the document, if the program is the one of another document that imports it
    import: Option<PathBuf>,
}

impl Context {
    fn linked(&self) -> Linked<'_> {
        let linked = self.program.as_ref().and_then(|program| {
            self.import.as_ref().map_or_else(
                || Some(program.linked_to_entry()),
                |path| program.linked_to_import(path),
            )
        });
        linked.unwrap_or_default()
    }
}

/// Returns the programs of all the open documents that import this one, or else its own one. There is always at least one.
fn contexts_of(uri: &Url, programs: &LintedPrograms) -> Vec<Context> {
    let path = file_path(uri).map(|path| File::canonical_path(&path));
    let programs = programs.lock().unwrap_or_else(PoisonError::into_inner);
    let importers = path
        .as_ref()
        .map_or_else(Vec::new, |path| importers_of(uri, path, &programs));
    if importers.is_empty() {
        return vec![Context {
            program: programs.get(uri).cloned(),
            import: None,
        }];
    }
    importers
        .into_iter()
        .map(|(_, program)| Context {
            program: Some(program.clone()),
            import: path.clone(),
        })
        .collect()
}

/// Same as `contexts_of`, for the requests that can only use one program
fn first_context_of(uri: &Url, programs: &LintedPrograms) -> Context {
    contexts_of(uri, programs)
        .into_iter()
        .next()
        .unwrap_or(Context {
            program: None,
            import: None,
        })
}

/// Finds places in all the programs that contain the document
fn find_in_contexts(
    uri: &Url,
    text: &str,
    builtins: &Builtins,
    programs: &LintedPrograms,
    find: impl Fn(&Document) -> Vec<Place>,
) -> Vec<Location> {
    let mut locations = Vec::new();
    for context in contexts_of(uri, programs) {
        let linked = context.linked();
        let places = find(&Document::new(text, &linked, builtins));
        for location in to_locations(places, uri) {
            if !locations.contains(&location) {
                locations.push(location);
            }
        }
    }
    locations
}

fn complete(
    params: CompletionParams,
    completer: &Completer,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> Vec<CompletionItem> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position;
    documents.get(&uri).map_or_else(Vec::new, |text| {
        completer.complete(text, position, &first_context_of(&uri, programs).linked())
    })
}

fn go_to_definition(
    params: GotoDefinitionParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> Vec<Location> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position_params;
    let Some(text) = documents.get(&uri) else {
        return Vec::new();
    };
    if let Some(import) = definition::import_at(text, position) {
        let import = file_path(&uri).and_then(|path| find_import(&path, import));
        let location = import.map(|uri| Location::new(uri, Range::default()));
        return location.into_iter().collect();
    }
    find_in_contexts(&uri, text, builtins, programs, |document| {
        definition::find(document, position)
    })
}

fn find_references(
    params: ReferenceParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> Vec<Location> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position;
    let Some(text) = documents.get(&uri) else {
        return Vec::new();
    };
    let include_declaration = params.context.include_declaration;
    find_in_contexts(&uri, text, builtins, programs, |document| {
        references::find(document, position, include_declaration)
    })
}

fn hover(
    params: HoverParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
    constants: &LintedConstants,
) -> Option<Hover> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position_params;
    let text = documents.get(&uri)?;
    let constants = constants.lock().unwrap_or_else(PoisonError::into_inner);
    let values = constants
        .get(&uri)
        .filter(|constants| constants.text == *text)
        .map(|constants| &constants.values);
    contexts_of(&uri, programs).iter().find_map(|context| {
        let linked = context.linked();
        hover::hover(&Document::new(text, &linked, builtins), position, values)
    })
}

fn outline(
    params: &DocumentSymbolParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
) -> Vec<DocumentSymbol> {
    let text = documents.get(&params.text_document.uri);
    text.map_or_else(Vec::new, |text| {
        outline::outline(&Document::new(text, &Linked::default(), builtins))
    })
}

fn highlight(
    params: &SemanticTokensParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> SemanticTokens {
    let uri = &params.text_document.uri;
    let data = documents.get(uri).map_or_else(Vec::new, |text| {
        let context = first_context_of(uri, programs);
        let linked = context.linked();
        semantic_tokens::semantic_tokens(&Document::new(text, &linked, builtins))
    });
    SemanticTokens {
        result_id: None,
        data,
    }
}

/// `uri` is the one of the document
fn to_locations(places: Vec<Place>, uri: &Url) -> Vec<Location> {
    places
        .into_iter()
        .filter_map(|place| {
            let uri = match place.path {
                Some(path) => file_uri(&path)?,
                None => uri.clone(),
            };
            Some(Location::new(uri, place.range))
        })
        .collect()
}

fn find_import(effect_path: &str, import: &str) -> Option<Url> {
    match File::find_import_real_path(effect_path, import) {
        FindImportRealPathResult::Found(path) => file_uri(&path),
        FindImportRealPathResult::NotFound => None,
    }
}

fn file_uri(path: &str) -> Option<Url> {
    let uri = Url::from_file_path(path).ok()?;
    // Parsing it resolves `..`. Otherwise, editors may open the same file twice.
    Url::parse(uri.as_str()).ok()
}

/// Returns `None` if the document is not on disk
fn file_path(uri: &Url) -> Option<String> {
    let path = uri.to_file_path().ok()?;
    Some(path.to_string_lossy().to_string())
}

fn to_lsp_range(location: &crate::Location) -> Range {
    let range = location.to_utf16_range();
    Range::new(
        position(range.start_line, range.start_column),
        position(range.end_line, range.end_column),
    )
}

fn position(line: usize, column: usize) -> Position {
    let to_u32 = |value| u32::try_from(value).unwrap_or(u32::MAX);
    Position::new(to_u32(line), to_u32(column))
}

/// Returns `None` if the notification is not about the text of a document
fn to_event(notification: Notification) -> Result<Option<Event>, serde_json::Error> {
    let Notification { method, params } = notification;
    let event = match method.as_str() {
        DidOpenTextDocument::METHOD => {
            let params: DidOpenTextDocumentParams = serde_json::from_value(params)?;
            Some(Event::Changed {
                uri: params.text_document.uri,
                version: params.text_document.version,
                text: params.text_document.text,
            })
        }
        DidChangeTextDocument::METHOD => {
            let params: DidChangeTextDocumentParams = serde_json::from_value(params)?;
            // Each change contains the entire text, so only the last one matters
            params
                .content_changes
                .into_iter()
                .next_back()
                .map(|change| Event::Changed {
                    uri: params.text_document.uri,
                    version: params.text_document.version,
                    text: change.text,
                })
        }
        DidCloseTextDocument::METHOD => {
            let params: DidCloseTextDocumentParams = serde_json::from_value(params)?;
            Some(Event::Closed {
                uri: params.text_document.uri,
            })
        }
        _ => None,
    };
    Ok(event)
}
