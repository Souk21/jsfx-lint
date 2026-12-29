//! Transport of REAPER: plays or stops the project of the effect that is shown in the views

use std::path::PathBuf;
use std::slice;
use std::time::{Duration, Instant};

use lsp_server::{ErrorCode, Request, Response};
use lsp_types::Url;
use serde_json::{Value, json};

use super::{
    BUSY_TIMEOUT, Job, Live, LiveThread, TIMEOUT, call_with_retries, canonical_path, project_name,
};
use crate::lsp::live_client::ServerError;

/// Request that returns the play state of REAPER, and can change it. Not in the protocol. All the parameters are optional,
/// except `action` (`"status"`, `"play"`, `"stop"` or `"toggle"`):
/// - `uri`: a document. The project is the one of the selected effect that uses it, or else of the first one. If there are
///   none, it's the active project.
/// - `canStopRecording`: otherwise, nothing is done if this would stop a recording, and `needsConfirmation` is `true`
/// - `isBackground`: same as in `LIST_INSTANCES`
///
/// The response is `null` if live values are disabled.
pub const TRANSPORT: &str = "jsfx-lint/liveTransport";

/// REAPER may have a lot to do when it starts or stops
const ACTION_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Status,
    Play,
    Stop,
    /// Stops if it's playing, or else plays
    Toggle,
}

pub struct TransportQuery {
    action: Action,
    can_stop_recording: bool,
    pub is_background: bool,
}

impl TransportQuery {
    /// Returns `None` if the parameters are invalid
    fn parse(params: &Value) -> Option<Self> {
        let flag = |key| params.get(key).and_then(Value::as_bool) == Some(true);
        Some(Self {
            action: match params.get("action")?.as_str()? {
                "status" => Action::Status,
                "play" => Action::Play,
                "stop" => Action::Stop,
                "toggle" => Action::Toggle,
                _ => return None,
            },
            can_stop_recording: flag("canStopRecording"),
            is_background: flag("isBackground"),
        })
    }
}

impl Live {
    /// `request` is `TRANSPORT`
    pub fn transport(&self, request: Request) {
        let Request { id, params, .. } = request;
        // `Some(None)` if there is no document, and `None` if it's invalid
        let uri = match params.get("uri").filter(|uri| !uri.is_null()) {
            Some(uri) => uri.as_str().and_then(|uri| Url::parse(uri).ok()).map(Some),
            None => Some(None),
        };
        let response = match uri.zip(TransportQuery::parse(&params)) {
            Some((uri, query)) if self.is_enabled => {
                self.send(Job::Transport {
                    id,
                    path: uri.as_ref().and_then(canonical_path),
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

/// Where a request is sent
#[derive(Default)]
struct Target {
    /// Process ID of REAPER, or `None` for all of them
    pid: Option<u64>,
    /// Effect whose project is used, or `None` for the active project
    instance: Option<u64>,
}

type Answer = Result<Value, ServerError>;

impl LiveThread {
    pub fn transport(
        &mut self,
        path: Option<&PathBuf>,
        query: &TransportQuery,
        mut deadline: Instant,
    ) -> Value {
        if !query.is_background {
            // Like `recompile`, it should work even if it waited for other requests
            self.servers.forget_failures();
            deadline = Instant::now() + TIMEOUT;
        }
        let paths = path.map(slice::from_ref).unwrap_or_default();
        let (server_count, instances) = self.instances(paths, deadline);
        if server_count == 0 {
            return response(false, None, None);
        }
        let mut target = self
            .watched(&instances)
            .map_or_else(Target::default, |it| Target {
                pid: Some(it.id.pid),
                instance: Some(it.id.id),
            });
        let mut answers = self.call_transport("transport", &target, deadline);
        // Some of the REAPER processes may be too old
        answers.sort_by_key(|(_, answer)| answer.is_err());
        let state = match answers.into_iter().next() {
            Some((pid, Ok(state))) => {
                target.pid = Some(pid);
                state
            }
            Some((_, Err(error))) => return response(true, None, Some(&error)),
            None => return no_answer("REAPER did not respond"),
        };
        let is = |key| state.get(key).and_then(Value::as_bool) == Some(true);
        let method = match query.action {
            Action::Status => return response(true, Some(&state), None),
            Action::Toggle if is("playing") => "stop",
            Action::Play | Action::Toggle => "play",
            Action::Stop => "stop",
        };
        if method == "stop" && is("recording") && !query.can_stop_recording {
            let mut response = response(true, Some(&state), None);
            if let Some(response) = response.as_object_mut() {
                response.insert("needsConfirmation".to_string(), json!(true));
            }
            return response;
        }
        // Both do nothing if it's already done, so they can be sent again if the connection was closed
        let answers = self.call_transport(method, &target, Instant::now() + ACTION_TIMEOUT);
        match answers.into_iter().next() {
            Some((_, Ok(state))) => response(true, Some(&state), None),
            Some((_, Err(error))) => response(true, None, Some(&error)),
            None => no_answer("REAPER did not respond, but may do it later"),
        }
    }

    /// Returns the answers of the REAPER processes that responded, with their ID
    fn call_transport(
        &mut self,
        method: &str,
        target: &Target,
        deadline: Instant,
    ) -> Vec<(u64, Answer)> {
        let answers = self.servers.query(deadline, |connection| {
            if target.pid.is_some_and(|pid| pid != connection.pid) {
                return Ok(None);
            }
            let params = match target.instance {
                Some(id) => json!({"instance": id}),
                None => json!({}),
            };
            let results =
                call_with_retries(connection, method, vec![params], BUSY_TIMEOUT, deadline)?;
            let answer = results.into_iter().next();
            Ok(answer.map(|answer| (connection.pid, answer)))
        });
        answers.into_iter().flatten().collect()
    }
}

/// `state` is the result of any of the methods of REAPER
fn response(is_connected: bool, state: Option<&Value>, error: Option<&ServerError>) -> Value {
    let state = state.map(|state| {
        let is = |key| state.get(key).and_then(Value::as_bool) == Some(true);
        let project = state.get("project").and_then(|project| {
            let path = project.get("path").and_then(Value::as_str);
            Some(project_name(project.get("number")?.as_u64()?, path))
        });
        json!({
            "isPlaying": is("playing"),
            "isPaused": is("paused"),
            "isRecording": is("recording"),
            "project": project,
        })
    });
    let code = error.map(|error| error.code.as_str());
    let message = code.and_then(|code| match code {
        "busy" => None,
        "unknown_method" => {
            Some("This version of JSFX+ can't control the transport of REAPER".to_string())
        }
        "unknown_instance" => Some("This effect was just removed".to_string()),
        "internal" => Some("This version of REAPER may be too old to be controlled".to_string()),
        code => Some(format!("JSFX+ failed to control the transport ({code})")),
    });
    json!({
        "isConnected": is_connected,
        "state": state,
        "needsConfirmation": false,
        "isBusy": code == Some("busy"),
        "error": message,
    })
}

fn no_answer(message: &str) -> Value {
    let mut response = response(true, None, None);
    if let Some(response) = response.as_object_mut() {
        response.insert("error".to_string(), json!(message));
    }
    response
}
