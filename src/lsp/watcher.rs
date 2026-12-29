//! Asks the client to send events when files change on disk, as they may be imported by the open documents.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_server::Request;
use lsp_types::Url;
use lsp_types::notification::{DidChangeWatchedFiles, Notification as _};
use lsp_types::request::{RegisterCapability, Request as _, UnregisterCapability};
use serde_json::{Value, json};

use super::file_path;
use crate::file::File;

/// Returns `None` if the client doesn't support it. `params` are the ones of `initialize`.
pub fn watch_files(params: &Value) -> Option<Request> {
    if !is_supported(params, "dynamicRegistration") {
        return None;
    }
    // Imports can have any extension. This only watches the workspace.
    let mut watchers = vec![json!({"globPattern": "**/*"})];
    if is_supported(params, "relativePatternSupport") {
        // Imports are also searched there, and effects are often opened without a workspace
        let effects = effects_dir().and_then(|path| Url::from_directory_path(path).ok());
        if let Some(uri) = effects {
            watchers.push(json!({"globPattern": {"baseUri": uri, "pattern": "**/*"}}));
        }
    }
    Some(register("watch-files", &json!(watchers)))
}

/// Watches the directories of the imports that are neither in the workspace nor in the Effects directory
pub struct ImportWatcher {
    /// Canonical paths of the directories that `watch_files` already watches, with their subdirectories
    roots: Vec<PathBuf>,
    /// ID of the registration of each directory
    watched: HashMap<PathBuf, String>,
    /// Number of requests, as each one needs a different ID
    request_count: usize,
}

impl ImportWatcher {
    /// Returns `None` if the client doesn't support it. `params` are the ones of `initialize`.
    pub fn new(params: &Value) -> Option<Self> {
        let is_supported = is_supported(params, "dynamicRegistration")
            && is_supported(params, "relativePatternSupport");
        is_supported.then(|| {
            let folders = params
                .pointer("/workspaceFolders")
                .and_then(Value::as_array);
            let folders = folders.into_iter().flatten().filter_map(|f| f.get("uri"));
            // Older clients only have one folder
            let uris = folders.chain(params.get("rootUri"));
            let roots = uris
                .filter_map(|uri| file_path(&Url::parse(uri.as_str()?).ok()?))
                .map(|path| File::canonical_path(&path))
                .chain(effects_dir().map(|path| File::canonical_path(&path.to_string_lossy())))
                .collect();
            Self {
                roots,
                watched: HashMap::new(),
                request_count: 0,
            }
        })
    }

    /// Returns the requests to send in order to only watch these directories (canonical paths), without their subdirectories
    pub fn update(&mut self, dirs: &HashSet<PathBuf>) -> Vec<Request> {
        let mut requests = Vec::new();
        for dir in dirs {
            if self.watched.contains_key(dir) || self.is_in_roots(dir) {
                continue;
            }
            let Ok(uri) = Url::from_directory_path(dir) else {
                continue;
            };
            let id = self.next_id("watch-imports");
            let watchers = json!([{"globPattern": {"baseUri": uri, "pattern": "*"}}]);
            requests.push(register(&id, &watchers));
            self.watched.insert(dir.clone(), id);
        }
        let (kept, removed): (HashMap<_, _>, HashMap<_, _>) = std::mem::take(&mut self.watched)
            .into_iter()
            .partition(|(dir, _)| dirs.contains(dir));
        self.watched = kept;
        if !removed.is_empty() {
            let registrations: Vec<_> = removed
                .values()
                .map(|id| json!({"id": id, "method": DidChangeWatchedFiles::METHOD}))
                .collect();
            requests.push(Request::new(
                self.next_id("unwatch-imports").into(),
                UnregisterCapability::METHOD.to_string(),
                // The typo is in the protocol
                json!({"unregisterations": registrations}),
            ));
        }
        requests
    }

    fn is_in_roots(&self, dir: &Path) -> bool {
        self.roots.iter().any(|root| dir.starts_with(root))
    }

    fn next_id(&mut self, name: &str) -> String {
        self.request_count += 1;
        format!("{name}-{}", self.request_count)
    }
}

fn is_supported(params: &Value, name: &str) -> bool {
    params
        .pointer("/capabilities/workspace/didChangeWatchedFiles")
        .and_then(|capabilities| capabilities.get(name))
        .and_then(Value::as_bool)
        == Some(true)
}

fn effects_dir() -> Option<PathBuf> {
    File::jsfx_effects_path().filter(|path| path.is_dir())
}

/// `id` is the one of the registration, and of the request
fn register(id: &str, watchers: &Value) -> Request {
    let params = json!({
        "registrations": [{
            "id": id,
            "method": DidChangeWatchedFiles::METHOD,
            "registerOptions": {"watchers": watchers},
        }],
    });
    let id = id.to_string().into();
    Request::new(id, RegisterCapability::METHOD.to_string(), params)
}
