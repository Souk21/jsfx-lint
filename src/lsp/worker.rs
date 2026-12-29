use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use indexmap::IndexSet;
use lsp_server::{Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{Notification as _, PublishDiagnostics};
use lsp_types::request::{CodeLensRefresh, InlayHintRefreshRequest, Request as _};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, DiagnosticTag, FileChangeType, FileEvent, InlayHint,
    NumberOrString, PublishDiagnosticsParams, Range, TextDocumentIdentifier, Url,
};

use super::colors::{DocumentColor, document_colors};
use super::inlay_hints::{self, Hints};
use super::program_symbols::{ProgramSymbols, importers_of};
use super::settings::{HintSettings, HoverSettings, LensSettings};
use super::watcher::ImportWatcher;
use super::{Constants, LintedConstants, LintedPrograms, file_path, position, to_lsp_range};
use crate::file::{File, OpenFiles};
use crate::issue::{Issue, IssueTracker};
use crate::location::Location;
use crate::program::Program;
use crate::{IssueKind, Severity};

/// Documents are linted when nothing has changed for this long
const DEBOUNCE: Duration = Duration::from_millis(300);

/// Notification that the colors of a document have changed, but not its text. Not in the protocol.
const COLORS_CHANGED: &str = "jsfx-lint/colorsChanged";

/// What the client can request again when it changes in a document whose text is the same
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Refreshes {
    pub hints: bool,
    pub colors: bool,
    pub lenses: bool,
}

pub enum Event {
    /// The document was opened or edited
    Changed {
        uri: Url,
        version: i32,
        text: String,
    },
    Closed {
        uri: Url,
    },
    ConfigChanged {
        /// Severity of the lints
        lints: HashMap<IssueKind, Severity>,
        hints: HintSettings,
        /// For the main thread
        hover: HoverSettings,
        /// For the main thread
        lenses: LensSettings,
        /// The setting that shows the values of the running effects, for the main thread
        live_values: Option<serde_json::Value>,
    },
    /// Files were created, changed or deleted on disk
    FilesChanged(Vec<FileEvent>),
    /// Request that is answered when the latest version of the document is linted
    Request(DocumentRequest),
}

pub struct DocumentRequest {
    pub id: RequestId,
    pub uri: Url,
    pub kind: RequestKind,
}

pub enum RequestKind {
    InlayHints(Range),
    Colors,
}

struct Document {
    version: i32,
    text: String,
    /// Canonical path. `None` if it's not on disk.
    path: Option<PathBuf>,
    /// Found the last time it was linted. `None` if it wasn't, or if the linter panicked.
    linted: Option<Linted>,
    /// What the editor shows. `None` if this version was never published.
    published: Option<Report>,
}

/// What is found in a file
#[derive(Default, Clone)]
struct Report {
    diagnostics: Vec<Diagnostic>,
    hints: Hints,
}

/// Result of linting a document, with its imports
#[derive(Default)]
struct Linted {
    report: Report,
    /// Reports of the imports that were open, by canonical path
    imports: HashMap<PathBuf, Report>,
    dependencies: Dependencies,
}

/// The imports of a document (direct or not)
#[derive(Default)]
struct Dependencies {
    /// Canonical paths
    paths: HashSet<PathBuf>,
    /// In lowercase. Also includes the imports that were not found, as they may exist later.
    names: HashSet<String>,
    /// Canonical paths of the directories where a change can affect them, except the Effects directory.
    /// Subdirectories are not included.
    dirs: HashSet<PathBuf>,
}

impl Dependencies {
    fn new(program: &Program) -> Self {
        let imports = program.files.iter().skip(1);
        let paths = imports.filter_map(|file| file.full_path.as_ref());
        let names = program.imports.iter();
        let mut dependencies = Self {
            paths: paths.map(|path| File::canonical_path(path)).collect(),
            names: names
                .map(|import| File::import_name(&import.path).to_ascii_lowercase())
                .collect(),
            dirs: HashSet::new(),
        };
        dependencies.dirs = dependencies.find_dirs(program);
        dependencies
    }

    fn find_dirs(&self, program: &Program) -> HashSet<PathBuf> {
        let files = program.files.iter().filter_map(|f| f.full_path.as_ref());
        // Imports are searched next to the other files
        let mut dirs: HashSet<_> = files
            .filter_map(|path| Path::new(path).parent())
            .map(|dir| File::canonical_path(&dir.to_string_lossy()))
            .collect();
        if self.has_missing() {
            let expected: Vec<_> = dirs
                .iter()
                .flat_map(|dir| {
                    let imports = program.imports.iter();
                    imports.flat_map(|import| File::import_candidates(dir, &import.path))
                })
                // The directory may not exist yet either
                .filter_map(|path| {
                    path.ancestors()
                        .skip(1)
                        .find(|dir| dir.is_dir())
                        .map(Path::to_path_buf)
                })
                .map(|dir| File::canonical_path(&dir.to_string_lossy()))
                .collect();
            dirs.extend(expected);
        }
        // Different if the files are symlinks
        dirs.extend(
            self.paths
                .iter()
                .filter_map(|path| Some(path.parent()?.to_path_buf())),
        );
        dirs
    }

    /// Whether a file or directory that was created, changed or deleted can be one of them, or contain some of them
    fn may_be_affected_by(&self, path: &Path, change: FileChangeType) -> bool {
        self.may_contain(path)
            // Clients may only send one event for a directory that is deleted, renamed or moved
            || change == FileChangeType::DELETED
                && self.paths.iter().any(|import| import.starts_with(path))
            || change == FileChangeType::CREATED && self.has_missing() && path.is_dir()
    }

    /// Whether some of the imports were not found
    fn has_missing(&self) -> bool {
        let found: HashSet<_> = self
            .paths
            .iter()
            .filter_map(|path| path.file_name())
            .map(lowercase)
            .collect();
        !self.names.is_subset(&found)
    }

    fn may_contain(&self, path: &Path) -> bool {
        self.paths.contains(path)
            || path
                .file_name()
                .is_some_and(|name| self.names.contains(&lowercase(name)))
    }
}

fn lowercase(name: &OsStr) -> String {
    name.to_string_lossy().to_ascii_lowercase()
}

pub struct Worker {
    config: HashMap<IssueKind, Severity>,
    hint_settings: HintSettings,
    client: Sender<Message>,
    refreshes: Refreshes,
    /// `None` if the client can't watch files
    watcher: Option<ImportWatcher>,
    /// Number of requests sent to the client, as each one needs a different ID
    request_count: usize,
    /// Only the latest version of each open document
    documents: HashMap<Url, Document>,
    /// Open documents to lint
    pending: IndexSet<Url>,
    /// Waiting for their document to be linted
    requests: Vec<DocumentRequest>,
    last_event: Instant,
    /// Whether the reports of the documents may have changed
    are_reports_outdated: bool,
    /// Whether the references of a document may have changed because of another file, or of the settings
    are_lenses_outdated: bool,
    /// Shared with the main thread, to answer requests
    programs: LintedPrograms,
    /// Shared with the main thread, for hover
    constants: LintedConstants,
}

impl Worker {
    pub fn new(
        config: HashMap<IssueKind, Severity>,
        hint_settings: HintSettings,
        client: Sender<Message>,
        refreshes: Refreshes,
        watcher: Option<ImportWatcher>,
        programs: LintedPrograms,
        constants: LintedConstants,
    ) -> Self {
        Self {
            config,
            hint_settings,
            client,
            refreshes,
            watcher,
            request_count: 0,
            documents: HashMap::new(),
            pending: IndexSet::new(),
            requests: Vec::new(),
            last_event: Instant::now(),
            are_reports_outdated: false,
            are_lenses_outdated: false,
            programs,
            constants,
        }
    }

    /// Returns when the other side of `events` is dropped
    pub fn run(mut self, events: &Receiver<Event>) {
        loop {
            let event = if self.pending.is_empty() {
                events.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                events.recv_timeout(DEBOUNCE.saturating_sub(self.last_event.elapsed()))
            };
            match event {
                Ok(event) => self.handle_event(event),
                Err(RecvTimeoutError::Timeout) => self.lint_next(events),
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if std::mem::take(&mut self.are_reports_outdated) {
                self.publish_reports();
                self.watch_imports();
            }
            if self.pending.is_empty() && std::mem::take(&mut self.are_lenses_outdated) {
                self.refresh_lenses();
            }
            self.answer_requests();
        }
    }

    fn handle_event(&mut self, event: Event) {
        let (uri, path) = match event {
            Event::Request(request) => {
                // Not a change, so it doesn't delay linting
                self.requests.push(request);
                return;
            }
            Event::ConfigChanged { lints, hints, .. } => {
                self.are_lenses_outdated = true;
                if self.config == lints && self.hint_settings == hints {
                    return;
                }
                self.config = lints;
                self.hint_settings = hints;
                self.last_event = Instant::now();
                self.pending.extend(self.documents.keys().cloned());
                return;
            }
            Event::FilesChanged(changes) => {
                self.handle_file_changes(&changes);
                return;
            }
            Event::Changed { uri, version, text } => {
                let path = file_path(&uri).map(|path| File::canonical_path(&path));
                let document = Document {
                    version,
                    text,
                    path: path.clone(),
                    // Outdated, but its imports are probably the same
                    linted: self.documents.remove(&uri).and_then(|old| old.linted),
                    published: None,
                };
                self.documents.insert(uri.clone(), document);
                self.pending.insert(uri.clone());
                (uri, path)
            }
            Event::Closed { uri } => {
                let document = self.documents.remove(&uri);
                self.pending.shift_remove(&uri);
                self.are_lenses_outdated |= self.has_imports(&uri);
                lock(&self.programs).remove(&uri);
                lock(&self.constants).remove(&uri);
                self.publish(uri.clone(), None, Vec::new());
                self.are_reports_outdated = true;
                (uri, document.and_then(|document| document.path))
            }
        };
        self.last_event = Instant::now();
        if let Some(path) = path {
            let importers: Vec<_> = self
                .documents
                .iter()
                .filter(|(other, document)| **other != uri && may_import(document, &path))
                .map(|(other, _)| other.clone())
                .collect();
            self.pending.extend(importers);
        }
    }

    /// Lints the documents that import these files again
    fn handle_file_changes(&mut self, changes: &[FileEvent]) {
        for change in changes {
            let Some(path) = file_path(&change.uri).map(|path| File::canonical_path(&path)) else {
                continue;
            };
            let is_open = self
                .documents
                .values()
                .any(|document| document.path.as_ref() == Some(&path));
            if is_open && change.typ == FileChangeType::CHANGED {
                // The text of the editor is used instead
                continue;
            }
            let importers: Vec<_> = self
                .documents
                .iter()
                .filter(|(_, document)| match &document.linted {
                    Some(linted) => linted.dependencies.may_be_affected_by(&path, change.typ),
                    // Not linted yet, so it's already pending, unless the linter panicked
                    None => may_import(document, &path),
                })
                .map(|(uri, _)| uri.clone())
                .collect();
            if !importers.is_empty() {
                self.last_event = Instant::now();
                self.pending.extend(importers);
            }
        }
    }

    /// Asks the client to watch the directories of the imports of the open documents
    fn watch_imports(&mut self) {
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        let linted = self.documents.values().filter_map(|d| d.linted.as_ref());
        let dirs = linted.flat_map(|linted| linted.dependencies.dirs.iter().cloned());
        for request in watcher.update(&dirs.collect()) {
            // This fails if the client disconnected. `run` will return soon.
            let _ = self.client.send(request.into());
        }
    }

    fn lint_next(&mut self, events: &Receiver<Event>) {
        let Some(uri) = self.pending.shift_remove_index(0) else {
            return;
        };
        if !self.documents.contains_key(&uri) {
            return;
        }
        self.are_reports_outdated = true;
        let had_imports = self.has_imports(&uri);
        // The panic message is already logged to stderr by the default panic hook
        let result = catch_unwind(AssertUnwindSafe(|| self.lint(&uri)));
        if result.is_err() {
            eprintln!("The linter panicked on {uri}");
        }
        // Otherwise, the references are only in the document, and the editor requests them when it changes
        self.are_lenses_outdated |= had_imports || self.has_imports(&uri);
        // Before handling the other events, as they need the new dependencies
        if let Some(document) = self.documents.get_mut(&uri) {
            document.linted = result.ok();
        }
        // Linting can be slow, so the result may already be outdated
        while let Ok(event) = events.try_recv() {
            self.handle_event(event);
        }
    }

    fn has_imports(&self, uri: &Url) -> bool {
        let programs = lock(&self.programs);
        programs
            .get(uri)
            .is_some_and(|program| program.has_imports())
    }

    /// Publishes the reports that changed, if they are up to date
    fn publish_reports(&mut self) {
        let mut reports: Vec<_> = self
            .documents
            .iter()
            .filter(|(uri, document)| !self.is_outdated(uri, document))
            .filter_map(|(uri, document)| {
                let in_importers = self.reports_in_importers(uri, document);
                let is_imported = !in_importers.is_empty();
                let report = if is_imported {
                    combine(&in_importers)
                } else {
                    document.linted.as_ref()?.report.clone()
                };
                Some((is_imported, uri.clone(), report))
            })
            .collect();
        // Imports are last
        reports.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        let mut have_hints_changed = false;
        for (_, uri, report) in reports {
            have_hints_changed |= self.publish_report(uri, report);
        }
        if have_hints_changed && self.refreshes.hints {
            self.refresh_hints();
        }
    }

    /// What was found in a document through each open one that imports it
    fn reports_in_importers(&self, uri: &Url, document: &Document) -> Vec<&Report> {
        let Some(path) = &document.path else {
            return Vec::new();
        };
        importers_of(uri, path, &lock(&self.programs))
            .into_iter()
            .filter_map(|(importer, _)| {
                let linted = self.documents.get(importer)?.linted.as_ref()?;
                linted.imports.get(path)
            })
            .collect()
    }

    /// Whether the document, or another one that may import it, has to be linted again
    fn is_outdated(&self, uri: &Url, document: &Document) -> bool {
        self.pending.contains(uri)
            || document.path.as_ref().is_some_and(|path| {
                self.pending.iter().any(|other| {
                    let importer = self.documents.get(other);
                    importer.is_some_and(|importer| may_import(importer, path))
                })
            })
    }

    /// Returns whether the editor may show outdated hints. It requests them itself when the text changes.
    fn publish_report(&mut self, uri: Url, report: Report) -> bool {
        let Some(document) = self.documents.get_mut(&uri) else {
            return false;
        };
        let version = document.version;
        let diagnostics = report.diagnostics.clone();
        let constants = Constants {
            text: document.text.clone(),
            values: report.hints.values.clone(),
        };
        lock(&self.constants).insert(uri.clone(), constants);
        // The hints may be different even if the diagnostics are the same
        let (have_hints_changed, have_colors_changed) =
            document.published.as_ref().map_or((false, false), |old| {
                (
                    !old.hints.has_same_hints(&report.hints),
                    old.hints.colors != report.hints.colors,
                )
            });
        let published = document.published.replace(report);
        if published.is_none_or(|published| published.diagnostics != diagnostics) {
            self.publish(uri.clone(), Some(version), diagnostics);
        }
        if have_colors_changed && self.refreshes.colors {
            let params = TextDocumentIdentifier { uri };
            let notification = Notification::new(COLORS_CHANGED.to_string(), params);
            // This fails if the client disconnected. `run` will return soon.
            let _ = self.client.send(notification.into());
        }
        have_hints_changed
    }

    fn refresh_hints(&mut self) {
        self.send_refresh(InlayHintRefreshRequest::METHOD);
    }

    fn refresh_lenses(&mut self) {
        if self.refreshes.lenses {
            self.send_refresh(CodeLensRefresh::METHOD);
        }
    }

    /// Asks the client to send its requests about all the documents again. There is no way to only ask for one.
    fn send_refresh(&mut self, method: &str) {
        self.request_count += 1;
        let id = format!("refresh-{}", self.request_count).into();
        let request = Request::new(id, method.to_string(), ());
        // This fails if the client disconnected. `run` will return soon.
        let _ = self.client.send(request.into());
    }

    /// Answers the requests about documents that are up to date (or not open)
    fn answer_requests(&mut self) {
        let requests = std::mem::take(&mut self.requests);
        for request in requests {
            let document = self.documents.get(&request.uri);
            if document.is_some_and(|document| self.is_outdated(&request.uri, document)) {
                self.requests.push(request);
                continue;
            }
            let DocumentRequest { id, kind, .. } = request;
            let hints = document
                .and_then(|document| document.published.as_ref())
                .map(|report| &report.hints);
            let response = match kind {
                RequestKind::InlayHints(range) => {
                    let in_range =
                        |hint: &&InlayHint| (range.start..=range.end).contains(&hint.position);
                    let hints = hints.map_or_else(Vec::new, |hints| {
                        hints.hints.iter().filter(in_range).collect()
                    });
                    Response::new_ok(id, hints)
                }
                RequestKind::Colors => {
                    let computed = hints.map_or(&[][..], |hints| &hints.colors);
                    let colors = document.map_or_else(Vec::new, |document| {
                        document_colors(&document.text, computed)
                    });
                    let colors: Vec<_> = colors.iter().map(DocumentColor::to_json).collect();
                    Response::new_ok(id, colors)
                }
            };
            // This fails if the client disconnected. `run` will return soon.
            let _ = self.client.send(response.into());
        }
    }

    fn lint(&self, uri: &Url) -> Linted {
        let Some(Document { text, .. }) = self.documents.get(uri) else {
            return Linted::default();
        };
        self.analyze(uri, text).unwrap_or_else(|error| Linted {
            report: Report {
                diagnostics: vec![first_line_error(text, error.to_string())],
                hints: Hints::default(),
            },
            ..Default::default()
        })
    }

    fn analyze(&self, uri: &Url, text: &str) -> Result<Linted, Box<dyn Error>> {
        let file = match file_path(uri) {
            Some(path) => File::from_source(path.clone(), path, text.to_string(), true)?,
            // Not saved yet, so there is no directory to look for imports in
            None => File::from_str(text)?,
        };
        let mut open_files = OpenFiles::new();
        for (uri, document) in &self.documents {
            if let Some(path) = file_path(uri) {
                open_files.insert(&path, document.text.clone());
            }
        }
        let mut issues = IssueTracker::new_with_config(self.config.clone());
        let program = Program::from_file_with_open_files(&Rc::new(file), &open_files, &mut issues);
        lock(&self.programs).insert(uri.clone(), Arc::new(ProgramSymbols::new(&program)));
        let dependencies = Dependencies::new(&program);
        // The document, and its imports that are open. Issues in the other ones are not shown.
        let (paths, files): (Vec<_>, Vec<_>) = program
            .files
            .iter()
            .filter_map(|file| {
                if file.is_entry {
                    return Some((None, file.clone()));
                }
                let path = File::canonical_path(file.full_path.as_ref()?);
                let is_open = self
                    .documents
                    .values()
                    .any(|document| document.path.as_ref() == Some(&path));
                is_open.then(|| (Some(path), file.clone()))
            })
            .unzip();
        let hints = inlay_hints::inlay_hints(&program, &issues, &files, &self.hint_settings);
        let issues = program.lint(issues);
        let mut linted = Linted {
            dependencies,
            ..Default::default()
        };
        for ((path, file), hints) in paths.into_iter().zip(&files).zip(hints) {
            let report = Report {
                diagnostics: diagnostics_in(file, &issues),
                hints,
            };
            match path {
                Some(path) => {
                    linted.imports.insert(path, report);
                }
                None => linted.report = report,
            }
        }
        Ok(linted)
    }

    fn publish(&self, uri: Url, version: Option<i32>, diagnostics: Vec<Diagnostic>) {
        let notification = Notification::new(
            PublishDiagnostics::METHOD.to_string(),
            PublishDiagnosticsParams {
                uri,
                diagnostics,
                version,
            },
        );
        // This fails if the client disconnected. `run` will return soon.
        let _ = self.client.send(notification.into());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `path` is the canonical path of another document
fn may_import(document: &Document, path: &Path) -> bool {
    match &document.linted {
        Some(linted) => linted.dependencies.may_contain(path),
        // Its imports are not known yet, as they can have imports too
        None => document.text.lines().any(|line| line.starts_with("import")),
    }
}

/// Combines what was found in a document through each one that imports it
fn combine(reports: &[&Report]) -> Report {
    let mut combined = Report::default();
    for report in reports {
        for diagnostic in &report.diagnostics {
            // An error is a problem even if it's only in one of them. Other issues often depend on what the importer uses.
            let is_relevant = diagnostic.severity == Some(DiagnosticSeverity::ERROR)
                || reports
                    .iter()
                    .all(|other| other.diagnostics.contains(diagnostic));
            if is_relevant && !combined.diagnostics.contains(diagnostic) {
                combined.diagnostics.push(diagnostic.clone());
            }
        }
    }
    if let Some((first, others)) = reports.split_first() {
        combined.hints = first.hints.clone();
        // Only the values that are the same in all of them
        for other in others {
            combined.hints.retain_common(&other.hints);
        }
    }
    combined
}

pub fn diagnostics_in(file: &Rc<File>, issues: &[Issue]) -> Vec<Diagnostic> {
    let is_in_file = |location: &&Location| Rc::ptr_eq(&location.file, file);
    let mut diagnostics = Vec::new();
    for issue in issues {
        let severity = match issue.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
            Severity::Style | Severity::Silent => DiagnosticSeverity::INFORMATION,
        };
        let location = Some(&issue.location).filter(is_in_file);
        diagnostics.extend(location.map(|location| to_diagnostic(issue, location, severity)));
        // Hints are highlighted in the code, but VS Code doesn't list or count them as problems.
        // The first location can be in another file.
        let others = issue.other_locations.iter().filter(is_in_file);
        diagnostics.extend(
            others
                // It would be the entire `<? ?>` block
                .filter(|location| !location.to_raw_range().in_preprocessor)
                .map(|location| to_diagnostic(issue, location, DiagnosticSeverity::HINT)),
        );
    }
    diagnostics
}

fn to_diagnostic(issue: &Issue, location: &Location, severity: DiagnosticSeverity) -> Diagnostic {
    // Editors fade out unnecessary code
    let is_unnecessary = issue.kind == IssueKind::GlobalNeverRead;
    Diagnostic {
        // What to put in the settings to change its severity
        code: Some(NumberOrString::String(issue.kind.name().to_string())),
        tags: is_unnecessary.then(|| vec![DiagnosticTag::UNNECESSARY]),
        // The editor sends it back when it asks for quick fixes
        data: issue.replacement.clone().map(Into::into),
        ..diagnostic(to_lsp_range(location), severity, issue.text.clone())
    }
}

/// For errors that are not located in the source
fn first_line_error(text: &str, message: String) -> Diagnostic {
    let first_line = text.lines().next().unwrap_or_default();
    let end = position(0, first_line.encode_utf16().count());
    diagnostic(
        Range::new(position(0, 0), end),
        DiagnosticSeverity::ERROR,
        message,
    )
}

fn diagnostic(range: Range, severity: DiagnosticSeverity, message: String) -> Diagnostic {
    Diagnostic {
        range,
        severity: Some(severity),
        source: Some("jsfx-lint".to_string()),
        message,
        ..Default::default()
    }
}
