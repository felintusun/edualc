//! What a window attaching later is told again, and what a session waits on you for.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use crate::agent;
use crate::call::{self, AcpOption, AcpOptionKind};
use crate::edualc_tool::EdualcTool;
use crate::external::wire::{
    self, DENIED_STOP, IncomingRequest, PermissionResult, PermissionUpdate, Reply, TaskId,
    ToolInput, ToolName,
};
use crate::ids::RequestId;
use crate::ipc::{ApprovalDecision, HostedState, PendingApproval};
use crate::present::{pending_approval_for_acp, pending_approval_for_control};
use crate::provider::Backend;
use crate::tools;

use super::MAX_PENDING;

/// What the daemon needs to answer a pending approval directly from another window.
#[derive(Debug, PartialEq)]
pub(super) enum PendingAnswer {
    Control {
        request_id: RequestId,
        tool_name: ToolName,
        input: serde_json::Value,
        always_rule: Option<serde_json::Value>,
    },
    Acp {
        request_id: RequestId,
        options: Vec<AcpOption>,
    },
}

impl Eq for PendingAnswer {}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Asked {
    pub(super) summary: String,
    pub(super) line: String,
    pub(super) since: SystemTime,
    pub(super) approval: Option<PendingApproval>,
    pub(super) answer: Option<PendingAnswer>,
}

/// What a window attaching is told again (sans-io): how many turns are under way, the
/// process's latest `init` (its session, model and mode), what runs in the background, then the
/// permission requests it asked and nothing answered yet. Stored as serialized [`agent::Event`]
/// lines ready to send over IPC.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Pending {
    pub(super) init: Option<String>,
    /// The latest list of background tasks: each one names them all.
    pub(super) tasks: Option<String>,
    /// What was said about each task begun in this turn and not yet ended: a foreground one is
    /// in no list of background tasks.
    pub(super) open_tasks: BTreeMap<TaskId, Vec<String>>,
    /// How far each running task got, as last said; a background one runs on after its turn.
    pub(super) progress: BTreeMap<TaskId, String>,
    pub(super) asked: BTreeMap<String, Asked>,
    /// Turns under way, counted as the window counts them, for one that attaches meanwhile.
    pub(super) turns: crate::turns::Turns,
    /// A turn the session started itself, as for another session's message: no prompt was
    /// written for it, so the model's first words tell it, and its result ends it.
    pub(super) own_turn: bool,
}

impl Pending {
    /// Takes an event the process wrote, with the line it came as, to give windows that attach.
    pub(super) fn saw(
        &mut self,
        event: &agent::Event,
        wire_line: &str,
        cwd: &Path,
        backend: Backend,
    ) {
        match event {
            agent::Event::System(wire::System::Init { .. }) => {
                self.init = Some(wire_line.to_owned());
            }
            agent::Event::System(wire::System::BackgroundTasksChanged { .. }) => {
                self.tasks = Some(wire_line.to_owned());
            }
            agent::Event::System(wire::System::TaskStarted { task_id, .. }) => {
                if self.open_tasks.len() < MAX_PENDING {
                    self.open_tasks
                        .insert(task_id.clone(), vec![wire_line.to_owned()]);
                }
            }
            agent::Event::System(wire::System::TaskUpdated { task_id, .. }) => {
                if let Some(said) = self.open_tasks.get_mut(task_id)
                    && said.len() < MAX_PENDING
                {
                    said.push(wire_line.to_owned());
                }
            }
            agent::Event::System(wire::System::TaskNotification { task_id }) => {
                self.open_tasks.remove(task_id);
                self.progress.remove(task_id);
            }
            agent::Event::System(wire::System::TaskProgress { task_id, .. }) => {
                if self.progress.len() < MAX_PENDING || self.progress.contains_key(task_id) {
                    self.progress.insert(task_id.clone(), wire_line.to_owned());
                }
            }
            agent::Event::ControlRequest {
                request_id,
                request,
            } if self.asked.len() < MAX_PENDING => {
                let approval = pending_approval_for_control(request_id, request, cwd, backend);
                let answer = if approval.is_some()
                    && let IncomingRequest::CanUseTool {
                        tool_name,
                        input,
                        permission_suggestions,
                        suppress_always_allow_rule,
                        ..
                    } = request
                {
                    let always_rule = (!*suppress_always_allow_rule)
                        .then(|| permission_suggestions.first().cloned())
                        .flatten();
                    Some(PendingAnswer::Control {
                        request_id: request_id.clone(),
                        tool_name: tool_name.clone(),
                        input: input.clone(),
                        always_rule,
                    })
                } else {
                    None
                };
                let asked = Asked {
                    summary: request_summary(request, cwd),
                    since: SystemTime::now(),
                    line: wire_line.to_owned(),
                    approval,
                    answer,
                };
                self.asked.insert(request_id.to_string(), asked);
            }
            agent::Event::PermissionAsked {
                request_id,
                call,
                options,
                ..
            } if self.asked.len() < MAX_PENDING => {
                let approval = Some(pending_approval_for_acp(
                    request_id, call, options, cwd, backend,
                ));
                let asked = Asked {
                    summary: acp_request_summary(call, cwd),
                    since: SystemTime::now(),
                    line: wire_line.to_owned(),
                    approval,
                    answer: Some(PendingAnswer::Acp {
                        request_id: request_id.clone(),
                        options: options.clone(),
                    }),
                };
                self.asked.insert(request_id.to_string(), asked);
            }
            agent::Event::RequestCancelled { request_id }
            | agent::Event::RequestResolved { request_id, .. } => {
                self.asked.remove(&request_id.to_string());
            }
            agent::Event::Result(_) => {
                self.turns.result();
                self.own_turn = false;
                // No foreground task outlives its turn, and the list names those that run on.
                self.open_tasks.clear();
            }
            agent::Event::Assistant { .. }
            | agent::Event::Stream { .. }
            | agent::Event::AgentMessageChunk { .. }
            | agent::Event::AgentThoughtChunk { .. }
            | agent::Event::ToolCall { .. }
                if !self.turns.under_way() =>
            {
                self.own_turn = true;
            }
            agent::Event::Stream { .. }
            | agent::Event::Assistant { .. }
            | agent::Event::AgentMessageChunk { .. }
            | agent::Event::AgentThoughtChunk { .. }
            | agent::Event::ToolCall { .. }
            | agent::Event::User(_)
            | agent::Event::System(_)
            | agent::Event::RateLimits(_)
            | agent::Event::ControlRequest { .. }
            | agent::Event::PermissionAsked { .. }
            | agent::Event::ControlAnswered(_) => {}
            agent::Event::CommandLifecycle { prompt, state } => self.turns.told(*prompt, *state),
        }
    }

    /// Takes a command the window sent to the session.
    pub(super) fn sent(&mut self, command: &agent::Command) {
        match command {
            agent::Command::ControlResponse { .. } | agent::Command::Choose { .. } => {
                if let Some(id) = command.answered_request_id() {
                    self.asked.remove(&id.to_string());
                }
            }
            agent::Command::Prompt { id, .. } => self.turns.sent(*id),
            agent::Command::Shell { .. } | agent::Command::ControlRequest { .. } => {}
        }
    }

    /// Builds the agent command answering `request_id` with `decision` if it is still waiting,
    /// returning `(command, allowed)`. A stale or duplicate answer returns `None`.
    pub(super) fn build_answer(
        &self,
        request_id: &RequestId,
        decision: ApprovalDecision,
    ) -> Option<(agent::Command, bool)> {
        let asked = self.asked.get(&request_id.to_string())?;
        let answer = asked.answer.as_ref()?;
        match answer {
            PendingAnswer::Control {
                request_id,
                tool_name,
                input,
                always_rule,
            } => {
                let (response, allowed) = match decision {
                    ApprovalDecision::AllowOnce => (
                        PermissionResult::Allow {
                            updated_input: ToolInput::AsAsked(input.clone()),
                            updated_permissions: Vec::new(),
                        },
                        true,
                    ),
                    ApprovalDecision::AllowAlways => (
                        PermissionResult::Allow {
                            updated_input: ToolInput::AsAsked(input.clone()),
                            updated_permissions: always_rule
                                .clone()
                                .map(PermissionUpdate::Offered)
                                .into_iter()
                                .collect(),
                        },
                        true,
                    ),
                    ApprovalDecision::Reject => {
                        let incoming = *tool_name == ToolName::Edualc(EdualcTool::IncomingMessage);
                        let (message, interrupt) = if incoming {
                            ("The user turned the message down.".to_owned(), false)
                        } else {
                            (DENIED_STOP.to_owned(), true)
                        };
                        (PermissionResult::Deny { message, interrupt }, false)
                    }
                };
                Some((
                    agent::Command::ControlResponse {
                        response: Reply::Success {
                            request_id: request_id.clone(),
                            response,
                        },
                    },
                    allowed,
                ))
            }
            PendingAnswer::Acp {
                request_id,
                options,
            } => {
                let (kinds, allowed): (&[AcpOptionKind], bool) = match decision {
                    ApprovalDecision::AllowOnce => (
                        &[AcpOptionKind::AllowOnce, AcpOptionKind::AllowAlways],
                        true,
                    ),
                    ApprovalDecision::AllowAlways => (
                        &[AcpOptionKind::AllowAlways, AcpOptionKind::AllowOnce],
                        true,
                    ),
                    ApprovalDecision::Reject => (
                        &[AcpOptionKind::RejectOnce, AcpOptionKind::RejectAlways],
                        false,
                    ),
                };
                let command = match call::first_of(options, kinds) {
                    Some(option) => agent::Command::Choose {
                        request_id: request_id.clone(),
                        option: option.id.clone(),
                    },
                    None => agent::Command::ControlResponse {
                        response: Reply::Error {
                            request_id: request_id.clone(),
                            error: "the agent offered no such choice".to_owned(),
                        },
                    },
                };
                Some((command, allowed))
            }
        }
    }

    /// Returns what the session does now; a question's summary was made when it was asked.
    pub(super) fn state(&self) -> HostedState {
        if let Some(asked) = self.asked.values().min_by_key(|asked| asked.since) {
            HostedState::Waiting {
                question: asked.summary.clone(),
                since: asked.since,
                approval: asked.approval.clone(),
            }
        } else if self.in_turn() {
            HostedState::Busy
        } else {
            HostedState::Idle
        }
    }

    /// Returns whether a turn is under way, started by a prompt or by the session itself.
    pub(super) fn in_turn(&self) -> bool {
        self.turns.under_way() || self.own_turn
    }

    pub(super) fn lines(&self) -> impl Iterator<Item = &String> {
        self.init
            .iter()
            .chain(self.tasks.iter())
            .chain(self.open_tasks.values().flatten())
            .chain(self.progress.values())
            .chain(self.asked.values().map(|asked| &asked.line))
    }
}

pub(super) fn request_summary(request: &IncomingRequest, cwd: &Path) -> String {
    let IncomingRequest::CanUseTool {
        tool_name,
        input,
        description,
        ..
    } = request
    else {
        return "Waiting for you".to_owned();
    };
    let view = tools::describe(tool_name, input, cwd, tools::Depth::Headline);
    let summary = match tool_name {
        wire::ToolName::AskUserQuestion => {
            if view.summary.trim().is_empty() {
                "Question for you".to_owned()
            } else {
                view.summary
            }
        }
        wire::ToolName::ExitPlanMode => "Plan ready for review".to_owned(),
        wire::ToolName::Bash
        | wire::ToolName::BashOutput
        | wire::ToolName::KillShell
        | wire::ToolName::Monitor
        | wire::ToolName::Read
        | wire::ToolName::Write
        | wire::ToolName::Edit
        | wire::ToolName::MultiEdit
        | wire::ToolName::NotebookRead
        | wire::ToolName::NotebookEdit
        | wire::ToolName::Glob
        | wire::ToolName::Grep
        | wire::ToolName::Ls
        | wire::ToolName::WebFetch
        | wire::ToolName::WebSearch
        | wire::ToolName::Task
        | wire::ToolName::Agent
        | wire::ToolName::TodoWrite
        | wire::ToolName::Skill
        | wire::ToolName::SendMessage
        | wire::ToolName::Edualc(_)
        | wire::ToolName::Other(_) => {
            if !description.trim().is_empty() {
                description.clone()
            } else if !view.summary.trim().is_empty() {
                format!("{}: {}", view.title, view.summary)
            } else {
                view.title
            }
        }
    };
    let first = summary.lines().next().unwrap_or(&summary).trim();
    if first.is_empty() {
        "Waiting for you".to_owned()
    } else {
        tools::truncate_chars(first, 120)
    }
}

/// Says what an ACP agent asks about, as its call's card does.
pub(super) fn acp_request_summary(call: &crate::call::AcpCall, cwd: &Path) -> String {
    let view = tools::describe_acp(call, cwd, tools::Depth::Headline);
    let summary = if view.summary.trim().is_empty() {
        view.title
    } else {
        format!("{}: {}", view.title, view.summary)
    };
    let first = summary.lines().next().unwrap_or(&summary).trim();
    tools::truncate_chars(first, 120)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::call::{AcpCall, AcpOption};
    use crate::ids::ToolUseId;
    use crate::provider::Backend;

    #[test]
    fn edit_permission_builds_diff_approval_and_deduplicates_answers() {
        let mut pending = Pending::default();
        let request_id = RequestId::from("req-edit".to_owned());
        let event = agent::Event::ControlRequest {
            request_id: request_id.clone(),
            request: IncomingRequest::CanUseTool {
                tool_name: ToolName::Edit,
                input: json!({
                    "file_path": "/work/src/lib.rs",
                    "old_string": "let x = 1;",
                    "new_string": "let x = 2;"
                }),
                permission_suggestions: Vec::new(),
                description: String::new(),
                tool_use_id: Some(ToolUseId::from("tu-1".to_owned())),
                suppress_always_allow_rule: false,
            },
        };
        pending.saw(&event, "{}", Path::new("/work"), Backend::Claude);

        let HostedState::Waiting {
            approval: Some(approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with approval");
        };
        assert_eq!(approval.request_id, request_id);
        assert_eq!(
            approval
                .choices
                .iter()
                .map(|c| (c.decision, c.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ApprovalDecision::AllowOnce, "Yes"),
                (ApprovalDecision::Reject, "No"),
            ]
        );
        assert!(!approval.diff.is_empty());

        let (command, allowed) = pending
            .build_answer(&request_id, ApprovalDecision::AllowOnce)
            .expect("first answer");
        assert!(allowed);
        pending.sent(&command);

        // Once sent, the request is no longer waiting and a second answer is ignored.
        assert!(
            pending
                .build_answer(&request_id, ApprovalDecision::Reject)
                .is_none()
        );
        assert_eq!(pending.state(), HostedState::Idle);
    }

    #[test]
    fn plan_and_question_requests_leave_inline_approval_empty() {
        let mut pending = Pending::default();
        let request_id = RequestId::from("req-plan".to_owned());
        let event = agent::Event::ControlRequest {
            request_id: request_id.clone(),
            request: IncomingRequest::CanUseTool {
                tool_name: ToolName::ExitPlanMode,
                input: json!({ "plan": "1. Do the thing" }),
                permission_suggestions: Vec::new(),
                description: String::new(),
                tool_use_id: Some(ToolUseId::from("tu-2".to_owned())),
                suppress_always_allow_rule: false,
            },
        };
        pending.saw(&event, "{}", Path::new("/work"), Backend::Claude);

        let HostedState::Waiting { approval, .. } = pending.state() else {
            panic!("expected waiting state");
        };
        assert!(approval.is_none());
        assert!(
            pending
                .build_answer(&request_id, ApprovalDecision::AllowOnce)
                .is_none()
        );
    }

    #[test]
    fn acp_permission_maps_decision_to_choose_option() {
        let mut pending = Pending::default();
        let request_id = RequestId::from("req-acp".to_owned());
        let event = agent::Event::PermissionAsked {
            request_id: request_id.clone(),
            tool_use_id: ToolUseId::from("acp-1".to_owned()),
            call: AcpCall {
                title: "cargo test".to_owned(),
                kind: Some(crate::call::AcpKind::Execute),
                input: Some(json!({ "command": "cargo test" })),
                locations: Vec::new(),
                diffs: Vec::new(),
                status: crate::call::AcpStatus::Pending,
                output: None,
            },
            options: vec![
                AcpOption {
                    id: "once".to_owned().into(),
                    name: "Allow once".to_owned(),
                    kind: AcpOptionKind::AllowOnce,
                },
                AcpOption {
                    id: "always".to_owned().into(),
                    name: "Always allow".to_owned(),
                    kind: AcpOptionKind::AllowAlways,
                },
                AcpOption {
                    id: "reject".to_owned().into(),
                    name: "Reject".to_owned(),
                    kind: AcpOptionKind::RejectOnce,
                },
            ],
        };
        pending.saw(&event, "{}", Path::new("/work"), Backend::Opencode);

        let HostedState::Waiting {
            approval: Some(approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with ACP approval");
        };
        assert_eq!(
            approval
                .choices
                .iter()
                .map(|c| (c.decision, c.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ApprovalDecision::AllowOnce, "Allow once"),
                (ApprovalDecision::AllowAlways, "Always allow"),
                (ApprovalDecision::Reject, "Reject"),
            ]
        );

        let (command, allowed) = pending
            .build_answer(&request_id, ApprovalDecision::Reject)
            .expect("reject answer");
        assert!(!allowed);
        assert!(matches!(
            command,
            agent::Command::Choose { ref option, .. } if option.as_str() == "reject"
        ));
    }
}
