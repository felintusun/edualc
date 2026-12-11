//! The files Claude Code keeps that edualc reads, in the fields read.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::external::wire::{ContentBlock, UserContent};
use crate::ids::SessionId;
use crate::sessions::{LiveKind, LiveStatus};

/// A running session's record, `sessions/<pid>.json` in Claude Code's home, in the fields
/// other sessions read to find it and message it: written for an ACP agent's session too (see
/// edualcd's `acp::inbox`). Others are dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub pid: u32,
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub proc_start: String,
    pub messaging_socket_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_protocol: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_updated_at: Option<u64>,
}

/// The key beside a session's record, `sessions/<pid>.<hash>.key`, that other sessions
/// authenticate to its socket with. Not `Debug`: it holds the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionKey {
    pub peer_token: zeroize::Zeroizing<String>,
    /// The record's `procStart`; Claude Code 2.1.329 names it `procStartFt` on Windows, and a key
    /// that names it as the record does is read too.
    #[cfg_attr(windows, serde(rename = "procStartFt", alias = "procStart"))]
    pub proc_start: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_domain: Option<String>,
}

/// `~/.claude.json`.
#[derive(Debug, Default, Deserialize)]
pub struct ClaudeJson {
    #[serde(default)]
    pub projects: HashMap<PathBuf, Project>,
    /// Whether Claude in Chrome is on in a session that doesn't say. Interactive Claude Code
    /// follows it; `claude -p` (2.1.329) doesn't, and takes `--chrome` instead.
    #[serde(default, rename = "claudeInChromeDefaultEnabled")]
    pub chrome_by_default: bool,
}

/// A folder in `~/.claude.json`.
#[derive(Debug, Deserialize)]
pub struct Project {
    #[serde(default, rename = "hasTrustDialogAccepted")]
    pub accepted: bool,
}

/// `~/.claude.json` whole, to record a folder's trust and write the file back: its folders, and
/// everything else in it kept as it is.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct ClaudeJsonWhole {
    #[serde(default)]
    pub projects: std::collections::BTreeMap<PathBuf, ProjectWhole>,
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

/// A folder in `~/.claude.json` whole: its trust, if it says, and everything else it holds.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct ProjectWhole {
    #[serde(
        default,
        rename = "hasTrustDialogAccepted",
        skip_serializing_if = "Option::is_none"
    )]
    pub accepted: Option<bool>,
    #[serde(flatten)]
    pub rest: serde_json::Map<String, serde_json::Value>,
}

impl ProjectWhole {
    /// Makes a new folder's record, trusted, with what Claude Code 2.1.323's trust dialog puts
    /// in one.
    pub fn trusted() -> serde_json::Result<Self> {
        let defaults = serde_json::to_value(NewProject::default())?;
        let serde_json::Value::Object(rest) = defaults else {
            return Err(serde::ser::Error::custom(
                "a project's record isn't an object",
            ));
        };
        Ok(Self {
            accepted: Some(true),
            rest,
        })
    }
}

/// Claude Code's defaults for a folder's record in `~/.claude.json`, but for its trust.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct NewProject {
    allowed_tools: Vec<String>,
    mcp_context_uris: Vec<String>,
    mcp_servers: serde_json::Map<String, serde_json::Value>,
    enabled_mcpjson_servers: Vec<String>,
    disabled_mcpjson_servers: Vec<String>,
    has_claude_md_external_includes_approved: bool,
    has_claude_md_external_includes_warning_shown: bool,
}

/// A folder's `.claude/settings.json` or `settings.local.json`, in what it has Claude Code run
/// or set as it starts and works there.
#[derive(Debug, Default, Deserialize)]
pub struct ProjectSettings {
    /// Commands run on Claude Code's events, by event ("PreToolUse").
    #[serde(default)]
    pub hooks: HashMap<String, Vec<HookMatcher>>,
    /// Environment variables set for the session and what it runs; only the names are read.
    #[serde(default)]
    pub env: HashMap<String, serde::de::IgnoredAny>,
    /// A command whose output is used as the API key.
    #[serde(default, rename = "apiKeyHelper")]
    pub api_key_helper: Option<String>,
    #[serde(default, rename = "statusLine")]
    pub status_line: Option<StatusLine>,
    /// Plugins, which bring hooks and MCP servers of their own, by name and whether on.
    #[serde(default, rename = "enabledPlugins")]
    pub enabled_plugins: HashMap<String, bool>,
    #[serde(default)]
    pub permissions: Permissions,
    /// Plugin marketplaces added, by name.
    #[serde(default, rename = "extraKnownMarketplaces")]
    pub marketplaces: HashMap<String, serde::de::IgnoredAny>,
    /// Every other key, by name only: Claude Code has more settings than this window reads,
    /// and new ones come with its releases.
    #[serde(flatten)]
    pub other: HashMap<String, serde::de::IgnoredAny>,
}

/// The permission settings that let more run without asking; `deny` and `ask` rules only take
/// away, and aren't read.
#[derive(Debug, Default, Deserialize)]
pub struct Permissions {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default, rename = "additionalDirectories")]
    pub additional_directories: Vec<String>,
    #[serde(default, rename = "defaultMode")]
    pub default_mode: Option<String>,
}

/// Hooks for an event, for the tools `matcher` names (all, if empty).
#[derive(Debug, Deserialize)]
pub struct HookMatcher {
    #[serde(default)]
    pub matcher: String,
    #[serde(default)]
    pub hooks: Vec<Hook>,
}

/// A hook, by the fields of each of Claude Code's hook types: a command (`command`), a URL
/// (`http`), an MCP server's tool (`mcp_tool`), or a prompt to a model or an agent (`prompt`,
/// `agent`), which run no command of their own.
#[derive(Debug, Deserialize)]
pub struct Hook {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub tool: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StatusLine {
    #[serde(default)]
    pub command: Option<String>,
}

/// A folder's `.mcp.json`: the MCP servers it has Claude Code start.
#[derive(Debug, Default, Deserialize)]
pub struct McpJson {
    #[serde(default, rename = "mcpServers")]
    pub servers: HashMap<String, McpServer>,
}

/// An MCP server: a command started (with its arguments), or one reached at a URL.
#[derive(Debug, Deserialize)]
pub struct McpServer {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// What Claude Code keeps beside a subagent's transcript (`subagents/agent-<id>.meta.json`):
/// `finished` is set once it ends.
#[derive(Debug, Deserialize)]
pub struct AgentRecord {
    #[serde(default)]
    pub finished: bool,
}

/// A running session's record.
#[derive(Debug, Deserialize)]
pub struct LiveRecord {
    pub pid: u32,
    #[serde(rename = "sessionId")]
    pub session_id: SessionId,
    pub cwd: PathBuf,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: LiveKind,
    #[serde(default)]
    pub status: LiveStatus,
    /// The process's start time, as `/proc/<pid>/stat` has it: tells a reused pid apart.
    #[serde(rename = "procStart")]
    pub proc_start: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// A line posted into a session's inbox, as Claude Code's own sessions post them: the token,
/// then each message as a user line.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InboxLine {
    Auth {
        token: Zeroizing<String>,
    },
    User {
        message: InboxMessage,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct InboxMessage {
    #[serde(default)]
    role: Role,
    pub content: UserContent,
}

impl InboxMessage {
    pub fn new(content: UserContent) -> Self {
        Self {
            role: Role::User,
            content,
        }
    }

    /// Returns the message's text as it came, or its text blocks a line each; `None` without
    /// text.
    pub fn into_text(self) -> Option<String> {
        match self.content {
            UserContent::Text(text) => Some(text),
            UserContent::Blocks(blocks) => {
                let texts: Vec<String> = blocks
                    .into_iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text),
                        ContentBlock::Thinking { .. }
                        | ContentBlock::ToolUse { .. }
                        | ContentBlock::ServerToolUse { .. }
                        | ContentBlock::ToolResult { .. }
                        | ContentBlock::Image { .. }
                        | ContentBlock::Other => None,
                    })
                    .collect();
                (!texts.is_empty()).then(|| texts.join("\n"))
            }
        }
    }
}

/// What edualc reads of `~/.claude/settings.json`: the default model and mode.
#[derive(Debug, Default, Deserialize)]
pub struct ClaudeUserSettings {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permissions: Option<ClaudeUserPermissions>,
}

/// The `permissions` object of `~/.claude/settings.json`.
#[derive(Debug, Default, Deserialize)]
pub struct ClaudeUserPermissions {
    #[serde(default, rename = "defaultMode")]
    pub default_mode: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    #[default]
    User,
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A key as Claude Code 2.1.329 wrote it on Windows (2026-12-11), its token replaced.
    const KEY_2_1_329: &str = r#"{"peerToken":"0123456789abcdef0123456789abcdef","procStartFt":"134414064468955677","pidDomain":"win32:host-1"}"#;

    #[test]
    fn a_windows_key_is_read_as_claude_code_writes_it_and_as_the_record_names_its_start() {
        let key: SessionKey = serde_json::from_str(KEY_2_1_329).expect("a key");
        assert_eq!(*key.peer_token, "0123456789abcdef0123456789abcdef");
        assert_eq!(key.proc_start, "134414064468955677");
        assert_eq!(key.pid_domain.as_deref(), Some("win32:host-1"));
        assert_eq!(
            serde_json::to_value(&key).expect("written"),
            serde_json::from_str::<serde_json::Value>(KEY_2_1_329).expect("JSON"),
            "written back with Claude Code's names"
        );
        let named_as_the_record: SessionKey =
            serde_json::from_str(r#"{"peerToken":"t","procStart":"42"}"#).expect("a key");
        assert_eq!(named_as_the_record.proc_start, "42");
    }
}
