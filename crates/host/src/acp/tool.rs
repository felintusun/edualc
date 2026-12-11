//! edualc's messaging tool as the agent gets it: an MCP server on stdio that hands each call to
//! the adapter.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Write as _};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::external::acp::{JsonRpc, Reply, RpcErrorBody};
use crate::external::mcp;
use crate::external::tool_input::{SendMessageInput, StartSessionInput};
use crate::provider::Backend;

/// The protocol version the tool answers with when the agent names none.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// JSON-RPC's code for a method the receiver doesn't have.
const METHOD_NOT_FOUND: i64 = -32601;
/// Passed after the socket when this session was itself started by another session, so it cannot
/// start further sessions.
pub(super) const NO_SPAWN_FLAG: &str = "--no-spawn";

/// What the tool asks the adapter, a line on the socket.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "call", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Send {
        to: String,
        message: String,
    },
    List,
    StartSession {
        backend: Backend,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
    },
}

/// The adapter's answer, a line on the socket.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub text: String,
    pub error: bool,
}

/// The tools this server offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ToolName {
    SendMessage,
    ListSessions,
    StartSession,
}

/// The arguments the tools take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Argument {
    To,
    Message,
    Backend,
    Cwd,
    Model,
    Prompt,
}

/// The JSON Schema of a tool's arguments, or of one argument.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Schema {
    Object {
        properties: BTreeMap<Argument, Schema>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        required: Vec<Argument>,
    },
    /// A string; `type: string` in the schema.
    #[serde(rename = "string")]
    Text {
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(rename = "enum", skip_serializing_if = "Vec::is_empty")]
        choices: Vec<Backend>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolListing {
    name: ToolName,
    description: String,
    input_schema: Schema,
}

/// `tools/list`'s answer.
#[derive(Debug, Serialize)]
struct Listing {
    tools: Vec<ToolListing>,
}

/// `initialize`'s answer.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Initialized {
    protocol_version: String,
    capabilities: Capabilities,
    server_info: ServerInfo,
}

#[derive(Debug, Serialize)]
struct Capabilities {
    tools: ToolsCapability,
}

/// The server offers tools, and nothing more is set for them.
#[derive(Debug, Serialize)]
struct ToolsCapability {}

#[derive(Debug, Serialize)]
struct ServerInfo {
    name: String,
    version: String,
}

/// `tools/call`'s answer.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CallResult {
    content: Vec<Content>,
    is_error: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Content {
    Text { text: String },
}

/// A line the tool writes back: the answer to a request, under the id it came with.
#[derive(Debug, Serialize)]
struct Response<T> {
    jsonrpc: JsonRpc,
    id: Value,
    #[serde(flatten)]
    reply: Reply<T>,
}

fn response_line<T: Serialize>(id: Value, reply: Reply<T>) -> Result<String, serde_json::Error> {
    serde_json::to_string(&Response {
        jsonrpc: JsonRpc::TwoPointZero,
        id,
        reply,
    })
}

/// Answers a method the tool doesn't have.
fn unserved(id: Value) -> Result<String, serde_json::Error> {
    response_line::<()>(
        id,
        Reply::Error(RpcErrorBody {
            code: METHOD_NOT_FOUND,
            message: "edualc's tool doesn't serve this".to_owned(),
        }),
    )
}

/// Lists the tools as `tools/list` does; `start_session` offers the programs `installed`.
fn listing(allow_spawn: bool, installed: &[Backend]) -> Listing {
    let offered = installed
        .iter()
        .map(|&backend| <&'static str>::from(backend))
        .collect::<Vec<_>>()
        .join(", ");
    let text = |description: Option<&str>| Schema::Text {
        description: description.map(str::to_owned),
        choices: Vec::new(),
    };
    let mut tools = vec![
        ToolListing {
            name: ToolName::SendMessage,
            description: "Send a message to another agent session on this computer (a Claude \
                Code session, say), by the name list_sessions gives it or the name a message came \
                from. The answer, if any, arrives later as a new message in this conversation."
                .to_owned(),
            input_schema: Schema::Object {
                properties: BTreeMap::from([
                    (Argument::To, text(Some("The session's name."))),
                    (Argument::Message, text(None)),
                ]),
                required: vec![Argument::To, Argument::Message],
            },
        },
        ToolListing {
            name: ToolName::ListSessions,
            description: "List the other agent sessions running on this computer, by the names \
                send_message takes."
                .to_owned(),
            input_schema: Schema::Object {
                properties: BTreeMap::new(),
                required: Vec::new(),
            },
        },
    ];
    if allow_spawn {
        tools.push(ToolListing {
            name: ToolName::StartSession,
            description: format!(
                "Start a new agent session attached to edualc's daemon ({offered}) within this \
                 project or its git worktrees, optionally with a delegated task prompt, and \
                 return the name send_message takes to talk to it."
            ),
            input_schema: Schema::Object {
                properties: BTreeMap::from([
                    (
                        Argument::Backend,
                        Schema::Text {
                            description: Some(format!(
                                "The program to run, one of those installed: {offered}."
                            )),
                            choices: installed.to_vec(),
                        },
                    ),
                    (
                        Argument::Cwd,
                        text(Some(
                            "Working folder for the new session (must stay within this project \
                             or its git worktrees). Defaults to this session's folder.",
                        )),
                    ),
                    (
                        Argument::Model,
                        text(Some(
                            "Model name or alias (for example `opencode/big-pickle`, `sonnet`). \
                             Omit for the program's default.",
                        )),
                    ),
                    (
                        Argument::Prompt,
                        text(Some(
                            "Optional initial task prompt attributed to this session as a peer \
                             message.",
                        )),
                    ),
                ]),
                required: vec![Argument::Backend],
            },
        });
    }
    Listing { tools }
}

/// Runs the tool until the agent closes its input.
pub fn run() -> std::process::ExitCode {
    let Some(socket) = std::env::args_os().nth(2).map(PathBuf::from) else {
        eprintln!("edualc: the messaging tool needs the adapter's socket");
        return std::process::ExitCode::from(2);
    };
    let allow_spawn = std::env::args_os().nth(3).as_deref() != Some(NO_SPAWN_FLAG.as_ref());
    let installed = crate::usage::available_backends();
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let message = match serde_json::from_str::<mcp::Incoming>(&line) {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(%error, "a line from the agent the tool can't read");
                continue;
            }
        };
        // Notifications want no answer.
        let Some(id) = message.id else {
            continue;
        };
        let line = match message.method {
            mcp::Method::Initialize => response_line(
                id,
                Reply::Result(Initialized {
                    protocol_version: protocol_version(message.params),
                    capabilities: Capabilities {
                        tools: ToolsCapability {},
                    },
                    server_info: ServerInfo {
                        name: "edualc".to_owned(),
                        version: env!("CARGO_PKG_VERSION").to_owned(),
                    },
                }),
            ),
            mcp::Method::ToolsList => {
                response_line(id, Reply::Result(listing(allow_spawn, &installed)))
            }
            mcp::Method::ToolsCall => {
                let Answer { text, error } = called(&socket, message.params, allow_spawn);
                response_line(
                    id,
                    Reply::Result(CallResult {
                        content: vec![Content::Text { text }],
                        is_error: error,
                    }),
                )
            }
            mcp::Method::Other => unserved(id),
        };
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(%error, "an answer the tool can't write");
                continue;
            }
        };
        if writeln!(stdout, "{line}")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            break;
        }
    }
    std::process::ExitCode::SUCCESS
}

/// Passes a call to the adapter and returns its answer.
fn called(socket: &std::path::Path, params: Value, allow_spawn: bool) -> Answer {
    let unreadable = || Answer {
        text: super::outbox::Refusal::Unreadable.to_string(),
        error: true,
    };
    let no_such_tool = || Answer {
        text: "edualc has no such tool.".to_owned(),
        error: true,
    };
    let Ok(call) = serde_json::from_value::<mcp::CallParams>(params) else {
        return no_such_tool();
    };
    let request = match call.name {
        mcp::CalledTool::SendMessage => {
            match serde_json::from_value::<SendMessageInput>(call.arguments) {
                Ok(SendMessageInput { to, message }) => Request::Send { to, message },
                Err(_) => return unreadable(),
            }
        }
        mcp::CalledTool::ListSessions => Request::List,
        mcp::CalledTool::StartSession => {
            if !allow_spawn {
                return Answer {
                    text: "Sessions started by another session cannot start further sessions."
                        .to_owned(),
                    error: true,
                };
            }
            match serde_json::from_value::<StartSessionInput>(call.arguments) {
                Ok(StartSessionInput {
                    backend,
                    cwd,
                    model,
                    prompt,
                }) => Request::StartSession {
                    backend,
                    cwd,
                    model,
                    prompt,
                },
                Err(_) => {
                    let backends = Backend::ALL
                        .iter()
                        .map(|&backend| <&'static str>::from(backend))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Answer {
                        text: format!(
                            "start_session takes `backend` (one of {backends}), and optional \
                             `cwd`, `model` and `prompt`."
                        ),
                        error: true,
                    };
                }
            }
        }
        mcp::CalledTool::Other => return no_such_tool(),
    };
    asked(socket, &request).unwrap_or_else(|error| Answer {
        text: format!("edualc couldn't be reached: {error}"),
        error: true,
    })
}

/// Returns the protocol version the agent asked for, else the tool's own.
fn protocol_version(params: Value) -> String {
    match serde_json::from_value::<Option<mcp::InitializeParams>>(params) {
        Ok(Some(mcp::InitializeParams {
            protocol_version: Some(version),
        })) => version,
        Ok(
            Some(mcp::InitializeParams {
                protocol_version: None,
            })
            | None,
        ) => PROTOCOL_VERSION.to_owned(),
        Err(error) => {
            tracing::warn!(%error, "an initialize the tool can't read: answered with its own version");
            PROTOCOL_VERSION.to_owned()
        }
    }
}

fn asked(socket: &std::path::Path, request: &Request) -> std::io::Result<Answer> {
    let mut stream = connect(socket)?;
    let line = serde_json::to_string(request)?;
    writeln!(stream, "{line}")?;
    let mut answer = String::new();
    BufReader::new(std::io::Read::take(stream, ANSWER_BYTES)).read_line(&mut answer)?;
    Ok(serde_json::from_str(&answer)?)
}

/// The most the tool reads of the adapter's answer to one call.
const ANSWER_BYTES: u64 = 1024 * 1024;

#[cfg(unix)]
fn connect(socket: &std::path::Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(socket)
}

/// How long the tool waits for the adapter's pipe while each of its instances is taken, which
/// lasts only until the adapter has made the next one.
#[cfg(windows)]
const BUSY: std::time::Duration = std::time::Duration::from_secs(2);
/// How long the tool waits before it tries a busy pipe again.
#[cfg(windows)]
const BUSY_POLL: std::time::Duration = std::time::Duration::from_millis(5);

/// Opens the adapter's pipe, which may learn which process this is but not act as you, and
/// checks that a process of yours made it.
#[cfg(windows)]
fn connect(pipe: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    let deadline = std::time::Instant::now() + BUSY;
    let adapter = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(pipe)
        {
            Ok(adapter) => break adapter,
            Err(error)
                if error.raw_os_error() == i32::try_from(ERROR_PIPE_BUSY).ok()
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(BUSY_POLL);
            }
            Err(error) => return Err(error),
        }
    };
    let server = crate::ipc::server_of(&adapter).map_err(std::io::Error::other)?;
    let user_of = |pid| crate::process::owner(pid).map(|owner| owner.user);
    match (user_of(server), user_of(std::process::id())) {
        (Some(theirs), Some(ours)) if theirs == ours => Ok(adapter),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("the pipe was made by process {server}, not one of yours"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_the_tool_cant_carry_are_errors() {
        let nowhere = std::path::Path::new("/nonexistent/edualc.sock");
        let answer = |params: Value| called(nowhere, params, true);
        let unknown = answer(serde_json::json!({ "name": "delete_everything" }));
        assert!(unknown.error);
        assert_eq!(unknown.text, "edualc has no such tool.");
        let unaddressed = answer(serde_json::json!({
            "name": "send_message",
            "arguments": { "message": "hi" },
        }));
        assert!(unaddressed.error);
        assert_eq!(
            unaddressed.text,
            super::super::outbox::Refusal::Unreadable.to_string()
        );
        let bad_spawn = answer(serde_json::json!({
            "name": "start_session",
            "arguments": { "backend": "unknown" },
        }));
        assert!(bad_spawn.error);
        assert!(bad_spawn.text.contains("start_session"));
        let nested_spawn = called(
            nowhere,
            serde_json::json!({
                "name": "start_session",
                "arguments": { "backend": "opencode" },
            }),
            false,
        );
        assert!(nested_spawn.error);
        assert!(nested_spawn.text.contains("cannot start further sessions"));
        assert_eq!(listing(true, &Backend::ALL).tools.len(), 3);
        assert_eq!(listing(false, &Backend::ALL).tools.len(), 2);
    }

    #[test]
    fn start_session_offers_the_programs_installed() {
        let listed = serde_json::to_value(listing(true, &[Backend::Claude, Backend::Opencode]))
            .expect("a listing");
        let backend = listed
            .pointer("/tools/2/inputSchema/properties/backend")
            .expect("backend schema");
        assert_eq!(
            backend.get("enum"),
            Some(&serde_json::json!(["claude", "opencode"]))
        );
        assert_eq!(
            backend.get("description"),
            Some(&serde_json::json!(
                "The program to run, one of those installed: claude, opencode."
            ))
        );
    }

    #[test]
    fn requests_and_answers_read_back() {
        let request = Request::Send {
            to: "calm-heron".to_owned(),
            message: "hi".to_owned(),
        };
        let line = serde_json::to_string(&request).expect("a line");
        assert_eq!(line, r#"{"call":"send","to":"calm-heron","message":"hi"}"#);
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"call":"list"}"#).expect("a list"),
            Request::List
        );
        let start = Request::StartSession {
            backend: Backend::Opencode,
            cwd: Some(PathBuf::from("/work")),
            model: Some("opencode/big-pickle".to_owned()),
            prompt: Some("hello".to_owned()),
        };
        let start_line = serde_json::to_string(&start).expect("a start line");
        assert_eq!(
            serde_json::from_str::<Request>(&start_line).expect("reads back"),
            start
        );
        assert!(
            serde_json::from_str::<Request>(r#"{"call":"send","to":"a","message":"b","from":"c"}"#)
                .is_err()
        );
    }
}
