//! Client of the live server of the modified JSFX library, which gives access to the effects that are running in REAPER.
//!
//! Each REAPER process that has it writes `<pid>.json` in a folder when it starts listening. The protocol is one JSON object
//! per line. REAPER answers from its UI thread, so anything can time out.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PROTOCOL: u64 = 1;

/// The OS accepts connections even when REAPER is blocked, so this is only reached when nothing listens
const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);

/// Servers that failed are ignored for this long: they may have crashed without deleting their file, or be blocked by a dialog
const RETRY_DELAY: Duration = Duration::from_secs(5);

/// Longest response, in case something else listens on the port of a REAPER that crashed
const MAX_RESPONSE_SIZE: usize = 64 << 20;

/// Content of `<pid>.json`. The token is different each time a server starts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ServerInfo {
    pid: u64,
    port: u16,
    token: String,
}

impl ServerInfo {
    fn read(path: &Path) -> Option<Self> {
        let info: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if info.get("protocol")?.as_u64()? != PROTOCOL {
            return None;
        }
        Some(Self {
            pid: info.get("pid")?.as_u64()?,
            port: info.get("port")?.as_u64()?.try_into().ok()?,
            token: info.get("token")?.as_str()?.to_string(),
        })
    }
}

/// Error of a single request
#[derive(Debug, PartialEq, Eq)]
pub struct ServerError {
    pub code: String,
}

pub struct Connection {
    /// Process ID of REAPER
    pub pid: u64,
    stream: BufReader<TcpStream>,
}

impl Connection {
    fn open(server: &ServerInfo, deadline: Instant) -> io::Result<Self> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port));
        let timeout = remaining(deadline)?.min(CONNECT_TIMEOUT);
        let stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_nodelay(true)?;
        let mut connection = Self {
            pid: server.pid,
            stream: BufReader::new(stream),
        };
        let hello = connection.call("hello", json!({"token": server.token}), deadline)?;
        let protocol = hello.ok().and_then(|hello| hello.get("protocol")?.as_u64());
        if protocol == Some(PROTOCOL) {
            Ok(connection)
        } else {
            Err(io::Error::other("the server refused the connection"))
        }
    }

    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> io::Result<Result<Value, ServerError>> {
        let mut results = self.call_all(method, vec![params], deadline)?;
        results.pop().ok_or_else(|| invalid_data("no response"))
    }

    /// Sends several requests at once, and returns their results in the same order. The connection can't be used anymore
    /// after an `Err`, as the responses could still be received later.
    pub fn call_all(
        &mut self,
        method: &str,
        params: Vec<Value>,
        deadline: Instant,
    ) -> io::Result<Vec<Result<Value, ServerError>>> {
        let count = params.len();
        let mut requests = String::new();
        for (id, params) in params.into_iter().enumerate() {
            requests += &json!({"id": id, "method": method, "params": params}).to_string();
            requests.push('\n');
        }
        let stream = self.stream.get_mut();
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        stream.write_all(requests.as_bytes())?;
        (0..count)
            .map(|id| {
                let line = self.read_line(deadline)?;
                let mut response: Value = serde_json::from_slice(&line)?;
                if response.get("id").and_then(Value::as_u64) != u64::try_from(id).ok() {
                    return Err(invalid_data("unexpected response"));
                }
                if let Some(error) = response.get("error") {
                    let code = error.get("code").and_then(Value::as_str);
                    return Ok(Err(ServerError {
                        code: code.unwrap_or_default().to_string(),
                    }));
                }
                let result = response.get_mut("result").map(Value::take);
                result.map(Ok).ok_or_else(|| invalid_data("no result"))
            })
            .collect()
    }

    fn read_line(&mut self, deadline: Instant) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        loop {
            // Not using `read_until`, as the timeout would start again each time something is received
            let timeout = remaining(deadline)?;
            self.stream.get_ref().set_read_timeout(Some(timeout))?;
            let received = match self.stream.fill_buf() {
                Ok([]) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(received) => received,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let end = received.iter().position(|byte| *byte == b'\n');
            let len = end.unwrap_or(received.len());
            line.extend(received.iter().take(len));
            self.stream.consume(end.map_or(len, |end| end + 1));
            if end.is_some() {
                return Ok(line);
            }
            if line.len() > MAX_RESPONSE_SIZE {
                return Err(invalid_data("the response is too long"));
            }
        }
    }
}

fn invalid_data(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

/// Never zero, as sockets don't accept it as a timeout
fn remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(remaining)
}

/// Whether the server may only be slow, instead of gone
fn is_timeout(error: &io::Error) -> bool {
    // It depends on the OS
    matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock)
}

/// Connections to all the REAPER processes
pub struct Servers {
    folder: PathBuf,
    connections: HashMap<ServerInfo, Connection>,
    /// When the servers that don't work were last tried
    failures: HashMap<ServerInfo, Instant>,
    /// Servers whose failure is already in the log, until they work again
    logged: HashSet<ServerInfo>,
}

impl Servers {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            connections: HashMap::new(),
            failures: HashMap::new(),
            logged: HashSet::new(),
        }
    }

    /// Also forgets which servers didn't work
    pub fn disconnect(&mut self) {
        self.close_connections();
        self.forget_failures();
    }

    /// The servers that didn't work are tried again by the next query, instead of being ignored for a while
    pub fn forget_failures(&mut self) {
        self.failures.clear();
    }

    /// REAPER looks for requests more often while something is connected
    pub fn close_connections(&mut self) {
        self.connections.clear();
    }

    /// Runs `query` on each server at the same time, so that one that doesn't respond has no effect on the other ones.
    /// Returns the results of the ones that worked. `query` can run twice, if a connection was closed.
    pub fn query<T: Send>(
        &mut self,
        deadline: Instant,
        query: impl Fn(&mut Connection) -> io::Result<T> + Sync,
    ) -> Vec<T> {
        let mut servers = self.find();
        servers.sort_by_key(|server| server.pid);
        self.connections.retain(|info, _| servers.contains(info));
        self.failures
            .retain(|info, time| servers.contains(info) && time.elapsed() < RETRY_DELAY);
        self.logged.retain(|info| servers.contains(info));
        servers.retain(|info| !self.failures.contains_key(info));

        let run = |server: &ServerInfo, connection: Option<Connection>| {
            if let Some(mut connection) = connection {
                match query(&mut connection) {
                    Ok(result) => return Ok((connection, result)),
                    Err(error) if is_timeout(&error) => return Err(error),
                    // Closed by the server since the last query
                    Err(_) => {}
                }
            }
            let mut connection = Connection::open(server, deadline)?;
            let result = query(&mut connection)?;
            Ok((connection, result))
        };
        let run = &run;
        let results: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = servers
                .into_iter()
                .map(|server| {
                    let connection = self.connections.remove(&server);
                    scope.spawn(move || {
                        let result = run(&server, connection);
                        (server, result)
                    })
                })
                .collect();
            // `join` only fails if the thread panicked
            threads
                .into_iter()
                .filter_map(|thread| thread.join().ok())
                .collect()
        });
        let mut found = Vec::new();
        for (server, result) in results {
            match result {
                Ok((connection, result)) => {
                    found.push(result);
                    self.logged.remove(&server);
                    self.connections.insert(server, connection);
                }
                Err(error) => {
                    if self.logged.insert(server.clone()) {
                        eprintln!("Live values: REAPER {}: {error}", server.pid);
                    }
                    self.failures.insert(server, Instant::now());
                }
            }
        }
        found
    }

    fn find(&self) -> Vec<ServerInfo> {
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| is_info_file(path))
            .filter_map(|path| ServerInfo::read(&path))
            .collect()
    }
}

/// Whether it's `<pid>.json`
fn is_info_file(path: &Path) -> bool {
    let is_number = |name: &str| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit());
    let name = path.file_name().and_then(|name| name.to_str());
    name.and_then(|name| name.strip_suffix(".json"))
        .is_some_and(is_number)
}

/// The servers only run while this folder exists
pub fn default_folder() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|home| home.is_absolute())?;
    Some(home.join(".jsfx-live"))
}

/// Starts the servers, within a few seconds
pub fn create_folder(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(folder) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists && folder.is_dir() => Ok(()),
        result => result,
    }
}

/// Stops the servers, within a few seconds. The folder is kept if there is anything else in it.
pub fn delete_folder(folder: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let path = entry?.path();
        if is_info_file(&path) {
            // REAPER may have just deleted it
            let _ = fs::remove_file(path);
        }
    }
    fs::remove_dir(folder)
}
