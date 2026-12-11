//! What the Chrome DevTools protocol carries, as far as the driver uses it: evaluating a script
//! in a page, and the list of pages (`/json/list`).

use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Call<'a> {
    pub id: u64,
    pub method: Method,
    pub params: Params<'a>,
}

#[derive(Serialize)]
pub enum Method {
    #[serde(rename = "Runtime.evaluate")]
    Evaluate,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Params<'a> {
    pub expression: &'a str,
    pub await_promise: bool,
    pub return_by_value: bool,
}

/// An answer to a call, or an event (which has no `id`).
#[derive(Deserialize)]
pub struct Reply {
    pub id: Option<u64>,
    pub result: Option<Evaluated>,
    pub error: Option<Refusal>,
}

#[derive(Deserialize)]
pub struct Refusal {
    pub message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evaluated {
    pub result: RemoteObject,
    pub exception_details: Option<Thrown>,
}

#[derive(Deserialize)]
pub struct RemoteObject {
    pub value: Option<serde_json::Value>,
    pub description: Option<String>,
}

#[derive(Deserialize)]
pub struct Thrown {
    pub text: String,
    pub exception: Option<RemoteObject>,
}

/// One of the pages `/json/list` names.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    #[serde(rename = "type")]
    pub kind: String,
    pub web_socket_debugger_url: Option<String>,
}
