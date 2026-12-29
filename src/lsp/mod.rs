//! Language server, over stdin and stdout. It publishes diagnostics, completes code, describes, finds and highlights symbols,
//! describes the parameters of the call being typed, shows the value of constant variables, shows and edits colors, renames variables and functions, and fixes issues. Hover
//! can also show the values of the effects that are running in REAPER, and a request recompiles them.
//!
//! The main thread receives messages, and forwards document changes to a worker thread, which does the linting.
//! A `Program` can't be sent between threads (it uses `Rc`), so it never leaves the worker.
//! Linting can take seconds, so requests are answered by the main thread, from the text and the symbols that the worker found
//! in the other files of the program. Hover also shows the values that the worker found, if the text hasn't changed since. Inlay hints
//! and colors need the `Program`, so the worker answers these requests, once the document is linted.

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeConfiguration, DidChangeTextDocument, DidChangeWatchedFiles, DidCloseTextDocument,
    DidOpenTextDocument, Notification as _,
};
use lsp_types::request::{
    CodeActionRequest, CodeLensRequest, CodeLensResolve, ColorPresentationRequest, Completion,
    DocumentColor, DocumentSymbolRequest, GotoDefinition, HoverRequest, InlayHintRequest,
    PrepareRenameRequest, References, Rename, Request as _, ResolveCompletionItem,
    SemanticTokensFullRequest, SignatureHelpRequest,
};
use lsp_types::{
    AnnotatedTextEdit, ChangeAnnotation, CodeAction, CodeActionKind, CodeActionOptions,
    CodeActionParams, CodeLens, CodeLensOptions, CodeLensParams, ColorPresentation,
    ColorPresentationParams, ColorProviderCapability, CompletionItem, CompletionOptions,
    CompletionParams, DidChangeConfigurationParams, DidChangeTextDocumentParams,
    DidChangeWatchedFilesParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DocumentChanges, DocumentColorParams, DocumentSymbol, DocumentSymbolParams,
    GotoDefinitionParams, HoverParams, InlayHintParams, Location, OneOf,
    OptionalVersionedTextDocumentIdentifier, Position, PrepareRenameResponse, Range,
    ReferenceParams, RenameOptions, RenameParams, SemanticTokens, SemanticTokensFullOptions,
    SemanticTokensOptions, SemanticTokensParams, ServerCapabilities, SignatureHelp,
    SignatureHelpOptions, SignatureHelpParams, TextDocumentEdit, TextDocumentIdentifier,
    TextDocumentPositionParams, TextDocumentSyncKind, TextEdit, Url, WorkDoneProgressOptions,
    WorkspaceEdit,
};

use crate::file::{File, decode};
use crate::{IssueKind, Severity, config};
use completion::Completer;
use expand::{ExpandBlock, ExpandFile};
use inlay_hints::ConstantValues;
use live::{Live, LiveNames};
use program_symbols::{Linked, ProgramSymbols, Programs, importers_of};
use rename::Doubt;
use settings::{HintSettings, LensSettings};
use symbol::{Builtins, Document, Place};
use watcher::{ImportWatcher, watch_files};
use worker::{DocumentRequest, Event, Refreshes, RequestKind, Worker};

mod block_ends;
mod call_hints;
mod code;
pub(crate) mod colors;
pub(crate) mod completion;
pub(crate) mod definition;
mod expand;
pub(crate) mod hover;
pub(crate) mod inlay_hints;
pub(crate) mod lenses;
mod live;
mod live_client;
mod magic_numbers;
mod members;
pub(crate) mod outline;
pub(crate) mod program_symbols;
pub(crate) mod quick_fixes;
pub(crate) mod references;
pub(crate) mod rename;
pub(crate) mod semantic_tokens;
pub(crate) mod settings;
pub(crate) mod signature_help;
mod snippets;
pub(crate) mod symbol;
#[cfg(test)]
mod tests;
mod watcher;
pub(crate) mod worker;

/// Symbols of the program of each open document (with its imports), the last time it was linted
type LintedPrograms = Arc<Mutex<Programs>>;

/// Constants of each open document, the last time it was linted (or the ones that import it)
type LintedConstants = Arc<Mutex<HashMap<Url, Constants>>>;

struct Constants {
    /// The one that was linted. Positions are wrong in any other text.
    text: String,
    values: ConstantValues,
}

/// What the worker shares with the main thread
#[derive(Clone, Copy)]
struct Shared<'a> {
    programs: &'a LintedPrograms,
    constants: &'a LintedConstants,
}

/// Settings that the main thread uses
struct Settings {
    lenses: LensSettings,
    /// Whether the client can show the references when a lens is clicked
    can_show_references: bool,
    /// Whether the client can let the user rename a variable that was just created
    can_start_rename: bool,
    /// Whether the client can ask the user to confirm some edits
    can_confirm_edits: bool,
}

/// Runs the server until the client disconnects. Nothing else can write to stdout, so errors are logged to stderr.
pub fn run_stdio() -> Result<(), Box<dyn Error>> {
    let (connection, io_threads) = Connection::stdio();
    run(connection, live_client::default_folder())?;
    io_threads.join()?;
    Ok(())
}

/// `live_folder` is where REAPER processes write how to connect to them
fn run(connection: Connection, live_folder: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let capabilities = ServerCapabilities {
        // Clients send the entire text on each change
        text_document_sync: Some(TextDocumentSyncKind::FULL.into()),
        completion_provider: Some(CompletionOptions {
            // Clients already ask for completion when a word is typed
            trigger_characters: Some([".", "#", "@"].map(String::from).to_vec()),
            resolve_provider: Some(true),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(["(", ","].map(String::from).to_vec()),
            ..Default::default()
        }),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        hover_provider: Some(true.into()),
        document_symbol_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        code_lens_provider: Some(CodeLensOptions {
            resolve_provider: Some(true),
        }),
        code_action_provider: Some(
            CodeActionOptions {
                code_action_kinds: Some(vec![
                    CodeActionKind::QUICKFIX,
                    CodeActionKind::REFACTOR_EXTRACT,
                    CodeActionKind::REFACTOR_REWRITE,
                ]),
                ..Default::default()
            }
            .into(),
        ),
        color_provider: Some(ColorProviderCapability::Simple(true)),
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

    let can_confirm_edits = {
        let supports =
            |name| params.pointer(&format!("/capabilities/workspace/workspaceEdit/{name}"));
        supports("documentChanges").and_then(serde_json::Value::as_bool) == Some(true)
            && supports("changeAnnotationSupport").is_some_and(|support| !support.is_null())
    };

    if let Some(request) = watch_files(&params) {
        connection.sender.send(request.into())?;
    }

    let (events, received_events) = mpsc::channel();
    let programs = LintedPrograms::default();
    let constants = LintedConstants::default();
    let worker = Worker::new(
        load_config(params.pointer("/initializationOptions/lints")),
        HintSettings::new(params.pointer("/initializationOptions/inlayHints")),
        connection.sender.clone(),
        supported_refreshes(&params),
        ImportWatcher::new(&params),
        programs.clone(),
        constants.clone(),
    );
    let worker = thread::spawn(move || worker.run(&received_events));
    let (mut live, live_thread) = Live::start(live_folder, connection.sender.clone());
    live.set_enabled(params.pointer("/initializationOptions/liveValues"));
    // Drops `events` and `live` when it returns, which stops the threads
    let completer = Completer::new(has_snippets);
    let builtins = Builtins::new();
    let result = handle_messages(
        &connection,
        events,
        Shared {
            programs: &programs,
            constants: &constants,
        },
        &completer,
        &builtins,
        Settings {
            lenses: LensSettings::new(params.pointer("/initializationOptions/codeLens")),
            can_show_references: params
                .pointer("/initializationOptions/showReferences")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            can_start_rename: params
                .pointer("/initializationOptions/startRename")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
            can_confirm_edits,
        },
        live,
    );
    live_thread
        .join()
        .map_err(|_| "the live values thread panicked")?;
    worker.join().map_err(|_| "the worker thread panicked")?;
    result
}

fn handle_messages(
    connection: &Connection,
    events: Sender<Event>,
    shared: Shared,
    completer: &Completer,
    builtins: &Builtins,
    mut settings: Settings,
    mut live: Live,
) -> Result<(), Box<dyn Error>> {
    let programs = shared.programs;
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
                if request.method == live::LIST_INSTANCES {
                    let id = request.id.clone();
                    let is_background = request.params.get("isBackground");
                    let is_background =
                        is_background.and_then(serde_json::Value::as_bool) == Some(true);
                    match serde_json::from_value::<TextDocumentIdentifier>(request.params) {
                        Ok(params) => live.list_instances(id, &params.uri, is_background),
                        Err(error) => {
                            let code = ErrorCode::InvalidParams as i32;
                            let response = Response::new_err(id, code, error.to_string());
                            connection.sender.send(response.into())?;
                        }
                    }
                    continue;
                }
                if request.method == live::RECOMPILE {
                    live.recompile(request);
                    continue;
                }
                if request.method == live::TRANSPORT {
                    live.transport(request);
                    continue;
                }
                if matches!(
                    request.method.as_str(),
                    live::VARIABLES | live::MEMORY | live::EVALUATE
                ) {
                    live.inspect(request);
                    continue;
                }
                if matches!(
                    request.method.as_str(),
                    InlayHintRequest::METHOD | DocumentColor::METHOD
                ) {
                    let id = request.id.clone();
                    match to_document_request(request) {
                        Ok(request) => events.send(Event::Request(request))?,
                        Err(error) => {
                            let code = ErrorCode::InvalidParams as i32;
                            let response = Response::new_err(id, code, error.to_string());
                            connection.sender.send(response.into())?;
                        }
                    }
                    continue;
                }
                if request.method == HoverRequest::METHOD {
                    match serde_json::from_value(request.params) {
                        Ok(params) => {
                            hover(request.id, params, builtins, &documents, shared, &live)
                        }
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
                    SignatureHelpRequest::METHOD => {
                        respond::<SignatureHelpRequest>(request, |params| {
                            signature_help(params, builtins, &documents, programs)
                        })
                    }
                    GotoDefinition::METHOD => respond::<GotoDefinition>(request, |params| {
                        Some(go_to_definition(params, builtins, &documents, programs).into())
                    }),
                    References::METHOD => respond::<References>(request, |params| {
                        Some(find_references(params, builtins, &documents, programs))
                    }),
                    PrepareRenameRequest::METHOD => {
                        try_respond::<PrepareRenameRequest>(request, |params| {
                            prepare_rename(&params, builtins, &documents, programs).map(Some)
                        })
                    }
                    Rename::METHOD => try_respond::<Rename>(request, |params| {
                        let can_confirm = settings.can_confirm_edits;
                        rename_symbol(&params, builtins, &documents, programs, can_confirm)
                            .map(Some)
                    }),
                    CodeActionRequest::METHOD => respond::<CodeActionRequest>(request, |params| {
                        let can_rename = settings.can_start_rename;
                        let actions =
                            find_quick_fixes(&params, builtins, &documents, programs, can_rename);
                        Some(actions.into_iter().map(Into::into).collect())
                    }),
                    CodeLensRequest::METHOD => respond::<CodeLensRequest>(request, |params| {
                        Some(if settings.lenses.references {
                            find_lenses(&params, builtins, &documents)
                        } else {
                            Vec::new()
                        })
                    }),
                    CodeLensResolve::METHOD => respond::<CodeLensResolve>(request, |lens| {
                        let can_show = settings.can_show_references;
                        resolve_lens(lens, builtins, &documents, programs, can_show)
                    }),
                    ColorPresentationRequest::METHOD => {
                        respond::<ColorPresentationRequest>(request, |params| {
                            present_color(&params, &documents)
                        })
                    }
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
            Message::Notification(notification) if notification.method == live::SELECT_INSTANCE => {
                live.select_instance(&notification.params);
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
                        Event::ConfigChanged {
                            live_values,
                            lenses,
                            ..
                        } => {
                            settings.lenses = *lenses;
                            live.set_enabled(live_values.as_ref());
                        }
                        Event::FilesChanged(_) | Event::Request(_) => {}
                    }
                    events.send(event)?;
                }
                Ok(None) => {}
                Err(error) => eprintln!("Invalid notification: {error}"),
            },
            Message::Response(response) => {
                if let Err(error) = response.response_result {
                    eprintln!("Request {} failed: {}", response.id, error.message);
                }
            }
        }
    }
    Ok(())
}

/// Severity of the lints, from the settings of the editor
fn load_config(lints: Option<&serde_json::Value>) -> HashMap<IssueKind, Severity> {
    let (config, errors) = config::from_settings(lints);
    for error in errors {
        eprintln!("Invalid lint settings: {error}");
    }
    config
}

/// `params` are the ones of `initialize`
fn supported_refreshes(params: &serde_json::Value) -> Refreshes {
    let is_true = |path| params.pointer(path).and_then(serde_json::Value::as_bool) == Some(true);
    Refreshes {
        hints: is_true("/capabilities/workspace/inlayHint/refreshSupport"),
        lenses: is_true("/capabilities/workspace/codeLens/refreshSupport"),
        // Not in the protocol, so clients have to ask for it
        colors: is_true("/initializationOptions/colorsChanged"),
    }
}

/// Parses a request that the worker answers
fn to_document_request(request: Request) -> Result<DocumentRequest, serde_json::Error> {
    let Request { id, method, params } = request;
    let (uri, kind) = if method == InlayHintRequest::METHOD {
        let params: InlayHintParams = serde_json::from_value(params)?;
        (
            params.text_document.uri,
            RequestKind::InlayHints(params.range),
        )
    } else {
        let params: DocumentColorParams = serde_json::from_value(params)?;
        (params.text_document.uri, RequestKind::Colors)
    };
    Ok(DocumentRequest { id, uri, kind })
}

/// Parses the parameters of a request, and responds with what `handle` returns
fn respond<R: lsp_types::request::Request>(
    request: Request,
    handle: impl FnOnce(R::Params) -> R::Result,
) -> Response {
    try_respond::<R>(request, |params| Ok(handle(params)))
}

/// Same as `respond`, for the requests that can fail. The editor shows the error.
fn try_respond<R: lsp_types::request::Request>(
    request: Request,
    handle: impl FnOnce(R::Params) -> Result<R::Result, String>,
) -> Response {
    match serde_json::from_value(request.params) {
        Ok(params) => match handle(params) {
            Ok(result) => Response::new_ok(request.id, result),
            Err(error) => Response::new_err(request.id, ErrorCode::RequestFailed as i32, error),
        },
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

fn signature_help(
    params: SignatureHelpParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> Option<SignatureHelp> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position_params;
    let text = documents.get(&uri)?;
    contexts_of(&uri, programs).iter().find_map(|context| {
        let linked = context.linked();
        signature_help::signature_help(&Document::new(text, &linked, builtins), position)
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
        return find_import(&uri, import, programs);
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

fn prepare_rename(
    params: &TextDocumentPositionParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
) -> Result<PrepareRenameResponse, String> {
    let uri = &params.text_document.uri;
    let text = documents.get(uri).ok_or("This file is not open")?;
    let context = first_context_of(uri, programs);
    let linked = context.linked();
    let document = Document::new(text, &linked, builtins);
    let (range, placeholder) = rename::prepare(&document, params.position)?;
    Ok(PrepareRenameResponse::RangeWithPlaceholder { range, placeholder })
}

/// Changes the document and the other files of its program, even if they are not open. Effects that are not open are not
/// searched, so the ones that import the same files are not changed. If the client can't ask for a confirmation, only what
/// is certain is changed.
fn rename_symbol(
    params: &RenameParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
    can_confirm: bool,
) -> Result<WorkspaceEdit, String> {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = &params.text_document_position;
    let text = documents.get(uri).ok_or("This file is not open")?;
    let mut texts: HashMap<String, Option<String>> = HashMap::new();
    let mut changes: HashMap<Url, Vec<(TextEdit, Option<Doubt>)>> = HashMap::new();
    for context in contexts_of(uri, programs) {
        if context.program.is_none() {
            return Err("This file is still being analyzed, try again".to_string());
        }
        let linked = context.linked();
        let document = Document::new(text, &linked, builtins);
        for edit in rename::rename(&document, *position, &params.new_name)? {
            if !can_confirm {
                match edit.doubt {
                    None => {}
                    Some(Doubt::OtherVariable { .. }) => continue,
                    Some(Doubt::NameUsed) => {
                        return Err(format!(
                            "'{}' may already be used, in a function that is never called",
                            edit.new_text
                        ));
                    }
                }
            }
            let edited_uri = match edit.path() {
                None => uri.clone(),
                Some(path) => {
                    let current = texts
                        .entry(path.clone())
                        .or_insert_with(|| current_text(path, documents));
                    let (range, name) = edit.name();
                    if current.as_deref().and_then(|text| text_in(text, range)) != Some(name) {
                        return Err(format!(
                            "'{name}' can't be renamed in {path}:{}: it's generated by a `<? ?>` block, or the file has just changed",
                            range.start.line.saturating_add(1)
                        ));
                    }
                    file_uri(path).ok_or_else(|| format!("Invalid path: {path}"))?
                }
            };
            let edits = changes.entry(edited_uri).or_default();
            let range = edit.range();
            // The same file can be in several programs
            match edits.iter_mut().find(|(other, _)| other.range == range) {
                Some((_, doubt)) => {
                    // It can be certain in only one of them
                    if matches!(doubt, Some(Doubt::OtherVariable { .. }))
                        || edit.doubt == Some(Doubt::NameUsed)
                    {
                        *doubt = edit.doubt;
                    }
                }
                None => edits.push((TextEdit::new(range, edit.new_text), edit.doubt)),
            }
        }
    }
    Ok(to_workspace_edit(changes))
}

/// The client asks for a confirmation if any edit has a doubt
fn to_workspace_edit(changes: HashMap<Url, Vec<(TextEdit, Option<Doubt>)>>) -> WorkspaceEdit {
    if changes.values().flatten().all(|(_, doubt)| doubt.is_none()) {
        let without_doubt = |edits: Vec<_>| edits.into_iter().map(|(edit, _)| edit).collect();
        let changes = changes.into_iter();
        return WorkspaceEdit::new(
            changes
                .map(|(uri, edits)| (uri, without_doubt(edits)))
                .collect(),
        );
    }
    let mut annotations = HashMap::new();
    let mut annotate = |text_edit, doubt| {
        let (label, description) = match doubt {
            None => return OneOf::Left(text_edit),
            Some(Doubt::OtherVariable { conflict: None }) => (
                "May be another variable",
                "Depends on functions that are never called".to_string(),
            ),
            Some(Doubt::OtherVariable {
                conflict: Some(conflict),
            }) => ("May be another variable, and has a conflict", conflict),
            Some(Doubt::NameUsed) => (
                "The new name may already be used",
                "In functions that are never called".to_string(),
            ),
        };
        let annotation_id = format!("{label}: {description}");
        annotations.insert(
            annotation_id.clone(),
            ChangeAnnotation {
                label: label.to_string(),
                needs_confirmation: Some(true),
                description: Some(description),
            },
        );
        OneOf::Right(AnnotatedTextEdit {
            text_edit,
            annotation_id,
        })
    };
    let document_changes = changes
        .into_iter()
        .map(|(uri, edits)| TextDocumentEdit {
            text_document: OptionalVersionedTextDocumentIdentifier { uri, version: None },
            edits: edits
                .into_iter()
                .map(|(edit, doubt)| annotate(edit, doubt))
                .collect(),
        })
        .collect();
    WorkspaceEdit {
        changes: None,
        document_changes: Some(DocumentChanges::Edits(document_changes)),
        change_annotations: Some(annotations),
    }
}

/// Text of a file in the editor, or else on disk
fn current_text(path: &str, documents: &HashMap<Url, String>) -> Option<String> {
    let canonical_path = File::canonical_path(path);
    let open = documents.iter().find(|(uri, _)| {
        file_path(uri).is_some_and(|path| File::canonical_path(&path) == canonical_path)
    });
    match open {
        Some((_, text)) => Some(text.clone()),
        None => std::fs::read(path).ok().map(decode),
    }
}

fn text_in(text: &str, range: Range) -> Option<&str> {
    let (_, start) = code::find_position(text, range.start)?;
    let (_, end) = code::find_position(text, range.end)?;
    text.get(start..end)
}

fn find_quick_fixes(
    params: &CodeActionParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
    can_rename: bool,
) -> Vec<CodeAction> {
    let is_wanted = |wanted: &CodeActionKind| {
        params.context.only.as_ref().is_none_or(|kinds| {
            // An empty kind includes all of them, and `refactor` includes `refactor.rewrite`
            kinds.iter().any(|kind| {
                *kind == CodeActionKind::EMPTY
                    || wanted
                        .as_str()
                        .strip_prefix(kind.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
        })
    };
    let has_fixes = is_wanted(&CodeActionKind::QUICKFIX);
    let has_conversions = is_wanted(&CodeActionKind::REFACTOR_REWRITE);
    let has_extractions = is_wanted(&CodeActionKind::REFACTOR_EXTRACT);
    let uri = &params.text_document.uri;
    let is_any_wanted = has_fixes || has_conversions || has_extractions;
    let Some(text) = documents.get(uri).filter(|_| is_any_wanted) else {
        return Vec::new();
    };
    let context = first_context_of(uri, programs);
    let linked = context.linked();
    let document = Document::new(text, &linked, builtins);
    let mut actions = Vec::new();
    if has_fixes {
        actions.extend(quick_fixes::find(
            &document,
            uri,
            &params.context.diagnostics,
        ));
    }
    if has_conversions {
        actions.extend(quick_fixes::conversions(&document, uri, params.range));
    }
    if has_extractions {
        actions.extend(quick_fixes::extractions(
            &document,
            uri,
            params.range,
            can_rename,
        ));
    }
    actions
}

fn find_lenses(
    params: &CodeLensParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
) -> Vec<CodeLens> {
    let uri = &params.text_document.uri;
    documents.get(uri).map_or_else(Vec::new, |text| {
        lenses::find(&Document::new(text, &Linked::default(), builtins), uri)
    })
}

/// Adds the number of references. They are the same as the ones of `find_references`, without the declaration.
fn resolve_lens(
    mut lens: CodeLens,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    programs: &LintedPrograms,
    can_show: bool,
) -> CodeLens {
    let target = lens.data.clone().map(serde_json::from_value);
    let Some(Ok(target)) = target else {
        return lens;
    };
    let target: TextDocumentPositionParams = target;
    let uri = &target.text_document.uri;
    if let Some(text) = documents.get(uri) {
        let found = find_in_contexts(uri, text, builtins, programs, |document| {
            references::find(document, target.position, false)
        });
        lens.command = Some(lenses::command(&target, &found, can_show));
    }
    lens
}

/// Responds from another thread if the values of the running effects are needed
fn hover(
    id: RequestId,
    params: HoverParams,
    builtins: &Builtins,
    documents: &HashMap<Url, String>,
    Shared {
        programs,
        constants,
    }: Shared,
    live: &Live,
) {
    let TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri },
        position,
    } = params.text_document_position_params;
    let mut found = None;
    let mut live_names = LiveNames::default();
    let mut objects = Vec::new();
    if let Some(text) = documents.get(&uri) {
        let constants = constants.lock().unwrap_or_else(PoisonError::into_inner);
        let values = constants
            .get(&uri)
            .filter(|constants| constants.text == *text)
            .map(|constants| &constants.values);
        for context in contexts_of(&uri, programs) {
            let linked = context.linked();
            let document = Document::new(text, &linked, builtins);
            if found.is_none() {
                found = hover::hover(&document, position, values);
            }
            // They are different in each program
            hover::add_this_objects(&document, position, &mut objects);
            if live.is_enabled() {
                live_names.add(&document, position);
            }
        }
    }
    if let Some(found) = &mut found {
        hover::show_this_objects(found, &objects);
    }
    live.hover(id, found, &uri, live_names);
}

fn present_color(
    params: &ColorPresentationParams,
    documents: &HashMap<Url, String>,
) -> Vec<ColorPresentation> {
    let text = documents.get(&params.text_document.uri);
    text.map_or_else(Vec::new, |text| {
        colors::color_presentations(text, params.range, params.color)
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

/// Finds the file that an `import` of the document refers to. It can be different in each program that contains the document.
fn find_import(uri: &Url, import: &str, programs: &LintedPrograms) -> Vec<Location> {
    let Some(path) = file_path(uri) else {
        return Vec::new();
    };
    let canonical_path = File::canonical_path(&path);
    let mut found = Vec::new();
    for context in contexts_of(uri, programs) {
        let program = context.program.as_ref();
        let import = program.and_then(|program| program.find_import(&canonical_path, import));
        if let Some(uri) = import.and_then(file_uri)
            && !found.contains(&uri)
        {
            found.push(uri);
        }
    }
    if found.is_empty() {
        // Not linted yet
        let import = File::find_import(&path, &path, import);
        found.extend(import.and_then(|path| file_uri(&path)));
    }
    found
        .into_iter()
        .map(|uri| Location::new(uri, Range::default()))
        .collect()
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

/// Returns `None` if the notification is not about the text of a document, files on disk, or settings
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
        DidChangeWatchedFiles::METHOD => {
            let params: DidChangeWatchedFilesParams = serde_json::from_value(params)?;
            Some(Event::FilesChanged(params.changes))
        }
        DidChangeConfiguration::METHOD => {
            let params: DidChangeConfigurationParams = serde_json::from_value(params)?;
            // Clients may send the settings of other servers, or none
            let settings = params.settings.get("jsfx-lint");
            settings.map(|settings| Event::ConfigChanged {
                lints: load_config(settings.get("lints")),
                hints: HintSettings::new(settings.get("inlayHints")),
                lenses: LensSettings::new(settings.get("codeLens")),
                live_values: settings.get("liveValues").cloned(),
            })
        }
        _ => None,
    };
    Ok(event)
}
