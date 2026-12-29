//! Live values, from fake REAPER processes

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lsp_types::Url;
use serde_json::{Value, json};

use super::Client;

const TOKEN: &str = "0123456789abcdef";

type Respond = dyn Fn(&str, &Value) -> Result<Value, &'static str> + Send + Sync;

/// Same protocol as the live server of REAPER
struct Reaper {
    /// Methods and parameters, without `hello`
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    connections: Arc<AtomicUsize>,
}

impl Reaper {
    fn start(
        client: &Client,
        pid: u32,
        respond: impl Fn(&str, &Value) -> Result<Value, &'static str> + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        write_info(client, pid, port);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();
        let respond: Arc<Respond> = Arc::new(respond);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (respond, received) = (respond.clone(), received.clone());
                let count = count.clone();
                thread::spawn(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    serve(stream.unwrap(), &*respond, &received);
                    count.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            requests,
            connections,
        }
    }

    /// Waits until there are this many open connections
    fn wait_for_connections(&self, count: usize) {
        let start = Instant::now();
        while self.connections.load(Ordering::SeqCst) != count {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Names in the last request for variables
    fn last_names(&self) -> Value {
        let requests = self.requests.lock().unwrap();
        let mut requests = requests.iter().rev();
        let (_, params) = requests.find(|(method, _)| method == "variables").unwrap();
        params["names"].clone()
    }
}

fn serve(mut stream: TcpStream, respond: &Respond, received: &Mutex<Vec<(String, Value)>>) {
    let mut is_authorized = false;
    for line in BufReader::new(stream.try_clone().unwrap()).lines() {
        let Ok(line) = line else {
            return;
        };
        let request: Value = serde_json::from_str(&line).unwrap();
        let (method, params) = (request["method"].as_str().unwrap(), &request["params"]);
        let result = if method == "hello" {
            is_authorized = params["token"] == TOKEN;
            Ok(json!({"protocol": 1}))
        } else {
            received
                .lock()
                .unwrap()
                .push((method.to_string(), params.clone()));
            respond(method, params)
        };
        let result = if is_authorized {
            result
        } else {
            Err("unauthorized")
        };
        let response = match result {
            Ok(result) => json!({"id": request["id"], "result": result}),
            Err(code) => json!({"id": request["id"], "error": {"code": code, "message": ""}}),
        };
        if writeln!(stream, "{response}").is_err() {
            return;
        }
    }
}

fn write_info(client: &Client, pid: u32, port: u16) {
    let info = json!({"protocol": 1, "pid": pid, "port": port, "token": TOKEN});
    client.save(&format!(".jsfx-live/{pid}.json"), &info.to_string());
}

/// `path` is the only file
fn instance(id: u32, uri: &Url, track: u32, name: &str) -> Value {
    let path = uri.to_file_path().unwrap();
    json!({
        "id": id, "path": path, "files": [path], "name": "Effect",
        "project": {"number": 1, "path": "/songs/My song.RPP"},
        "track": {"number": track, "name": name},
        "chain": "track", "fxIndex": 0, "inContainer": false,
        "generation": 1, "loadedAt": 0, "lastError": null, "lastErrorFile": null, "lastWarning": null,
    })
}

/// Responds with the variables that exist, like REAPER
fn variables(params: &Value, all: &Value) -> Value {
    let names = params["names"].as_array().unwrap().iter();
    let found = names.filter_map(|name| {
        let name = name.as_str().unwrap();
        Some((name.to_string(), all.get(name.to_lowercase())?.clone()))
    });
    json!({"generation": 1, "initPending": false, "vars": found.collect::<serde_json::Map<_, _>>()})
}

impl Client {
    fn set_live_values(&self, is_enabled: bool) {
        self.notify(
            "workspace/didChangeConfiguration",
            json!({"settings": {"jsfx-lint": {"liveValues": is_enabled}}}),
        );
    }

    /// The text that is added to the description of a symbol
    fn live_values(&self, uri: &Url, line: u32, character: u32) -> Option<String> {
        let position = json!({"line": line, "character": character});
        let params = json!({"textDocument": {"uri": uri}, "position": position});
        let hover = self.request("textDocument/hover", params);
        let value = hover["contents"]["value"].as_str().unwrap();
        let (_, live) = value.split_once("\n\nLive in REAPER:\n\n")?;
        Some(live.to_string())
    }

    fn live_instances(&self, uri: &Url) -> Value {
        self.request("jsfx-lint/liveInstances", json!({"uri": uri}))
    }
}

#[test]
fn values_of_each_kind_of_variable() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "desc:a\nslider1:gain=0<0,1,1>Gain\nslider02:0<0,1,1>Mix\n@init\n\
        function set(v) local(l) instance(own) (this.x = v; own = l; #s = \"\";);\n\
        a.set(1); b.c.set(1); B.C.set(2);\nFoo = srate; big = small = weird;\ngain = slider2;\nmissing;\n";
    client.save("a.jsfx", text);
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    let effect = instance(7, &uri, 1, "Track 1");
    let reaper = Reaper::start(&client, 1, move |method, params| {
        let all = json!({
            "gain": 0.5, "slider2": 1, "a.x": 1, "b.c.x": -2.25, "a.own": 0, "foo": 1e300,
            "srate": 44100, "big": "-inf", "small": 1e-7, "weird": "nan",
        });
        Ok(match method {
            "instances" => json!([effect]),
            _ => variables(params, &all),
        })
    });
    // Disabled by default
    assert_eq!(client.live_values(&uri, 6, 0), None);
    assert_eq!(client.live_instances(&uri), Value::Null);
    assert!(reaper.requests.lock().unwrap().is_empty());

    client.set_live_values(true);
    // Hovers the first occurrence of `code`
    let live_values = |line: usize, code: &str| {
        let character = text.lines().nth(line).unwrap().find(code).unwrap();
        client.live_values(
            &uri,
            line.try_into().unwrap(),
            character.try_into().unwrap(),
        )
    };
    let check = |line, code, expected: &str| {
        let live = live_values(line, code);
        assert_eq!(live.unwrap(), format!("- {expected}: Track 1, FX 1"));
    };
    check(6, "Foo", "`1e300`");
    assert_eq!(reaper.last_names(), json!(["Foo"]));
    check(6, "srate", "`44100`");
    check(6, "big", "`-inf`");
    check(6, "small", "`1e-7`");
    check(6, "weird", "`nan`");
    // `slider1` doesn't exist if it has a name
    check(1, "gain", "`0.5`");
    assert_eq!(reaper.last_names(), json!(["gain"]));
    check(7, "gain", "`0.5`");
    check(7, "slider2", "`1`");
    // On each object
    check(4, "this.x", "`a.x = 1`, `b.c.x = -2.25`");
    check(4, "own = l", "`a.own = 0`");

    let count = reaper.requests.lock().unwrap().len();
    for code in ["v)", "l)"] {
        assert_eq!(live_values(4, code), None, "{code}");
    }
    assert_eq!(reaper.requests.lock().unwrap().len(), count);
    assert_eq!(live_values(8, "missing"), None);
    client.shutdown();
}

#[test]
fn strings() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "@init\nfunction set() instance(#own) (#this.s = #own = #glob = \"\");\n\
        a.set(); b.c.set(); B.C.set();\n#Name = #long = #empty = #missing;\n";
    client.save("a.jsfx", text);
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    let instances = json!([
        instance(1, &uri, 1, ""),
        instance(2, &uri, 2, ""),
        instance(3, &uri, 3, ""),
        instance(4, &uri, 4, "")
    ]);
    let reaper = Reaper::start(&client, 1, move |method, params| {
        Ok(match (method, params["instance"].as_u64()) {
            ("instances", _) => instances.clone(),
            ("variables", Some(2)) => json!({"generation": 1, "initPending": true, "vars": {}}),
            ("variables", _) => variables(params, &json!({})),
            ("strings", Some(1)) => json!({"generation": 1, "numbered": {"0": "zero"}, "named": {
                "#name": "a \"b\"\n\\ ``é`\u{0}", "#LONG": "é".repeat(201), "#empty": "", "#glob": "g",
                "#a.s": "1", "#B.c.s": "2", "#a.own": "3",
            }}),
            ("strings", Some(2)) => {
                json!({"generation": 1, "named": {"#empty": ""}, "numbered": {}})
            }
            ("strings", Some(3)) => return Err("busy"),
            _ => return Err("unknown_method"),
        })
    });
    client.set_live_values(true);
    let live_values = |line: u32, code: &str| {
        let lines = text.lines().nth(line.try_into().unwrap()).unwrap();
        let character = lines.find(code).unwrap().try_into().unwrap();
        client.live_values(&uri, line, character).unwrap()
    };
    let check = |line, code, expected: &str| {
        let expected = format!("- {expected}: Track 1, FX 1\n- *busy*: Track 3, FX 1");
        assert_eq!(live_values(line, code), expected);
    };
    check(3, "#Name", r#"```"a \"b\"\n\\ ``é`\x00"```"#);
    check(3, "#long", &format!("`\"{}\"…`", "é".repeat(200)));
    check(1, "#glob", "`\"g\"`");
    check(1, "#this.s", "`#a.s = \"1\"`, `#b.c.s = \"2\"`");
    check(1, "#own =", "`#a.own = \"3\"`");
    assert_eq!(
        live_values(3, "#empty"),
        "- `\"\"`: Track 1, FX 1\n- `\"\"` (`@init` has not run yet): Track 2, FX 1\n- *busy*: Track 3, FX 1"
    );
    assert_eq!(live_values(3, "#missing"), "- *busy*: Track 3, FX 1");
    let requests = reaper.requests.lock().unwrap();
    assert!(requests.iter().all(|(method, _)| method != "memory"));
    drop(requests);
    client.shutdown();
}

#[test]
fn memory() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "@init\nfunction f() (this.buf[0] = 1);\na.f(); b.f();\n\
        buf [1] = 2; buf;\nfree[0]; negative[0]; weird[0]; huge[0]; old[0]; gmem[0];\n";
    client.save("a.jsfx", text);
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    let effect = instance(7, &uri, 1, "");
    let is_busy = AtomicUsize::new(1);
    let reaper = Reaper::start(&client, 1, move |method, params| {
        let all = json!({
            "buf": 99.999999, "a.buf": 0, "b.buf": 1000.5, "free": 200, "negative": -1, "weird": "nan",
            "huge": 1e9, "old": 300, "gmem": 0,
        });
        Ok(match (method, params["offset"].as_u64()) {
            ("instances", _) => json!([effect]),
            ("variables", _) => variables(params, &all),
            // Only the first time
            (_, Some(0)) if is_busy.swap(0, Ordering::SeqCst) == 1 => return Err("busy"),
            (_, Some(0)) => json!({"generation": 1, "values": [0, 0, 0, 0, 0, 0, 0, 0]}),
            (_, Some(100)) => {
                json!({"generation": 1, "values": [1, -2.5, "inf", 1e-9, 0, 0, null, null]})
            }
            (_, Some(1000)) => json!({"generation": 1, "values": [5]}),
            (_, Some(200)) => json!({"generation": 1, "values": [null, null]}),
            _ => return Err("unknown_method"),
        })
    });
    client.set_live_values(true);
    let check = |line: u32, code: &str, expected: &str| {
        let lines = text.lines().nth(line.try_into().unwrap()).unwrap();
        let character = lines.find(code).unwrap().try_into().unwrap();
        let live = client.live_values(&uri, line, character).unwrap();
        assert_eq!(live, format!("- {expected}: Track 1, FX 1"));
    };
    let memory_requests = || {
        let mut requests = reaper.requests.lock().unwrap();
        let requests = requests.drain(..);
        let requests = requests.filter(|(method, _)| method == "memory");
        requests.map(|(_, params)| params).collect::<Vec<_>>()
    };
    check(
        3,
        "buf [",
        "`99.999999 → [1, -2.5, inf, 1e-9, 0, 0, 0, 0, …]`",
    );
    // Rounded like the official implementation
    let params = json!({"instance": 7, "offset": 100, "count": 8});
    assert_eq!(memory_requests(), [params]);
    check(
        1,
        "this.buf",
        "`a.buf = 0 → [0, 0, 0, 0, 0, 0, 0, 0, …]`, `b.buf = 1000.5 → [5, …]`",
    );
    check(4, "free", "`200 → [unallocated]`");
    check(4, "old", "`300`");
    memory_requests();
    check(3, "buf;", "`99.999999`");
    check(4, "negative", "`-1`");
    check(4, "weird", "`nan`");
    check(4, "huge", "`1000000000`");
    check(4, "gmem", "`0`");
    assert_eq!(memory_requests(), [Value::Null; 0]);
    client.shutdown();
}

#[test]
fn instances_and_selection() {
    let client = Client::new();
    let effect = client.uri("a.jsfx");
    let import = client.uri("b.jsfx-inc");
    client.save("b.jsfx-inc", "@init\nx = 1;\n");
    client.save("a.jsfx", "import b.jsfx-inc\n@init\ny = 1;\n");
    client.open(&import, "@init\nx = 1;\n");
    client.diagnostics(&import, 1);

    let using_import = |id, track, name: &str| {
        let mut instance = instance(id, &effect, track, name);
        // Not canonical. The one that doesn't exist is ignored.
        let files = instance["files"].as_array_mut().unwrap();
        let import = client.dir.join("sub/../b.jsfx-inc");
        files.push(json!(import.to_str().unwrap()));
        files.push(json!("/missing/c.jsfx-inc"));
        instance
    };
    client.save("sub/empty", "");
    let mut master = using_import(1, 0, "MASTER");
    master["chain"] = json!("input");
    master["lastError"] = json!("@init:1: error");
    let other = instance(2, &client.uri("other.jsfx"), 1, "");
    let in_container = using_import(3, 2, "*Bass*\n");
    let mut in_container = in_container;
    in_container["inContainer"] = json!(true);
    let mut unknown = using_import(1, 1, "");
    for key in ["track", "chain", "fxIndex", "project"] {
        unknown[key] = Value::Null;
    }
    let respond = |instances: Value| {
        move |method: &str, params: &Value| {
            Ok(match method {
                "instances" => instances.clone(),
                _ => variables(params, &json!({"x": params["instance"]})),
            })
        }
    };
    Reaper::start(&client, 10, respond(json!([master, other, in_container])));
    Reaper::start(&client, 20, respond(json!([unknown])));
    client.set_live_values(true);

    let all = "- `1`: Master track, input, FX 1, My song\n\
        - `3`: Track 2 \"\\*Bass\\* \", My song\n- `1`: Effect";
    assert_eq!(client.live_values(&import, 1, 0).unwrap(), all);
    let list = client.live_instances(&import);
    assert_eq!(list["isConnected"], true);
    assert_eq!(
        list["instances"][0],
        json!({
            "instance": {"pid": 10, "id": 1}, "label": "Master track, input, FX 1", "name": "Effect",
            "project": "My song", "lastError": "@init:1: error", "errorLocation": null, "isSelected": false,
        })
    );
    assert_eq!(list["instances"].as_array().unwrap().len(), 3);

    let select = |instance: Value| {
        let params = json!({"uri": import, "instance": instance});
        client.notify("jsfx-lint/selectLiveInstance", params);
    };
    select(json!({"pid": 10, "id": 1}));
    // Replaces it
    select(json!({"pid": 20, "id": 1}));
    assert_eq!(client.live_values(&import, 1, 0).unwrap(), "- `1`: Effect");
    let list = client.live_instances(&import);
    assert_eq!(list["instances"][0]["isSelected"], false);
    assert_eq!(list["instances"][2]["isSelected"], true);
    select(Value::Null);
    assert_eq!(client.live_values(&import, 1, 0).unwrap(), all);
    client.shutdown();
}

#[test]
fn recompile() {
    let client = Client::new();
    let effect = client.uri("a.jsfx");
    let import = client.uri("b:12.jsfx-inc");
    let import_path = import.to_file_path().unwrap();
    client.save("a.jsfx", "");
    client.save("b:12.jsfx-inc", "");
    let call = |uris: Value, reset: &str, instance: Value| {
        let params = json!({"uris": uris, "reset": reset, "instance": instance});
        client.request("jsfx-lint/recompile", params)
    };
    assert_eq!(call(json!([effect]), "none", Value::Null), Value::Null);
    client.set_live_values(true);
    let none = json!({"isConnected": false, "instances": []});
    assert_eq!(call(json!([effect]), "none", Value::Null), none);

    let mut failed = instance(2, &effect, 2, "");
    failed["files"]
        .as_array_mut()
        .unwrap()
        .push(json!(import_path));
    failed["lastError"] = json!("12: config: duplicate symbol 'a'");
    failed["lastErrorFile"] = json!(effect.to_file_path().unwrap());
    let instances = json!([
        instance(1, &effect, 1, ""),
        failed,
        instance(3, &client.uri("other.jsfx"), 3, ""),
        instance(4, &effect, 4, ""),
        instance(5, &effect, 5, ""),
    ]);
    let is_busy = AtomicUsize::new(1);
    let reaper = Reaper::start(&client, 10, move |method, params| {
        if method == "instances" {
            return Ok(instances.clone());
        }
        match params["instance"].as_u64().unwrap() {
            // Only the first time
            1 if is_busy.swap(0, Ordering::SeqCst) == 1 => Err("busy"),
            1 => Ok(json!({"ok": true, "warning": "warning: a", "generation": 2})),
            2 => Ok(json!({
                "ok": false, "error": "import b:12.jsfx-inc:34: syntax error: '1:2:'",
                "errorFile": import_path, "generation": 1,
            })),
            4 => Err("unknown_instance"),
            _ => Err("unknown_method"),
        }
    });
    // Same IDs in another process
    let old = json!([instance(1, &effect, 1, "")]);
    let other = Reaper::start(&client, 20, move |method, _| match method {
        "instances" => Ok(old.clone()),
        _ => Ok(json!({"ok": true, "generation": 2})),
    });

    let recompiled = |pid: u32, id: u32| {
        json!({
            "instance": {"pid": pid, "id": id}, "label": format!("Track {id}, FX 1"), "failure": null,
            "error": null, "errorLocation": null, "warning": null, "isReplaced": true,
        })
    };
    let mut with_warning = recompiled(10, 1);
    with_warning["warning"] = json!("warning: a");
    let mut with_error = recompiled(10, 2);
    with_error["error"] = json!("import b:12.jsfx-inc:34: syntax error: '1:2:'");
    with_error["errorLocation"] = json!({"uri": import, "line": 33});
    with_error["isReplaced"] = json!(false);
    let mut unsupported = recompiled(10, 5);
    unsupported["failure"] = json!("This version of JSFX+ can't recompile effects");
    unsupported["isReplaced"] = json!(false);
    // Once, even if it uses several of the files
    let result = call(json!([effect, import]), "none", Value::Null);
    let all = json!([with_warning, with_error, unsupported, recompiled(20, 1)]);
    assert_eq!(result, json!({"isConnected": true, "instances": all}));

    reaper.requests.lock().unwrap().clear();
    other.requests.lock().unwrap().clear();
    let result = call(json!([effect]), "all", json!({"pid": 20, "id": 1}));
    assert_eq!(result["instances"], json!([recompiled(20, 1)]));
    let last = (
        "recompile".to_string(),
        json!({"instance": 1, "reset": "all"}),
    );
    assert_eq!(other.requests.lock().unwrap().last(), Some(&last));
    let result = call(json!([import]), "variables", Value::Null);
    assert_eq!(result["instances"], json!([with_error]));
    let requests = reaper.requests.lock().unwrap().clone();
    let requests: Vec<_> = requests
        .iter()
        .filter(|(method, _)| method == "recompile")
        .map(|(_, params)| params)
        .collect();
    assert_eq!(requests, [&json!({"instance": 2, "reset": "variables"})]);

    // Invalid parameters never recompile anything
    let count = other.requests.lock().unwrap().len();
    call(json!([effect]), "everything", Value::Null);
    call(json!([effect]), "all", json!({"pid": 20}));
    assert_eq!(other.requests.lock().unwrap().len(), count);

    let list = client.live_instances(&effect);
    assert_eq!(list["instances"][0]["errorLocation"], Value::Null);
    assert_eq!(
        list["instances"][1]["errorLocation"],
        json!({"uri": effect, "line": 11})
    );
    client.shutdown();
}

#[test]
fn background_requests_do_not_stay_connected() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "@init\nx = 1;\n");
    client.open(&uri, "@init\nx = 1;\n");
    client.diagnostics(&uri, 1);
    let list = || {
        let params = json!({"uri": uri, "isBackground": true});
        client.request("jsfx-lint/liveInstances", params)
    };
    assert_eq!(list(), Value::Null);
    client.set_live_values(true);
    assert_eq!(list(), json!({"isConnected": false, "instances": []}));

    let effect = instance(1, &uri, 1, "");
    let reaper = Reaper::start(&client, 1, move |method, params| {
        Ok(match method {
            "instances" => json!([effect]),
            _ => variables(params, &json!({"x": 1})),
        })
    });
    let instances = list();
    assert_eq!(instances["isConnected"], true);
    assert_eq!(instances["instances"][0]["label"], "Track 1, FX 1");
    reaper.wait_for_connections(0);

    // The connection that hover uses is kept
    assert!(client.live_values(&uri, 1, 0).is_some());
    assert_eq!(list(), instances);
    assert_eq!(list(), instances);
    thread::sleep(Duration::from_millis(50));
    reaper.wait_for_connections(1);
    client.shutdown();
}

#[test]
fn servers_that_do_not_work() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "@init\nx = 1;\n");
    client.open(&uri, "@init\nx = 1;\n");
    client.diagnostics(&uri, 1);
    client.set_live_values(true);
    assert_eq!(client.live_values(&uri, 1, 0), None);
    let none = json!({"isConnected": false, "instances": []});
    assert_eq!(client.live_instances(&uri), none);

    // Crashed, blocked, not from REAPER, and invalid files
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    write_info(&client, 1, port);
    let blocked = TcpListener::bind("127.0.0.1:0").unwrap();
    write_info(&client, 2, blocked.local_addr().unwrap().port());
    let garbage = TcpListener::bind("127.0.0.1:0").unwrap();
    write_info(&client, 3, garbage.local_addr().unwrap().port());
    thread::spawn(move || {
        for stream in garbage.incoming() {
            let _ = stream.unwrap().write_all(b"HTTP/1.1 400\n\xff\n");
        }
    });
    client.save(".jsfx-live/4.json", "{");
    let info = json!({"protocol": 2, "pid": 5, "port": port, "token": TOKEN});
    client.save(".jsfx-live/5.json", &info.to_string());

    // The other ones have no effect on the one that works
    let effect = instance(1, &uri, 1, "");
    let busy_until = Instant::now() + Duration::from_millis(1150);
    Reaper::start(&client, 6, move |method, params| match method {
        "instances" => Ok(json!([effect])),
        _ if Instant::now() < busy_until => Err("busy"),
        _ => Ok(variables(params, &json!({"x": 1}))),
    });
    assert_eq!(
        client.live_values(&uri, 1, 0).unwrap(),
        "- *busy*: Track 1, FX 1"
    );
    // The ones that failed are not tried again each time
    let start = Instant::now();
    assert_eq!(
        client.live_values(&uri, 1, 0).unwrap(),
        "- `1`: Track 1, FX 1"
    );
    assert!(start.elapsed() < Duration::from_millis(800));
    client.shutdown();
}

#[test]
fn disabling_deletes_the_folder() {
    let client = Client::new();
    let folder = client.dir.join(".jsfx-live");
    client.save("a.jsfx", "");
    let uri = client.uri("a.jsfx");
    let is_handled = || client.live_instances(&uri);
    client.set_live_values(false);
    is_handled();
    assert!(!folder.exists());
    client.set_live_values(true);
    is_handled();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    write_info(&client, 1, 1);
    client.set_live_values(false);
    assert_eq!(is_handled(), Value::Null);
    assert!(!folder.exists());

    // Anything else is kept
    client.set_live_values(true);
    is_handled();
    client.save(".jsfx-live/notes.json", "");
    client.set_live_values(false);
    is_handled();
    assert!(folder.join("notes.json").exists());
    client.shutdown();
}
