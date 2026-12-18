//! What the process says, taken into the state: the conversation's messages and stream
//! events, its own status, permission requests, and the answers to our control requests.

use serde::Deserialize;

use super::{App, Doing, LimitUse, ModelChoice, Modes, Refusal, Request, SignIn, TaskProgress};
use crate::agent::{self, Lost, Output};
use crate::chat::{Origin, UserText};
use crate::external::wire::{
    self, Activity, AssistantError, CommandInfo, ContentBlock, ControlRequest, ControlResponse,
    HoldCause, HoldOutcome, HoldState, IncomingRequest, Initialized, Progress, RateLimits,
    ResultKind, Sender, SettingsAnswer, StreamEvent, System, TurnResult, UserContent,
};
use crate::ipc::Generation;
use crate::present::{Command, Frontend};

impl<F: Frontend> App<F> {
    /// Takes what process `generation` said; output of a process the window no longer holds is
    /// dropped.
    pub(super) fn take(&mut self, generation: Generation, output: Output) {
        if self.column.process.as_ref().map(agent::Agent::key) != Some(generation) {
            return;
        }
        match output {
            Output::Event(event) => {
                self.column.heard = web_time::Instant::now();
                if matches!(self.column.status.doing, Doing::Silent(_)) {
                    self.column.status.doing = Doing::Working;
                }
                self.agent_event(event);
            }
            Output::Unreadable {
                lost: Lost::Result,
                error,
            } => self.result(&TurnResult {
                subtype: ResultKind::ErrorDuringExecution,
                is_error: true,
                result: None,
                errors: vec![serde_json::Value::String(format!(
                    "{} ended the turn with a line Warte can't read: {error}",
                    self.column.status.backend.program()
                ))],
                total_cost_usd: None,
                model_usage: std::collections::HashMap::new(),
                api_error_status: None,
                duration_ms: None,
                usage: wire::Usage::default(),
            }),
            Output::Unreadable {
                lost: Lost::Request(request),
                error,
            } => {
                self.write(|process| process.refuse(&request, "Warte can't read this request"));
                self.fail(format!(
                    "{} asked something Warte can't read, and was told so: {error}",
                    self.column.status.backend.program()
                ));
            }
            Output::Log(line) => {
                tracing::debug!(target: "claude", "{line}");
                self.column.log.push_back(line);
                if self.column.log.len() > super::LOG_LINES {
                    self.column.log.pop_front();
                }
            }
            Output::Started { pid, turns } => {
                if let Some(process) = self.column.process.as_mut() {
                    process.started(pid);
                }
                // Attached in the middle of a turn: it runs, doing what isn't told yet. A
                // process just started counts none; the window's own prompt may be on its way.
                if turns.count() > self.column.status.turns.count() {
                    self.column.status.turns = turns;
                    self.column.status.doing = Doing::Working;
                    self.start_listening();
                }
            }
            Output::Failed(failure) => {
                self.column.process = None;
                self.forget_process();
                if self.column.chat.cancel_waiting_prompts() {
                    self.view.focus_composer();
                }
                self.fail(failure.to_string());
            }
            Output::TurnChanged(summary) => {
                self.column.status.turn_changed = Some(summary);
                self.column.chat.turn_changed(summary);
                self.turn_changed();
            }
            Output::Waking { at, why } => self.waking(at, why),
            Output::Woke { why, prompt } => self.woke(why, prompt),
            Output::Ended(code) => {
                if self.column.chat.cancel_waiting_prompts() {
                    self.view.focus_composer();
                }
                self.ended(code);
            }
        }
    }

    fn agent_event(&mut self, event: agent::Event) {
        match event {
            agent::Event::Stream {
                event,
                parent_tool_use_id,
            } => {
                self.column
                    .chat
                    .stream_event(&event, parent_tool_use_id.as_ref());
                if parent_tool_use_id.is_none() {
                    self.stream_activity(&event);
                }
            }
            // "Please run /login", which Claude Code offers no way to do behind a pipe (or an ACP
            // session whose open/initialize failed auth).
            agent::Event::Assistant {
                message,
                parent_tool_use_id,
                error: Some(AssistantError::AuthenticationFailed),
            } => {
                if self.column.status.turns.under_way() {
                    self.column.turn_refusal = Some(Refusal::SignIn);
                } else {
                    self.column.status.sign_in = SignIn::Refused {
                        failed: self.column.last_prompt.take(),
                    };
                    if !message.content.is_empty() {
                        self.column
                            .chat
                            .assistant_message(&message, parent_tool_use_id.as_ref());
                    }
                }
            }
            agent::Event::Assistant {
                message,
                parent_tool_use_id,
                error,
            } => {
                // Its text says which limit and when it resets; the result then waits for it.
                if error == Some(AssistantError::RateLimit) {
                    self.column.turn_refusal = Some(Refusal::UsageLimit);
                }
                self.column
                    .chat
                    .assistant_message(&message, parent_tool_use_id.as_ref());
                if parent_tool_use_id.is_none() {
                    let context = message.usage.context();
                    if context > 0 {
                        self.column.status.context_tokens = context;
                    }
                }
                let running = message.content.iter().rev().find_map(|block| match block {
                    ContentBlock::ToolUse { name, .. } => Some(name),
                    ContentBlock::Text { .. }
                    | ContentBlock::Thinking { .. }
                    | ContentBlock::ServerToolUse { .. }
                    | ContentBlock::ToolResult { .. }
                    | ContentBlock::Image { .. }
                    | ContentBlock::Other => None,
                });
                if let Some(name) = running {
                    self.column.status.doing = Doing::Running(name.clone());
                }
            }
            agent::Event::AgentMessageChunk { text } => {
                self.column.chat.agent_message_chunk(&text);
                self.column.status.doing = Doing::Writing;
            }
            agent::Event::AgentThoughtChunk { text } => {
                self.column.chat.agent_thought_chunk(&text);
                self.column.status.doing = Doing::Thinking;
            }
            agent::Event::ToolCall {
                id,
                call,
                parent_tool_use_id,
            } => {
                self.column
                    .chat
                    .acp_call(&id, &call, parent_tool_use_id.as_ref());
                if parent_tool_use_id.is_none() {
                    self.column.status.doing =
                        Doing::Calling(crate::tools::first_line(&call.title));
                }
            }
            agent::Event::PermissionAsked {
                request_id,
                tool_use_id,
                call,
                options,
            } => self.ask_acp(request_id, tool_use_id, call, options),
            agent::Event::User(line) => match line.sender() {
                Sender::Peer { name, body } => {
                    self.column.chat.peer_message(&line.message, name, body)
                }
                Sender::Replayed => {}
                Sender::Synthetic(text) => self.column.chat.synthetic(text),
                Sender::Session => {
                    if let UserContent::Text(text) = &line.message.content
                        && matches!(
                            UserText::of(text),
                            UserText::Shell(_) | UserText::ShellOutput { .. }
                        )
                    {
                        self.column.shell_rows.push(text.clone());
                    }
                    self.column.chat.user_message(&line.message, Origin::Live);
                }
            },
            agent::Event::System(system) => self.system(system),
            agent::Event::Result(result) => self.result(&result),
            agent::Event::RateLimits(rate_limit_info) => self.take_limits(&rate_limit_info),
            agent::Event::ControlRequest {
                request_id,
                request,
            } => match request {
                IncomingRequest::CanUseTool {
                    tool_name,
                    input,
                    permission_suggestions,
                    description,
                    tool_use_id,
                    suppress_always_allow_rule,
                } => {
                    // Claude Code's own dialog then offers no rule to remember either.
                    let offered = if suppress_always_allow_rule {
                        Vec::new()
                    } else {
                        permission_suggestions
                    };
                    self.ask(
                        request_id,
                        tool_name,
                        input,
                        offered,
                        description,
                        tool_use_id,
                    );
                }
                IncomingRequest::Other => {
                    self.write(|process| {
                        process.refuse(&request_id, "not supported by this client")
                    });
                }
            },
            agent::Event::ControlAnswered(response) => self.control_response(response),
            agent::Event::RequestCancelled { request_id } => self.cancel(&request_id),
            agent::Event::RequestResolved {
                request_id,
                allowed,
            } => self.resolve_ask(&request_id, allowed),
            agent::Event::CommandLifecycle { prompt, state } => {
                let under_way = self.column.status.turns.under_way();
                self.column.status.turns.told(prompt, state);
                let effect = self.column.chat.prompt_lifecycle(prompt, state);
                if effect.promoted {
                    self.show_recall();
                }
                if effect.editor_closed {
                    self.view.focus_composer();
                }
                // Prompts an interrupt or cancel dropped before a turn took them in end without a result.
                if under_way && !self.column.status.turns.under_way() {
                    self.column.status.doing = Doing::Nothing;
                    self.column.chat.end_turn();
                }
            }
            agent::Event::PromptEdited { prompt, text } => {
                if self.column.chat.update_queued_prompt(prompt, text) {
                    self.show_recall();
                }
            }
        }
    }

    fn stream_activity(&mut self, event: &StreamEvent) {
        let doing = match event {
            StreamEvent::MessageStart { .. } => Doing::Thinking,
            StreamEvent::ContentBlockStart { content_block, .. } => match content_block {
                ContentBlock::Text { .. } => Doing::Writing,
                ContentBlock::ToolUse { name, .. } | ContentBlock::ServerToolUse { name, .. } => {
                    Doing::Preparing(name.clone())
                }
                ContentBlock::Thinking { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::Image { .. }
                | ContentBlock::Other => return,
            },
            StreamEvent::ContentBlockDelta { .. }
            | StreamEvent::ContentBlockStop { .. }
            | StreamEvent::Other => return,
        };
        self.column.status.doing = doing;
    }

    fn system(&mut self, system: System) {
        match system {
            System::Init {
                session_id,
                model,
                permission_mode,
                cwd,
            } => {
                self.read_linked_worktree(cwd, true);
                if self.column.status.session_id.as_ref() != Some(&session_id) {
                    // The daemon lists it under this id, for a window to come back to.
                    if let Some(process) = &self.column.process
                        && let Err(error) = process.identify(&session_id)
                    {
                        tracing::warn!(%error, "couldn't name the session to the daemon");
                    }
                    self.column.status.session_id = Some(session_id);
                    self.redraw.sessions = true;
                    // A new session gets its id only now, after what you sent first.
                    self.keep_open();
                }
                self.column.status.model = model;
                // An agent program's adapter names the program's mode here too; the menu has it
                // from the adapter's `initialize` answer and its `program_mode` messages.
                self.column.status.modes.claude_in(permission_mode);
                self.redraw.menus = true;
            }
            System::Status { status } => match status {
                Some(Activity::Requesting) => self.column.status.doing = Doing::Thinking,
                Some(Activity::Compacting) => self.column.status.doing = Doing::Compacting,
                Some(Activity::Other) | None => {}
            },
            System::ThinkingTokens { estimated_tokens } => {
                self.column.status.doing = Doing::ThinkingTokens(estimated_tokens);
            }
            System::ApiRetry {
                attempt,
                max_retries,
                error_status,
                error,
            } => {
                self.column.status.doing = Doing::Retrying(super::Retry {
                    attempt,
                    most: max_retries,
                    status: error_status,
                    cause: error,
                });
            }
            System::CompactBoundary => self.column.chat.compacted(),
            System::BackgroundTasksChanged { tasks } => {
                self.redraw.tasks |= self.column.status.tasks.list(tasks);
            }
            System::TaskStarted {
                task_id,
                task_type,
                subagent_type,
                description,
                is_backgrounded,
                ambient,
            } => {
                let task = wire::BackgroundTask {
                    task_id,
                    task_type: task_type.unwrap_or(wire::TaskKind::Other),
                    subagent_type,
                    description,
                    ambient,
                };
                self.redraw.tasks |= self.column.status.tasks.start(task, is_backgrounded);
            }
            System::TaskUpdated { task_id, patch } => {
                self.redraw.tasks |= self.column.status.tasks.update(&task_id, &patch);
            }
            System::TaskNotification { task_id } => {
                self.redraw.tasks |= self.column.status.tasks.end(&task_id);
            }
            System::TaskProgress {
                task_id,
                usage,
                last_tool_name,
                summary,
            } => {
                let progress = TaskProgress {
                    usage,
                    last_tool: last_tool_name,
                    summary: summary.filter(|line| !line.trim().is_empty()),
                };
                self.redraw.tasks |= self.column.status.tasks.progress(task_id, progress);
            }
            System::ControlRequestProgress { request_id, status } => {
                if status == Progress::ApiRetry
                    && let Some(Request::Side(index)) = self.column.requests.get(&request_id)
                {
                    let index = *index;
                    self.side_retrying(index);
                }
            }
            System::PermissionDenied { tool_use_id } => {
                self.column
                    .chat
                    .set_tool_state(&tool_use_id, crate::chat::ToolState::Denied);
            }
            System::PeerMessageHold {
                state,
                from_name,
                cause,
                outcome,
            } => {
                if let Some(text) = hold_text(state, from_name.as_deref(), cause, outcome) {
                    self.column.chat.info(text);
                }
            }
            System::ProgramMode { mode } => {
                if let Modes::Program { current, .. } = &mut self.column.status.modes {
                    *current = Some(mode);
                    self.redraw.menus = true;
                }
            }
            System::ContextUsed { used, size } => {
                self.column.status.context_tokens = used;
                self.column.status.context_window = size;
            }
            System::Commands { commands } => {
                self.set_commands(commands);
                self.redraw.menus = true;
            }
            System::SessionTitle { title } => {
                let title = title.trim();
                if !title.is_empty() {
                    self.column.status.title = Some(title.to_owned());
                    self.redraw.sessions = true;
                }
            }
            System::Other => {}
        }
    }

    fn result(&mut self, result: &TurnResult) {
        for prompt in self.column.status.turns.result() {
            let effect = self.column.chat.mark_prompt_seen(prompt);
            if effect.promoted {
                self.show_recall();
            }
            if effect.editor_closed {
                self.view.focus_composer();
            }
        }
        self.redraw.tasks |= self.column.status.tasks.end_turn();
        if let Some(cost) = result.total_cost_usd {
            self.column.status.cost_usd = cost;
        }
        if let Some(window) = result
            .model_usage
            .values()
            .filter_map(|usage| usage.context_window)
            .max()
        {
            self.column.status.context_window = window;
        }
        if !self.column.status.turns.under_way() {
            self.column.status.doing = Doing::Nothing;
            self.column.chat.end_turn();
        }
        // A turn the user stopped ends as failed during execution, and the transcript already
        // says so; one that failed so on its own (an API error after the retries) is told.
        let stop_asked = std::mem::take(&mut self.column.status.stop_asked);
        let stopped = stop_asked && result.subtype == ResultKind::ErrorDuringExecution;
        let refusal = self.column.turn_refusal.take();
        // However the turn says it ended, what runs beside it went on.
        if stop_asked {
            self.tasks_after_stop();
        }
        // Claude Code's message already said which limit, and when it resets.
        if refusal == Some(Refusal::UsageLimit) && !stopped {
            self.limit_reached();
        } else if result.is_error && !stopped {
            let errors: Vec<String> = result
                .errors
                .iter()
                .map(|error| match error.as_str() {
                    Some(text) => text.to_owned(),
                    None => error.to_string(),
                })
                .collect();
            let text = match &result.result {
                Some(text) if !text.is_empty() => text.clone(),
                _ if !errors.is_empty() => errors.join("\n"),
                _ => "The turn failed.".to_owned(),
            };
            if refusal == Some(Refusal::SignIn) || result.sign_in_refused() {
                self.column.status.sign_in = SignIn::Refused {
                    failed: self.column.last_prompt.take(),
                };
            } else {
                self.fail(text);
            }
        } else if result.reached_a_model() {
            self.column.status.sign_in = SignIn::SignedIn;
        }
        // Under a turn a model answered (not a command Claude Code answers itself): its facts,
        // and later what it changed.
        if !self.column.status.turns.under_way() && !result.model_usage.is_empty() {
            // The answer waits on you as a question does.
            self.view.command(Command::RequestAttention);
            let usage = &result.usage;
            let tokens_in = usage
                .input_tokens
                .saturating_add(usage.cache_creation_input_tokens)
                .saturating_add(usage.cache_read_input_tokens);
            self.column
                .chat
                .turn_ended(result.duration_ms, tokens_in, usage.output_tokens);
            if !result.is_error && !stopped {
                self.auto_read_last_assistant();
            }
        }
        // A new session gets its file and its title as it goes, and maybe a worktree.
        self.load_sessions();
        self.read_worktree();
        if self.usage.open {
            self.ask_usage();
        }
        if std::mem::take(&mut self.column.status.effort_stale) {
            self.ask_effort();
        }
    }

    /// Takes how much of the plan's usage limits is used, and when each resets.
    fn take_limits(&mut self, limits: &RateLimits) {
        let used = |window: &Option<wire::LimitWindow>| {
            let window = window.as_ref()?;
            Some(LimitUse {
                used: window.utilization?.clamp(0.0, 1.0),
                resets_at: window.resets_at,
            })
        };
        let windows = &limits.windows;
        let is_acp = self.column.status.backend.is_acp();
        let Some(kept) = self.column.status.limits_mut() else {
            return;
        };
        if is_acp {
            // The adapter reports both windows of the model in use at once, so a model with a
            // weekly limit alone clears the five hours another model left.
            kept.five_hour = used(&windows.five_hour);
            kept.seven_day = used(&windows.seven_day);
        } else {
            if let Some(used) = used(&windows.five_hour) {
                kept.five_hour = Some(used);
            }
            if let Some(used) = used(&windows.seven_day) {
                kept.seven_day = Some(used);
            }
        }
        self.set_limit_reset();
    }

    fn control_response(&mut self, response: ControlResponse) {
        let (id, outcome) = match response {
            ControlResponse::Success {
                request_id,
                response,
            } => (request_id, Ok(response)),
            ControlResponse::Error { request_id, error } => (request_id, Err(error)),
        };
        let Some(purpose) = self.column.requests.remove(&id) else {
            return;
        };
        match (purpose, outcome) {
            (Request::Initialize, Ok(answer)) => match Initialized::deserialize(&answer) {
                Ok(initialized) => self.take_initialized(initialized),
                Err(error) => tracing::warn!(%error, "an initialize answer that doesn't parse"),
            },
            (Request::Model(value), Ok(_)) => {
                self.column.status.model_choice = Some(ModelChoice {
                    backend: self.column.status.backend,
                    model: value,
                });
                // Another model may take other levels, or none.
                self.ask_effort();
            }
            (Request::Effort(level), Ok(_)) => {
                self.column.status.effort_choice = Some(level.clone());
                self.effort_told(Some(level));
            }
            (Request::Settings, Ok(answer)) => match SettingsAnswer::deserialize(&answer) {
                Ok(settings) => {
                    // Behind a pipe the model is named only as the first turn starts; ACP agents
                    // also normalize the model id to their `configOptions` value.
                    if let Some(model) = settings.applied.model
                        && (self.column.status.model.is_empty()
                            || self
                                .column
                                .status
                                .models
                                .iter()
                                .any(|item| item.value == model))
                    {
                        self.column.status.model = model;
                    }
                    if let Some(levels) = settings.applied.effort_levels {
                        self.column.status.dynamic_effort_levels = Some(levels);
                    }
                    self.effort_told(settings.applied.effort);
                }
                Err(error) => {
                    self.column.status.effort_menu_asked = false;
                    tracing::warn!(%error, "a settings answer that doesn't parse");
                }
            },
            (Request::Effort(level), Err(error)) => {
                self.redraw.menus = true;
                self.fail(format!(
                    "Couldn't set the effort to {}: {error}",
                    level.label()
                ));
            }
            (Request::Settings, Err(error)) => {
                self.column.status.effort_menu_asked = false;
                tracing::warn!(%error, "the session didn't say its settings");
            }
            (Request::Rename(title), Ok(_)) => self.renamed(title),
            (Request::Rename(title), Err(error)) => {
                self.fail(format!("Couldn't name the session “{title}”: {error}"));
            }
            (Request::Mode(mode), Ok(_)) => {
                self.column.status.modes.chose(&mode);
                self.column.status.mode_choice = Some(mode);
            }
            // The task's end comes as its notification.
            (Request::Interrupt | Request::StopTask(_), Ok(_)) => {}
            (Request::TaskOutput(task), outcome) => self.output_told(&task, outcome),
            (Request::Side(index), outcome) => self.side_answered(index, outcome),
            (Request::Usage(backend), outcome) => self.usage_answered(backend, outcome),
            (Request::ContextUsage(backend), outcome) => self.context_answered(backend, outcome),
            (Request::Initialize, Err(error)) => {
                tracing::warn!(%error, backend = %self.column.status.backend.program(), "session refused to initialize")
            }
            (Request::Model(value), Err(error)) => {
                self.fail(format!("Couldn't switch to {value}: {error}"));
            }
            (Request::Mode(mode), Err(error)) => {
                self.fail(format!(
                    "Couldn't switch to {}: {error}",
                    self.column.status.modes.label(&mode)
                ));
            }
            (Request::Interrupt, Err(error)) => {
                tracing::warn!(%error, "claude refused to interrupt")
            }
            (Request::StopTask(task), Err(error)) => {
                let what = self
                    .column
                    .status
                    .tasks
                    .running()
                    .find(|running| running.task.task_id == task)
                    .map_or_else(
                        || "the task".to_owned(),
                        |running| format!("\u{201c}{}\u{201d}", running.task.description),
                    );
                self.fail(format!("Couldn't stop {what}: {error}"));
            }
        }
        // A refused switch puts the menu back.
        self.redraw.menus = true;
    }

    fn set_commands(&mut self, mut commands: Vec<CommandInfo>) {
        let capabilities = self.column.status.capabilities();
        if capabilities.side_questions {
            // The terminal's own; this window answers it in the side panel.
            commands.push(CommandInfo {
                name: "btw".into(),
                description: "Ask a quick side question without interrupting the main conversation"
                    .into(),
                argument_hint: "[question]".into(),
            });
        }
        if capabilities.terminal_sign_in {
            commands.push(CommandInfo {
                name: "login".into(),
                description: "Sign in to Claude Code".into(),
                argument_hint: String::new(),
            });
        }
        commands.sort_by(|left, right| left.name.cmp(&right.name));
        self.column.status.commands = commands;
    }

    fn take_initialized(&mut self, initialized: Initialized) {
        self.column.status.models = initialized.models;
        if let Some(program) = initialized.program_modes {
            self.column.status.modes = Modes::Program {
                offered: program.offered,
                current: program.current,
            };
        }
        self.set_commands(initialized.commands);
        if !initialized.account.email.is_empty() && self.column.status.sign_in == SignIn::Unknown {
            self.column.status.sign_in = SignIn::SignedIn;
        }
        if self.column.status.capabilities().plan_limits
            && !initialized.account.subscription_type.is_empty()
        {
            self.column
                .status
                .claude_subscription
                .clone_from(&initialized.account.subscription_type);
        }
        self.column.status.account = initialized.account;
        self.column.status.version = initialized.claude_code_version;
        // The plan's limits at once, not only after the first turn reports them; it asks the
        // plan, not the model.
        let backend = self.column.status.backend;
        if self
            .column
            .status
            .plan_limits()
            .is_some_and(|limits| limits.five_hour.is_none())
            && self.request(ControlRequest::GetUsage, Request::Usage(backend))
        {
            self.usage.for_backend_mut(backend).waiting += 1;
        }
    }
}

/// Returns what the conversation says of another session's message Claude Code held: why it
/// waits and what became of it; `None` for a state Warte doesn't know.
fn hold_text(
    state: HoldState,
    from: Option<&str>,
    cause: Option<HoldCause>,
    outcome: Option<HoldOutcome>,
) -> Option<String> {
    let from = from.unwrap_or("another session");
    match state {
        HoldState::Held => {
            let why = match cause {
                Some(HoldCause::ModeMismatch) => {
                    "one of you bypasses permissions and the other asks"
                }
                Some(HoldCause::NoModeAsserted | HoldCause::ModeUnknown) => {
                    "it didn't say whether it asks before running tools"
                }
                Some(
                    HoldCause::ExplicitSetting
                    | HoldCause::ManagedSetting
                    | HoldCause::RepoSetting
                    | HoldCause::InvalidSetting
                    | HoldCause::BypassDefault,
                ) => "its crossSessionInbound setting holds messages from other sessions",
                Some(HoldCause::Other) | None => "of its rules for other sessions' messages",
            };
            Some(format!(
                "Claude Code is holding a message from {from}: {why}. It can't be let in from \
                 Warte, so it expires unless that changes."
            ))
        }
        HoldState::Released => Some(format!("The held message from {from} came in.")),
        HoldState::Dropped => Some(match outcome {
            Some(HoldOutcome::Expired) => {
                format!("The held message from {from} expired without coming in.")
            }
            Some(HoldOutcome::Refused) => {
                format!("Claude Code turned the held message from {from} away.")
            }
            Some(HoldOutcome::Dropped | HoldOutcome::Discarded | HoldOutcome::Other) | None => {
                format!("The held message from {from} was dropped without coming in.")
            }
        }),
        HoldState::Other => None,
    }
}
