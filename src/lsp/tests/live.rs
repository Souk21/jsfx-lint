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
        buf [1] = 2; buf;\nfree[0]; negative[0]; weird[0]; huge[0]; old[0];\n";
    client.save("a.jsfx", text);
    client.open(&uri, text);
    client.diagnostics(&uri, 1);
    let effect = instance(7, &uri, 1, "");
    let is_busy = AtomicUsize::new(1);
    let reaper = Reaper::start(&client, 1, move |method, params| {
        let all = json!({
            "buf": 99.999999, "a.buf": 0, "b.buf": 1000.5, "free": 200, "negative": -1, "weird": "nan",
            "huge": 1e9, "old": 300,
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

#[test]
fn watchlist() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    let list = || client.request("jsfx-lint/liveVariables", json!({"uri": uri}));
    assert_eq!(list(), Value::Null);
    client.set_live_values(true);
    let none = json!({"isConnected": false, "instance": null, "count": 0});
    assert_eq!(list(), none);

    let instances = json!([
        instance(1, &uri, 1, ""),
        instance(2, &uri, 2, ""),
        instance(3, &uri, 3, ""),
        instance(4, &uri, 4, "")
    ]);
    Reaper::start(&client, 1, move |method, params| {
        Ok(match (method, params["instance"].as_u64()) {
            ("instances", _) => instances.clone(),
            ("variables", Some(3)) => return Err("busy"),
            ("variables", id) => {
                assert_eq!(params.get("names"), None);
                json!({"generation": 1, "initPending": id == Some(2), "vars": {
                    "a.B": 1.5, "Srate": 44100, "spl1": "nan", "_global.reg00": 2,
                }})
            }
            (_, Some(1)) => json!({"generation": 1, "named": {"#s": "a\nb"}, "numbered": {
                "5": "é".repeat(1001),
            }}),
            _ => return Err("unknown_method"),
        })
    });
    let first = list();
    assert_eq!(first["instance"]["label"], "Track 1, FX 1");
    assert_eq!(first["count"], 4);
    assert_eq!(first["result"]["isInitPending"], false);
    let mut variables = vec![
        json!({"name": "Srate", "value": 44100, "kind": "system"}),
        json!({"name": "_global.reg00", "value": 2, "kind": "global"}),
        json!({"name": "a.B", "value": 1.5, "kind": "variable"}),
        json!({"name": "spl1", "value": "nan", "kind": "system"}),
    ];
    let mut with_strings = [
        variables.clone(),
        vec![
            json!({"name": "#s", "value": "a\nb", "kind": "string"}),
            json!({"name": "5", "value": "é".repeat(1000) + "…", "kind": "numbered"}),
        ],
    ]
    .concat();
    let sorted = |list: &Value| {
        let mut list = list["result"]["variables"].as_array().unwrap().clone();
        list.sort_by_key(|variable| variable["name"].to_string());
        list
    };
    with_strings.sort_by_key(|variable| variable["name"].to_string());
    assert_eq!(sorted(&first), with_strings);

    let select = |id: u32| {
        let params = json!({"uri": uri, "instance": {"pid": 1, "id": id}});
        client.notify("jsfx-lint/selectLiveInstance", params);
    };
    // Without strings
    select(2);
    let second = list();
    assert_eq!(second["instance"]["isSelected"], true);
    assert_eq!(second["result"]["isInitPending"], true);
    variables.sort_by_key(|variable| variable["name"].to_string());
    assert_eq!(sorted(&second), variables);
    select(3);
    let busy = list();
    assert_eq!(
        (&busy["isBusy"], &busy["result"]),
        (&json!(true), &Value::Null)
    );
    client.shutdown();
}

#[test]
fn memory_view() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    client.set_live_values(true);
    let effect = instance(7, &uri, 1, "");
    let reaper = Reaper::start(&client, 1, move |method, params| {
        Ok(match method {
            "instances" => json!([effect]),
            "variables" => variables(params, &json!({"buf": 100, "size": 3, "weird": "nan"})),
            _ => {
                let offset = params["offset"].as_u64().unwrap();
                let count = params["count"].as_u64().unwrap();
                let values: Vec<_> = (offset..offset + count).map(|n| n * 2).collect();
                json!({"generation": 1, "values": values})
            }
        })
    });
    let other = Reaper::start(&client, 2, |_, _| Ok(json!([])));
    let read = |start: &str, length: &str, offset: u32, count: u32| {
        let params = json!({
            "uri": uri, "start": start, "length": length, "offset": offset, "count": count,
        });
        client.request("jsfx-lint/liveMemory", params)
    };
    let check = |start, length, offset, count, expected: Value| {
        let mut result = read(start, length, offset, count)["result"].clone();
        assert_eq!(result["isInitPending"], false);
        result.as_object_mut().unwrap().remove("isInitPending");
        assert_eq!(result, expected, "{start}, {length}");
    };
    let range = |address: u32, length: u32, offset: u32, values: &[u32]| json!({"address": address, "length": length, "offset": offset, "namespace": null, "values": values});
    check("BUF", "Size", 0, 100, range(100, 3, 0, &[200, 202, 204]));
    check("buf", "size*2", 4, 100, range(100, 6, 4, &[208, 210]));
    check("buf", "size", 9, 1, range(100, 3, 3, &[]));
    check("buf[size]+1", "0x10", 1, 1, range(207, 16, 1, &[416]));
    let size = 2048 * 65536;
    check(
        &(size - 1).to_string(),
        "100",
        0,
        9,
        range(size - 1, 1, 0, &[2 * (size - 1)]),
    );
    let count = |reaper: &Reaper, method: &str| {
        let requests = reaper.requests.lock().unwrap();
        requests.iter().filter(|(name, _)| name == method).count()
    };
    let memory_count = count(&reaper, "memory");
    for (start, length, expected) in [
        ("missing", "1", "Unknown variable \"missing\""),
        ("buf+", "1", "The expression is incomplete"),
        ("buf", "", "0 is not a valid length"),
        ("0-1", "1", "-1 is not a valid address"),
        ("weird", "1", "NaN is not a valid address"),
        (&size.to_string(), "1", "134217728 is not a valid address"),
    ] {
        let response = read(start, length, 0, 1);
        assert_eq!(response["error"], expected, "{start}, {length}");
        assert_eq!(response["result"], Value::Null);
    }
    assert_eq!(count(&reaper, "memory"), memory_count);
    // Only the process of the effect is asked
    assert_eq!(count(&other, "variables"), 0);
    client.shutdown();
}

#[test]
fn watched_expressions() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    client.set_live_values(true);
    let instances = json!([instance(1, &uri, 1, ""), instance(2, &uri, 2, "")]);
    let reaper = Reaper::start(&client, 1, move |method, params| {
        Ok(match (method, params["instance"].as_u64()) {
            ("instances", _) => instances.clone(),
            ("variables", _) if params.get("names").is_some() => {
                variables(params, &json!({"reg00": 7}))
            }
            ("variables", _) => {
                json!({"generation": 1, "initPending": false, "vars": {"Buf": 100, "i": 3, "big": "inf"}})
            }
            ("memory", Some(1)) => {
                assert_eq!(params["count"], 1);
                let value = match params["offset"].as_u64().unwrap() {
                    5 => Value::Null,
                    6 => json!("nan"),
                    offset => json!(offset * 2),
                };
                json!({"generation": 1, "values": [value]})
            }
            _ => return Err("unknown_method"),
        })
    });
    let evaluate = |expressions: &[&str]| {
        let params = json!({"uri": uri, "expressions": expressions});
        let response = client.request("jsfx-lint/liveVariables", params);
        response["result"]["expressions"].clone()
    };
    let count = |method: &str| {
        let requests = reaper.requests.lock().unwrap();
        requests.iter().filter(|(name, _)| name == method).count()
    };
    assert_eq!(evaluate(&[]), json!([]));
    assert_eq!(evaluate(&["i*2"]), json!([{"value": 6.0}]));
    // All the variables were already known
    assert_eq!((count("variables"), count("memory")), (2, 0));

    let too_nested = "0".to_string() + &"[1]".repeat(17);
    let values = evaluate(&[
        "buf[I]",
        "buf[3]",
        "buf[buf[0]] + buf[1]",
        "5[]",
        "6[]",
        "big",
        "0-big",
        "REG00",
        "missing",
        "buf[",
        &too_nested,
    ]);
    let expected = json!([
        {"value": 206.0},
        {"value": 206.0},
        {"value": 802.0},
        {"value": 0.0},
        {"value": "nan"},
        {"value": "inf"},
        {"value": "-inf"},
        {"value": 7.0},
        {"error": "Unknown variable \"missing\""},
        {"error": "The expression is incomplete"},
        {"error": "The expression has too many nested []"},
    ]);
    assert_eq!(values, expected);
    // Each address is only read once
    let requests = reaper.requests.lock().unwrap().clone();
    let addresses = requests.iter().filter(|(method, _)| method == "memory");
    let addresses: Vec<_> = addresses.map(|(_, params)| &params["offset"]).collect();
    for address in [103, 100, 101, 300] {
        let count = addresses.iter().filter(|other| ***other == address).count();
        assert_eq!(count, 1, "{address}");
    }

    // The other values are still shown if the memory is not available
    let params = json!({"uri": uri, "instance": {"pid": 1, "id": 2}});
    client.notify("jsfx-lint/selectLiveInstance", params);
    let error = "This version of JSFX+ can't show the memory";
    let expected = json!([{"error": error}, {"value": 3.0}]);
    assert_eq!(evaluate(&["buf[0]", "i"]), expected);
    client.shutdown();
}

#[test]
fn repl() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    let run = |code: &str, id: u32| {
        let params = json!({"uri": uri, "code": code, "instance": {"pid": 1, "id": id}});
        client.request("jsfx-lint/liveEvaluate", params)
    };
    assert_eq!(run("1", 1), Value::Null);
    client.set_live_values(true);
    let instances = json!([
        instance(1, &uri, 1, ""),
        instance(2, &uri, 2, ""),
        instance(3, &uri, 3, ""),
        instance(4, &client.uri("other.jsfx"), 4, ""),
    ]);
    let is_busy = AtomicUsize::new(1);
    let reaper = Reaper::start(&client, 1, move |method, params| {
        if method == "instances" {
            return Ok(instances.clone());
        }
        assert_eq!(method, "evaluate");
        match (params["instance"].as_u64(), params["code"].as_str()) {
            (Some(3), _) => Err("unknown_method"),
            // Only the first time
            (Some(2), Some("x = 1")) if is_busy.swap(0, Ordering::SeqCst) == 1 => Err("busy"),
            (Some(2), Some("x = 1")) => Ok(json!({"generation": 1, "ok": true, "output": "1"})),
            // The connection is closed instead of getting a response
            (Some(1), Some("crash")) => panic!("expected"),
            _ => Ok(json!({"generation": 1, "ok": false, "output": "syntax error: 'x <!> '"})),
        }
    });
    let codes = || {
        let mut requests = reaper.requests.lock().unwrap();
        let requests = requests.drain(..);
        let requests = requests.filter(|(method, _)| method == "evaluate");
        let requests =
            requests.map(|(_, params)| (params["instance"].clone(), params["code"].clone()));
        requests.collect::<Vec<_>>()
    };
    let response = run("x = 1", 2);
    assert_eq!(response["instance"]["label"], "Track 2, FX 1");
    assert_eq!(response["result"], json!({"isOk": true, "output": "1"}));
    // Again, as it was busy
    assert_eq!(codes().len(), 2);
    let expected = json!({"isOk": false, "output": "syntax error: 'x <!> '"});
    assert_eq!(run("x (", 1)["result"], expected);
    assert_eq!(codes(), [(json!(1), json!("x ("))]);
    assert_eq!(run("1", 3)["error"], "This version of JSFX+ can't run code");
    codes();

    // Only in the requested instance, and never twice
    assert_eq!(run("1", 4)["instance"], Value::Null);
    assert_eq!(run("1", 9)["instance"], Value::Null);
    let invalid = json!({"uri": uri, "code": "1"});
    client.request("jsfx-lint/liveEvaluate", invalid);
    assert!(codes().is_empty());
    let error = "REAPER did not respond. The code may have run, or run later.";
    assert_eq!(run("crash", 1)["error"], error);
    assert_eq!(codes().len(), 1);
    client.shutdown();
}

#[test]
fn gmem() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    client.set_live_values(true);
    let instances = json!([
        instance(1, &uri, 1, ""),
        instance(2, &uri, 2, ""),
        instance(3, &uri, 3, "")
    ]);
    Reaper::start(&client, 1, move |method, params| {
        let id = params["instance"].as_u64();
        Ok(match method {
            "instances" => instances.clone(),
            "variables" if params.get("names").is_some() => variables(params, &json!({"i": 3})),
            "variables" => json!({"generation": 1, "initPending": false, "vars": {"i": 3}}),
            "gmem" if id != Some(3) => {
                let (namespace, size) = match id {
                    Some(1) => (json!("shared"), 33_554_432),
                    _ => (Value::Null, 1_048_576),
                };
                let offset = params["offset"].as_u64().unwrap();
                let end = offset + params["count"].as_u64().unwrap();
                // Null past the end
                let values = (offset..end).map(|n| (n < size).then_some(n * 2));
                let values: Vec<_> = values.collect();
                json!({"generation": 1, "namespace": namespace, "size": size, "values": values})
            }
            "memory" => json!({"generation": 1, "values": [5]}),
            _ => return Err("unknown_method"),
        })
    });
    let select = |id: u32| {
        let params = json!({"uri": uri, "instance": {"pid": 1, "id": id}});
        client.notify("jsfx-lint/selectLiveInstance", params);
    };
    let read = |start: &str, length: &str, offset: u32, count: u32| {
        let params = json!({
            "uri": uri, "start": start, "length": length, "offset": offset, "count": count,
            "isGmem": true,
        });
        client.request("jsfx-lint/liveMemory", params)
    };
    let evaluate = |expressions: &[&str]| {
        let params = json!({"uri": uri, "expressions": expressions});
        let response = client.request("jsfx-lint/liveVariables", params);
        response["result"]["expressions"].clone()
    };
    let expected = |address: u32, length: u32, namespace: Value, values: &[u32]| {
        json!({
            "isInitPending": false, "address": address, "length": length, "offset": 0,
            "namespace": namespace, "values": values,
        })
    };
    assert_eq!(
        read("i*2", "3", 0, 100)["result"],
        expected(6, 3, json!("shared"), &[12, 14, 16])
    );
    // Relative to a value in `gmem`
    assert_eq!(
        read("gmem[i]", "1", 0, 1)["result"],
        expected(6, 1, json!("shared"), &[12])
    );
    let values = json!([{"value": 6.0}, {"value": 11.0}, {"value": 5.0}, {"value": 2_097_152.0}]);
    let expressions = ["gmem[i]", "gmem[i] + 1[]", "gmem[i][1]", "gmem[1048576]"];
    assert_eq!(evaluate(&expressions), values);

    // The default one is smaller. Only effects wrap around.
    select(2);
    assert_eq!(
        read("1048575", "9", 0, 9)["result"],
        expected(1_048_575, 1, Value::Null, &[2_097_150])
    );
    let error = "1048576 is not a valid address in gmem";
    assert_eq!(read("1048576", "9", 0, 9)["error"], error);
    assert_eq!(evaluate(&["gmem[1048579]"]), json!([{"value": 6.0}]));
    assert_eq!(
        read("gmem[1048579]", "1", 0, 1)["result"]["address"],
        json!(6)
    );

    // The memory is still available if the server is too old
    select(3);
    let error = "This version of JSFX+ can't show gmem";
    assert_eq!(read("0", "1", 0, 1)["error"], error);
    assert_eq!(
        evaluate(&["gmem[0]", "1[]", "i"]),
        json!([{"error": error}, {"value": 5.0}, {"value": 3.0}])
    );
    client.shutdown();
}

#[test]
fn gmem_on_hover() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    let text = "@init\ngmem[I * 2 + 1];\ngmem [gmem[i]];\ngmem[];\ngmem[1048579];\ngmem[rand(1)];\ngmem[unknown];\n\
        function f(i) (gmem[i]; gmem[this.i]; gmem[j]);\ngmem;\ngmem[1";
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
        let id = params["instance"].as_u64();
        Ok(match method {
            "instances" => instances.clone(),
            "variables" if id == Some(2) => return Err("busy"),
            "variables" => {
                let i = if id == Some(4) { 5 } else { 3 };
                let mut result = variables(params, &json!({"i": i, "j": 7, "gmem": 0}));
                result["initPending"] = json!(id == Some(4));
                result
            }
            // The third one is too old
            "gmem" if id != Some(3) => {
                let offset = params["offset"].as_u64().unwrap();
                let end = offset + params["count"].as_u64().unwrap();
                let values: Vec<_> = (offset..end).map(|n| n * 2).collect();
                let namespace = if id == Some(4) {
                    json!("shared")
                } else {
                    Value::Null
                };
                let size = if id == Some(4) { 33_554_432 } else { 1_048_576 };
                json!({"generation": 1, "namespace": namespace, "size": size, "values": values})
            }
            _ => return Err("unknown_method"),
        })
    });
    client.set_live_values(true);
    // `starts` are the addresses that are shown for the first and the last instances
    let check = |line: u32, code: &str, starts: [u32; 2]| {
        let lines = text.lines().nth(line.try_into().unwrap()).unwrap();
        let character = lines.find(code).unwrap().try_into().unwrap();
        let [first, last] = starts.map(|start| {
            let values: Vec<_> = (start..start + 8).map(|n| (n * 2).to_string()).collect();
            format!("`gmem[{start}] → [{}, …]`", values.join(", "))
        });
        assert_eq!(
            client.live_values(&uri, line, character).unwrap(),
            format!(
                "- {first}: Track 1, FX 1\n- *busy*: Track 2, FX 1\n\
                 - {last} (`@init` has not run yet): Track 4, FX 1"
            ),
            "{code}"
        );
    };
    check(1, "gmem", [7, 11]);
    check(2, "gmem [", [6, 10]);
    check(2, "gmem[i", [3, 5]);
    check(3, "gmem", [0, 0]);
    // Only the default one wraps around
    check(4, "gmem", [3, 1_048_579]);
    // The index is not known
    check(5, "gmem", [0, 0]);
    check(6, "gmem", [0, 0]);
    check(7, "gmem[i]", [0, 0]);
    check(7, "gmem[this.i]", [0, 0]);
    check(7, "gmem[j]", [7, 7]);
    check(9, "gmem", [0, 0]);
    // Not the memory
    reaper.requests.lock().unwrap().clear();
    client.live_values(&uri, 8, 0);
    let requests = reaper.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .all(|(method, _)| method != "gmem" && method != "memory")
    );
    drop(requests);
    client.shutdown();
}

/// Play state of a fake REAPER
fn transport_state(state: &str) -> Value {
    json!({
        "playing": state.starts_with("playing"), "paused": state == "paused",
        "recording": state.ends_with("recording"),
        "project": {"number": 2, "path": "/songs/My song.RPP"},
    })
}

#[test]
fn transport() {
    let client = Client::new();
    let uri = client.uri("a.jsfx");
    client.save("a.jsfx", "");
    let send = |action: &str| {
        let params = json!({"uri": uri, "action": action});
        client.request("jsfx-lint/liveTransport", params)
    };
    assert_eq!(send("play"), Value::Null);
    client.set_live_values(true);
    let disconnected = send("play");
    assert_eq!(disconnected["isConnected"], false);
    assert_eq!(disconnected["state"], Value::Null);

    // Listed first, but it doesn't have the effect
    let other = Reaper::start(&client, 1, |method, _| {
        Ok(match method {
            "instances" => json!([]),
            _ => transport_state("stopped"),
        })
    });
    let effects = json!([instance(1, &uri, 1, ""), instance(2, &uri, 2, "")]);
    let state = Arc::new(Mutex::new("stopped"));
    let current = state.clone();
    let reaper = Reaper::start(&client, 2, move |method, _| {
        let mut state = current.lock().unwrap();
        match method {
            "instances" => return Ok(effects.clone()),
            "transport" => {}
            "play" => *state = "playing",
            "stop" => *state = "stopped",
            _ => return Err("unknown_method"),
        }
        Ok(transport_state(&state))
    });
    // Methods that change the state, and their parameters
    let actions = |reaper: &Reaper| {
        let mut requests = reaper.requests.lock().unwrap();
        let requests = requests.drain(..);
        let requests = requests.filter(|(method, _)| method == "play" || method == "stop");
        requests.collect::<Vec<_>>()
    };
    let action = |method: &str, id: u32| vec![(method.to_string(), json!({"instance": id}))];
    let response = |is_playing: bool, is_recording: bool, needs_confirmation: bool| {
        json!({
            "isConnected": true, "isBusy": false, "error": null,
            "needsConfirmation": needs_confirmation,
            "state": {
                "isPlaying": is_playing, "isPaused": false, "isRecording": is_recording,
                "project": "My song",
            },
        })
    };
    assert_eq!(send("status"), response(false, false, false));
    assert_eq!(actions(&reaper), []);
    assert_eq!(send("play"), response(true, false, false));
    assert_eq!(actions(&reaper), action("play", 1));
    let params = json!({"uri": uri, "instance": {"pid": 2, "id": 2}});
    client.notify("jsfx-lint/selectLiveInstance", params);
    assert_eq!(send("toggle"), response(false, false, false));
    assert_eq!(actions(&reaper), action("stop", 2));
    *state.lock().unwrap() = "paused";
    assert_eq!(send("toggle"), response(true, false, false));
    assert_eq!(actions(&reaper), action("play", 2));

    // Never stops a recording without a confirmation
    *state.lock().unwrap() = "playing recording";
    for name in ["stop", "toggle"] {
        assert_eq!(send(name), response(true, true, true));
        assert_eq!(actions(&reaper), []);
    }
    let params = json!({"uri": uri, "action": "stop", "canStopRecording": true});
    let stopped = client.request("jsfx-lint/liveTransport", params);
    assert_eq!(stopped, response(false, false, false));
    assert_eq!(actions(&reaper), action("stop", 2));
    assert_eq!(actions(&other), []);

    // The active project of a single process
    for params in [
        json!({"action": "play"}),
        json!({"action": "play", "uri": client.uri("unused.jsfx")}),
    ] {
        let response = client.request("jsfx-lint/liveTransport", params);
        assert_eq!(response["error"], Value::Null);
        assert_eq!(actions(&other), [("play".to_string(), json!({}))]);
        assert_eq!(actions(&reaper), []);
    }
    client.shutdown();
}

#[test]
fn transport_errors() {
    for (code, is_busy, error) in [
        ("busy", true, Value::Null),
        (
            "unknown_method",
            false,
            json!("This version of JSFX+ can't control the transport of REAPER"),
        ),
        (
            "internal",
            false,
            json!("This version of REAPER may be too old to be controlled"),
        ),
    ] {
        let client = Client::new();
        client.set_live_values(true);
        Reaper::start(&client, 1, move |method, _| match method {
            "instances" => Ok(json!([])),
            _ => Err(code),
        });
        let response = client.request("jsfx-lint/liveTransport", json!({"action": "play"}));
        let expected = json!({
            "isConnected": true, "state": null, "needsConfirmation": false, "isBusy": is_busy,
            "error": error,
        });
        assert_eq!(response, expected);
        client.shutdown();
    }
}
