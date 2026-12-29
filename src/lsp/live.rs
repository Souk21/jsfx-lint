//! Values of the variables, strings and memory of the effects that are running in REAPER, shown on hover. Also recompiles
//! these effects.
//!
//! REAPER can take a while to respond, so a thread does it, and answers the requests that depend on it. The main thread finds
//! the names of the variables.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lsp_server::{ErrorCode, Message, Request, RequestId, Response};
use lsp_types::{Hover, HoverContents, Position, Url};
use serde_json::{Value, json};

use super::code::Function;
use super::live_client::{Connection, ServerError, Servers, create_folder, delete_folder};
use super::members::names_on_objects;
use super::symbol::{Document, Symbol, on_this};
use super::{file_path, file_uri};
use crate::file::File;
use crate::get_builtin_vars;

mod expression;
mod inspect;
mod transport;

pub use inspect::{EVALUATE, MEMORY, VARIABLES};
pub use transport::TRANSPORT;

/// Requests are answered without the values after this long
const TIMEOUT: Duration = Duration::from_secs(1);

/// An effect is busy while `@gfx` has a menu open, which can last much longer
const BUSY_TIMEOUT: Duration = Duration::from_millis(300);
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Big effects can take seconds to compile. REAPER must still list its effects within `TIMEOUT`, so a blocked one is noticed
/// before.
const RECOMPILE_TIMEOUT: Duration = Duration::from_secs(15);
const RECOMPILE_BUSY_TIMEOUT: Duration = Duration::from_secs(1);

/// Disconnects after this long without a request
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// `this.foo` can be the variable of many objects
const MAX_NAMES: usize = 10;
const MAX_SHOWN_INSTANCES: usize = 5;

/// Characters of a string
const MAX_STRING_LEN: usize = 200;

const GMEM: &str = "gmem";

/// Values shown for `buf[...]` and `gmem[...]`, from the first one
const MEMORY_COUNT: u32 = 8;
/// The protocol only accepts up to 9 digits
const MAX_ADDRESS: f64 = 999_999_999.0;
/// Same as `NSEEL_CLOSEFACTOR`, which is added to addresses before rounding them down
const CLOSE_FACTOR: f64 = 0.00001;

/// Request that lists the running effects that use a document. Not in the protocol. The parameters are a
/// `TextDocumentIdentifier`, and `isBackground`, which is `true` if the client asks regularly instead of when the user needs
/// it. The response is `null` if live values are disabled.
pub const LIST_INSTANCES: &str = "jsfx-lint/liveInstances";

/// Notification that chooses which one of these is shown on hover, or all of them if `instance` is `null`
pub const SELECT_INSTANCE: &str = "jsfx-lint/selectLiveInstance";

/// Request that recompiles the running effects that use some files, from the disk. Not in the protocol. The parameters are
/// `uris`, `reset` (`"none"`, `"variables"` or `"all"`), and `instance` to only recompile this one. The response is `null` if
/// live values are disabled.
pub const RECOMPILE: &str = "jsfx-lint/recompile";

enum Job {
    Hover {
        id: RequestId,
        hover: Hover,
        path: PathBuf,
        names: LiveNames,
    },
    Instances {
        id: RequestId,
        path: Option<PathBuf>,
        is_background: bool,
    },
    Select {
        path: PathBuf,
        instance: Option<InstanceId>,
    },
    Recompile {
        id: RequestId,
        params: RecompileParams,
    },
    Inspect {
        id: RequestId,
        path: Option<PathBuf>,
        query: inspect::Query,
    },
    Transport {
        id: RequestId,
        path: Option<PathBuf>,
        query: transport::TransportQuery,
    },
    Disconnect,
}

impl Job {
    /// Whether the client sends it regularly, instead of when the user needs it
    const fn is_background(&self) -> bool {
        match self {
            Self::Instances { is_background, .. } => *is_background,
            Self::Transport { query, .. } => query.is_background,
            _ => false,
        }
    }
}

struct RecompileParams {
    /// Canonical
    paths: Vec<PathBuf>,
    reset: String,
    /// `None` for all of them
    instance: Option<InstanceId>,
}

impl RecompileParams {
    /// Returns `None` if they are invalid. `params` are the ones of `RECOMPILE`.
    fn parse(params: &Value) -> Option<Self> {
        let uris = params.get("uris")?.as_array()?.iter();
        let uris: Option<Vec<_>> = uris.map(|uri| Url::parse(uri.as_str()?).ok()).collect();
        let reset = params.get("reset")?.as_str()?;
        if !matches!(reset, "none" | "variables" | "all") {
            return None;
        }
        let instance = params.get("instance").filter(|id| !id.is_null());
        Some(Self {
            paths: uris?.iter().filter_map(canonical_path).collect(),
            reset: reset.to_string(),
            // Never all of them if the ID is invalid
            instance: match instance {
                Some(instance) => Some(InstanceId::parse(instance)?),
                None => None,
            },
        })
    }
}

/// Used by the main thread
pub struct Live {
    /// `None` if the home directory is not known
    folder: Option<PathBuf>,
    is_enabled: bool,
    client: crossbeam_channel::Sender<Message>,
    jobs: Sender<(Instant, Job)>,
}

impl Live {
    /// The thread stops when `Live` is dropped
    pub fn start(
        folder: Option<PathBuf>,
        client: crossbeam_channel::Sender<Message>,
    ) -> (Self, JoinHandle<()>) {
        let (jobs, received_jobs) = channel();
        let live = Self {
            folder: folder.clone(),
            is_enabled: false,
            client: client.clone(),
            jobs,
        };
        let thread = thread::spawn(move || {
            if let Some(folder) = folder {
                LiveThread {
                    servers: Servers::new(folder),
                    selected: HashSet::new(),
                    last_used: None,
                    builtins: get_builtin_vars().into_keys().collect(),
                    client,
                }
                .run(&received_jobs);
            }
        });
        (live, thread)
    }

    pub const fn is_enabled(&self) -> bool {
        self.is_enabled
    }

    /// `setting` is the one of the editor. The servers of REAPER are only stopped when it's disabled while this runs, as
    /// another editor may have enabled them.
    pub fn set_enabled(&mut self, setting: Option<&Value>) {
        let Some(is_enabled) = setting.and_then(Value::as_bool) else {
            return;
        };
        if is_enabled == self.is_enabled {
            return;
        }
        let Some(folder) = &self.folder else {
            eprintln!("Live values: the home directory is unknown");
            return;
        };
        let result = if is_enabled {
            create_folder(folder)
        } else {
            self.send(Job::Disconnect);
            delete_folder(folder)
        };
        if let Err(error) = result {
            eprintln!("Live values: {}: {error}", folder.display());
        }
        self.is_enabled = is_enabled;
    }

    /// Responds with the hover, and the live values of the variables if there are any
    pub fn hover(&self, id: RequestId, hover: Option<Hover>, uri: &Url, names: LiveNames) {
        match (hover, canonical_path(uri)) {
            (Some(hover), Some(path)) if self.is_enabled && !names.names.is_empty() => {
                self.send(Job::Hover {
                    id,
                    hover,
                    path,
                    names,
                });
            }
            (hover, _) => {
                let _ = self.client.send(Response::new_ok(id, hover).into());
            }
        }
    }

    pub fn list_instances(&self, id: RequestId, uri: &Url, is_background: bool) {
        if self.is_enabled {
            self.send(Job::Instances {
                id,
                path: canonical_path(uri),
                is_background,
            });
        } else {
            let _ = self.client.send(Response::new_ok(id, Value::Null).into());
        }
    }

    /// `params` are the ones of `SELECT_INSTANCE`
    pub fn select_instance(&self, params: &Value) {
        let uri = params.get("uri").and_then(Value::as_str);
        let uri = uri.and_then(|uri| Url::parse(uri).ok());
        if let Some(path) = uri.and_then(|uri| canonical_path(&uri)) {
            let instance = params.get("instance").and_then(InstanceId::parse);
            self.send(Job::Select { path, instance });
        }
    }

    /// `request` is `RECOMPILE`
    pub fn recompile(&self, request: Request) {
        let Request { id, params, .. } = request;
        let response = match RecompileParams::parse(&params) {
            Some(params) if self.is_enabled => {
                self.send(Job::Recompile { id, params });
                return;
            }
            Some(_) => Response::new_ok(id, Value::Null),
            None => {
                let code = ErrorCode::InvalidParams as i32;
                Response::new_err(id, code, "Invalid parameters".to_string())
            }
        };
        let _ = self.client.send(response.into());
    }

    fn send(&self, job: Job) {
        // This only fails if the thread panicked
        let _ = self.jobs.send((Instant::now(), job));
    }
}

fn canonical_path(uri: &Url) -> Option<PathBuf> {
    file_path(uri).map(|path| File::canonical_path(&path))
}

struct LiveThread {
    servers: Servers,
    /// Only these ones are shown, for the documents they use
    selected: HashSet<InstanceId>,
    /// Last request that was not in the background
    last_used: Option<Instant>,
    /// Names of the builtin variables
    builtins: HashSet<String>,
    client: crossbeam_channel::Sender<Message>,
}

impl LiveThread {
    fn run(mut self, jobs: &Receiver<(Instant, Job)>) {
        loop {
            match jobs.recv_timeout(IDLE_TIMEOUT) {
                // Requests that waited for other ones have less time, so that they don't accumulate if REAPER is blocked
                Ok((time, job)) => self.handle(job, time + TIMEOUT),
                Err(RecvTimeoutError::Timeout) => self.servers.disconnect(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, job: Job, deadline: Instant) {
        let is_background = job.is_background();
        if !is_background {
            self.last_used = Some(Instant::now());
        }
        match job {
            Job::Hover {
                id,
                mut hover,
                path,
                names,
            } => {
                let values = self.values(slice::from_ref(&path), &names, deadline);
                if let HoverContents::Markup(markup) = &mut hover.contents
                    && let Some(text) = describe(&names.names, &values)
                {
                    markup.value.push_str("\n\n");
                    markup.value.push_str(&text);
                }
                // This fails if the client disconnected
                let _ = self.client.send(Response::new_ok(id, hover).into());
            }
            Job::Instances { id, path, .. } => {
                if !is_background {
                    // The user asked for it, so also try the servers that didn't work
                    self.servers.disconnect();
                }
                let response = self.list(path.as_slice(), deadline);
                let _ = self.client.send(Response::new_ok(id, response).into());
            }
            Job::Select { path, instance } => {
                let (_, instances) = self.instances(slice::from_ref(&path), deadline);
                for other in instances {
                    self.selected.remove(&other.id);
                }
                self.selected.extend(instance);
            }
            Job::Recompile { id, params } => {
                let response = self.recompile(&params);
                let _ = self.client.send(Response::new_ok(id, response).into());
            }
            Job::Inspect { id, path, query } => {
                let response = self.inspect(path.as_slice(), &query, deadline);
                let _ = self.client.send(Response::new_ok(id, response).into());
            }
            Job::Transport { id, path, query } => {
                let response = self.transport(path.as_ref(), &query, deadline);
                let _ = self.client.send(Response::new_ok(id, response).into());
            }
            Job::Disconnect => self.servers.disconnect(),
        }
        // These requests are too frequent for the timeout of `run`
        if is_background
            && self
                .last_used
                .is_none_or(|time| time.elapsed() >= IDLE_TIMEOUT)
        {
            self.servers.close_connections();
        }
    }

    /// Finds the running effects that use one of these files. Also returns the number of REAPER processes.
    fn instances(&mut self, paths: &[PathBuf], deadline: Instant) -> (usize, Vec<Instance>) {
        let found = self
            .servers
            .query(deadline, |connection| find_instances(connection, deadline));
        let count = found.len();
        (count, using_files(found.into_iter().flatten(), paths))
    }

    /// The one that is used by the requests about a single instance: the selected one, or else the first one
    fn watched<'a>(&self, instances: &'a [Instance]) -> Option<&'a Instance> {
        let mut all = instances.iter();
        let selected = all.find(|instance| self.selected.contains(&instance.id));
        selected.or_else(|| instances.first())
    }

    fn list(&mut self, paths: &[PathBuf], deadline: Instant) -> Value {
        let (server_count, instances) = self.instances(paths, deadline);
        let instances: Vec<_> = instances
            .iter()
            .map(|instance| self.describe(instance))
            .collect();
        json!({"isConnected": server_count > 0, "instances": instances})
    }

    fn describe(&self, instance: &Instance) -> Value {
        json!({
            "instance": instance.id.to_json(),
            "label": instance.label(),
            "name": instance.name,
            "project": instance.project_name(),
            "lastError": instance.last_error,
            "errorLocation": instance.last_error.as_deref().and_then(|error| {
                error_location(error, instance.last_error_file.as_deref())
            }),
            "isSelected": self.selected.contains(&instance.id),
        })
    }

    fn recompile(&mut self, params: &RecompileParams) -> Value {
        // It may have waited for other requests, or for a dialog of REAPER to be closed. The user expects it to always work.
        let start = Instant::now();
        self.servers.forget_failures();
        let found = self.servers.query(start + TIMEOUT, |connection| {
            let instances = find_instances(connection, start + TIMEOUT)?;
            let mut instances = using_files(instances, &params.paths);
            if let Some(id) = params.instance {
                instances.retain(|instance| instance.id == id);
            }
            call_on_instances(
                connection,
                "recompile",
                instances,
                |id| json!({"instance": id, "reset": params.reset}),
                RECOMPILE_BUSY_TIMEOUT,
                start + RECOMPILE_TIMEOUT,
            )
        });
        let is_connected = !found.is_empty();
        let instances: Vec<_> = found
            .into_iter()
            .flatten()
            .filter_map(|(instance, result)| describe_recompile(&instance, &result))
            .collect();
        json!({"isConnected": is_connected, "instances": instances})
    }

    /// Values of these variables or strings in the running effects that use one of these files, or in the selected one
    fn values(
        &mut self,
        paths: &[PathBuf],
        names: &LiveNames,
        deadline: Instant,
    ) -> Vec<(Instance, Values)> {
        let found = self.servers.query(deadline, |connection| {
            let instances = find_instances(connection, deadline)?;
            let instances = using_files(instances, paths);
            if names.is_gmem {
                inspect::read_gmem(connection, instances, names.gmem_index.as_deref(), deadline)
            } else if names.are_strings() {
                read_strings(connection, instances, &names.names, deadline)
            } else {
                let found = read_variables(connection, instances, &names.names, deadline)?;
                if names.is_memory {
                    add_memory(connection, found, deadline)
                } else {
                    Ok(found)
                }
            }
        });
        let mut values: Vec<_> = found.into_iter().flatten().collect();
        let is_selected = |instance: &Instance| self.selected.contains(&instance.id);
        if values.iter().any(|(instance, _)| is_selected(instance)) {
            values.retain(|(instance, _)| is_selected(instance));
        }
        values
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
struct InstanceId {
    /// Process ID of REAPER
    pid: u64,
    id: u64,
}

impl InstanceId {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            pid: value.get("pid")?.as_u64()?,
            id: value.get("id")?.as_u64()?,
        })
    }

    fn to_json(self) -> Value {
        json!({"pid": self.pid, "id": self.id})
    }
}

/// Effect that is running in REAPER
struct Instance {
    id: InstanceId,
    /// Paths of the effect, its imports, and the files included by its preprocessor. They may not exist.
    files: Vec<String>,
    name: String,
    /// Position of its tab, and its path if it's saved
    project: Option<(u64, Option<String>)>,
    /// Number and name. 0 is the master track.
    track: Option<(u64, String)>,
    chain: Option<String>,
    /// 0-based. `None` if it's unknown, or in a container.
    fx_index: Option<u64>,
    /// Increases when the running code is replaced
    generation: Option<u64>,
    last_error: Option<String>,
    last_error_file: Option<String>,
}

impl Instance {
    /// `pid` is the one of REAPER, as it's not in the response
    fn parse(value: &Value, pid: u64) -> Option<Self> {
        let text = |value: &Value, key: &str| {
            let text = value.get(key).and_then(Value::as_str);
            text.map(String::from)
        };
        let number = |key: &str| {
            let value = value.get(key).filter(|value| !value.is_null())?;
            Some((value, value.get("number")?.as_u64()?))
        };
        let files = value.get("files").and_then(Value::as_array);
        let is_in_container = value.get("inContainer").and_then(Value::as_bool) == Some(true);
        Some(Self {
            id: InstanceId {
                pid,
                id: value.get("id")?.as_u64()?,
            },
            files: files
                .into_iter()
                .flatten()
                .chain(value.get("path"))
                .filter_map(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(String::from)
                .collect(),
            name: text(value, "name").unwrap_or_default(),
            project: number("project").map(|(project, number)| (number, text(project, "path"))),
            track: number("track")
                .map(|(track, number)| (number, text(track, "name").unwrap_or_default())),
            chain: text(value, "chain"),
            fx_index: value
                .get("fxIndex")
                .and_then(Value::as_u64)
                .filter(|_| !is_in_container),
            generation: value.get("generation").and_then(Value::as_u64),
            last_error: text(value, "lastError"),
            last_error_file: text(value, "lastErrorFile"),
        })
    }

    /// Where it is, e.g. `Track 1 "Bass", FX 2`
    fn label(&self) -> String {
        let chain = self.chain.as_deref();
        let mut label = match &self.track {
            Some((0, _)) => "Master track".to_string(),
            Some((number, name)) => {
                let label = format!("Track {number}");
                // Default name
                if name.is_empty() || *name == label {
                    label
                } else {
                    format!("{label} \"{name}\"")
                }
            }
            None if chain == Some("hardware") => "Hardware output".to_string(),
            None => self.name.clone(),
        };
        match chain {
            Some("input") => label.push_str(", input"),
            Some("take") => label.push_str(", take"),
            _ => {}
        }
        if let Some(index) = self.fx_index {
            label.push_str(&format!(", FX {}", index.saturating_add(1)));
        }
        label
    }

    fn project_name(&self) -> Option<String> {
        let (number, path) = self.project.as_ref()?;
        Some(project_name(*number, path.as_deref()))
    }
}

/// `path` is `None` if the project is not saved
fn project_name(number: u64, path: Option<&str>) -> String {
    let name = path.and_then(|path| Path::new(path).file_stem());
    name.map_or_else(
        || format!("Unsaved project {number}"),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn find_instances(connection: &mut Connection, deadline: Instant) -> io::Result<Vec<Instance>> {
    let instances = connection.call("instances", json!({}), deadline)?;
    let instances = instances.map_err(|error| io::Error::other(error.code))?;
    let instances = instances.as_array().into_iter().flatten();
    let pid = connection.pid;
    Ok(instances
        .filter_map(|instance| Instance::parse(instance, pid))
        .collect())
}

/// `paths` are canonical
fn using_files(instances: impl IntoIterator<Item = Instance>, paths: &[PathBuf]) -> Vec<Instance> {
    if paths.is_empty() {
        return Vec::new();
    }
    // Instances of the same effect have the same files
    let mut is_same: HashMap<String, bool> = HashMap::new();
    let mut is_used = |file: &String| {
        *is_same
            .entry(file.clone())
            .or_insert_with(|| paths.contains(&File::canonical_path(file)))
    };
    instances
        .into_iter()
        .filter(|instance| instance.files.iter().any(&mut is_used))
        .collect()
}

enum Values {
    Known {
        /// `@init` didn't run yet
        is_init_pending: bool,
        /// Only the variables that exist, as they are requested. The values are formatted.
        values: HashMap<String, String>,
    },
    Busy,
}

/// Sends a request for each instance. `params` gets the ID of the instance. The results are in the order in which the
/// instances were added.
fn call_on_instances(
    connection: &mut Connection,
    method: &str,
    mut instances: Vec<Instance>,
    params: impl Fn(u64) -> Value,
    busy_timeout: Duration,
    deadline: Instant,
) -> io::Result<Vec<(Instance, Result<Value, ServerError>)>> {
    instances.sort_by_key(|instance| instance.id.id);
    let all_params = instances.iter().map(|instance| params(instance.id.id));
    let all_params = all_params.collect();
    let results = call_with_retries(connection, method, all_params, busy_timeout, deadline)?;
    Ok(instances.into_iter().zip(results).collect())
}

/// Sends several requests at once, and again the ones whose effect is busy, until `busy_timeout`. The results are in the same
/// order.
fn call_with_retries(
    connection: &mut Connection,
    method: &str,
    params: Vec<Value>,
    busy_timeout: Duration,
    deadline: Instant,
) -> io::Result<Vec<Result<Value, ServerError>>> {
    let busy_deadline = deadline.min(Instant::now() + busy_timeout);
    let mut pending: Vec<_> = params.into_iter().enumerate().collect();
    let mut found = Vec::new();
    loop {
        let all_params = pending.iter().map(|(_, params)| params.clone()).collect();
        let results = connection.call_all(method, all_params, deadline)?;
        let can_retry = Instant::now() + BUSY_RETRY_DELAY < busy_deadline;
        let is_busy = |result: &Result<_, ServerError>| {
            result.as_ref().is_err_and(|error| error.code == "busy")
        };
        let (busy, done): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .zip(results)
            .partition(|(_, result)| can_retry && is_busy(result));
        found.extend(done);
        if busy.is_empty() {
            found.sort_by_key(|((idx, _), _)| *idx);
            return Ok(found.into_iter().map(|(_, result)| result).collect());
        }
        pending = busy.into_iter().map(|(request, _)| request).collect();
        thread::sleep(BUSY_RETRY_DELAY);
    }
}

/// Instances that were just removed are skipped
fn read_variables(
    connection: &mut Connection,
    instances: Vec<Instance>,
    names: &[String],
    deadline: Instant,
) -> io::Result<Vec<(Instance, Values)>> {
    let results = call_on_instances(
        connection,
        "variables",
        instances,
        |id| json!({"instance": id, "names": names}),
        BUSY_TIMEOUT,
        deadline,
    )?;
    let values = results.into_iter().filter_map(|(instance, result)| {
        let values = match result {
            Ok(result) => parse_values(&result),
            Err(error) if error.code == "busy" => Values::Busy,
            Err(_) => return None,
        };
        Some((instance, values))
    });
    Ok(values.collect())
}

/// `names` start with `#`. Instances whose server is too old to have strings are skipped.
fn read_strings(
    connection: &mut Connection,
    instances: Vec<Instance>,
    names: &[String],
    deadline: Instant,
) -> io::Result<Vec<(Instance, Values)>> {
    // Only to know whether `@init` has run
    let mut found = read_variables(connection, instances, &[], deadline)?;
    let params = found
        .iter()
        .map(|(instance, _)| json!({"instance": instance.id.id}))
        .collect();
    let results = call_with_retries(connection, "strings", params, BUSY_TIMEOUT, deadline)?;
    let mut results = results.into_iter();
    found.retain_mut(|(_, values)| match (results.next(), values) {
        (Some(Ok(result)), Values::Known { values, .. }) => {
            *values = parse_strings(&result, names);
            true
        }
        (Some(Err(error)), values) if error.code == "busy" => {
            *values = Values::Busy;
            true
        }
        (Some(Ok(_)), Values::Busy) => true,
        _ => false,
    });
    Ok(found)
}

/// Returns the strings that exist, as they are requested
fn parse_strings(result: &Value, names: &[String]) -> HashMap<String, String> {
    let named = result.get("named").and_then(Value::as_object);
    let named: HashMap<_, _> = named
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.to_ascii_lowercase(), value.as_str()?)))
        .collect();
    let found = names.iter().filter_map(|name| {
        let value = named.get(&name.to_ascii_lowercase())?;
        Some((name.clone(), format_string(value)))
    });
    found.collect()
}

/// Adds the start of the memory at the address in each variable. The variables are kept as they are if it can't be read.
fn add_memory(
    connection: &mut Connection,
    mut found: Vec<(Instance, Values)>,
    deadline: Instant,
) -> io::Result<Vec<(Instance, Values)>> {
    let mut params = Vec::new();
    let mut buffers = Vec::new();
    for (instance, values) in &mut found {
        let Values::Known { values, .. } = values else {
            continue;
        };
        for value in values.values_mut() {
            if let Some(address) = address(value) {
                let id = instance.id.id;
                params.push(json!({"instance": id, "offset": address, "count": MEMORY_COUNT}));
                buffers.push(value);
            }
        }
    }
    let results = call_with_retries(connection, "memory", params, BUSY_TIMEOUT, deadline)?;
    for (value, result) in buffers.into_iter().zip(results) {
        if let Some(memory) = result.ok().and_then(|result| format_memory(&result)) {
            value.push_str(" → ");
            value.push_str(&memory);
        }
    }
    Ok(found)
}

/// `value` is from `format_value`, which doesn't lose any precision
fn address(value: &str) -> Option<u64> {
    let address = (value.parse::<f64>().ok()? + CLOSE_FACTOR).floor();
    // The conversion is exact, as it's a small integer
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (0.0..=MAX_ADDRESS)
        .contains(&address)
        .then_some(address as u64)
}

/// `result` is the one of `memory`. Unallocated memory is null, and effects read it as 0.
fn format_memory(result: &Value) -> Option<String> {
    let values = result.get("values")?.as_array()?;
    if values.iter().all(Value::is_null) {
        return Some("[unallocated]".to_string());
    }
    let values: Vec<_> = values
        .iter()
        .map(|value| format_value(value).unwrap_or_else(|| "0".to_string()))
        .collect();
    Some(format!("[{}, …]", values.join(", ")))
}

/// Result of `RECOMPILE` for an instance, which is the one before it was recompiled. Returns `None` if it was just removed.
fn describe_recompile(instance: &Instance, result: &Result<Value, ServerError>) -> Option<Value> {
    let text = |key: &str| {
        let result = result.as_ref().ok();
        result.and_then(|result| result.get(key)?.as_str())
    };
    let failure = match result {
        Ok(_) => None,
        Err(error) => match error.code.as_str() {
            "unknown_instance" => return None,
            "busy" => Some("The effect is busy, e.g. because it has a menu open".to_string()),
            "unknown_method" => Some("This version of JSFX+ can't recompile effects".to_string()),
            code => Some(format!("JSFX+ failed to recompile the effect ({code})")),
        },
    };
    let generation = result
        .as_ref()
        .ok()
        .and_then(|result| result.get("generation")?.as_u64());
    let error = text("error");
    Some(json!({
        "instance": instance.id.to_json(),
        "label": instance.label(),
        "failure": failure,
        "error": error,
        "errorLocation": error.and_then(|error| error_location(error, text("errorFile"))),
        "warning": text("warning"),
        "isReplaced": generation.is_some() && generation != instance.generation,
    }))
}

/// `uri` and 0-based `line` of a compilation error. It's the first line if the error doesn't have one.
fn error_location(error: &str, file: Option<&str>) -> Option<Value> {
    let uri = file_uri(file?)?;
    let line = error_line(error).unwrap_or(1).saturating_sub(1);
    Some(json!({"uri": uri, "line": line}))
}

/// Line of `@section:LINE: message`, `import FILE:LINE: message` or `LINE: message`
fn error_line(error: &str) -> Option<u32> {
    let mut parts = error.split(':');
    if error.starts_with('@') {
        parts.next();
    } else if error.starts_with("import ") {
        // The name of the file can contain `:`
        return parts.skip(1).find_map(|part| part.parse().ok());
    }
    parts.next()?.parse().ok()
}

fn parse_values(result: &Value) -> Values {
    let variables = result.get("vars").and_then(Value::as_object);
    Values::Known {
        is_init_pending: result.get("initPending").and_then(Value::as_bool) == Some(true),
        values: variables
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.clone(), format_value(value)?)))
            .collect(),
    }
}

fn format_value(value: &Value) -> Option<String> {
    if let Some(text @ ("nan" | "inf" | "-inf")) = value.as_str() {
        return Some(text.to_string());
    }
    let number = value.as_f64()?;
    let magnitude = number.abs();
    Some(if number == 0.0 || (1e-5..1e15).contains(&magnitude) {
        number.to_string()
    } else {
        format!("{number:e}")
    })
}

/// On a single line, as in the code of an effect
fn format_string(text: &str) -> String {
    let mut formatted = "\"".to_string();
    for (idx, char) in text.chars().enumerate() {
        if idx == MAX_STRING_LEN {
            // After the quote, as it's not in the string
            return formatted + "\"…";
        }
        match char {
            '"' | '\\' => formatted.extend(['\\', char]),
            '\n' => formatted.push_str("\\n"),
            '\r' => formatted.push_str("\\r"),
            '\t' => formatted.push_str("\\t"),
            _ if char.is_control() => {
                formatted.push_str(&format!("\\x{:02x}", u32::from(char)));
            }
            _ => formatted.push(char),
        }
    }
    formatted + "\""
}

/// Markdown to show under the description of a variable, or `None` if it has no value. `names` are the requested ones.
fn describe(names: &[String], instances: &[(Instance, Values)]) -> Option<String> {
    let mut lines = Vec::new();
    for (instance, values) in instances {
        let text = match values {
            Values::Busy => "*busy*".to_string(),
            Values::Known {
                is_init_pending,
                values,
            } => {
                let known = names.iter().filter_map(|name| {
                    let value = values.get(name)?;
                    Some(match names {
                        [_] => code_span(value),
                        // Variables of different objects
                        _ => code_span(&format!("{name} = {value}")),
                    })
                });
                let known: Vec<_> = known.collect();
                if known.is_empty() {
                    continue;
                }
                let note = if *is_init_pending {
                    " (`@init` has not run yet)"
                } else {
                    ""
                };
                known.join(", ") + note
            }
        };
        lines.push((instance, text));
    }
    if lines.is_empty() {
        return None;
    }
    let projects: HashSet<_> = lines
        .iter()
        .map(|(instance, _)| (instance.id.pid, &instance.project))
        .collect();
    let mut markdown = "Live in REAPER:\n".to_string();
    for (instance, text) in lines.iter().take(MAX_SHOWN_INSTANCES) {
        let mut label = instance.label();
        if projects.len() > 1
            && let Some(project) = instance.project_name()
        {
            label = format!("{label}, {project}");
        }
        markdown.push_str(&format!("\n- {text}: {}", escape_markdown(&label)));
    }
    if lines.len() > MAX_SHOWN_INSTANCES {
        let count = lines.len() - MAX_SHOWN_INSTANCES;
        markdown.push_str(&format!("\n- and {count} more"));
    }
    Some(markdown)
}

/// Markdown code. `text` can contain backticks, but doesn't start or end with one.
fn code_span(text: &str) -> String {
    // The delimiter must be different from all the ones in the text
    let longest = text.split(|char| char != '`').map(str::len).max();
    let delimiter = "`".repeat(longest.unwrap_or(0) + 1);
    format!("{delimiter}{text}{delimiter}")
}

/// Users choose the names of tracks and projects
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::new();
    for char in text.chars() {
        // The other ones have no effect in the middle of a line
        if "\\`*_[]<>&~!|".contains(char) {
            escaped.push('\\');
        }
        escaped.push(if char.is_control() { ' ' } else { char });
    }
    escaped
}

/// What to show for the symbol at the cursor
#[derive(Default)]
pub struct LiveNames {
    /// Full names. They are either all variables, or all strings, which start with `#`.
    names: Vec<String>,
    /// Whether the variables are used as addresses, e.g. `buf[0]`
    is_memory: bool,
    /// Whether it's `gmem[...]`, which is the only name
    is_gmem: bool,
    /// Expression between its `[]`, if it only depends on global variables
    gmem_index: Option<String>,
}

impl LiveNames {
    /// The objects are different in each effect. The names that an effect doesn't have are ignored.
    pub fn add(&mut self, document: &Document, position: Position) {
        let is_indexed = document.is_indexed_at(position);
        if is_indexed
            && let Some((_, Symbol::BuiltinVariable(variable))) = document.symbol_at(position)
            && variable.name == GMEM
        {
            self.names = vec![GMEM.to_string()];
            self.is_gmem = true;
            self.gmem_index = document
                .index_at(position)
                .filter(|index| is_global_expression(index, document.function_at(position)))
                .map(String::from);
            return;
        }
        for name in names_at(document, position) {
            let mut names = self.names.iter();
            if !names.any(|other| other.eq_ignore_ascii_case(&name)) {
                self.names.push(name);
            }
        }
        self.is_memory = is_indexed;
    }

    fn are_strings(&self) -> bool {
        self.names.iter().any(|name| name.starts_with('#'))
    }
}

/// Whether an expression can be evaluated, and doesn't use `this`, or the parameters and the locals of `function`
fn is_global_expression(text: &str, function: Option<&Function>) -> bool {
    let is_own = |name: &String| function.is_some_and(|function| function.owns(name));
    expression::variables(text).is_ok_and(|names| !names.iter().any(is_own))
}

/// Full names of the variable or string at the cursor in a running effect. There can be several ones if it's relative to
/// `this`, and there are none for parameters and locals, as their values are not available.
fn names_at(document: &Document, position: Position) -> Vec<String> {
    let names = match document.symbol_at(position) {
        Some((_, Symbol::Global(name))) => vec![name.to_string()],
        Some((_, Symbol::BuiltinVariable(variable))) => vec![variable.name.clone()],
        Some((_, Symbol::Slider(slider))) => {
            // `sliderN` doesn't exist if the slider has a name
            let name = slider.identifier.map(String::from);
            let id = slider.id.parse::<u32>();
            name.or_else(|| Some(format!("slider{}", id.ok()?)))
                .into_iter()
                .collect()
        }
        Some((
            _,
            Symbol::Member {
                member, function, ..
            },
        )) => {
            let codes: Vec<_> = document.all_codes().collect();
            names_on_objects(&on_this(&member), function, &codes)
        }
        Some((_, Symbol::Function { .. } | Symbol::BuiltinFunction(_) | Symbol::Own { .. }))
        | None => Vec::new(),
    };
    names.into_iter().take(MAX_NAMES).collect()
}
