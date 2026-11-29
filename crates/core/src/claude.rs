//! Claude Code's stream-json made into [`crate::agent`] events, and commands into stream-json.

use crate::agent;
use crate::external::wire::{ControlPeek, Input, Message, PeekedKind};
use crate::ids::RequestId;

/// Returns the `claude` to run: `$CLAUDE_BIN` as the daemon was started with, or the one on
/// `PATH`.
#[cfg(not(windows))]
pub fn program() -> std::ffi::OsString {
    std::env::var_os("CLAUDE_BIN").unwrap_or_else(|| "claude".into())
}

/// Returns the `claude` to run: `$CLAUDE_BIN` as the daemon was started with, else the first
/// `claude.exe` or `claude.cmd` on `PATH`. Windows runs a program by its name only with `.exe`,
/// and npm installs Claude Code as `claude.cmd`, which starts the `claude.exe` in its package:
/// that one is run, so that ending it ends Claude Code and not only the shell around it.
#[cfg(windows)]
pub fn program() -> std::ffi::OsString {
    if let Some(named) = std::env::var_os("CLAUDE_BIN") {
        return named;
    }
    let found = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path).find_map(|folder| on_windows::claude_in(&folder))
    });
    found.map_or_else(|| "claude".into(), std::path::PathBuf::into_os_string)
}

#[cfg(windows)]
mod on_windows {
    use std::path::{Path, PathBuf};

    /// Where npm's `claude.cmd` finds `claude.exe`, from the folder it is in, as Claude Code
    /// 2.1.329's package lays it out.
    const NPM_PACKAGE_PROGRAM: &str = r"node_modules\@anthropic-ai\claude-code\bin\claude.exe";

    /// Returns the `claude` in `folder`: its `claude.exe`, or the program npm's `claude.cmd`
    /// there starts, or that `claude.cmd` itself if its package is laid out otherwise.
    pub(super) fn claude_in(folder: &Path) -> Option<PathBuf> {
        let program = folder.join("claude.exe");
        if program.is_file() {
            return Some(program);
        }
        let shim = folder.join("claude.cmd");
        if !shim.is_file() {
            return None;
        }
        let packaged = folder.join(NPM_PACKAGE_PROGRAM);
        Some(if packaged.is_file() { packaged } else { shim })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn npms_shim_is_seen_through_to_its_program() {
            let folder = std::env::temp_dir().join(format!("edualc-claude-{}", std::process::id()));
            let packaged = folder.join(NPM_PACKAGE_PROGRAM);
            std::fs::create_dir_all(packaged.parent().expect("a folder")).expect("a package");
            assert_eq!(claude_in(&folder), None, "nothing there yet");
            std::fs::write(folder.join("claude.cmd"), "@ECHO off").expect("a shim");
            assert_eq!(claude_in(&folder), Some(folder.join("claude.cmd")));
            std::fs::write(&packaged, "").expect("its program");
            assert_eq!(claude_in(&folder), Some(packaged));
            std::fs::write(folder.join("claude.exe"), "").expect("a program");
            assert_eq!(claude_in(&folder), Some(folder.join("claude.exe")));
            std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
        }
    }
}

/// Converts a parsed Claude `stream-json` message into a provider-neutral agent event, returning
/// `None` for unknown future message types (`Message::Other`).
pub fn from_message(message: Message) -> Option<agent::Event> {
    Some(match message {
        Message::StreamEvent {
            event,
            parent_tool_use_id,
        } => agent::Event::Stream {
            event,
            parent_tool_use_id,
        },
        Message::Assistant {
            message,
            parent_tool_use_id,
            error,
        } => agent::Event::Assistant {
            message,
            parent_tool_use_id,
            error,
        },
        Message::User(line) => agent::Event::User(line),
        Message::System(system) => agent::Event::System(system),
        Message::Result(result) => agent::Event::Result(result),
        Message::RateLimitEvent { rate_limit_info } => agent::Event::RateLimits(rate_limit_info),
        Message::ControlRequest {
            request_id,
            request,
        } => agent::Event::ControlRequest {
            request_id,
            request,
        },
        Message::ControlResponse { response } => agent::Event::ControlAnswered(response),
        Message::ControlCancelRequest { request_id } => {
            agent::Event::RequestCancelled { request_id }
        }
        Message::CommandLifecycle {
            command_uuid: Some(prompt),
            state,
        } => agent::Event::CommandLifecycle { prompt, state },
        Message::CommandLifecycle {
            command_uuid: None, ..
        }
        | Message::Other => return None,
    })
}

/// Converts a provider-neutral [`agent::Command`] into Claude Code's `stream-json` stdin line;
/// `None` for one Claude Code has no input for (a choice an ACP agent offered).
pub fn to_input(command: agent::Command) -> Option<Input> {
    Some(match command {
        agent::Command::Prompt {
            id,
            shell,
            images,
            text,
        } => Input::prompt_with(id, &shell, images, &text),
        agent::Command::Shell { command } => Input::bash_command(&command),
        agent::Command::ControlRequest {
            request_id,
            request,
        } => Input::ControlRequest {
            request_id,
            request,
        },
        agent::Command::ControlResponse { response } => Input::ControlResponse { response },
        agent::Command::Choose { .. }
        | agent::Command::EditQueued { .. }
        | agent::Command::CancelQueued { .. } => return None,
    })
}

/// Parses a single stdout line written by `claude -p --output-format stream-json`.
pub fn output_of_line(line: String) -> agent::Output {
    let error = match serde_json::from_str::<Message>(&line) {
        Ok(message) => {
            return match from_message(message) {
                Some(event) => agent::Output::Event(event),
                None => agent::Output::Log(line),
            };
        }
        Err(error) => error,
    };
    let lost = serde_json::from_str::<ControlPeek>(&line)
        .ok()
        .and_then(|peek| match (peek.kind, peek.request_id) {
            (PeekedKind::Result, _) => Some(agent::Lost::Result),
            (PeekedKind::ControlRequest, Some(request)) => {
                RequestId::try_from(request).ok().map(agent::Lost::Request)
            }
            (PeekedKind::ControlRequest, None)
            | (
                PeekedKind::System
                | PeekedKind::ControlCancelRequest
                | PeekedKind::ControlResponse
                | PeekedKind::User
                | PeekedKind::Assistant
                | PeekedKind::StreamEvent
                | PeekedKind::Other,
                _,
            ) => None,
        });
    match lost {
        Some(lost) => {
            tracing::warn!(%error, ?lost, "a line from claude the window can't read");
            agent::Output::Unreadable {
                lost,
                error: error.to_string(),
            }
        }
        None => {
            tracing::debug!(%error, "a line from claude that isn't a message");
            agent::Output::Log(line)
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn a_result_or_request_the_window_cant_read_is_told_as_lost() {
        let lost = |line: &str| match output_of_line(line.to_owned()) {
            agent::Output::Unreadable { lost, .. } => Some(lost),
            agent::Output::Log(_) => None,
            other @ (agent::Output::Started { .. }
            | agent::Output::Failed(_)
            | agent::Output::Event(_)
            | agent::Output::TurnChanged(_)
            | agent::Output::Waking { .. }
            | agent::Output::Woke { .. }
            | agent::Output::Ended(_)) => panic!("{line} read as {other:?}"),
        };
        assert_eq!(
            lost(r#"{"type":"result","subtype":"success","is_error":"no"}"#),
            Some(agent::Lost::Result)
        );
        assert_eq!(
            lost(
                r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":7}}"#
            ),
            Some(agent::Lost::Request(
                RequestId::try_from("r1".to_owned()).expect("request id")
            ))
        );
        assert_eq!(lost(r#"{"type":"assistant","message":5}"#), None);
        assert_eq!(lost("not JSON at all"), None);
        assert!(matches!(
            output_of_line(
                r#"{"type":"result","subtype":"success","result":"ok","total_cost_usd":null}"#
                    .to_owned()
            ),
            agent::Output::Event(agent::Event::Result(_))
        ));
    }

    #[test]
    fn command_encodes_prompt_and_control_to_stream_json() {
        let id = crate::ids::PromptId::new_random();
        let cmd = agent::Command::Prompt {
            id,
            shell: vec!["<bash-input>ls</bash-input>".to_owned()],
            images: Vec::new(),
            text: "hi".to_owned(),
        };
        let encoded = serde_json::to_string(&to_input(cmd).expect("an input")).expect("encodes");
        assert!(encoded.contains("<bash-input>ls</bash-input>"));
        assert!(encoded.contains("hi"));
        assert!(encoded.contains(&format!(r#""uuid":"{id}""#)), "{encoded}");
    }
}
