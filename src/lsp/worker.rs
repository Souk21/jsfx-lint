use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use indexmap::IndexSet;
use lsp_server::{Message, Notification, RequestId, Response};
use lsp_types::notification::{Notification as _, PublishDiagnostics};
use lsp_types::{Diagnostic, DiagnosticSeverity, InlayHint, PublishDiagnosticsParams, Range, Url};

use super::inlay_hints::{self, Hints};
use super::program_symbols::{ProgramSymbols, importers_of};
use super::{Constants, LintedConstants, LintedPrograms, file_path, position, to_lsp_range};
use crate::file::{File, OpenFiles};
use crate::issue::{Issue, IssueTracker};
use crate::program::Program;
use crate::{IssueKind, Severity};

/// Documents are linted when nothing has changed for this long
const DEBOUNCE: Duration = Duration::from_millis(300);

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
    /// Request that is answered when the latest version of the document is linted
    InlayHints {
        id: RequestId,
        uri: Url,
        range: Range,
    },
}

struct HintsRequest {
    id: RequestId,
    uri: Url,
    range: Range,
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
    /// Also includes the imports that were not found, as they may exist later
    names: HashSet<OsString>,
}

impl Dependencies {
    fn new(program: &Program) -> Self {
        let imports = program.files.iter().skip(1);
        let paths = imports.filter_map(|file| file.full_path.as_ref());
        let names = program.import_paths.iter();
        Self {
            paths: paths.map(|path| File::canonical_path(path)).collect(),
            names: names
                .filter_map(|path| Path::new(path).file_name())
                .map(OsString::from)
                .collect(),
        }
    }

    fn may_contain(&self, path: &Path) -> bool {
        self.paths.contains(path)
            || path
                .file_name()
                .is_some_and(|name| self.names.contains(name))
    }
}

pub struct Worker {
    config: HashMap<IssueKind, Severity>,
    client: Sender<Message>,
    /// Only the latest version of each open document
    documents: HashMap<Url, Document>,
    /// Open documents to lint
    pending: IndexSet<Url>,
    /// Waiting for their document to be linted
    hints_requests: Vec<HintsRequest>,
    last_event: Instant,
    /// Whether the reports of the documents may have changed
    are_reports_outdated: bool,
    /// Shared with the main thread, to answer requests
    programs: LintedPrograms,
    /// Shared with the main thread, for hover
    constants: LintedConstants,
}

impl Worker {
    pub fn new(
        config: HashMap<IssueKind, Severity>,
        client: Sender<Message>,
        programs: LintedPrograms,
        constants: LintedConstants,
    ) -> Self {
        Self {
            config,
            client,
            documents: HashMap::new(),
            pending: IndexSet::new(),
            hints_requests: Vec::new(),
            last_event: Instant::now(),
            are_reports_outdated: false,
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
            }
            self.answer_hints_requests();
        }
    }

    fn handle_event(&mut self, event: Event) {
        let (uri, path) = match event {
            Event::InlayHints { id, uri, range } => {
                // Not a change, so it doesn't delay linting
                self.hints_requests.push(HintsRequest { id, uri, range });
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

    fn lint_next(&mut self, events: &Receiver<Event>) {
        let Some(uri) = self.pending.shift_remove_index(0) else {
            return;
        };
        if !self.documents.contains_key(&uri) {
            return;
        }
        self.are_reports_outdated = true;
        // The panic message is already logged to stderr by the default panic hook
        let result = catch_unwind(AssertUnwindSafe(|| self.lint(&uri)));
        if result.is_err() {
            eprintln!("The linter panicked on {uri}");
        }
        // Before handling the other events, as they need the new dependencies
        if let Some(document) = self.documents.get_mut(&uri) {
            document.linted = result.ok();
        }
        // Linting can be slow, so the result may already be outdated
        while let Ok(event) = events.try_recv() {
            self.handle_event(event);
        }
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
        for (_, uri, report) in reports {
            self.publish_report(uri, report);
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

    fn publish_report(&mut self, uri: Url, report: Report) {
        let Some(document) = self.documents.get_mut(&uri) else {
            return;
        };
        let version = document.version;
        let diagnostics = report.diagnostics.clone();
        let constants = Constants {
            text: document.text.clone(),
            values: report.hints.values.clone(),
        };
        lock(&self.constants).insert(uri.clone(), constants);
        // The hints may be different even if the diagnostics are the same
        let published = document.published.replace(report);
        if published.is_none_or(|published| published.diagnostics != diagnostics) {
            self.publish(uri, Some(version), diagnostics);
        }
    }

    /// Answers the requests about documents that are up to date (or not open)
    fn answer_hints_requests(&mut self) {
        let requests = std::mem::take(&mut self.hints_requests);
        for request in requests {
            let document = self.documents.get(&request.uri);
            if document.is_some_and(|document| self.is_outdated(&request.uri, document)) {
                self.hints_requests.push(request);
                continue;
            }
            let HintsRequest { id, uri, range } = request;
            let document = self.documents.get(&uri);
            let report = document.and_then(|document| document.published.as_ref());
            let hints = report.map_or_else(Vec::new, |report| {
                let in_range =
                    |hint: &&InlayHint| (range.start..=range.end).contains(&hint.position);
                report.hints.hints.iter().filter(in_range).collect()
            });
            // This fails if the client disconnected. `run` will return soon.
            let _ = self.client.send(Response::new_ok(id, hints).into());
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
        let hints = inlay_hints::inlay_hints(&program, &issues, &files);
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

fn diagnostics_in(file: &Rc<File>, issues: &[Issue]) -> Vec<Diagnostic> {
    issues
        .iter()
        .filter(|issue| Rc::ptr_eq(&issue.location.file, file))
        .map(to_diagnostic)
        .collect()
}

fn to_diagnostic(issue: &Issue) -> Diagnostic {
    let severity = match issue.severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Style | Severity::Silent => DiagnosticSeverity::INFORMATION,
    };
    diagnostic(to_lsp_range(&issue.location), severity, issue.text.clone())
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
