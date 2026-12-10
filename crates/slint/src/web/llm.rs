//! Bridge to the optional in-browser WebGPU language model (`globalThis.__edualcLlm` in
//! `web/index.html`). When loaded by the user, prompts stream real tokens from the sandboxed
//! browser model instead of the scripted demo.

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
    TurnResult, Usage,
};
use crate::ids::{MessageId, SessionId};
use crate::ipc::Generation;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["globalThis", "__edualcLlm"], js_name = isReady)]
    fn js_is_ready() -> bool;

    #[wasm_bindgen(js_namespace = ["globalThis", "__edualcLlm"], js_name = modelName)]
    fn js_model_name() -> String;

    #[wasm_bindgen(js_namespace = ["globalThis", "__edualcLlm"], js_name = startTurn)]
    fn js_start_turn(messages_json: &str) -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["globalThis", "__edualcLlm"], js_name = nextChunk)]
    fn js_next_chunk() -> js_sys::Promise;

    #[wasm_bindgen(js_namespace = ["globalThis", "__edualcLlm"], js_name = abortTurn)]
    fn js_abort_turn();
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

/// Returns whether the user has loaded the in-browser WebGPU model.
pub(super) fn is_ready() -> bool {
    js_is_ready()
}

/// Aborts any in-flight generation in the WebGPU worker.
pub(super) fn abort() {
    js_abort_turn();
}

/// Builds the initial system message describing the sandboxed browser environment.
pub(super) fn system_message(cwd: &std::path::Path) -> ChatMessage {
    ChatMessage {
        role: Role::System,
        content: format!(
            "You are a helpful coding assistant running locally inside the user's browser via WebGPU (sandboxed inside the edualc WebAssembly demo, with no network or disk access). The active demo folder is {}. Keep replies clear, accurate, and concise.",
            cwd.display()
        ),
    }
}

/// Runs one live WebGPU turn, streaming `StreamEvent` deltas directly into `events` and returning
/// the final assistant text on completion.
pub(super) async fn run_turn(
    key: Generation,
    session_id: SessionId,
    cwd: PathBuf,
    messages: Vec<ChatMessage>,
    events: Sender<Event>,
    done: Sender<(Generation, String)>,
) {
    let model = js_model_name();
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
            return;
        }
    };

    if let Err(error) = JsFuture::from(js_start_turn(&payload)).await {
        emit_error(&events, key, &model, &js_error_text(&error));
        return;
    }

    let message_id = MessageId::from(format!("msg_webgpu_{}", started.elapsed().as_nanos()));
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
    loop {
        match JsFuture::from(js_next_chunk()).await {
            Ok(value) => {
                let Some(delta) = value.as_string() else {
                    break;
                };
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
                send_event(
                    &events,
                    key,
                    &agent::Event::Stream {
                        event: StreamEvent::ContentBlockStop { index: 0 },
                        parent_tool_use_id: None,
                    },
                );
                emit_error(&events, key, &model, &js_error_text(&error));
                return;
            }
        }
    }

    send_event(
        &events,
        key,
        &agent::Event::Stream {
            event: StreamEvent::ContentBlockStop { index: 0 },
            parent_tool_use_id: None,
        },
    );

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
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    send_event(
        &events,
        key,
        &agent::Event::Result(TurnResult {
            subtype: ResultKind::Success,
            is_error: false,
            result: Some(full_text.clone()),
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
            usage,
        }),
    );

    let _recorded = done.try_send((key, full_text));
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
        .unwrap_or_else(|| format!("{value:?}"))
}
