//! Usage asked of each program, so the usage panel works without a session of it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

use crate::claude;
use crate::external::wire::{
    AssistantError, ControlRequest, ControlResponse, Input, Message, RateLimitReport, UsageReport,
};
use crate::ids::RequestId;
use crate::ipc::{CantRunBecause, ProgramFound, ProviderUsage};
use crate::provider::Backend;

/// How long a standalone `claude` usage probe gets to answer.
const CLAUDE_USAGE_WAIT: Duration = Duration::from_secs(15);

/// Lists the programs on PATH, or named by `CLAUDE_BIN`, that edualcd can run here.
pub(crate) fn available_backends() -> Vec<Backend> {
    Backend::ALL
        .into_iter()
        .filter(|&backend| is_available(backend))
        .collect()
}

pub(crate) fn is_available(backend: Backend) -> bool {
    matches!(found(backend), ProgramFound::At(_))
}

/// Returns what edualcd finds of `backend`'s program, and whether it can run it here.
pub(crate) fn found(backend: Backend) -> ProgramFound {
    found_at(backend, program_path(backend))
}

fn found_at(backend: Backend, path: Option<PathBuf>) -> ProgramFound {
    match (path, cant_run(backend)) {
        (None, _) => ProgramFound::NotOnPath,
        (Some(path), None) => ProgramFound::At(path),
        (Some(path), Some(why)) => ProgramFound::CantRun { path, why },
    }
}

/// Returns why edualcd can't run `backend` on this system, if it can't.
#[cfg(windows)]
fn cant_run(backend: Backend) -> Option<CantRunBecause> {
    backend
        .is_acp()
        .then_some(CantRunBecause::AcpNeedsUnixSockets)
}

#[cfg(unix)]
fn cant_run(_backend: Backend) -> Option<CantRunBecause> {
    None
}

/// Returns where `backend`'s program is: on PATH, or named by `CLAUDE_BIN`.
fn program_path(backend: Backend) -> Option<PathBuf> {
    match backend {
        Backend::Claude => find_executable(&claude::program()),
        Backend::Agy => find_executable(OsStr::new("agy")),
        Backend::Opencode => find_executable(OsStr::new("opencode")),
    }
}

fn find_executable(program: &OsStr) -> Option<PathBuf> {
    let as_path = Path::new(program);
    if as_path.components().count() > 1 {
        return as_path.is_file().then(|| as_path.to_path_buf());
    }
    crate::on_path::find(program)
}

fn working_dir(cwd: Option<PathBuf>) -> PathBuf {
    cwd.filter(|dir| dir.is_dir())
        .or_else(dirs::home_dir)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Queries `backend` for its current usage / plan limits.
pub(crate) async fn query(backend: Backend, cwd: Option<PathBuf>) -> ProviderUsage {
    if !is_available(backend) {
        return ProviderUsage::Unavailable;
    }
    let dir = working_dir(cwd);
    match backend {
        Backend::Claude => query_claude(dir).await,
        Backend::Agy => query_agy(dir).await,
        Backend::Opencode => ProviderUsage::noted("opencode doesn't report usage or plan limits."),
    }
}

async fn query_agy(cwd: PathBuf) -> ProviderUsage {
    match crate::acp::agy_quotas(cwd).await {
        Ok(quotas) => {
            let limits = crate::acp::translate::plan_limits(&quotas, None);
            ProviderUsage::reported(UsageReport {
                rate_limits: RateLimitReport { limits },
                ..UsageReport::default()
            })
        }
        Err(error) => ProviderUsage::noted(format!("agy couldn't say its plan's quotas: {error}")),
    }
}

async fn query_claude(cwd: PathBuf) -> ProviderUsage {
    let Some(program) = find_executable(&claude::program()) else {
        return ProviderUsage::Unavailable;
    };
    let mut command = crate::spawn::command(program);
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--setting-sources=user",
        "--strict-mcp-config",
    ]);
    for name in crate::spawn::INHERITED_SESSION {
        command.env_remove(name);
    }
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ProviderUsage::noted(format!("Couldn't start Claude Code: {error}"));
        }
    };
    let Some(mut stdin) = child.stdin.take() else {
        return ProviderUsage::noted("Claude Code's input wasn't piped.");
    };
    let Some(stdout) = child.stdout.take() else {
        return ProviderUsage::noted("Claude Code's output wasn't piped.");
    };

    let init = Input::ControlRequest {
        request_id: RequestId::local(crate::ids::RequestKind::UsageInit, 0),
        request: ControlRequest::Initialize {
            per_task_stop_affordance: false,
        },
    };
    let usage_id = RequestId::local(crate::ids::RequestKind::UsageQuery, 0);
    let usage_req = Input::ControlRequest {
        request_id: usage_id.clone(),
        request: ControlRequest::GetUsage,
    };
    let payload = match (
        serde_json::to_string(&init),
        serde_json::to_string(&usage_req),
    ) {
        (Ok(init_line), Ok(usage_line)) => format!("{init_line}\n{usage_line}\n"),
        (Err(error), _) | (_, Err(error)) => {
            return ProviderUsage::noted(format!("Couldn't encode usage request: {error}"));
        }
    };
    if let Err(error) = stdin.write_all(payload.as_bytes()).await {
        return ProviderUsage::noted(format!("Couldn't ask Claude Code: {error}"));
    }
    if let Err(error) = stdin.flush().await {
        tracing::debug!(%error, "flushing claude usage probe failed");
    }

    let outcome = tokio::time::timeout(CLAUDE_USAGE_WAIT, async {
        let mut lines = BufReader::new(stdout).lines();
        let mut auth_failed = false;
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(message) = serde_json::from_str::<Message>(&line) else {
                continue;
            };
            match message {
                Message::Assistant {
                    error: Some(AssistantError::AuthenticationFailed),
                    ..
                } => auth_failed = true,
                Message::ControlResponse {
                    response:
                        ControlResponse::Success {
                            request_id,
                            response,
                        },
                } if request_id == usage_id => {
                    return match serde_json::from_value::<UsageReport>(response) {
                        Ok(report) => ProviderUsage::reported(report),
                        Err(error) => ProviderUsage::noted(format!(
                            "Couldn't read Claude Code's usage: {error}"
                        )),
                    };
                }
                Message::ControlResponse {
                    response: ControlResponse::Error { request_id, error },
                } if request_id == usage_id => {
                    return ProviderUsage::noted(error);
                }
                Message::StreamEvent { .. }
                | Message::Assistant { .. }
                | Message::User(_)
                | Message::System(_)
                | Message::Result(_)
                | Message::RateLimitEvent { .. }
                | Message::ControlRequest { .. }
                | Message::ControlResponse { .. }
                | Message::ControlCancelRequest { .. }
                | Message::CommandLifecycle { .. }
                | Message::Other => {}
            }
        }
        let note = if auth_failed {
            "Claude Code isn't signed in. Run `claude auth login` in a terminal."
        } else {
            "Claude Code ended before reporting usage."
        };
        ProviderUsage::noted(note)
    })
    .await;

    drop(stdin);
    if let Err(error) = child.start_kill() {
        tracing::debug!(%error, "claude usage probe already ended");
    }
    if let Err(error) = child.wait().await {
        tracing::debug!(%error, "waiting for claude usage probe failed");
    }

    outcome
        .unwrap_or_else(|_elapsed| ProviderUsage::noted("Claude Code didn't report usage in time."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `spawn` refuses agy and opencode on Windows (`Error::AcpNotHere`): they are found, but
    /// not offered.
    #[test]
    fn a_program_edualcd_cant_start_here_is_found_but_not_offered() {
        let path = || Some(PathBuf::from("/bin/program"));
        assert_eq!(
            found_at(Backend::Claude, path()),
            ProgramFound::At(PathBuf::from("/bin/program"))
        );
        assert_eq!(found_at(Backend::Agy, None), ProgramFound::NotOnPath);
        for backend in [Backend::Agy, Backend::Opencode] {
            let found = found_at(backend, path());
            #[cfg(windows)]
            assert!(matches!(found, ProgramFound::CantRun { .. }), "{found:?}");
            #[cfg(unix)]
            assert!(matches!(found, ProgramFound::At(_)), "{found:?}");
        }
    }
}
