use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::{
    CompletionItem, Diagnostic, DiagnosticSeverity, DiagnosticTag, Location, NumberOrString,
    Position, PublishDiagnosticsParams, Range, Url, WorkspaceEdit,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::run;

mod live;

/// Editor connected to a server that runs in another thread
struct Client {
    connection: Connection,
    server: JoinHandle<()>,
    /// Received while waiting for a response. Diagnostics can be sent at any time.
    received: RefCell<VecDeque<Message>>,
    /// Nothing is written to it. Not created, so imports are only found in open documents that were `save`d.
    dir: PathBuf,
}

impl Client {
    fn new() -> Self {
        Self::with_params(json!({"capabilities": {}}))
    }

    /// `params` are the ones of `initialize`
    fn with_params(params: Value) -> Self {
        let (server, connection) = Connection::memory();
        let dir = std::env::temp_dir().join(format!("jsfx-lint-{}", Uuid::new_v4()));
        let live_folder = dir.join(".jsfx-live");
        let server = thread::spawn(|| run(server, Some(live_folder)).unwrap());
        let client = Self {
            connection,
            server,
            received: RefCell::default(),
            dir,
        };
        let response = client.request("initialize", params);
        assert_eq!(response["capabilities"]["textDocumentSync"], 1);
        client.notify("initialized", json!({}));
        client
    }

    fn send(&self, message: impl Into<Message>) {
        self.connection.sender.send(message.into()).unwrap();
    }

    fn receive(&self) -> Message {
        let received = self.received.borrow_mut().pop_front();
        received.unwrap_or_else(|| self.receive_new())
    }

    /// Ignores the messages that were received while waiting for a response
    fn receive_new(&self) -> Message {
        let timeout = Duration::from_secs(30);
        self.connection.receiver.recv_timeout(timeout).unwrap()
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(Notification::new(method.to_string(), params));
    }

    fn request(&self, method: &str, params: Value) -> Value {
        self.send(Request::new(1.into(), method.to_string(), params));
        serde_json::to_value(self.response()).unwrap()["result"].clone()
    }

    /// Waits for the next response, and keeps the other messages for `receive`
    fn response(&self) -> Response {
        loop {
            match self.receive_new() {
                Message::Response(response) => return response,
                message => self.received.borrow_mut().push_back(message),
            }
        }
    }

    /// Waits for the next request of the server, which must be this one, and returns its parameters
    fn server_request(&self, method: &str) -> Value {
        let Message::Request(request) = self.receive() else {
            panic!("Expected a request");
        };
        assert_eq!(request.method, method);
        self.send(Response::new_ok(request.id, Value::Null));
        request.params
    }

    fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.dir.join(name)).unwrap()
    }

    fn save(&self, name: &str, text: &str) {
        let path = self.dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn open(&self, uri: &Url, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "jsfx", "version": 1, "text": text}}),
        );
    }

    fn change(&self, uri: &Url, version: i32, text: &str) {
        self.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]}),
        );
    }

    fn close(&self, uri: &Url) {
        self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri}}),
        );
    }

    /// Tells the server that a file was created (1), changed (2) or deleted (3) on disk
    fn file_event(&self, uri: &Url, change: i32) {
        self.notify(
            "workspace/didChangeWatchedFiles",
            json!({"changes": [{"uri": uri, "type": change}]}),
        );
    }

    /// Waits for the next diagnostics, which must be for this document and version
    fn diagnostics(&self, uri: &Url, version: impl Into<Option<i32>>) -> Vec<Diagnostic> {
        let Message::Notification(notification) = self.receive() else {
            panic!("Expected a notification");
        };
        assert_eq!(notification.method, "textDocument/publishDiagnostics");
        let params: PublishDiagnosticsParams = serde_json::from_value(notification.params).unwrap();
        assert_eq!((&params.uri, params.version), (uri, version.into()));
        params.diagnostics
    }

    /// Stops the server, which must not have sent anything else
    fn shutdown(self) {
        self.request("shutdown", Value::Null);
        self.notify("exit", Value::Null);
        self.server.join().unwrap();
        assert!(self.received.borrow().is_empty());
        assert!(self.connection.receiver.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn errors(diagnostics: &[Diagnostic]) -> Vec<&str> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Some(DiagnosticSeverity::ERROR))
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

#[test]
fn open_change_and_close() {
    let client = Client::new();
    // Neither needs to be saved
    for uri in [client.uri("a.jsfx"), Url::parse("untitled:a").unwrap()] {
        client.open(&uri, "desc:a\n@init\n/* é😀 */ foo();\n");
        let diagnostics = client.diagnostics(&uri, 1);
        assert_eq!(errors(&diagnostics).len(), 1, "{diagnostics:?}");
        // In UTF-16 code units
        let range = Range::new(Position::new(2, 10), Position::new(2, 13));
        assert!(diagnostics.iter().any(|issue| issue.range == range));

        client.change(&uri, 2, "desc:a\n@init\n");
        assert_eq!(client.diagnostics(&uri, 2), []);

        client.change(&uri, 3, "desc:a\n@init\nfoo();\n");
        assert_eq!(client.diagnostics(&uri, 3).len(), 1);
        client.close(&uri);
        assert_eq!(client.diagnostics(&uri, None), []);
    }
    client.shutdown();
}

#[test]
fn only_the_latest_version_is_linted() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\nfoo();\n");
    client.change(&uri, 2, "desc:a\n@init\nfoo(\n");
    client.change(&uri, 3, "desc:a\n@init\n");
    assert_eq!(client.diagnostics(&uri, 3), []);
    client.shutdown();
}

#[test]
fn outdated_results_are_dropped() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    // Takes 5 seconds, until the preprocessor is stopped
    client.open(&uri, "desc:a\n<? while(1) (1;); ?>\n");
    thread::sleep(Duration::from_secs(1));
    client.change(&uri, 2, "desc:a\n@init\n");
    assert_eq!(client.diagnostics(&uri, 2), []);
    client.shutdown();
}

#[test]
fn preprocessor_timeout_is_on_the_block() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:é😀\n<? while(1) (1;); ?>\n");
    let diagnostics = client.diagnostics(&uri, 1);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.contains("endless loop"));
    let range = Range::new(Position::new(1, 0), Position::new(1, 20));
    assert_eq!(diagnostics[0].range, range);
    client.shutdown();
}

#[test]
fn imports() {
    let client = Client::new();
    client.save("b.jsfx-inc", "@init\nfunction saved() (1;);\n");
    let effect = client.uri("a.jsfx");
    let import = client.uri("b.jsfx-inc");
    client.open(&effect, "desc:a\nimport b.jsfx-inc\n@init\nunsaved();\n");
    let diagnostics = client.diagnostics(&effect, 1);
    assert_eq!(errors(&diagnostics).len(), 1, "{diagnostics:?}");

    // The effect uses the unsaved text. The issues of the import are only shown there, once the effect is linted.
    client.open(
        &import,
        "@init\nfunction unsaved() (1;);\nunknown();\n@bad\n",
    );
    assert_eq!(client.diagnostics(&effect, 1), []);
    let diagnostics = client.diagnostics(&import, 1);
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("unknown"));
    assert!(diagnostics[1].message.contains("@bad"));

    // The effect uses the saved text again
    client.close(&import);
    assert_eq!(client.diagnostics(&import, None), []);
    assert_eq!(errors(&client.diagnostics(&effect, 1)).len(), 1);
    client.shutdown();
}

#[test]
fn imports_changed_on_disk() {
    let client = Client::new();
    let effect = client.uri("a.jsfx");
    let import = client.uri("lib/b.jsfx-inc");
    client.save("a.jsfx", "");
    client.open(&effect, "desc:a\nimport lib/b.jsfx-inc\n@init\nfoo();\n");
    // The import and the function
    assert_eq!(errors(&client.diagnostics(&effect, 1)).len(), 2);

    client.save("lib/b.jsfx-inc", "@init\nfunction foo() (1;);\n");
    client.file_event(&import, 1);
    assert_eq!(client.diagnostics(&effect, 1), []);

    client.save("lib/b.jsfx-inc", "@init\nfunction bar() (1;);\n");
    client.file_event(&client.uri("unrelated.txt"), 2);
    client.file_event(&import, 2);
    assert_eq!(errors(&client.diagnostics(&effect, 1)).len(), 1);

    // The text of the editor is used, not the one on disk
    client.open(&import, "@init\nfunction foo() (1;);\n");
    assert_eq!(client.diagnostics(&effect, 1), []);
    assert_eq!(client.diagnostics(&import, 1), []);
    client.file_event(&import, 2);
    client.close(&import);
    assert_eq!(client.diagnostics(&import, None), []);
    assert_eq!(errors(&client.diagnostics(&effect, 1)).len(), 1);

    // Only the directory is in the events
    let lib = client.dir.join("lib");
    std::fs::rename(&lib, client.dir.join("other")).unwrap();
    client.file_event(&client.uri("lib"), 3);
    // Only the Effects directory is searched
    assert_eq!(errors(&client.diagnostics(&effect, 1)).len(), 2);
    client.save("lib/b.jsfx-inc", "@init\nfunction foo() (1;);\n");
    client.file_event(&client.uri("lib"), 1);
    assert_eq!(client.diagnostics(&effect, 1), []);
    client.shutdown();
}

#[test]
fn watches_files_if_supported() {
    let watchers = |capabilities: Value| -> Option<Value> {
        let params =
            json!({"capabilities": {"workspace": {"didChangeWatchedFiles": capabilities}}});
        let request = super::watcher::watch_files(&params)?;
        assert_eq!(request.method, "client/registerCapability");
        let registration = request.params["registrations"][0].clone();
        assert_eq!(registration["method"], "workspace/didChangeWatchedFiles");
        Some(registration["registerOptions"]["watchers"].clone())
    };
    assert_eq!(watchers(Value::Null), None);
    assert_eq!(watchers(json!({"dynamicRegistration": false})), None);
    assert_eq!(
        watchers(json!({"dynamicRegistration": true})),
        Some(json!([{"globPattern": "**/*"}]))
    );
    // The second one depends on whether REAPER is installed
    let all = watchers(json!({"dynamicRegistration": true, "relativePatternSupport": true}));
    assert_eq!(all.unwrap()[0], json!({"globPattern": "**/*"}));
}

#[test]
fn watches_imports_outside_of_the_workspace() {
    let capabilities = json!({"dynamicRegistration": true, "relativePatternSupport": true});
    let root = std::env::temp_dir().join(format!("jsfx-lint-{}", Uuid::new_v4()));
    let client = Client::with_params(json!({
        "capabilities": {"workspace": {"didChangeWatchedFiles": capabilities}},
        "workspaceFolders": [{"uri": Url::from_file_path(&root).unwrap(), "name": "a"}],
    }));
    client.server_request("client/registerCapability");
    // The number of directories, as they are watched in any order
    let watched = |count: usize| -> Vec<(String, PathBuf)> {
        let mut watched: Vec<_> = (0..count)
            .map(|_| {
                let params = client.server_request("client/registerCapability");
                let registration = &params["registrations"][0];
                let pattern = &registration["registerOptions"]["watchers"][0]["globPattern"];
                assert_eq!(pattern["pattern"], "*");
                let uri = Url::parse(pattern["baseUri"].as_str().unwrap()).unwrap();
                let id = registration["id"].as_str().unwrap().to_string();
                (id, uri.to_file_path().unwrap())
            })
            .collect();
        watched.sort_by(|a, b| a.1.cmp(&b.1));
        watched
    };
    let unwatched = || {
        let params = client.server_request("client/unregisterCapability");
        let ids = params["unregisterations"].as_array().unwrap().iter();
        let mut ids: Vec<_> = ids.map(|r| r["id"].as_str().unwrap().to_string()).collect();
        ids.sort();
        ids
    };

    client.save("fx/a.jsfx", "");
    client.save("lib/b", "import c/d/e\n");
    let dir = client.dir.canonicalize().unwrap();
    let uri = client.uri("fx/a.jsfx");
    client.open(&uri, "desc:a\nimport ../lib/b\n");
    client.diagnostics(&uri, 1);
    let first = watched(2);
    assert_eq!(
        (&first[0].1, &first[1].1),
        (&dir.join("fx"), &dir.join("lib"))
    );

    // Only a part of the path of the missing import exists
    std::fs::create_dir(dir.join("lib/c")).unwrap();
    client.file_event(&client.uri("lib/c"), 1);
    let second = watched(1);
    assert_eq!(second[0].1, dir.join("lib/c"));
    client.save("lib/c/d/e", "");
    client.file_event(&client.uri("lib/c/d"), 1);
    let third = watched(1);
    assert_eq!(third[0].1, dir.join("lib/c/d"));
    // Nothing is missing in there anymore
    assert_eq!(unwatched(), [second[0].0.clone()]);

    client.close(&uri);
    client.diagnostics(&uri, None);
    let mut ids = [&first[0].0, &first[1].0, &third[0].0].map(String::clone);
    ids.sort();
    assert_eq!(unwatched(), ids);

    // Already watched
    let uri = Url::from_file_path(root.join("a.jsfx")).unwrap();
    client.open(&uri, "desc:a\n");
    client.diagnostics(&uri, 1);
    client.shutdown();
}

#[test]
fn settings() {
    let lints = json!({"unknown_function": "warning", "nope": "error"});
    let client = Client::with_params(json!({
        "capabilities": {},
        "initializationOptions": {"lints": lints},
    }));
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\nfoo();\n");
    let diagnostics = client.diagnostics(&uri, 1);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::WARNING));
    let code = NumberOrString::String("unknown_function".to_string());
    assert_eq!(diagnostics[0].code, Some(code));

    let change = |settings: Value| {
        client.notify(
            "workspace/didChangeConfiguration",
            json!({"settings": settings}),
        );
    };
    change(json!({"jsfx-lint": {"lints": {"unknown_function": "silent"}}}));
    assert_eq!(client.diagnostics(&uri, 1), []);
    // Not about this server
    change(Value::Null);
    change(json!({"other": {}}));
    // Back to the default
    change(json!({"jsfx-lint": {}}));
    assert_eq!(errors(&client.diagnostics(&uri, 1)).len(), 1);
    client.shutdown();
}

#[test]
fn completion() {
    let client = Client::new();
    client.save("b.jsfx-inc", "@init\nfunction imported() (1;);\n");
    let uri = client.uri("a.jsfx");
    client.open(
        &uri,
        "desc:a\nimport b.jsfx-inc\n@init\nx = 1;\nimported(x);\n",
    );
    client.diagnostics(&uri, 1);
    // Doesn't wait for the new text to be linted
    client.change(&uri, 2, "desc:a\nimport b.jsfx-inc\n@init\ny = (im\n");
    let labels = |uri: &Url| -> Vec<String> {
        let params = json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 7}});
        let items = client.request("textDocument/completion", params);
        let items: Vec<CompletionItem> = serde_json::from_value(items).unwrap();
        items.into_iter().map(|item| item.label).collect()
    };
    let found = labels(&uri);
    for label in ["imported", "y", "abs"] {
        assert!(found.iter().any(|other| other == label), "{label}");
    }
    assert!(!found.iter().any(|label| label == "x"));
    let item = json!({"label": "abs", "data": "abs"});
    let resolved = client.request("completionItem/resolve", item);
    let doc = resolved["documentation"]["value"].as_str().unwrap();
    assert!(doc.contains("absolute value"), "{doc}");
    assert!(labels(&client.uri("unknown.jsfx")).is_empty());
    client.diagnostics(&uri, 2);
    client.shutdown();
}

#[test]
fn signature_help() {
    let client = Client::new();
    client.save("b.jsfx-inc", "@init\nfunction imported(a, b) (a + b;);\n");
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\nimport b.jsfx-inc\n@init\nimported(1, 2);\n");
    client.diagnostics(&uri, 1);
    // Doesn't wait for the new text to be linted
    let text = "desc:a\nimport b.jsfx-inc\n@init\nx = imported(1, max(2, ";
    client.change(&uri, 2, text);
    let help = |character: u32| {
        let position = json!({"line": 3, "character": character});
        let params = json!({"textDocument": {"uri": uri}, "position": position});
        client.request("textDocument/signatureHelp", params)
    };
    assert_eq!(help(0), Value::Null);
    let imported = help(16);
    assert_eq!(imported["signatures"][0]["label"], "imported(a, b)");
    assert_eq!(imported["activeParameter"], 1);
    let max = help(23);
    assert_eq!(max["signatures"][0]["label"], "max(x, y)");
    let param = &max["signatures"][0]["parameters"][1];
    assert_eq!(param["label"], json!([7, 8]));
    assert_eq!(param["documentation"]["value"], "Values to compare");
    client.diagnostics(&uri, 2);
    client.shutdown();
}

#[test]
fn definition() {
    let client = Client::new();
    let import = "desc:b\n<? printf(\"\\n\\n\"); ?>\n@init\n/* é😀 */ function imported(a) (this.x = a;);\nglobal = 1;\n<? printf(\"generated = 1;\"); ?>\n";
    client.save("lib/b.jsfx-inc", import);
    let uri = client.uri("a.jsfx");
    let text = "desc:a\nimport lib/../lib/b.jsfx-inc\nimport unknown.jsfx-inc\n@init\no.imported(1);\nglobal = 2;\ngenerated;\n";
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    // Doesn't wait for the new text to be linted, and it can't be parsed
    client.change(&uri, 2, &format!("{text}y = 1; (y"));

    let definitions = |uri: &Url, line: u32, character: u32| -> Vec<Location> {
        let params = json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}});
        let locations = client.request("textDocument/definition", params);
        serde_json::from_value(locations).unwrap()
    };
    let location = |uri: &Url, start: (u32, u32), end: (u32, u32)| {
        let range = Range::new(Position::new(start.0, start.1), Position::new(end.0, end.1));
        vec![Location::new(uri.clone(), range)]
    };
    let import = client.uri("lib/b.jsfx-inc");
    assert_eq!(definitions(&uri, 1, 9), location(&import, (0, 0), (0, 0)));
    assert_eq!(definitions(&uri, 2, 9), []);
    // In the raw source, in UTF-16 code units
    assert_eq!(definitions(&uri, 4, 4), location(&import, (3, 19), (3, 27)));
    assert_eq!(definitions(&uri, 5, 0), location(&import, (4, 0), (4, 6)));
    // The entire block
    assert_eq!(definitions(&uri, 6, 0), location(&import, (5, 0), (5, 31)));
    assert_eq!(definitions(&uri, 7, 9), location(&uri, (7, 0), (7, 1)));
    assert_eq!(definitions(&client.uri("unknown.jsfx"), 0, 0), []);
    client.diagnostics(&uri, 2);
    client.shutdown();
}

/// Imports are searched next to the last file that was loaded, so they depend on the previous ones
#[test]
fn definition_of_imports() {
    let client = Client::new();
    let import = "import lib/b.inc\nimport c.inc\n@init\n";
    client.save("c.inc", "@init\n");
    client.save("lib/b.inc", "@init\n");
    client.save("lib/c.inc", "@init\n");
    client.save("d.inc", import);
    let definitions = |uri: &Url, line: u32| -> Vec<Url> {
        let position = Position::new(line, 8);
        let params = json!({"textDocument": {"uri": uri}, "position": position});
        let locations = client.request("textDocument/definition", params);
        let locations: Vec<Location> = serde_json::from_value(locations).unwrap();
        locations.into_iter().map(|found| found.uri).collect()
    };
    let (near, in_lib) = (client.uri("c.inc"), client.uri("lib/c.inc"));
    let effect = client.uri("a.jsfx");
    client.open(&effect, "desc:a\nimport lib/b.inc\nimport c.inc\n@init\n");
    client.diagnostics(&effect, 1);
    assert_eq!(definitions(&effect, 1), [client.uri("lib/b.inc")]);
    assert_eq!(definitions(&effect, 2), [in_lib.clone()]);
    client.close(&effect);
    client.diagnostics(&effect, None);

    // From an import, it depends on the effect
    let import_uri = client.uri("d.inc");
    client.open(&import_uri, import);
    client.diagnostics(&import_uri, 1);
    assert_eq!(definitions(&import_uri, 1), [in_lib]);
    // `lib/b.inc` is already loaded, so `d.inc` is the last one
    client.open(
        &effect,
        "desc:a\nimport lib/b.inc\nimport ../d.inc\n@init\n",
    );
    client.diagnostics(&effect, 1);
    assert_eq!(definitions(&import_uri, 0), [client.uri("lib/b.inc")]);
    assert_eq!(definitions(&import_uri, 1), [near]);
    client.shutdown();
}

#[test]
fn references_hover_outline_and_highlighting() {
    let client = Client::new();
    client.save(
        "b.jsfx-inc",
        "@init\nfunction imported() (glob = 1;);\n/* é😀 */ imported();\n<? printf(\"glob;glob;\"); ?>\n",
    );
    let uri = client.uri("a.jsfx");
    let text = "desc:a\nimport b.jsfx-inc\n@init\nimported();\nglob;\n";
    client.open(&uri, text);
    client.diagnostics(&uri, 1);

    let import = client.uri("b.jsfx-inc");
    let references = |line: u32, include_declaration: bool| -> Vec<(Url, u32, u32)> {
        let params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": 0},
            "context": {"includeDeclaration": include_declaration},
        });
        let locations = client.request("textDocument/references", params);
        let locations: Vec<Location> = serde_json::from_value(locations).unwrap();
        locations
            .into_iter()
            .map(|location| {
                let start = location.range.start;
                (location.uri, start.line, start.character)
            })
            .collect()
    };
    let in_document = (uri.clone(), 3, 0);
    let call_in_import = (import.clone(), 2, 10);
    assert_eq!(
        references(3, true),
        [
            in_document.clone(),
            (import.clone(), 1, 9),
            call_in_import.clone()
        ]
    );
    assert_eq!(references(3, false), [in_document, call_in_import]);
    // The generated ones are only listed once
    assert_eq!(
        references(4, true),
        [
            (uri.clone(), 4, 0),
            (import.clone(), 1, 21),
            (import.clone(), 3, 0)
        ]
    );
    assert_eq!(references(0, true), []);

    let params = json!({"textDocument": {"uri": uri}, "position": {"line": 3, "character": 2}});
    let hover = client.request("textDocument/hover", params);
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(value.contains("function imported()") && value.contains("b.jsfx-inc"));
    let params = json!({"textDocument": {"uri": uri}, "position": {"line": 0, "character": 2}});
    assert_eq!(
        client.request("textDocument/hover", params.clone()),
        Value::Null
    );

    let symbols = client.request("textDocument/documentSymbol", params);
    assert_eq!(symbols[0]["name"], "@init");

    let params = json!({"textDocument": {"uri": uri}});
    let tokens = client.request("textDocument/semanticTokens/full", params);
    // `imported` is a function, and `glob` a global variable
    let expected = json!([3, 0, 8, 3, 0, 1, 0, 4, 0, 2]);
    assert_eq!(tokens["data"], expected);
    client.shutdown();
}

#[test]
fn rename() {
    let client = Client::new();
    let import_text = "/* é😀 */\n@init\nfunction set() (this.a = glob = 1;);\n/* é😀 */ glob;\n<? printf(\"generated;\"); ?>\n";
    client.save("b.jsfx-inc", import_text);
    let uri = client.uri("a.jsfx");
    let text = "slider1:foo=0<0,1,1>foo\nimport b.jsfx-inc\n@init\nobj.set();\nobj.a = glob;\ngenerated;\n";
    let import = client.uri("b.jsfx-inc");
    client.open(&uri, text);
    client.diagnostics(&uri, 1);

    let request = |method: &str, uri: &Url, line: u32, character: u32| {
        let params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": line, "character": character},
            "newName": "new",
        });
        client.send(Request::new(1.into(), method.to_string(), params));
        client.response().response_result
    };
    let rename = |uri: &Url, line: u32, character: u32| {
        let edit = request("textDocument/rename", uri, line, character).unwrap();
        let edit: WorkspaceEdit = serde_json::from_value(edit).unwrap();
        let mut edits: Vec<_> = edit
            .changes
            .unwrap()
            .into_iter()
            .flat_map(|(uri, edits)| edits.into_iter().map(move |edit| (uri.clone(), edit)))
            .map(|(uri, edit)| {
                let start = edit.range.start;
                (uri, start.line, start.character, edit.new_text)
            })
            .collect();
        edits.sort();
        edits
    };
    let edit = |uri: &Url, line: u32, character: u32, text: &str| {
        (uri.clone(), line, character, text.to_string())
    };

    let prepared = request("textDocument/prepareRename", &uri, 4, 5).unwrap();
    let range = Range::new(Position::new(4, 4), Position::new(4, 5));
    assert_eq!(prepared, json!({"range": range, "placeholder": "a"}));
    let function = [edit(&uri, 3, 4, "new"), edit(&import, 2, 9, "new")];
    assert_eq!(rename(&uri, 3, 5), function);

    // The import is only on disk
    let member = [edit(&uri, 4, 4, "new"), edit(&import, 2, 21, "new")];
    assert_eq!(rename(&uri, 4, 4), member);
    let global = [
        edit(&uri, 4, 8, "new"),
        edit(&import, 2, 25, "new"),
        edit(&import, 3, 10, "new"),
    ];
    assert_eq!(rename(&uri, 4, 9), global);
    let error = request("textDocument/rename", &uri, 5, 0).unwrap_err();
    assert!(error.message.contains("b.jsfx-inc:5"), "{}", error.message);

    // From the import, once it's open
    client.open(&import, import_text);
    client.diagnostics(&import, 1);
    assert_eq!(rename(&import, 2, 21), member);
    assert_eq!(rename(&import, 3, 11), global);
    assert_eq!(rename(&import, 2, 10), function);
    client.shutdown();
}

#[test]
fn rename_with_confirmation() {
    let rename = |capabilities: Value, new_name: &str| {
        let client = Client::with_params(json!({"capabilities": capabilities}));
        let uri = client.uri("a.jsfx");
        client.open(
            &uri,
            "@init\nfunction set() (this.a = 1);\nfunction get() (this.a + this.b);\n",
        );
        client.diagnostics(&uri, 1);
        let params = json!({
            "textDocument": {"uri": uri},
            "position": {"line": 1, "character": 21},
            "newName": new_name,
        });
        client.send(Request::new(
            1.into(),
            "textDocument/rename".to_string(),
            params,
        ));
        let result = client.response().response_result;
        client.shutdown();
        (uri, result)
    };
    let range =
        |line, start| Range::new(Position::new(line, start), Position::new(line, start + 1));
    let certain = json!({"range": range(1, 21), "newText": "new"});

    let with_annotations = json!({"workspace": {"workspaceEdit": {
        "documentChanges": true,
        "changeAnnotationSupport": {"groupsOnLabel": true},
    }}});
    let (uri, edit) = rename(with_annotations.clone(), "new");
    let id = "May be another variable: Depends on functions that are never called";
    assert_eq!(
        edit.unwrap(),
        json!({
            "documentChanges": [{
                "textDocument": {"uri": uri, "version": null},
                "edits": [certain, {"range": range(2, 21), "newText": "new", "annotationId": id}],
            }],
            "changeAnnotations": {id: {
                "label": "May be another variable",
                "needsConfirmation": true,
                "description": "Depends on functions that are never called",
            }},
        })
    );
    let edit = rename(with_annotations, "b").1.unwrap();
    let edits = edit["documentChanges"][0]["edits"].as_array().unwrap();
    assert!(edits.iter().all(|edit| edit["annotationId"].is_string()));

    // Only what is certain
    let (uri, edit) = rename(json!({}), "new");
    assert_eq!(edit.unwrap(), json!({"changes": {uri.as_str(): [certain]}}));
    let error = rename(json!({}), "b").1.unwrap_err();
    assert!(error.message.contains("may already be used"));
}

#[test]
fn hover_shows_constants() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let hover = |line: u32, character: u32| {
        let position = json!({"line": line, "character": character});
        let params = json!({"textDocument": {"uri": uri}, "position": position});
        let hover = client.request("textDocument/hover", params);
        let value = hover["contents"]["value"].as_str().unwrap();
        value.lines().nth(1).unwrap().to_string()
    };
    let text = "slider3:foo=0<0,1,1>Foo\n@init\na = 1 / 3; s = \"a long string that is truncated\"; o.b = 2;\n\
        x = A;\nx = s;\nx = o.b;\nx = spl0;\nx = x;\nx = slider3;\nx = foo;\n";
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    // Not rounded or truncated, unlike inlay hints
    assert_eq!(hover(3, 4), "A = 0.3333333333333333");
    assert_eq!(hover(4, 4), "s = \"a long string that is truncated\"");
    assert_eq!(hover(5, 6), "o.b = 2");
    // Not constant
    assert_eq!(hover(6, 4), "spl0");
    assert_eq!(hover(7, 4), "x");
    assert_eq!(hover(9, 4), "slider3:foo=0<0,1,1>Foo");

    // The value may have changed, until the new text is linted
    client.change(&uri, 2, "@init\na = 2;\n\nx = A;\n");
    assert_eq!(hover(3, 4), "A");
    client.diagnostics(&uri, 2);
    assert_eq!(hover(3, 4), "A = 2");
    client.shutdown();
}

#[test]
fn inlay_hints() {
    let client = Client::with_params(json!({
        "initializationOptions": {"inlayHints": {"constants": true}},
    }));
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\na = 1;\nx = a;\nx = a;\n");
    client.diagnostics(&uri, 1);
    let params = |uri: &Url, last_line: u32| {
        let end = json!({"line": last_line, "character": 0});
        json!({"textDocument": {"uri": uri}, "range": {"start": {"line": 0, "character": 0}, "end": end}})
    };
    let method = "textDocument/inlayHint";
    let hints = client.request(method, params(&uri, 5));
    assert_eq!(hints.as_array().unwrap().len(), 2);
    assert_eq!(hints[0]["label"], "1");
    assert_eq!(hints[0]["position"], json!({"line": 3, "character": 5}));
    // Only in the range
    let hints = client.request(method, params(&uri, 4));
    assert_eq!(hints.as_array().unwrap().len(), 1);

    // Waits for the new text to be linted
    client.change(&uri, 2, "desc:a\n@init\na = 2;\nx = a;\n");
    client.send(Request::new(2.into(), method.into(), params(&uri, 5)));
    client.diagnostics(&uri, 2);
    let Message::Response(response) = client.receive() else {
        panic!("Expected a response");
    };
    assert_eq!(response.id, 2.into());
    let response = serde_json::to_value(response).unwrap();
    assert_eq!(response["result"][0]["label"], "2");

    let unknown = client.uri("unknown.jsfx");
    assert_eq!(client.request(method, params(&unknown, 5)), json!([]));

    // The missing import could write to the variable
    client.change(&uri, 3, "desc:a\nimport c.jsfx-inc\n@init\nx = a;\n");
    client.diagnostics(&uri, 3);
    assert_eq!(client.request(method, params(&uri, 5)), json!([]));

    client.shutdown();
}

#[test]
fn hint_settings() {
    let client = Client::with_params(json!({
        "capabilities": {"workspace": {"inlayHint": {"refreshSupport": true}}},
        "initializationOptions": {"inlayHints": {"parameterNames": false}},
    }));
    let uri = client.uri("a.jsfx");
    client.open(
        &uri,
        "desc:a\n@init\nfunction f(size) (this.a = size);\no.f(1);\n",
    );
    client.diagnostics(&uri, 1);
    let labels = || {
        let range =
            json!({"start": {"line": 0, "character": 0}, "end": {"line": 9, "character": 0}});
        let params = json!({"textDocument": {"uri": uri}, "range": range});
        let hints = client.request("textDocument/inlayHint", params);
        let hints = hints.as_array().unwrap().iter();
        hints
            .map(|hint| hint["label"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(), [""; 0]);

    // The defaults
    client.notify(
        "workspace/didChangeConfiguration",
        json!({"settings": {"jsfx-lint": {}}}),
    );
    client.server_request("workspace/inlayHint/refresh");
    assert_eq!(labels(), ["size:"]);
    client.shutdown();
}

/// Returns the lines and the resolved commands
fn lenses(client: &Client, uri: &Url) -> Vec<(u64, Value)> {
    let params = json!({"textDocument": {"uri": uri}});
    let lenses = client.request("textDocument/codeLens", params);
    let lenses = lenses.as_array().unwrap().iter();
    lenses
        .map(|lens| {
            let lens = client.request("codeLens/resolve", lens.clone());
            let line = lens["range"]["start"]["line"].as_u64().unwrap();
            (line, lens["command"].clone())
        })
        .collect()
}

#[test]
fn reference_lenses() {
    let client = Client::with_params(json!({
        "capabilities": {"workspace": {"codeLens": {"refreshSupport": true}}},
        "initializationOptions": {"showReferences": true},
    }));
    // The diagnostics of the import can also change
    let wait_for_refresh = || {
        loop {
            match client.receive() {
                Message::Notification(notification) => {
                    assert_eq!(notification.method, "textDocument/publishDiagnostics");
                }
                Message::Request(request) => {
                    assert_eq!(request.method, "workspace/codeLens/refresh");
                    return client.send(Response::new_ok(request.id, Value::Null));
                }
                Message::Response(_) => panic!("Expected a refresh"),
            }
        }
    };
    let titles = |uri: &Url| -> Vec<(u64, String)> {
        let lenses = lenses(&client, uri).into_iter();
        lenses
            .map(|(line, command)| (line, command["title"].as_str().unwrap().to_string()))
            .collect()
    };
    let import_text =
        "@init\nfunction f() (1;);\nfunction g(a) (a);\nfunction g(a, b) (a + b);\ng(f());\n";
    client.save("lens.jsfx-inc", import_text);
    let import = client.uri("lens.jsfx-inc");
    client.open(&import, import_text);
    client.diagnostics(&import, 1);
    let alone = [(1, "1 reference"), (2, "1 reference"), (3, "0 references")];
    let alone = alone.map(|(line, title)| (line, title.to_string()));
    assert_eq!(titles(&import), alone);

    // Also counts the ones of the effect, once it's linted
    let effect = client.uri("a.jsfx");
    let effect_text = "desc:a\nimport lens.jsfx-inc\n@init\no.f();\nx = (\n";
    client.open(&effect, effect_text);
    client.diagnostics(&effect, 1);
    wait_for_refresh();
    let commands = lenses(&client, &import);
    let range = |line: u32, start: u32| json!({"start": {"line": line, "character": start}, "end": {"line": line, "character": start + 1}});
    let in_effect =
        json!({"start": {"line": 3, "character": 0}, "end": {"line": 3, "character": 3}});
    assert_eq!(
        commands[0].1,
        json!({
            "title": "2 references",
            "command": "jsfx-lint.showReferences",
            "arguments": [
                import,
                {"line": 1, "character": 9},
                [{"uri": import, "range": range(4, 2)}, {"uri": effect, "range": in_effect}],
            ],
        })
    );
    // Nothing to show
    assert_eq!(
        commands[2].1,
        json!({"title": "0 references", "command": ""})
    );

    client.close(&effect);
    client.diagnostics(&effect, None);
    wait_for_refresh();
    assert_eq!(titles(&import), alone);

    client.notify(
        "workspace/didChangeConfiguration",
        json!({"settings": {"jsfx-lint": {"codeLens": {"references": false}}}}),
    );
    wait_for_refresh();
    assert_eq!(titles(&import), []);
    client.shutdown();
}

#[test]
fn reference_lenses_without_command() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "@init\nfunction f() (1;);\nf();\n");
    client.diagnostics(&uri, 1);
    let expected = json!({"title": "1 reference", "command": ""});
    assert_eq!(lenses(&client, &uri), [(1, expected)]);
    client.shutdown();
}

#[test]
fn colors() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "desc:a\n@gfx\nred = 1;\ngfx_set(1, 0, 0);\ngfx_set(red, 0, 0);\n";
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    let method = "textDocument/documentColor";
    let params = json!({"textDocument": {"uri": uri}});
    let colors = client.request(method, params.clone());
    let red = json!({"red": 1.0, "green": 0.0, "blue": 0.0, "alpha": 1.0});
    let range = |line: u32, end: u32| json!({"start": {"line": line, "character": 0}, "end": {"line": line, "character": end}});
    assert_eq!(
        colors,
        json!([
            {"range": range(3, 16), "color": red, "isEditable": true},
            {"range": range(4, 18), "color": red, "isEditable": false},
        ])
    );

    let present = |range: Value| {
        let color = json!({"red": 0.0, "green": 0.2, "blue": 0.0, "alpha": 1.0});
        let params = json!({"textDocument": {"uri": uri}, "range": range, "color": color});
        client.request("textDocument/colorPresentation", params)
    };
    let presentations = present(range(3, 16));
    assert_eq!(presentations[0]["label"], "gfx_set(0, 0.2, 0)");
    assert_eq!(presentations[0]["textEdit"]["newText"], "0, 0.2, 0");
    assert_eq!(present(range(4, 18)), json!([]));

    // Literals don't need code that can be parsed
    client.change(&uri, 2, &format!("{text}(\n"));
    client.send(Request::new(2.into(), method.into(), params));
    client.diagnostics(&uri, 2);
    let Message::Response(response) = client.receive() else {
        panic!("Expected a response");
    };
    let response = serde_json::to_value(response).unwrap();
    assert_eq!(response["result"].as_array().unwrap().len(), 1);

    let unknown = json!({"textDocument": {"uri": client.uri("unknown.jsfx")}});
    assert_eq!(client.request(method, unknown), json!([]));
    client.shutdown();
}

#[test]
fn only_the_effects_that_use_an_import_are_linted_again() {
    let client = Client::new();
    client.save("b.jsfx-inc", "import c.jsfx-inc\n@init\n");
    client.save("c.jsfx-inc", "@init\n");
    let user = client.uri("a.jsfx");
    let other = client.uri("other.jsfx");
    client.open(&user, "desc:a\nimport b.jsfx-inc\n@init\nf();\n");
    assert_eq!(errors(&client.diagnostics(&user, 1)).len(), 1);
    client.open(&other, "desc:a\nimport later.jsfx-inc\n@init\n");
    assert_eq!(errors(&client.diagnostics(&other, 1)).len(), 1);

    // Through another import
    let import = client.uri("c.jsfx-inc");
    client.open(&import, "@init\nfunction f() (1;);\n");
    assert_eq!(client.diagnostics(&user, 1), []);
    assert_eq!(client.diagnostics(&import, 1), []);
    // The import that was missing now exists
    client.save("later.jsfx-inc", "");
    let later = client.uri("later.jsfx-inc");
    client.open(&later, "@init\n");
    assert_eq!(client.diagnostics(&other, 1), []);
    assert_eq!(client.diagnostics(&later, 1), []);
    client.shutdown();
}

#[test]
fn other_locations_are_hints() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "desc:a\n@init\nx = y;\nx = y;\n<? printf(\"x = y;\") ?>\n";
    client.open(&uri, text);
    let mut found: Vec<_> = client
        .diagnostics(&uri, 1)
        .into_iter()
        .map(|issue| {
            let is_faded = issue.tags == Some(vec![DiagnosticTag::UNNECESSARY]);
            let Position { line, character } = issue.range.start;
            (line, character, issue.severity.unwrap(), is_faded)
        })
        .collect();
    found.sort_by_key(|issue| (issue.0, issue.1));
    let (warning, hint) = (DiagnosticSeverity::WARNING, DiagnosticSeverity::HINT);
    // Not in the generated code
    let expected = [
        (2, 0, warning, true),
        (2, 4, warning, false),
        (3, 0, hint, true),
        (3, 4, hint, false),
    ];
    assert_eq!(found, expected);
    client.shutdown();
}

#[test]
fn imports_are_linted_through_effects() {
    let client = Client::new();
    let text = "@init\nfunction lib() (from_a(); 1;);\nx = 1;\n";
    client.save("lib.jsfx-inc", text);
    let import = client.uri("lib.jsfx-inc");
    // Same as any other file if nothing imports it
    client.open(&import, text);
    let alone = client.diagnostics(&import, 1);
    assert!(
        alone
            .iter()
            .any(|issue| issue.message.contains("lib() is never used"))
    );

    // `x` is never read, and the function is defined too late
    let a = client.uri("a.jsfx");
    client.open(&a, "desc:a\nimport lib.jsfx-inc\n@init\nlib();\n");
    client.diagnostics(&a, 1);
    let messages = |diagnostics: &[Diagnostic]| -> Vec<String> {
        let messages = diagnostics.iter().map(|issue| issue.message.clone());
        messages.collect()
    };
    let found = messages(&client.diagnostics(&import, 1));
    assert!(
        found.iter().any(|text| text.contains("from_a")),
        "{found:?}"
    );
    assert!(found.iter().any(|text| text.contains("`x` is never read")));

    // This one reads `x`, so only the error is left
    let b = client.uri("b.jsfx");
    client.open(
        &b,
        "desc:b\nimport lib.jsfx-inc\n@init\nlib();\n@block\nspl0 = x;\n",
    );
    client.diagnostics(&b, 1);
    let found = messages(&client.diagnostics(&import, 1));
    assert!(
        found.iter().any(|text| text.contains("from_a")),
        "{found:?}"
    );
    assert!(!found.iter().any(|text| text.contains("`x`")), "{found:?}");

    client.close(&b);
    client.diagnostics(&b, None);
    let found = messages(&client.diagnostics(&import, 1));
    assert!(found.iter().any(|text| text.contains("`x` is never read")));

    // Not imported anymore
    client.change(&a, 2, "desc:a\n@init\n");
    client.diagnostics(&a, 2);
    assert_eq!(client.diagnostics(&import, 1), alone);
    client.shutdown();
}

#[test]
fn extensions_do_not_matter() {
    let client = Client::new();
    let messages = |uri: &Url| -> Vec<String> {
        let diagnostics = client.diagnostics(uri, 1);
        diagnostics.into_iter().map(|issue| issue.message).collect()
    };
    let lib = "import nested.txt\n@init\nfunction f() (from_effect = nested(););\n";
    let nested = "@init\nfunction nested() (2;);\n";
    client.save("lib", lib);
    client.save("nested.txt", nested);
    let (lib_uri, nested_uri) = (client.uri("lib"), client.uri("nested.txt"));
    client.open(&nested_uri, nested);
    assert_eq!(messages(&nested_uri), ["function nested() is never used"]);
    client.open(&lib_uri, lib);
    assert!(messages(&lib_uri).contains(&"function f() is never used".to_string()));
    assert_eq!(messages(&nested_uri), [""; 0]);
    // The nested import is also seen through the effect, not only through `lib`
    let effect = client.uri("effect.jsfx-inc");
    client.open(
        &effect,
        "import lib\n@init\nf(); spl0 = from_effect; nested();\n",
    );
    messages(&effect);
    assert_eq!(messages(&lib_uri), [""; 0]);
    client.shutdown();
}

#[test]
fn files_that_import_each_other() {
    let client = Client::new();
    let (a, b) = (client.uri("a.jsfx"), client.uri("b.jsfx"));
    let (text_a, text_b) = (
        "import b.jsfx\n@init\nbad_a();\n",
        "import a.jsfx\n@init\nbad_b();\n",
    );
    client.save("a.jsfx", text_a);
    client.save("b.jsfx", text_b);
    client.open(&a, text_a);
    assert_eq!(errors(&client.diagnostics(&a, 1)).len(), 1);
    client.open(&b, text_b);
    assert_eq!(errors(&client.diagnostics(&b, 1)).len(), 1);
    client.shutdown();
}

#[test]
fn hints_of_imports() {
    let client = Client::with_params(json!({
        "initializationOptions": {"inlayHints": {"constants": true}},
    }));
    let text = "@gfx\ny = SIZE;\nz = OTHER;\ny = gain;\n";
    client.save("lib.jsfx-inc", text);
    let import = client.uri("lib.jsfx-inc");
    let a = client.uri("a.jsfx");
    let b = client.uri("b.jsfx");
    let effect = |other: i32| {
        format!(
            "slider1:gain=0<0,1,1>Gain\nimport lib.jsfx-inc\n@init\nSIZE = 8; OTHER = {other};\n"
        )
    };
    let labels = || -> Vec<String> {
        let range =
            json!({"start": {"line": 0, "character": 0}, "end": {"line": 9, "character": 0}});
        let params = json!({"textDocument": {"uri": import}, "range": range});
        let hints = client.request("textDocument/inlayHint", params);
        let hints = hints.as_array().unwrap().iter();
        hints
            .map(|hint| hint["label"].as_str().unwrap().to_string())
            .collect()
    };
    client.open(&a, &effect(1));
    client.diagnostics(&a, 1);
    client.open(&import, text);
    client.diagnostics(&import, 1);
    assert_eq!(labels(), ["8", "1", "slider1"]);
    let position = json!({"line": 1, "character": 5});
    let params = json!({"textDocument": {"uri": import}, "position": position});
    let hover = client.request("textDocument/hover", params);
    let value = hover["contents"]["value"].as_str().unwrap();
    assert!(value.contains("SIZE = 8"), "{value}");

    // Only the values that are the same in both effects. The diagnostics are also the same, so they are not sent again.
    client.open(&b, &effect(2));
    client.diagnostics(&b, 1);
    assert_eq!(labels(), ["8", "slider1"]);
    client.shutdown();
}

#[test]
fn refreshes_hints_and_colors() {
    let client = Client::with_params(json!({
        "capabilities": {"workspace": {"inlayHint": {"refreshSupport": true}}},
        "initializationOptions": {"colorsChanged": true, "inlayHints": {"constants": true, "parameterNames": false}},
    }));
    let next_refresh = || {
        let Message::Request(request) = client.receive() else {
            panic!("Expected a request");
        };
        assert_eq!(request.method, "workspace/inlayHint/refresh");
        client.send(Response::new_ok(request.id.clone(), Value::Null));
        request.id
    };
    let next_colors_changed = |uri: &Url| {
        let Message::Notification(notification) = client.receive() else {
            panic!("Expected a notification");
        };
        assert_eq!(notification.method, "jsfx-lint/colorsChanged");
        assert_eq!(notification.params, json!({"uri": uri}));
    };
    let import_text = |red: &str| format!("@init\nred = {red};\n");
    client.save("refreshed.jsfx-inc", &import_text("0"));
    let effect = client.uri("a.jsfx");
    let import = client.uri("refreshed.jsfx-inc");
    // The editor requests the hints of a new text itself
    client.open(
        &effect,
        "desc:a\nimport refreshed.jsfx-inc\n@gfx\ngfx_set(red, 0, 0);\n",
    );
    client.diagnostics(&effect, 1);
    client.open(&import, &import_text("0"));
    client.diagnostics(&import, 1);

    // The effect shows other values when the import changes
    client.change(&import, 2, &import_text("1"));
    next_colors_changed(&effect);
    client.diagnostics(&import, 2);
    let first = next_refresh();
    let range = json!({"start": {"line": 0, "character": 0}, "end": {"line": 9, "character": 0}});
    let params = json!({"textDocument": {"uri": effect}, "range": range});
    let hints = client.request("textDocument/inlayHint", params);
    assert_eq!(hints[0]["label"], "1");

    // Nothing to refresh if the values are the same
    client.change(&import, 3, &import_text("1 "));
    client.diagnostics(&import, 3);

    client.change(&import, 4, &import_text("0.5"));
    next_colors_changed(&effect);
    client.diagnostics(&import, 4);
    assert_ne!(next_refresh(), first);
    client.shutdown();
}

#[test]
fn refreshes_hints_of_imports() {
    let client = Client::with_params(json!({
        "capabilities": {"workspace": {"inlayHint": {"refreshSupport": true}}},
        "initializationOptions": {"inlayHints": {"constants": true}},
    }));
    let text = "@gfx\ny = SIZE;\n";
    client.save("refreshed.jsfx-inc", text);
    let import = client.uri("refreshed.jsfx-inc");
    let effect = client.uri("a.jsfx");
    client.open(&import, text);
    client.diagnostics(&import, 1);
    let effect_text =
        |size: i32| format!("desc:a\nimport refreshed.jsfx-inc\n@init\nSIZE = {size};\n");
    let expect_refresh = |version: i32| {
        // The diagnostics of the import can also change
        let mut is_effect_published = false;
        loop {
            match client.receive() {
                Message::Notification(notification) => {
                    let params = &notification.params;
                    is_effect_published |=
                        params["uri"] == json!(effect) && params["version"] == version;
                }
                Message::Request(request) => {
                    assert_eq!(request.method, "workspace/inlayHint/refresh");
                    break;
                }
                Message::Response(_) => panic!("Expected a refresh"),
            }
        }
        assert!(is_effect_published);
    };
    client.open(&effect, &effect_text(8));
    expect_refresh(1);
    client.change(&effect, 2, &effect_text(9));
    expect_refresh(2);
    client.shutdown();
}

#[test]
fn symbols_of_the_effects_from_an_import() {
    let client = Client::new();
    let text = "@init\nfunction lib() (glob; foo; helper(););\n@gfx\nlater();\n";
    client.save("lib.jsfx-inc", text);
    client.save("helpers.jsfx-inc", "@init\nfunction helper() (1;);\n");
    let import = client.uri("lib.jsfx-inc");
    let helpers = client.uri("helpers.jsfx-inc");
    let effect = |name: &str| {
        let uri = client.uri(name);
        client.open(
            &uri,
            "slider1:foo=0<0,1,1>Foo\nimport helpers.jsfx-inc\nimport lib.jsfx-inc\n@init\nglob = 1; lib();\nfunction later() (2;);\n",
        );
        client.diagnostics(&uri, 1);
        uri
    };
    let a = effect("a.jsfx");
    let b = effect("b.jsfx");
    client.open(&import, text);
    client.diagnostics(&import, 1);

    let request = |method: &str, line: u32, character: u32| {
        let params = json!({
            "textDocument": {"uri": import},
            "position": {"line": line, "character": character},
            "context": {"includeDeclaration": true},
        });
        client.request(method, params)
    };
    let places = |method: &str, line: u32, character: u32| -> Vec<(Url, u32, u32)> {
        let locations = request(method, line, character);
        let locations: Vec<Location> = serde_json::from_value(locations).unwrap();
        let places = locations.into_iter().map(|location| {
            let start = location.range.start;
            (location.uri, start.line, start.character)
        });
        places.collect()
    };
    let definition = "textDocument/definition";
    let references = "textDocument/references";
    // `lib`
    assert_eq!(
        places(references, 1, 10),
        [
            (import.clone(), 1, 9),
            (a.clone(), 4, 10),
            (b.clone(), 4, 10)
        ]
    );
    // `glob` is only written by the effects, but it's first used in the import
    let in_effects = |line, character| [(a.clone(), line, character), (b.clone(), line, character)];
    assert_eq!(places(definition, 1, 17), in_effects(4, 0));
    // `foo` is a slider
    assert_eq!(places(definition, 1, 23), in_effects(0, 8));
    // From another import
    assert_eq!(places(definition, 1, 30), [(helpers, 1, 9)]);
    // Defined after the import
    assert_eq!(places(definition, 3, 1), in_effects(5, 9));

    let hover = |line: u32, character: u32| -> String {
        let hover = request("textDocument/hover", line, character);
        hover["contents"]["value"].as_str().unwrap().to_string()
    };
    assert!(hover(1, 23).contains("slider1:foo=0<0,1,1>Foo"));
    assert!(hover(1, 17).contains("Defined in `a.jsfx`"));
    let labels = |line: u32| -> Vec<String> {
        let params =
            json!({"textDocument": {"uri": import}, "position": {"line": line, "character": 0}});
        let items = client.request("textDocument/completion", params);
        let items: Vec<CompletionItem> = serde_json::from_value(items).unwrap();
        items.into_iter().map(|item| item.label).collect()
    };
    let has = |labels: &[String], name: &str| labels.iter().any(|label| label == name);
    let in_init = labels(1);
    assert!(has(&in_init, "helper") && has(&in_init, "foo") && has(&in_init, "glob"));
    assert!(!has(&in_init, "later"));
    assert!(has(&labels(3), "later"));

    // From the effect, the import is still found once
    let params = json!({"textDocument": {"uri": a}, "position": {"line": 4, "character": 11}});
    let found = client.request(definition, params);
    let found: Vec<Location> = serde_json::from_value(found).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].uri, import);
    client.shutdown();
}

#[test]
fn expansion() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n");
    client.diagnostics(&uri, 1);
    // Uses the latest text
    client.change(&uri, 2, "desc:a\n@init\n<? printf(\"x = 1;\"); ?>\n");
    let block = |line: u32| {
        let params =
            json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": 3}});
        client.request("jsfx-lint/expandBlock", params)
    };
    assert_eq!(block(2), "@init\nx = 1;");
    assert_eq!(block(1), Value::Null);
    let file = client.request("jsfx-lint/expandFile", json!({"uri": uri}));
    assert_eq!(file, "desc:a\n@init\nx = 1;\n");
    client.diagnostics(&uri, 2);

    let unknown = json!({"uri": client.uri("unknown.jsfx")});
    assert_eq!(client.request("jsfx-lint/expandFile", unknown), Value::Null);

    // Other requests are answered while the preprocessor runs
    client.change(&uri, 3, "desc:a\n@init\n<? while(1) (1;); ?>\n");
    let send = |id: i32, method: &str, params: Value| {
        client.send(Request::new(id.into(), method.to_string(), params));
    };
    send(2, "jsfx-lint/expandFile", json!({"uri": uri}));
    send(
        3,
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": uri}}),
    );
    assert_eq!(client.response().id, 3.into());
    let response = serde_json::to_value(client.response()).unwrap();
    assert_eq!(response["id"], 2);
    let error = response["error"]["message"].as_str().unwrap();
    assert!(
        error.contains("line 3") && error.contains("endless loop"),
        "{error}"
    );
    // The document is also linted
    client.diagnostics(&uri, 3);
    client.shutdown();
}

#[test]
fn unsupported_messages_are_ignored() {
    let client = Client::new();
    assert_eq!(
        client.request("textDocument/rename", json!({})),
        Value::Null
    );
    client.notify("textDocument/didOpen", json!({"invalid": 1}));
    client.notify("$/setTrace", json!({"value": "off"}));
    client.shutdown();
}

#[test]
fn quick_fixes() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(
        &uri,
        "desc:a\n@init\nfunction f() global() (\n  foo = 1;\n  foo;\n);\nf();\n",
    );
    let diagnostics = client.diagnostics(&uri, 1);
    let fixes = |only: Value| {
        let range = Range::new(Position::new(3, 2), Position::new(3, 2));
        let context = json!({"diagnostics": diagnostics, "only": only});
        client.request(
            "textDocument/codeAction",
            json!({"textDocument": {"uri": uri}, "range": range, "context": context}),
        )
    };
    let found = fixes(Value::Null);
    let titles: Vec<_> = found
        .as_array()
        .unwrap()
        .iter()
        .map(|fix| &fix["title"])
        .collect();
    assert_eq!(
        titles,
        [
            "Add 'foo' to local()",
            "Add 'foo' to global()",
            "Add 'foo' to instance()"
        ]
    );
    let end = Position::new(2, 21);
    assert_eq!(
        found[0]["edit"]["changes"][uri.as_str()],
        json!([{"range": Range::new(end, end), "newText": " local(foo)"}])
    );
    assert_eq!(fixes(json!(["quickfix"])), found);
    assert_eq!(fixes(json!(["source.organizeImports"])), json!([]));
    client.shutdown();
}

#[test]
fn convert_variable() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\nfunction f() (foo = 1);\n");
    let actions = |only: Value| {
        let position = Position::new(2, 15);
        let actions = client.request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": Range::new(position, position),
                "context": {"diagnostics": [], "only": only},
            }),
        );
        actions.as_array().unwrap().clone()
    };
    let found = actions(Value::Null);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["title"], "Make 'foo' local");
    let end = Position::new(2, 12);
    assert_eq!(
        found[0]["edit"]["changes"][uri.as_str()],
        json!([{"range": Range::new(end, end), "newText": " local(foo)"}])
    );
    assert_eq!(actions(json!(["refactor"])), found);
    assert!(actions(json!(["quickfix"])).is_empty());
    client.shutdown();
}

#[test]
fn extract_variable() {
    let client = Client::with_params(json!({
        "capabilities": {},
        "initializationOptions": {"startRename": true},
    }));
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\na = b * 2;\n");
    let selection = Range::new(Position::new(2, 4), Position::new(2, 9));
    let actions = |only: Value| {
        client.request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": selection,
                "context": {"diagnostics": [], "only": only},
            }),
        )
    };
    let start = Position::new(2, 0);
    let found = actions(Value::Null);
    assert_eq!(
        found,
        json!([{
            "title": "Extract to global variable",
            "kind": "refactor.extract",
            "edit": {"changes": {uri.as_str(): [
                {"range": Range::new(start, start), "newText": "new_var = b * 2;\n"},
                {"range": selection, "newText": "new_var"},
            ]}},
            "command": {
                "title": "Rename",
                "command": "jsfx-lint.rename",
                "arguments": [uri, start],
            },
        }])
    );
    assert_eq!(actions(json!(["refactor.extract"])), found);
    assert_eq!(actions(json!(["refactor.rewrite"])), json!([]));
    client.shutdown();
}

/// The editor sends back the name that the linter found
#[test]
fn quick_fix_for_a_typo() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.open(&uri, "desc:a\n@init\nx = foor(1.5);\n");
    let diagnostics = client.diagnostics(&uri, 1);
    let range = Range::new(Position::new(2, 4), Position::new(2, 8));
    let fixes = client.request(
        "textDocument/codeAction",
        json!({
            "textDocument": {"uri": uri},
            "range": range,
            "context": {"diagnostics": diagnostics},
        }),
    );
    assert_eq!(fixes.as_array().unwrap().len(), 1, "{fixes}");
    assert_eq!(fixes[0]["title"], "Replace with 'floor'");
    assert_eq!(
        fixes[0]["edit"]["changes"][uri.as_str()],
        json!([{"range": range, "newText": "floor"}])
    );
    client.shutdown();
}
