//! Bridge to the optional in-browser WebGPU language model (`globalThis.__edualcLlm` in
//! `web/index.html`). When loaded by the user, prompts stream real tokens from the browser model
//! instead of the scripted demo.

use std::collections::HashMap;
use std::path::PathBuf;

use async_channel::Sender;
use serde::Serialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_time::Instant;

use crate::agent::{self, Output};
use crate::app::{Event, Mode, PermissionMode};
use crate::external::wire::{
    ApiMessage, ContentBlock, Delta, MessageStart, ModelUsage, ResultKind, StreamEvent, System,
    TurnResult, Usage, UserContent, UserLine,
};
use crate::ids::{MessageId, SessionId};
use crate::ipc::Generation;

const SENTINEL_DONE: &str = "\u{0000}DONE";
const SENTINEL_ABORTED: &str = "\u{0000}ABORTED";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = ["globalThis", "__edualcLlm"], js_name = isReady)]
    fn js_is_ready() -> Result<bool, JsValue>;

    #[wasm_bindgen(catch, js_namespace = ["globalThis", "__edualcLlm"], js_name = modelName)]
    fn js_model_name() -> Result<String, JsValue>;

    #[wasm_bindgen(catch, js_namespace = ["globalThis", "__edualcLlm"], js_name = startTurn)]
    fn js_start_turn(turn: u32, messages_json: &str) -> Result<js_sys::Promise, JsValue>;

    #[wasm_bindgen(catch, js_namespace = ["globalThis", "__edualcLlm"], js_name = nextChunk)]
    fn js_next_chunk(turn: u32) -> Result<js_sys::Promise, JsValue>;

    #[wasm_bindgen(catch, js_namespace = ["globalThis", "__edualcLlm"], js_name = abortTurn)]
    fn js_abort_turn(turn: u32) -> Result<(), JsValue>;
}

/// Identifies one in-flight browser WebGPU turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TurnId(u32);

impl TurnId {
    pub(super) const FIRST: Self = Self(1);

    pub(super) fn next(self) -> Self {
        Self(self.0.wrapping_add(1).max(1))
    }

    pub(super) fn as_u32(self) -> u32 {
        self.0
    }
}

/// Role of a message in the OpenAI-compatible chat history sent to WebLLM.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Role {
    System,
    User,
    Assistant,
}

/// One message in a session's in-browser chat history.
#[derive(Debug, Clone, Serialize)]
pub(super) struct ChatMessage {
    pub(super) role: Role,
    pub(super) content: String,
}

/// How an in-browser WebGPU turn ended.
#[derive(Debug)]
pub(super) enum TurnOutcome {
    Completed(String),
    Aborted,
    Failed,
}

/// Returns whether the user has loaded the in-browser WebGPU model.
pub(super) fn is_ready() -> bool {
    js_is_ready().unwrap_or(false)
}

/// Aborts a specific in-flight turn in the WebGPU worker.
pub(super) fn abort(turn_id: TurnId) {
    let _aborted = js_abort_turn(turn_id.as_u32());
}

/// Builds the initial system message describing the browser demo environment.
pub(super) fn system_message(cwd: &std::path::Path) -> ChatMessage {
    ChatMessage {
        role: Role::System,
        content: format!(
            "You are a helpful coding assistant running locally inside the user's browser via WebGPU in the edualc WebAssembly demo (with no disk access or live tools). The active demo folder is {}. Keep replies clear, accurate, and concise.",
            cwd.display()
        ),
    }
}

/// Runs one live WebGPU turn, streaming `StreamEvent` deltas directly into `events` and reporting
/// the final outcome on `done`.
pub(super) async fn run_turn(
    key: Generation,
    turn_id: TurnId,
    session_id: SessionId,
    cwd: PathBuf,
    messages: Vec<ChatMessage>,
    events: Sender<Event>,
    done: Sender<(Generation, TurnId, TurnOutcome)>,
) {
    let model = js_model_name().unwrap_or_else(|_| "webgpu-local".to_owned());
    let started = Instant::now();
    send_event(
        &events,
        key,
        &agent::Event::System(System::Init {
            session_id,
            model: model.clone(),
            permission_mode: Mode::Known(PermissionMode::Default),
            cwd,
        }),
    );

    let payload = match serde_json::to_string(&messages) {
        Ok(json) => json,
        Err(error) => {
            emit_error(
                &events,
                key,
                &model,
                &format!("couldn't encode prompt: {error}"),
            );
            let _sent = done.try_send((key, turn_id, TurnOutcome::Failed));
            return;
        }
    };

    let start_promise = match js_start_turn(turn_id.as_u32(), &payload) {
        Ok(promise) => promise,
        Err(error) => {
            emit_error(&events, key, &model, &js_error_text(&error));
            let _sent = done.try_send((key, turn_id, TurnOutcome::Failed));
            return;
        }
    };
    if let Err(error) = JsFuture::from(start_promise).await {
        emit_error(&events, key, &model, &js_error_text(&error));
        let _sent = done.try_send((key, turn_id, TurnOutcome::Failed));
        return;
    }

    let message_id = MessageId::from(format!("msg_webgpu_{}", turn_id.as_u32()));
    send_event(
        &events,
        key,
        &agent::Event::Stream {
            event: StreamEvent::MessageStart {
                message: MessageStart {
                    id: message_id.clone(),
                },
            },
            parent_tool_use_id: None,
        },
    );
    send_event(
        &events,
        key,
        &agent::Event::Stream {
            event: StreamEvent::ContentBlockStart {
                index: 0,
                content_block: ContentBlock::Text {
                    text: String::new(),
                },
            },
            parent_tool_use_id: None,
        },
    );

    let mut full_text = String::new();
    let mut output_chunks = 0u64;
    let mut was_aborted = false;
    loop {
        let next_promise = match js_next_chunk(turn_id.as_u32()) {
            Ok(promise) => promise,
            Err(error) => {
                send_block_stop(&events, key);
                emit_error(&events, key, &model, &js_error_text(&error));
                let _sent = done.try_send((key, turn_id, TurnOutcome::Failed));
                return;
            }
        };
        match JsFuture::from(next_promise).await {
            Ok(value) => {
                let Some(delta) = value.as_string() else {
                    break;
                };
                if delta == SENTINEL_DONE {
                    break;
                }
                if delta == SENTINEL_ABORTED {
                    was_aborted = true;
                    break;
                }
                if delta.is_empty() {
                    continue;
                }
                full_text.push_str(&delta);
                output_chunks = output_chunks.saturating_add(1);
                send_event(
                    &events,
                    key,
                    &agent::Event::Stream {
                        event: StreamEvent::ContentBlockDelta {
                            index: 0,
                            delta: Delta::Text { text: delta },
                        },
                        parent_tool_use_id: None,
                    },
                );
            }
            Err(error) => {
                send_block_stop(&events, key);
                emit_error(&events, key, &model, &js_error_text(&error));
                let _sent = done.try_send((key, turn_id, TurnOutcome::Failed));
                return;
            }
        }
    }

    send_block_stop(&events, key);

    if was_aborted {
        send_event(
            &events,
            key,
            &agent::Event::User(UserLine::of_session(UserContent::Blocks(vec![
                ContentBlock::Text {
                    text: "[Request interrupted by user]".to_owned(),
                },
            ]))),
        );
        emit_result(&events, key, model, "interrupted", 0, started);
        let _sent = done.try_send((key, turn_id, TurnOutcome::Aborted));
        return;
    }

    let usage = Usage {
        input_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        output_tokens: output_chunks,
    };
    send_event(
        &events,
        key,
        &agent::Event::Assistant {
            message: ApiMessage {
                id: message_id,
                content: vec![ContentBlock::Text {
                    text: full_text.clone(),
                }],
                usage,
            },
            parent_tool_use_id: None,
            error: None,
        },
    );
    emit_result(&events, key, model, &full_text, output_chunks, started);
    let _sent = done.try_send((key, turn_id, TurnOutcome::Completed(full_text)));
}

fn send_block_stop(events: &Sender<Event>, key: Generation) {
    send_event(
        events,
        key,
        &agent::Event::Stream {
            event: StreamEvent::ContentBlockStop { index: 0 },
            parent_tool_use_id: None,
        },
    );
}

fn emit_result(
    events: &Sender<Event>,
    key: Generation,
    model: String,
    text: &str,
    output_tokens: u64,
    started: Instant,
) {
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    send_event(
        events,
        key,
        &agent::Event::Result(TurnResult {
            subtype: ResultKind::Success,
            is_error: false,
            result: Some(text.to_owned()),
            errors: Vec::new(),
            total_cost_usd: Some(0.0),
            model_usage: HashMap::from([(
                model,
                ModelUsage {
                    context_window: Some(32_768),
                },
            )]),
            api_error_status: None,
            duration_ms: Some(duration_ms),
            usage: Usage {
                input_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                output_tokens,
            },
        }),
    );
}

fn emit_error(events: &Sender<Event>, key: Generation, model: &str, message: &str) {
    send_event(
        events,
        key,
        &agent::Event::Result(TurnResult {
            subtype: ResultKind::ErrorDuringExecution,
            is_error: true,
            result: None,
            errors: vec![serde_json::Value::String(message.to_owned())],
            total_cost_usd: Some(0.0),
            model_usage: HashMap::from([(
                model.to_owned(),
                ModelUsage {
                    context_window: Some(32_768),
                },
            )]),
            api_error_status: None,
            duration_ms: None,
            usage: Usage::default(),
        }),
    );
}

fn send_event(events: &Sender<Event>, key: Generation, event: &agent::Event) {
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    let _sent = events.try_send(Event::Agent {
        generation: key,
        output: Output::of_line(line),
    });
}

fn js_error_text(value: &JsValue) -> String {
    value
        .as_string()
        .or_else(|| {
            js_sys::Reflect::get(value, &JsValue::from_str("message"))
                .ok()
                .and_then(|msg| msg.as_string())
        })
        .unwrap_or_else(|| "In-browser model error.".to_owned())
}
