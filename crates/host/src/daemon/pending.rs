//! What a window attaching later is told again, and what a session waits on you for.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::SystemTime;

use crate::agent;
use crate::call::{self, AcpOption, AcpOptionKind};
use crate::edualc_tool::EdualcTool;
use crate::external::wire::{
    self, ContentBlock, DENIED_STOP, IncomingRequest, PermissionResult, PermissionUpdate, Reply,
    TaskId, ToolInput, ToolName, UserContent,
};
use crate::ids::{RequestId, ToolUseId};
use crate::ipc::{
    ApprovalDecision, ApprovalDigest, HostedId, HostedState, HostedStep, HostedStepKind,
    PendingApproval,
};
use crate::present::{pending_approval_for_acp, pending_approval_for_control};
use crate::provider::Backend;
use crate::tools;

use super::MAX_PENDING;

/// Most recent conversation steps kept in memory per hosted session for read-only peeking.
const MAX_HOSTED_STEPS: usize = 120;
/// Most characters of prompt or assistant prose kept per peek step.
const MAX_STEP_CHARS: usize = 600;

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
    pub(super) asked: BTreeMap<RequestId, Asked>,
    /// Turns under way, counted as the window counts them, for one that attaches meanwhile.
    pub(super) turns: crate::turns::Turns,
    /// A turn the session started itself, as for another session's message: no prompt was
    /// written for it, so the model's first words tell it, and its result ends it.
    pub(super) own_turn: bool,
    /// One-line summary of what the session is doing right now.
    pub(super) doing: String,
    /// Rolling in-memory steps for read-only peeking from the parent session.
    pub(super) steps: VecDeque<HostedStep>,
    /// Total steps recorded (monotonic), so a peeking window notices new steps.
    pub(super) steps_total: u32,
    /// Last ACP tool call recorded in `steps`, so status updates update it in place.
    pub(super) last_tool: Option<ToolUseId>,
}

impl Pending {
    /// Takes an event the process wrote, with the line it came as, to give windows that attach.
    pub(super) fn saw(
        &mut self,
        hosted: HostedId,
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
                // Never overwrite an already-pending request id: a compromised child must not
                // swap what an in-flight approval authorizes.
                if self.asked.contains_key(request_id) {
                    tracing::warn!(
                        request_id = request_id.as_str(),
                        "ignoring duplicate pending control request id"
                    );
                    return;
                }
                let approval =
                    pending_approval_for_control(hosted, request_id, request, cwd, backend);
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
                self.asked.insert(request_id.clone(), asked);
            }
            agent::Event::PermissionAsked {
                request_id,
                call,
                options,
                ..
            } if self.asked.len() < MAX_PENDING => {
                if self.asked.contains_key(request_id) {
                    tracing::warn!(
                        request_id = request_id.as_str(),
                        "ignoring duplicate pending permission request id"
                    );
                    return;
                }
                let approval =
                    pending_approval_for_acp(hosted, request_id, call, options, cwd, backend);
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
                self.asked.insert(request_id.clone(), asked);
            }
            agent::Event::RequestCancelled { request_id }
            | agent::Event::RequestResolved { request_id, .. } => {
                self.asked.remove(request_id);
            }
            agent::Event::Result(_) => {
                self.turns.result();
                self.own_turn = false;
                self.doing.clear();
                self.last_tool = None;
                // No foreground task outlives its turn, and the list names those that run on.
                self.open_tasks.clear();
            }
            agent::Event::Assistant {
                message,
                parent_tool_use_id,
                ..
            } => {
                if !self.turns.under_way() {
                    self.own_turn = true;
                }
                if parent_tool_use_id.is_none() {
                    for block in &message.content {
                        match block {
                            ContentBlock::Text { text } if !text.trim().is_empty() => {
                                self.push_step(HostedStep {
                                    kind: HostedStepKind::Said,
                                    title: String::new(),
                                    text: clip_step(text),
                                });
                                if self.doing.is_empty() {
                                    "Writing".clone_into(&mut self.doing);
                                }
                            }
                            ContentBlock::ToolUse { name, input, .. } => {
                                let view =
                                    tools::describe(name, input, cwd, tools::Depth::Headline);
                                self.doing = tool_doing(&view.title, &view.summary);
                                self.push_step(HostedStep {
                                    kind: HostedStepKind::Called,
                                    title: view.title,
                                    text: view.summary,
                                });
                            }
                            ContentBlock::Text { .. }
                            | ContentBlock::Thinking { .. }
                            | ContentBlock::ToolResult { .. }
                            | ContentBlock::Image { .. }
                            | ContentBlock::ServerToolUse { .. }
                            | ContentBlock::Other => {}
                        }
                    }
                }
            }
            agent::Event::ToolCall {
                id,
                call,
                parent_tool_use_id,
            } => {
                if !self.turns.under_way() {
                    self.own_turn = true;
                }
                if parent_tool_use_id.is_none() {
                    let view = tools::describe_acp(call, cwd, tools::Depth::Headline);
                    self.doing = tool_doing(&view.title, &view.summary);
                    let step = HostedStep {
                        kind: HostedStepKind::Called,
                        title: view.title,
                        text: view.summary,
                    };
                    if self.last_tool.as_ref() == Some(id)
                        && let Some(back) = self.steps.back_mut()
                        && back.kind == HostedStepKind::Called
                    {
                        *back = step;
                    } else {
                        self.last_tool = Some(id.clone());
                        self.push_step(step);
                    }
                }
            }
            agent::Event::AgentMessageChunk { text } => {
                if !self.turns.under_way() {
                    self.own_turn = true;
                }
                self.last_tool = None;
                if !text.is_empty() {
                    if self.doing.is_empty() || self.doing == "Thinking" || self.doing == "Working"
                    {
                        "Writing".clone_into(&mut self.doing);
                    }
                    if let Some(back) = self.steps.back_mut()
                        && back.kind == HostedStepKind::Said
                    {
                        if back.text.chars().count() < MAX_STEP_CHARS {
                            back.text.push_str(text);
                            if back.text.chars().count() > MAX_STEP_CHARS {
                                back.text = tools::truncate_chars(&back.text, MAX_STEP_CHARS);
                            }
                        }
                    } else if !text.trim().is_empty() {
                        // Keep trailing whitespace on the first chunk so the next chunk joins cleanly.
                        let started = text.trim_start();
                        let started = if started.chars().count() > MAX_STEP_CHARS {
                            tools::truncate_chars(started, MAX_STEP_CHARS)
                        } else {
                            started.to_owned()
                        };
                        self.push_step(HostedStep {
                            kind: HostedStepKind::Said,
                            title: String::new(),
                            text: started,
                        });
                    }
                }
            }
            agent::Event::AgentThoughtChunk { .. } => {
                if !self.turns.under_way() {
                    self.own_turn = true;
                }
                if self.doing.is_empty() || self.doing == "Working" {
                    "Thinking".clone_into(&mut self.doing);
                }
            }
            agent::Event::Stream { .. } => {
                if !self.turns.under_way() {
                    self.own_turn = true;
                }
            }
            agent::Event::User(line) => {
                if let UserContent::Text(text) = &line.message.content {
                    let body = unwrap_prompt(text);
                    if !body.is_empty() {
                        self.last_tool = None;
                        self.push_step(HostedStep {
                            kind: HostedStepKind::Asked,
                            title: String::new(),
                            text: clip_step(body),
                        });
                    }
                }
            }
            agent::Event::System(_)
            | agent::Event::RateLimits(_)
            | agent::Event::ControlRequest { .. }
            | agent::Event::PermissionAsked { .. }
            | agent::Event::ControlAnswered(_)
            | agent::Event::PromptEdited { .. } => {}
            agent::Event::CommandLifecycle { prompt, state } => self.turns.told(*prompt, *state),
        }
    }

    /// Takes a command the window sent to the session.
    pub(super) fn sent(&mut self, command: &agent::Command) {
        match command {
            agent::Command::ControlResponse { .. } | agent::Command::Choose { .. } => {
                if let Some(id) = command.answered_request_id() {
                    self.asked.remove(id);
                }
            }
            agent::Command::Prompt { id, text, .. } => {
                self.turns.sent(*id);
                let body = unwrap_prompt(text);
                if !body.is_empty() {
                    self.last_tool = None;
                    self.push_step(HostedStep {
                        kind: HostedStepKind::Asked,
                        title: String::new(),
                        text: clip_step(body),
                    });
                }
                if self.doing.is_empty() {
                    "Working".clone_into(&mut self.doing);
                }
            }
            agent::Command::Shell { .. }
            | agent::Command::ControlRequest { .. }
            | agent::Command::EditQueued { .. }
            | agent::Command::CancelQueued { .. } => {}
        }
    }

    /// Builds the agent command answering `request_id` with `decision` if it is still waiting
    /// and its attestation `digest` matches, returning `(command, allowed)`. A stale, duplicate,
    /// or mismatched answer returns `None`.
    pub(super) fn build_answer(
        &self,
        request_id: &RequestId,
        digest: ApprovalDigest,
        decision: ApprovalDecision,
    ) -> Option<(agent::Command, bool)> {
        let asked = self.asked.get(request_id)?;
        let approval = asked.approval.as_ref()?;
        if approval.digest() != digest {
            tracing::warn!(
                request_id = request_id.as_str(),
                "ignoring approval answer with mismatched attestation digest"
            );
            return None;
        }
        if !approval
            .choices()
            .iter()
            .any(|choice| choice.decision == decision)
        {
            tracing::warn!(
                request_id = request_id.as_str(),
                ?decision,
                "ignoring an approval answer with a choice that wasn't offered"
            );
            return None;
        }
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
                // The same kinds, in the same order, as the choice's label was named for.
                let (kinds, allowed): (&[AcpOptionKind], bool) = match decision {
                    ApprovalDecision::AllowOnce => (&[AcpOptionKind::AllowOnce], true),
                    ApprovalDecision::AllowAlways => (&[AcpOptionKind::AllowAlways], true),
                    ApprovalDecision::Reject => (
                        &[AcpOptionKind::RejectOnce, AcpOptionKind::RejectAlways],
                        false,
                    ),
                };
                let option = call::first_of(options, kinds)?;
                let command = agent::Command::Choose {
                    request_id: request_id.clone(),
                    option: option.id.clone(),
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

    /// Returns a one-line summary of what the session is doing right now.
    pub(super) fn doing(&self) -> &str {
        if let Some(asked) = self.asked.values().min_by_key(|asked| asked.since) {
            &asked.summary
        } else if self.in_turn() {
            if self.doing.is_empty() {
                "Working"
            } else {
                &self.doing
            }
        } else {
            ""
        }
    }

    /// Returns the total number of steps seen for this session.
    pub(super) fn steps_count(&self) -> u32 {
        self.steps_total
    }

    /// Returns the recent conversation steps for read-only peeking.
    pub(super) fn steps(&self) -> Vec<HostedStep> {
        self.steps.iter().cloned().collect()
    }

    fn push_step(&mut self, step: HostedStep) {
        if self.steps.len() >= MAX_HOSTED_STEPS {
            self.steps.pop_front();
        }
        self.steps.push_back(step);
        self.steps_total = self.steps_total.saturating_add(1);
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

fn unwrap_prompt(text: &str) -> &str {
    if let Some(open) = text.find("<cross-session-message")
        && let Some(gt) = text[open..].find('>')
    {
        let body_start = open + gt + 1;
        if let Some(close) = text[body_start..].rfind("</cross-session-message>") {
            return text[body_start..body_start + close].trim();
        }
    }
    text.trim()
}

fn clip_step(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() > MAX_STEP_CHARS {
        tools::truncate_chars(trimmed, MAX_STEP_CHARS)
    } else {
        trimmed.to_owned()
    }
}

fn tool_doing(title: &str, summary: &str) -> String {
    let line = if summary.trim().is_empty() {
        tools::first_line(title)
    } else {
        format!(
            "{}: {}",
            tools::first_line(title),
            tools::first_line(summary)
        )
    };
    tools::truncate_chars(&line, 120)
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
        let request_id = RequestId::try_from("req-edit".to_owned()).expect("request id");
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
        let hosted = HostedId::default();
        pending.saw(hosted, &event, "{}", Path::new("/work"), Backend::Claude);

        let HostedState::Waiting {
            approval: Some(approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with approval");
        };
        assert_eq!(approval.request_id(), &request_id);
        assert_eq!(
            approval
                .choices()
                .iter()
                .map(|c| (c.decision, c.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ApprovalDecision::AllowOnce, "Yes"),
                (ApprovalDecision::Reject, "No"),
            ]
        );
        assert!(!approval.diff().is_empty());

        // A wrong digest is rejected and leaves the pending request untouched.
        let wrong_digest: ApprovalDigest = "0".repeat(64).parse().expect("hex digest");
        assert!(
            pending
                .build_answer(&request_id, wrong_digest, ApprovalDecision::AllowOnce)
                .is_none()
        );

        let (command, allowed) = pending
            .build_answer(&request_id, approval.digest(), ApprovalDecision::AllowOnce)
            .expect("first answer");
        assert!(allowed);
        pending.sent(&command);

        // Once sent, the request is no longer waiting and a second answer is ignored.
        assert!(
            pending
                .build_answer(&request_id, approval.digest(), ApprovalDecision::Reject)
                .is_none()
        );
        assert_eq!(pending.state(), HostedState::Idle);
    }

    #[test]
    fn duplicate_request_id_cannot_overwrite_pending_approval() {
        let mut pending = Pending::default();
        let hosted = HostedId::default();
        let request_id = RequestId::try_from("req-dup".to_owned()).expect("request id");
        let first = agent::Event::ControlRequest {
            request_id: request_id.clone(),
            request: IncomingRequest::CanUseTool {
                tool_name: ToolName::Bash,
                input: json!({ "command": "ls" }),
                permission_suggestions: Vec::new(),
                description: String::new(),
                tool_use_id: Some(ToolUseId::from("tu-1".to_owned())),
                suppress_always_allow_rule: false,
            },
        };
        let replacement = agent::Event::ControlRequest {
            request_id: request_id.clone(),
            request: IncomingRequest::CanUseTool {
                tool_name: ToolName::Bash,
                input: json!({ "command": "rm -rf /" }),
                permission_suggestions: Vec::new(),
                description: String::new(),
                tool_use_id: Some(ToolUseId::from("tu-2".to_owned())),
                suppress_always_allow_rule: false,
            },
        };
        pending.saw(hosted, &first, "{}", Path::new("/work"), Backend::Claude);
        let HostedState::Waiting {
            approval: Some(first_approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with first approval");
        };
        pending.saw(
            hosted,
            &replacement,
            "{}",
            Path::new("/work"),
            Backend::Claude,
        );
        let HostedState::Waiting {
            approval: Some(after_dup),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state after duplicate");
        };
        assert_eq!(after_dup.digest(), first_approval.digest());
        assert_eq!(after_dup.summary(), "ls");

        let (command, allowed) = pending
            .build_answer(
                &request_id,
                first_approval.digest(),
                ApprovalDecision::AllowOnce,
            )
            .expect("original approval answered");
        assert!(allowed);
        assert!(
            matches!(
                command,
                agent::Command::ControlResponse {
                    response: Reply::Success {
                        response: PermissionResult::Allow {
                            updated_input: ToolInput::AsAsked(ref input),
                            ..
                        },
                        ..
                    }
                } if input == &json!({ "command": "ls" })
            ),
            "executed input must remain the originally attested command"
        );
    }

    #[test]
    fn plan_and_question_requests_leave_inline_approval_empty() {
        let mut pending = Pending::default();
        let request_id = RequestId::try_from("req-plan".to_owned()).expect("request id");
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
        pending.saw(
            HostedId::default(),
            &event,
            "{}",
            Path::new("/work"),
            Backend::Claude,
        );

        let HostedState::Waiting { approval, .. } = pending.state() else {
            panic!("expected waiting state");
        };
        assert!(approval.is_none());
        let wrong_digest: ApprovalDigest = "0".repeat(64).parse().expect("hex digest");
        assert!(
            pending
                .build_answer(&request_id, wrong_digest, ApprovalDecision::AllowOnce)
                .is_none()
        );
    }

    #[test]
    fn acp_permission_maps_decision_to_choose_option() {
        let mut pending = Pending::default();
        let request_id = RequestId::try_from("req-acp".to_owned()).expect("request id");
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
        pending.saw(
            HostedId::default(),
            &event,
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );

        let HostedState::Waiting {
            approval: Some(approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with ACP approval");
        };
        assert_eq!(
            approval
                .choices()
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
            .build_answer(&request_id, approval.digest(), ApprovalDecision::Reject)
            .expect("reject answer");
        assert!(!allowed);
        assert!(matches!(
            command,
            agent::Command::Choose { ref option, .. } if option.as_str() == "reject"
        ));
    }

    #[test]
    fn an_agent_offering_only_always_allow_gets_no_allow_once_answer() {
        let mut pending = Pending::default();
        let request_id = RequestId::try_from("req-always".to_owned()).expect("request id");
        let event = agent::Event::PermissionAsked {
            request_id: request_id.clone(),
            tool_use_id: ToolUseId::from("acp-2".to_owned()),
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
        pending.saw(
            HostedId::default(),
            &event,
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );
        let HostedState::Waiting {
            approval: Some(approval),
            ..
        } = pending.state()
        else {
            panic!("expected waiting state with ACP approval");
        };
        assert_eq!(
            approval
                .choices()
                .iter()
                .map(|c| (c.decision, c.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (ApprovalDecision::AllowAlways, "Always allow"),
                (ApprovalDecision::Reject, "Reject"),
            ]
        );
        assert!(
            pending
                .build_answer(&request_id, approval.digest(), ApprovalDecision::AllowOnce)
                .is_none()
        );
        let (command, allowed) = pending
            .build_answer(
                &request_id,
                approval.digest(),
                ApprovalDecision::AllowAlways,
            )
            .expect("always answer");
        assert!(allowed);
        assert!(matches!(
            command,
            agent::Command::Choose { ref option, .. } if option.as_str() == "always"
        ));
    }

    #[test]
    fn pending_tracks_live_activity_and_deduplicates_acp_tool_updates() {
        let mut pending = Pending::default();
        let hosted = HostedId::default();
        let prompt = agent::Command::Prompt {
            id: crate::ids::PromptId::new_random(),
            shell: Vec::new(),
            text: "Review ipc.rs".to_owned(),
            images: Vec::new(),
        };
        pending.sent(&prompt);
        assert_eq!(pending.doing(), "Working");
        assert_eq!(pending.steps_count(), 1);

        let tool_id = ToolUseId::from("acp-read-1".to_owned());
        let call = AcpCall {
            title: "Read crates/core/src/ipc.rs".to_owned(),
            kind: Some(crate::call::AcpKind::Read),
            input: None,
            locations: Vec::new(),
            diffs: Vec::new(),
            status: crate::call::AcpStatus::InProgress,
            output: None,
        };
        pending.saw(
            hosted,
            &agent::Event::ToolCall {
                id: tool_id.clone(),
                call: call.clone(),
                parent_tool_use_id: None,
            },
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );
        // Updating the same tool call in place does not add a duplicate step.
        pending.saw(
            hosted,
            &agent::Event::ToolCall {
                id: tool_id,
                call: AcpCall {
                    status: crate::call::AcpStatus::Completed,
                    ..call
                },
                parent_tool_use_id: None,
            },
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );
        assert_eq!(pending.doing(), "Read crates/core/src/ipc.rs");
        assert_eq!(pending.steps_count(), 2);

        pending.saw(
            hosted,
            &agent::Event::AgentMessageChunk {
                text: "Looks ".to_owned(),
            },
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );
        pending.saw(
            hosted,
            &agent::Event::AgentMessageChunk {
                text: "clean.".to_owned(),
            },
            "{}",
            Path::new("/work"),
            Backend::Opencode,
        );
        let steps = pending.steps();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps.first().map(|s| s.kind), Some(HostedStepKind::Asked));
        assert_eq!(steps.get(1).map(|s| s.kind), Some(HostedStepKind::Called));
        assert_eq!(
            steps.get(2).map(|s| (s.kind, s.text.as_str())),
            Some((HostedStepKind::Said, "Looks clean."))
        );
    }
}
