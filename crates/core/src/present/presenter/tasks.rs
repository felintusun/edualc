//! What runs in the background, and the subagent or command followed in the side panel.

use std::path::Path;

use crate::app::{
    CommandOutput, Conversation, Followed, Peek, PeekTarget, PeekView, Place, Running, Tasks,
};
use crate::external::wire;
use crate::ipc::{Hosted, HostedState};
use crate::present::model::{LiveState, PeekStep, StepKind, TaskItem, TaskKind};
use crate::present::{Command, Frontend};
use crate::sessions::{self, LiveSession, MessagingName};

use super::Presenter;
use super::usage::duration_text;

impl<F: Frontend> Presenter<F> {
    /// Shows what runs besides the turn (native subagents, child sessions started with
    /// `start_session`, and background commands), how much of each kind, and whether a stopped
    /// turn left tasks running.
    pub fn render_tasks(
        &mut self,
        tasks: &Tasks,
        children: &[&Hosted],
        left_running: bool,
        parent_cwd: Option<&Path>,
        live: &[LiveSession],
    ) {
        let session = &mut self.session;
        let mut kinds: Vec<TaskKind> = tasks
            .running()
            .map(|running| task_kind(running.task.task_type))
            .collect();
        kinds.extend(std::iter::repeat_n(TaskKind::Session, children.len()));
        session.tasks_summary = task_kinds_summary(&kinds);
        session.tasks_waiting = children
            .iter()
            .any(|child| matches!(child.state, HostedState::Waiting { .. }));
        let mut items: Vec<TaskItem> = tasks.running().map(task_item).collect();
        items.extend(
            children
                .iter()
                .map(|child| child_session_item(child, parent_cwd, live)),
        );
        session.tasks = items;
        session.tasks_left_running = left_running;
    }

    /// Opens the list of what runs.
    pub fn show_tasks(&mut self) {
        self.command(Command::ShowTasks);
    }

    /// Shows the subagent, command, or child session followed in the side panel, if one is,
    /// and whether it still runs.
    pub fn render_peek(&mut self, peek: Option<&Peek>, tasks: &Tasks, hosted: &[Hosted]) {
        let global = &mut self.peek;
        let Some(peek) = peek else {
            global.open = false;
            global.can_open = false;
            global.waiting = false;
            global.steps = Vec::new();
            global.output = Vec::new();
            return;
        };
        global.open = true;
        global.title = peek.title.as_str().into();
        match (&peek.target, &peek.view) {
            (PeekTarget::Task(task_id), PeekView::Conversation(conversation)) => {
                global.kind = task_kind(peek.kind);
                global.detail = peek_detail(peek);
                global.running = tasks
                    .running()
                    .any(|running| running.task.task_id == *task_id);
                global.can_open = false;
                global.waiting = false;
                global.steps = conversation.steps.iter().map(peek_step).collect();
                global.output = Vec::new();
                global.note = String::new();
            }
            (PeekTarget::Task(task_id), PeekView::Output(output)) => {
                global.kind = task_kind(peek.kind);
                global.detail = peek_detail(peek);
                global.running = tasks
                    .running()
                    .any(|running| running.task.task_id == *task_id);
                global.can_open = false;
                global.waiting = false;
                global.steps = Vec::new();
                global.output = output.text.lines().map(String::from).collect();
                global.note = output_note(output);
            }
            (PeekTarget::Hosted(hosted_id), PeekView::Hosted(child)) => {
                let current = hosted.iter().find(|item| item.id == *hosted_id);
                global.kind = TaskKind::Session;
                global.can_open = true;
                global.running = current.is_some();
                global.waiting =
                    current.is_some_and(|item| matches!(item.state, HostedState::Waiting { .. }));
                let state_note = match current.map(|item| &item.state) {
                    Some(HostedState::Waiting { .. }) => "waiting for you",
                    Some(HostedState::Busy) => "working",
                    Some(HostedState::Idle) => "idle",
                    None => "ended",
                };
                global.detail = format!("{} · {state_note}", child.backend.program());
                global.steps = child.steps.iter().map(peek_step).collect();
                global.output = Vec::new();
                global.note = String::new();
            }
            _ => {
                global.kind = task_kind(peek.kind);
                global.detail = peek_detail(peek);
                global.running = false;
                global.can_open = false;
                global.waiting = false;
                global.steps = Vec::new();
                global.output = Vec::new();
                global.note = String::new();
            }
        }
    }
}

/// Returns a task's kind as the window tells them apart.
pub(super) fn task_kind(kind: wire::TaskKind) -> TaskKind {
    match kind {
        wire::TaskKind::LocalAgent
        | wire::TaskKind::RemoteAgent
        | wire::TaskKind::InProcessTeammate => TaskKind::Agent,
        wire::TaskKind::LocalBash => TaskKind::Command,
        wire::TaskKind::LocalWorkflow => TaskKind::Workflow,
        wire::TaskKind::MonitorMcp | wire::TaskKind::MonitorWs => TaskKind::Monitor,
        wire::TaskKind::Other => TaskKind::Other,
    }
}

pub(super) fn task_item(running: Running<'_>) -> TaskItem {
    let Running {
        task,
        place,
        progress,
    } = running;
    let what = match task.task_type {
        wire::TaskKind::LocalAgent => "Agent",
        wire::TaskKind::RemoteAgent => "Agent in the cloud",
        wire::TaskKind::InProcessTeammate => "Teammate",
        wire::TaskKind::LocalBash => "Shell command",
        wire::TaskKind::LocalWorkflow => "Workflow",
        wire::TaskKind::MonitorMcp | wire::TaskKind::MonitorWs => "Monitor",
        wire::TaskKind::Other => "Task",
    };
    let mut detail = match &task.subagent_type {
        Some(agent) => format!("{what} · {agent}"),
        None => what.to_owned(),
    };
    if place == Place::Foreground {
        detail.push_str(" · in the foreground");
    }
    let used = progress.map(|progress| task_used(progress.usage));
    let now = progress.and_then(|progress| match (&progress.summary, &progress.last_tool) {
        (Some(summary), _) => Some(summary.clone()),
        (None, Some(tool)) => Some(format!("Last used {tool}")),
        (None, None) => None,
    });
    TaskItem {
        id: task.task_id.to_string(),
        kind: task_kind(task.task_type),
        title: if task.description.is_empty() {
            what.into()
        } else {
            task.description.as_str().into()
        },
        detail,
        used: used.unwrap_or_default(),
        now: now.unwrap_or_default(),
        peekable: Followed::of(task.task_type).is_some(),
        state: LiveState::Busy,
        can_open: false,
        project_folder: String::new(),
        session_id: String::new(),
        hosted_id: String::new(),
    }
}

fn child_session_item(child: &Hosted, parent_cwd: Option<&Path>, live: &[LiveSession]) -> TaskItem {
    let messaging_name = MessagingName::of(&child.session, &child.cwd).to_string();
    let title = live
        .iter()
        .find(|item| item.id == child.session)
        .and_then(|item| item.title.clone())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(messaging_name);
    let mut detail = child.backend.program().to_owned();
    if parent_cwd != Some(child.cwd.as_path()) {
        detail.push_str(" · ");
        detail.push_str(&sessions::folder_name(&child.cwd));
    }
    let (state, now) = match &child.state {
        HostedState::Waiting { question, .. } => {
            (LiveState::Waiting, format!("Waiting: {question}"))
        }
        HostedState::Busy => (
            LiveState::Busy,
            if child.doing.is_empty() {
                "Working".to_owned()
            } else {
                child.doing.clone()
            },
        ),
        HostedState::Idle => (LiveState::Idle, "Idle".to_owned()),
    };
    let hosted_id = child.id.to_string();
    TaskItem {
        id: hosted_id.clone(),
        kind: TaskKind::Session,
        title,
        detail,
        used: String::new(),
        now,
        peekable: true,
        state,
        can_open: true,
        project_folder: child.cwd.to_string_lossy().into_owned(),
        session_id: child.session.as_str().to_owned(),
        hosted_id,
    }
}

/// Names a peeked task as the chip's list does: "Agent · Explore", "Shell command".
pub(super) fn peek_detail(peek: &Peek) -> String {
    match &peek.view {
        PeekView::Conversation(Conversation {
            agent: Some(agent), ..
        }) => format!("Agent · {agent}"),
        PeekView::Conversation(_) => "Agent".to_owned(),
        PeekView::Output(_) => "Shell command".to_owned(),
        PeekView::Hosted(child) => child.backend.program().to_owned(),
    }
}

/// Returns what the side panel says beside a command's output: why there is none, or that it
/// is only the end.
pub(super) fn output_note(output: &CommandOutput) -> String {
    match output.refusal() {
        Some(refusal) => format!("Claude Code doesn't show what it printed: {refusal}"),
        None if output.truncated => format!(
            "Only the end of the {} it printed",
            bytes_text(output.total_bytes)
        ),
        None => String::new(),
    }
}

/// Writes the size of a command's output, "9 KB" or "1.2 MB"; it is shown whole below 8 KB.
pub(super) fn bytes_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * KB;
    match bytes {
        ..MB => format!("{} KB", bytes.div_ceil(KB)),
        MB.. => format!("{}.{} MB", bytes / MB, (bytes % MB) * 10 / MB),
    }
}

pub(super) fn peek_step(step: &crate::app::Step) -> PeekStep {
    PeekStep {
        kind: match step.kind {
            crate::app::StepKind::Asked => StepKind::Asked,
            crate::app::StepKind::Said => StepKind::Said,
            crate::app::StepKind::Called => StepKind::Called,
        },
        title: step.title.as_str().into(),
        text: step.text.as_str().into(),
    }
}

/// Writes what a task used, "14 tool uses · 31k tokens · 2m 40s", leaving out what isn't
/// known yet.
pub(super) fn task_used(usage: wire::TaskUsage) -> String {
    let tools = match usage.tool_uses {
        0 => None,
        1 => Some("1 tool use".to_owned()),
        uses => Some(format!("{uses} tool uses")),
    };
    let tokens =
        (usage.total_tokens > 0).then(|| format!("{} tokens", short_count(usage.total_tokens)));
    let time = (usage.duration_ms > 0).then(|| duration_text(usage.duration_ms));
    [tools, tokens, time]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Says how much runs of each kind, the most common first: "2 agents, 1 command".
#[cfg(test)]
pub(super) fn tasks_summary(kinds: &[wire::TaskKind]) -> String {
    let mapped: Vec<TaskKind> = kinds.iter().map(|kind| task_kind(*kind)).collect();
    task_kinds_summary(&mapped)
}

fn task_kinds_summary(kinds: &[TaskKind]) -> String {
    [
        TaskKind::Agent,
        TaskKind::Session,
        TaskKind::Command,
        TaskKind::Workflow,
        TaskKind::Monitor,
        TaskKind::Other,
    ]
    .into_iter()
    .filter_map(|kind| {
        let count = kinds.iter().filter(|item| **item == kind).count();
        let (one, many) = match kind {
            TaskKind::Agent => ("agent", "agents"),
            TaskKind::Session => ("session", "sessions"),
            TaskKind::Command => ("command", "commands"),
            TaskKind::Workflow => ("workflow", "workflows"),
            TaskKind::Monitor => ("monitor", "monitors"),
            TaskKind::Other => ("task", "tasks"),
        };
        match count {
            0 => None,
            1 => Some(format!("1 {one}")),
            _ => Some(format!("{count} {many}")),
        }
    })
    .collect::<Vec<_>>()
    .join(", ")
}

/// Writes a count briefly: 950, 4.2k, 45k, 1.2M.
pub fn short_count(count: u64) -> String {
    let scaled = |divisor: u32, unit: &str| {
        let hundreds = f64::from(u32::try_from(count / 100).unwrap_or(u32::MAX));
        let value = hundreds * 100.0 / f64::from(divisor);
        format!("{value:.1}{unit}").replace(".0", "")
    };
    match count {
        0..1_000 => count.to_string(),
        1_000..10_000 => scaled(1_000, "k"),
        10_000..1_000_000 => format!("{}k", count / 1_000),
        _ => scaled(1_000_000, "M"),
    }
}
