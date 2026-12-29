//! Requests of the watchlist, the memory view and the REPL, which use a single instance. The first two show the selected one,
//! or else the first one.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lsp_server::{ErrorCode, Request, Response};
use lsp_types::Url;
use serde_json::{Value, json};

use super::expression::{EvalError, MEMORY_SIZE, Source, Space, evaluate, to_slot, variables};
use super::{
    BUSY_TIMEOUT, GMEM, Instance, InstanceId, Job, Live, LiveThread, MEMORY_COUNT, TIMEOUT, Values,
    call_on_instances, call_with_retries, canonical_path, format_memory,
};
use crate::lsp::live_client::{Connection, ServerError};

/// Request that returns all the variables and strings of a running effect that uses a document. Not in the protocol, like the
/// next ones. The parameters are its `uri`, and optional `expressions` to evaluate. The response is `null` if live values are
/// disabled.
pub const VARIABLES: &str = "jsfx-lint/liveVariables";

/// Request that returns a part of its memory. `start` and `length` are the expressions of a range, and `offset` and `count`
/// are the values to read in this range. If the optional `isGmem` is `true`, it's a range of `gmem[]` instead.
pub const MEMORY: &str = "jsfx-lint/liveMemory";

/// Request that runs `code` in an `instance`, which is required as this can change anything in the effect
pub const EVALUATE: &str = "jsfx-lint/liveEvaluate";

/// The code can be slow, and REAPER is blocked while it runs
const EVALUATE_TIMEOUT: Duration = Duration::from_secs(15);

/// Reads of the memory that depend on each other in an expression, e.g. 2 for `a[b[0]]`. Each one waits for REAPER.
const MAX_NESTED_READS: usize = 16;

/// Same as the protocol of REAPER
const MAX_COUNT: u32 = 65536;

/// Characters of a string, which is on a single line
const MAX_STRING_LEN: usize = 1000;

pub enum Query {
    Variables { expressions: Vec<String> },
    Memory(MemoryQuery),
    Evaluate { code: String, instance: InstanceId },
}

pub struct MemoryQuery {
    start: String,
    length: String,
    offset: u32,
    count: u32,
    space: Space,
}

impl Query {
    /// Returns `None` if the parameters are invalid
    fn parse(method: &str, params: &Value) -> Option<Self> {
        let text = |key| Some(params.get(key)?.as_str()?.to_string());
        if method == VARIABLES {
            let expressions = match params.get("expressions") {
                Some(expressions) => {
                    let texts = expressions.as_array()?.iter();
                    texts
                        .map(|text| Some(text.as_str()?.to_string()))
                        .collect::<Option<_>>()?
                }
                None => Vec::new(),
            };
            return Some(Self::Variables { expressions });
        }
        if method == EVALUATE {
            return Some(Self::Evaluate {
                code: text("code")?,
                instance: InstanceId::parse(params.get("instance")?)?,
            });
        }
        let number = |key| u32::try_from(params.get(key)?.as_u64()?).ok();
        Some(Self::Memory(MemoryQuery {
            start: text("start")?,
            length: text("length")?,
            offset: number("offset")?,
            count: number("count")?.min(MAX_COUNT),
            space: match params.get("isGmem").and_then(Value::as_bool) {
                Some(true) => Space::Gmem,
                _ => Space::Local,
            },
        }))
    }
}

impl Live {
    /// `request` is `VARIABLES`, `MEMORY` or `EVALUATE`
    pub fn inspect(&self, request: Request) {
        let Request { id, method, params } = request;
        let uri = params.get("uri").and_then(Value::as_str);
        let uri = uri.and_then(|uri| Url::parse(uri).ok());
        let response = match uri.zip(Query::parse(&method, &params)) {
            Some((uri, query)) if self.is_enabled => {
                self.send(Job::Inspect {
                    id,
                    path: canonical_path(&uri),
                    query,
                });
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
}

/// Why an instance has no result
enum Failure {
    Busy,
    /// To show to the user
    Message(String),
}

impl From<ServerError> for Failure {
    fn from(error: ServerError) -> Self {
        match error.code.as_str() {
            "busy" => Self::Busy,
            "unknown_method" => {
                Self::Message("This version of JSFX+ can't show the memory".to_string())
            }
            "unknown_instance" => Self::Message("This effect was just removed".to_string()),
            code => Self::Message(format!("JSFX+ failed to read the values ({code})")),
        }
    }
}

impl Space {
    /// Method of the protocol that reads it
    const fn method(self) -> &'static str {
        match self {
            Self::Local => "memory",
            Self::Gmem => GMEM,
        }
    }

    fn failure(self, error: ServerError) -> Failure {
        if self == Self::Gmem && error.code == "unknown_method" {
            return Failure::Message("This version of JSFX+ can't show gmem".to_string());
        }
        error.into()
    }
}

type Outcome = io::Result<Result<Value, Failure>>;

impl LiveThread {
    pub fn inspect(&mut self, paths: &[PathBuf], query: &Query, mut deadline: Instant) -> Value {
        let is_evaluation = matches!(query, Query::Evaluate { .. });
        if is_evaluation {
            // Like `recompile`, it should work even if it waited for other requests
            self.servers.forget_failures();
            deadline = Instant::now() + TIMEOUT;
        }
        let (server_count, instances) = self.instances(paths, deadline);
        let count = instances.len();
        let found = if let Query::Evaluate { instance: id, .. } = query {
            // Never another one
            instances.iter().find(|instance| instance.id == *id)
        } else {
            self.watched(&instances)
        };
        let Some(instance) = found else {
            return json!({"isConnected": server_count > 0, "instance": null, "count": 0});
        };
        if is_evaluation {
            deadline = Instant::now() + EVALUATE_TIMEOUT;
        }
        let is_sent = AtomicBool::new(false);
        let builtins = &self.builtins;
        let outcomes = self.servers.query(deadline, |connection| {
            if connection.pid != instance.id.pid {
                return Ok(None);
            }
            let id = instance.id.id;
            let outcome = match query {
                Query::Variables { expressions } => {
                    read_all(connection, id, expressions, deadline, &|name| {
                        builtins.contains(&name.to_ascii_lowercase())
                    })
                }
                Query::Memory(query) => read_range(connection, id, query, deadline),
                Query::Evaluate { code, .. } => {
                    // This closure is called again if the connection was closed, but the code may have run
                    if is_sent.swap(true, Ordering::SeqCst) {
                        return Ok(None);
                    }
                    run_code(connection, id, code, deadline)
                }
            };
            outcome.map(Some)
        });
        let mut response = json!({
            "isConnected": true,
            "instance": self.describe(instance),
            "count": count,
            "result": null,
            "isBusy": false,
            "error": null,
        });
        let (key, value) = match outcomes.into_iter().flatten().next() {
            Some(Ok(result)) => ("result", result),
            Some(Err(Failure::Busy)) => ("isBusy", json!(true)),
            Some(Err(Failure::Message(message))) => ("error", json!(message)),
            None if is_evaluation => {
                let message = "REAPER did not respond. The code may have run, or run later.";
                ("error", json!(message))
            }
            None => ("error", json!("REAPER did not respond")),
        };
        if let Some(response) = response.as_object_mut() {
            response.insert(key.to_string(), value);
        }
        response
    }
}

fn call(
    connection: &mut Connection,
    method: &str,
    params: Value,
    deadline: Instant,
) -> io::Result<Result<Value, ServerError>> {
    let results = call_with_retries(connection, method, vec![params], BUSY_TIMEOUT, deadline)?;
    let result = results.into_iter().next();
    result.ok_or_else(|| io::Error::other("no response"))
}

fn is_init_pending(result: &Value) -> bool {
    result.get("initPending").and_then(Value::as_bool) == Some(true)
}

fn run_code(connection: &mut Connection, id: u64, code: &str, deadline: Instant) -> Outcome {
    let params = json!({"instance": id, "code": code});
    // Effects that are busy didn't run it, so it's sent to them again
    let result = call(connection, "evaluate", params, deadline)?;
    Ok(match result {
        Ok(result) => Ok(json!({
            "isOk": result.get("ok").and_then(Value::as_bool) == Some(true),
            "output": result.get("output").and_then(Value::as_str).unwrap_or_default(),
        })),
        Err(error) if error.code == "unknown_method" => {
            let message = "This version of JSFX+ can't run code".to_string();
            Err(Failure::Message(message))
        }
        Err(error) if error.code != "busy" && error.code != "unknown_instance" => {
            let message = format!("JSFX+ failed to run the code ({})", error.code);
            Err(Failure::Message(message))
        }
        Err(error) => Err(error.into()),
    })
}

/// Variables and strings, in no particular order, and the values of the expressions, in the same order
fn read_all(
    connection: &mut Connection,
    id: u64,
    expressions: &[String],
    deadline: Instant,
    is_builtin: &dyn Fn(&str) -> bool,
) -> Outcome {
    let variables = match call(connection, "variables", json!({"instance": id}), deadline)? {
        Ok(result) => result,
        Err(error) => return Ok(Err(error.into())),
    };
    let strings = match call(connection, "strings", json!({"instance": id}), deadline)? {
        Ok(result) => result,
        // Too old to have strings
        Err(error) if error.code == "unknown_method" => Value::Null,
        Err(error) => return Ok(Err(error.into())),
    };
    let evaluated = match evaluate_all(connection, id, expressions, &variables, deadline)? {
        Ok(evaluated) => evaluated,
        Err(failure) => return Ok(Err(failure)),
    };
    let entries = |result: &Value, key: &str| {
        let entries = result.get(key).and_then(Value::as_object).cloned();
        entries.into_iter().flatten()
    };
    let mut all = Vec::new();
    for (name, value) in entries(&variables, "vars") {
        let kind = match name.split_once('.') {
            Some((object, _)) if object.eq_ignore_ascii_case("_global") => "global",
            _ if is_builtin(&name) => "system",
            _ => "variable",
        };
        all.push(json!({"name": name, "value": value, "kind": kind}));
    }
    for (key, kind) in [("named", "string"), ("numbered", "numbered")] {
        for (name, value) in entries(&strings, key) {
            let text = value.as_str().unwrap_or_default();
            let mut chars = text.chars();
            let mut start: String = chars.by_ref().take(MAX_STRING_LEN).collect();
            if chars.next().is_some() {
                start.push('…');
            }
            all.push(json!({"name": name, "value": start, "kind": kind}));
        }
    }
    Ok(Ok(json!({
        "isInitPending": is_init_pending(&variables),
        "variables": all,
        "expressions": evaluated,
    })))
}

/// Evaluates expressions with the memory that is already known
struct Snapshot<'a> {
    /// The names are lowercase
    variables: &'a HashMap<String, f64>,
    memory: &'a HashMap<(Space, u32), f64>,
    /// Addresses to read before evaluating the expression again. The value is meaningless if there are any.
    missing: Vec<(Space, u32)>,
}

impl Source for Snapshot<'_> {
    fn variable(&mut self, name: &str) -> Option<f64> {
        self.variables.get(&name.to_ascii_lowercase()).copied()
    }

    fn memory(&mut self, space: Space, address: u32) -> Result<f64, EvalError> {
        let value = self.memory.get(&(space, address)).copied();
        Ok(value.unwrap_or_else(|| {
            self.missing.push((space, address));
            // Not a valid address, so `a[b[0]]` doesn't read anything else for now
            f64::NAN
        }))
    }
}

/// Returns `{value}` or `{error}` for each expression. They are evaluated together, as each request waits for the UI thread of
/// REAPER. `known` is the result of `variables`.
fn evaluate_all(
    connection: &mut Connection,
    id: u64,
    expressions: &[String],
    known: &Value,
    deadline: Instant,
) -> io::Result<Result<Vec<Value>, Failure>> {
    let mut values = numbers(known);
    // Some of the ones that exist are not listed, e.g. `reg00` and unused channels
    let names: HashSet<_> = expressions
        .iter()
        .filter_map(|text| variables(text).ok())
        .flatten()
        .filter(|name| !values.contains_key(&name.to_ascii_lowercase()))
        .collect();
    if !names.is_empty() {
        let params = json!({"instance": id, "names": names});
        match call(connection, "variables", params, deadline)? {
            Ok(result) => values.extend(numbers(&result)),
            Err(error) => return Ok(Err(error.into())),
        }
    }
    let mut memory = HashMap::new();
    // Older versions don't have `gmem`
    let mut failures = HashMap::new();
    let mut is_too_nested = false;
    let mut read_count = 0;
    loop {
        let mut missing = HashSet::new();
        let results = expressions.iter().map(|text| {
            let mut snapshot = Snapshot {
                variables: &values,
                memory: &memory,
                missing: Vec::new(),
            };
            let result = evaluate(text, &mut snapshot);
            match result {
                Ok(_) if !snapshot.missing.is_empty() => {
                    let mut spaces = snapshot.missing.iter().map(|(space, _)| space);
                    if is_too_nested {
                        json!({"error": "The expression has too many nested []"})
                    } else if let Some(message) = spaces.find_map(|space| failures.get(space)) {
                        json!({"error": message})
                    } else {
                        missing.extend(snapshot.missing);
                        Value::Null
                    }
                }
                Ok(value) => json!({"value": from_f64(value)}),
                Err(EvalError::Invalid(message)) => json!({"error": message}),
                // `Snapshot` never returns them
                Err(error) => json!({"error": format!("{error:?}")}),
            }
        });
        let results = results.collect();
        if missing.is_empty() {
            return Ok(Ok(results));
        }
        read_count += 1;
        if read_count > MAX_NESTED_READS {
            is_too_nested = true;
            continue;
        }
        for space in [Space::Local, Space::Gmem] {
            let addresses = missing.iter().filter(|(other, _)| *other == space);
            let addresses: Vec<_> = addresses.map(|(_, address)| *address).collect();
            let found = read_values(connection, id, space, &addresses, deadline)?;
            for (address, result) in addresses.into_iter().zip(found) {
                match result.map_err(|error| space.failure(error)) {
                    Ok(value) => {
                        memory.insert((space, address), value);
                    }
                    Err(Failure::Message(message)) => {
                        failures.insert(space, message);
                    }
                    Err(Failure::Busy) => return Ok(Err(Failure::Busy)),
                }
            }
        }
    }
}

/// Reads the value at each address, like the effect would. The results are in the same order.
fn read_values(
    connection: &mut Connection,
    id: u64,
    space: Space,
    addresses: &[u32],
    deadline: Instant,
) -> io::Result<Vec<Result<f64, ServerError>>> {
    let mut read = |addresses: &[u32]| {
        let params = addresses
            .iter()
            .map(|address| json!({"instance": id, "offset": address, "count": 1}))
            .collect();
        call_with_retries(connection, space.method(), params, BUSY_TIMEOUT, deadline)
    };
    let mut results = read(addresses)?;
    let (indices, wrapped): (Vec<_>, Vec<_>) = addresses
        .iter()
        .zip(&results)
        .enumerate()
        .filter_map(|(idx, (address, result))| {
            Some((idx, wrap_gmem_address(result.as_ref().ok()?, *address)?))
        })
        .unzip();
    if !wrapped.is_empty() {
        for (idx, result) in indices.into_iter().zip(read(&wrapped)?) {
            if let Some(old) = results.get_mut(idx) {
                *old = result;
            }
        }
    }
    let results = results.into_iter();
    Ok(results.map(|result| Ok(first_value(&result?))).collect())
}

/// Values of `gmem[index]` and the next ones, for hover. They are the first ones of `gmem` if the index is unknown. Instances
/// that were just removed are skipped, and also the ones whose server is too old.
pub fn read_gmem(
    connection: &mut Connection,
    instances: Vec<Instance>,
    index: Option<&str>,
    deadline: Instant,
) -> io::Result<Vec<(Instance, Values)>> {
    let index = index.unwrap_or_default();
    let names = variables(index).unwrap_or_default();
    // Also needed without any name, to know whether `@init` has run
    let results = call_on_instances(
        connection,
        "variables",
        instances,
        |id| json!({"instance": id, "names": names}),
        BUSY_TIMEOUT,
        deadline,
    )?;
    let mut found = Vec::new();
    // Index in `found`, and address
    let mut pending: Vec<(usize, u32)> = Vec::new();
    for (instance, result) in results {
        let values = match result {
            Ok(result) => {
                let mut effect = Effect {
                    connection,
                    id: instance.id.id,
                    deadline,
                    variables: numbers(&result),
                };
                match evaluate(index, &mut effect) {
                    Err(EvalError::Io(error)) => return Err(error),
                    Err(EvalError::Busy) => Values::Busy,
                    value => {
                        let address = value.ok().and_then(to_slot).unwrap_or(0);
                        pending.push((found.len(), address));
                        Values::Known {
                            is_init_pending: is_init_pending(&result),
                            values: HashMap::new(),
                        }
                    }
                }
            }
            Err(error) if error.code == "busy" => Values::Busy,
            Err(_) => continue,
        };
        found.push((instance, values));
    }
    while !pending.is_empty() {
        let params = pending.iter().filter_map(|(idx, address)| {
            let (instance, _) = found.get(*idx)?;
            Some(json!({"instance": instance.id.id, "offset": address, "count": MEMORY_COUNT}))
        });
        let params = params.collect();
        let results = call_with_retries(connection, GMEM, params, BUSY_TIMEOUT, deadline)?;
        let mut wrapped = Vec::new();
        for ((idx, address), result) in pending.into_iter().zip(results) {
            let Some((_, values)) = found.get_mut(idx) else {
                continue;
            };
            match (result, values) {
                (Ok(result), Values::Known { values, .. }) => {
                    if let Some(address) = wrap_gmem_address(&result, address) {
                        wrapped.push((idx, address));
                    } else if let Some(memory) = format_memory(&result) {
                        let text = format!("{GMEM}[{address}] → {memory}");
                        values.insert(GMEM.to_string(), text);
                    }
                }
                (Err(error), values) if error.code == "busy" => *values = Values::Busy,
                _ => {}
            }
        }
        pending = wrapped;
    }
    Ok(found)
}

/// Effects wrap around in the default `gmem`, but not the protocol. Returns the address to read instead, if it's different.
/// `result` is the one of `gmem`.
fn wrap_gmem_address(result: &Value, address: u32) -> Option<u32> {
    let is_default = result.get("namespace").is_none_or(Value::is_null);
    let size = gmem_size(result).filter(|size| is_default && address >= *size)?;
    address.checked_rem(size)
}

/// Number of values in `gmem`, which depends on the namespace. The result of `memory` doesn't have it.
fn gmem_size(result: &Value) -> Option<u32> {
    result.get("size")?.as_u64()?.try_into().ok()
}

/// Values of the variables in the result of `variables`. The names are lowercase.
fn numbers(result: &Value) -> HashMap<String, f64> {
    let found = result.get("vars").and_then(Value::as_object);
    found
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.to_ascii_lowercase(), to_f64(value)?)))
        .collect()
}

/// `result` is the one of `memory` or `gmem`. Unallocated memory is null.
fn first_value(result: &Value) -> f64 {
    result.pointer("/values/0").and_then(to_f64).unwrap_or(0.0)
}

struct Effect<'a> {
    connection: &'a mut Connection,
    id: u64,
    deadline: Instant,
    /// The names are lowercase
    variables: HashMap<String, f64>,
}

impl Source for Effect<'_> {
    fn variable(&mut self, name: &str) -> Option<f64> {
        self.variables.get(&name.to_ascii_lowercase()).copied()
    }

    fn memory(&mut self, space: Space, address: u32) -> Result<f64, EvalError> {
        let results = read_values(self.connection, self.id, space, &[address], self.deadline);
        let result = results.map_err(EvalError::Io)?.into_iter().next();
        let result = result.ok_or_else(|| EvalError::Io(io::Error::other("no response")))?;
        result.map_err(|error| match space.failure(error) {
            Failure::Busy => EvalError::Busy,
            Failure::Message(message) => EvalError::Invalid(message),
        })
    }
}

/// See `format_value`
fn to_f64(value: &Value) -> Option<f64> {
    match value.as_str() {
        Some("nan") => Some(f64::NAN),
        Some("inf") => Some(f64::INFINITY),
        Some("-inf") => Some(f64::NEG_INFINITY),
        _ => value.as_f64(),
    }
}

/// JSON doesn't have these numbers either
fn from_f64(value: f64) -> Value {
    if value.is_nan() {
        json!("nan")
    } else if value.is_infinite() {
        json!(if value > 0.0 { "inf" } else { "-inf" })
    } else {
        json!(value)
    }
}

fn read_range(
    connection: &mut Connection,
    id: u64,
    query: &MemoryQuery,
    deadline: Instant,
) -> Outcome {
    match evaluate_range(connection, id, query, deadline) {
        Ok((is_init_pending, address, length)) => {
            let offset = query.offset.min(length);
            let count = query.count.min(length - offset);
            let params = json!({"instance": id, "offset": address + offset, "count": count});
            let mut result = match call(connection, query.space.method(), params, deadline)? {
                Ok(result) => result,
                Err(error) => return Ok(Err(query.space.failure(error))),
            };
            // `gmem` is smaller than the memory
            let max = match gmem_size(&result) {
                Some(size) if address >= size => {
                    let message = format!("{address} is not a valid address in gmem");
                    return Ok(Err(Failure::Message(message)));
                }
                Some(size) => size - address,
                None => length,
            };
            let length = length.min(max);
            let offset = offset.min(length);
            let mut values = result.get_mut("values").map(Value::take);
            if let Some(values) = values.as_mut().and_then(Value::as_array_mut) {
                values.truncate((length - offset).try_into().unwrap_or(usize::MAX));
            }
            Ok(Ok(json!({
                "isInitPending": is_init_pending,
                "address": address,
                "length": length,
                "offset": offset,
                "namespace": result.get("namespace"),
                "values": values,
            })))
        }
        Err(EvalError::Invalid(message)) => Ok(Err(Failure::Message(message))),
        Err(EvalError::Busy) => Ok(Err(Failure::Busy)),
        Err(EvalError::Io(error)) => Err(error),
    }
}

/// Returns whether `@init` is pending, then the address and the length, which are in the memory
fn evaluate_range(
    connection: &mut Connection,
    id: u64,
    query: &MemoryQuery,
    deadline: Instant,
) -> Result<(bool, u32, u32), EvalError> {
    let mut names = variables(&query.start)?;
    names.extend(variables(&query.length)?);
    let params = json!({"instance": id, "names": names});
    let result = call(connection, "variables", params, deadline).map_err(EvalError::Io)?;
    let result = result.map_err(|error| match Failure::from(error) {
        Failure::Busy => EvalError::Busy,
        Failure::Message(message) => EvalError::Invalid(message),
    })?;
    let mut effect = Effect {
        connection,
        id,
        deadline,
        variables: numbers(&result),
    };
    let start = evaluate(&query.start, &mut effect)?;
    let address = to_slot(start)
        .ok_or_else(|| EvalError::Invalid(format!("{start} is not a valid address")))?;
    let length = evaluate(&query.length, &mut effect)?;
    let max = MEMORY_SIZE - address;
    let length = if length >= f64::from(max) {
        max
    } else {
        let slots = to_slot(length).filter(|length| *length > 0);
        slots.ok_or_else(|| EvalError::Invalid(format!("{length} is not a valid length")))?
    };
    Ok((is_init_pending(&result), address, length))
}
