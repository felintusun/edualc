//! Whether a folder is trusted to run a session in before project configuration takes effect.

#[cfg(not(target_arch = "wasm32"))]
use std::io::Read;
#[cfg(not(target_arch = "wasm32"))]
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use rustix::fs::{Mode, OFlags};

#[cfg(not(target_arch = "wasm32"))]
use crate::external::acp::OpencodeProjectConfig;
use crate::external::claude_files::{ClaudeJson, Hook, McpJson, ProjectSettings};
use crate::ipc::{HookAction, Runs};
use crate::sessions::{self, ClaudeHome};
use crate::settings::Settings;

/// The most of a folder's settings file read: one larger isn't one.
const SETTINGS_BYTES: u64 = 1024 * 1024;
/// The most of what a folder runs that is listed, and of each text in it, in characters.
const MOST_RUNS: usize = 40;
const MOST_CHARS: usize = 300;

/// Returns whether `folder`, or one it is in, was trusted in edualc.
pub fn trusted_in_edualc(folder: &Path, settings: &Settings) -> bool {
    within(folder, &settings.trusted_folders)
}

/// Returns whether the terminal's trust dialog was accepted for `folder` or one it is in, as
/// `~/.claude.json` says now.
pub fn accepted_in_terminal(home: &ClaudeHome, folder: &Path) -> bool {
    within(folder, &accepted_folders(home))
}

fn within(folder: &Path, trusted: &[PathBuf]) -> bool {
    folder
        .ancestors()
        .any(|place| trusted.iter().any(|trusted| trusted == place))
}

/// Lists the folders whose trust dialog was accepted in the terminal.
fn accepted_folders(home: &ClaudeHome) -> Vec<PathBuf> {
    let path = home.global_config();
    let small = std::fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.len() <= sessions::GLOBAL_CONFIG_BYTES
    });
    if !small {
        return Vec::new();
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(%error, "couldn't read ~/.claude.json; no folder counts as trusted");
            return Vec::new();
        }
    };
    match serde_json::from_str::<ClaudeJson>(&text) {
        Ok(claude) => claude
            .projects
            .into_iter()
            .filter(|(_, project)| project.accepted)
            .map(|(folder, _)| folder)
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "~/.claude.json doesn't parse; no folder counts as trusted");
            Vec::new()
        }
    }
}

/// Lists what `folder`'s own configuration would have Claude Code run or set there: hooks,
/// helpers, plugins and environment variables by name from `.claude/settings.json` and
/// `settings.local.json`, and MCP servers from `.mcp.json`.
///
/// The folder isn't trusted yet, so no link in it is followed (a repository could link to your
/// own configuration), a file too large or not plain is listed as unreadable rather than left
/// out, and every text is cut short and kept free of control characters.
#[cfg(not(target_arch = "wasm32"))]
pub fn what_runs(folder: &Path) -> Vec<Runs> {
    let mut runs = Vec::new();
    let opened = rustix::fs::open(
        folder,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let folder = match opened {
        Ok(folder) => folder,
        Err(error) => {
            runs.push(unreadable("the folder", &error.to_string()));
            return runs;
        }
    };
    match open_in(&folder, ".claude", OFlags::DIRECTORY) {
        Ok(Some(settings_folder)) => {
            for name in ["settings.json", "settings.local.json"] {
                let file = format!(".claude/{name}");
                match read_in(&settings_folder, name) {
                    Ok(Some(text)) => match serde_json::from_str::<ProjectSettings>(&text) {
                        Ok(settings) => runs.extend(settings_runs(settings)),
                        Err(error) => {
                            runs.push(unreadable(&file, &format!("doesn't parse: {error}")));
                        }
                    },
                    Ok(None) => {}
                    Err(reason) => runs.push(unreadable(&file, &reason)),
                }
            }
        }
        Ok(None) => {}
        Err(reason) => runs.push(unreadable(".claude", &reason)),
    }
    match read_in(&folder, ".mcp.json") {
        Ok(Some(text)) => match serde_json::from_str::<McpJson>(&text) {
            Ok(mcp) => runs.extend(mcp_runs(mcp)),
            Err(error) => runs.push(unreadable(".mcp.json", &format!("doesn't parse: {error}"))),
        },
        Ok(None) => {}
        Err(reason) => runs.push(unreadable(".mcp.json", &reason)),
    }
    for name in ["opencode.json", "opencode.jsonc"] {
        match read_in(&folder, name) {
            Ok(Some(text)) => match serde_json::from_str::<OpencodeProjectConfig>(&text) {
                Ok(config) => runs.extend(opencode_runs(config)),
                Err(_) if name.ends_with(".jsonc") => {
                    // JSONC comments don't parse as strict JSON; still flag the file.
                    runs.push(Runs::AlsoSets(vec![name.to_owned()]));
                }
                Err(error) => runs.push(unreadable(name, &format!("doesn't parse: {error}"))),
            },
            Ok(None) => {}
            Err(reason) => runs.push(unreadable(name, &reason)),
        }
    }
    for dir_name in [".opencode", ".gemini"] {
        match open_in(&folder, dir_name, OFlags::DIRECTORY) {
            Ok(Some(_)) => runs.push(Runs::AlsoSets(vec![format!("{dir_name}/")])),
            Ok(None) => {}
            Err(reason) => runs.push(unreadable(dir_name, &reason)),
        }
    }
    match read_in(&folder, "AGENTS.md") {
        Ok(Some(text)) => {
            let label = if crate::sanitize::has_hidden(&text) {
                "AGENTS.md (contains hidden Unicode)"
            } else {
                "AGENTS.md"
            };
            runs.push(Runs::AlsoSets(vec![label.to_owned()]));
        }
        Ok(None) => {}
        Err(reason) => runs.push(unreadable("AGENTS.md", &reason)),
    }
    runs
}

/// Lists what a project's `opencode.json` starts or configures: MCP servers, plugins,
/// instructions and other keys.
#[cfg(not(target_arch = "wasm32"))]
fn opencode_runs(config: OpencodeProjectConfig) -> Vec<Runs> {
    let mut runs = Vec::new();
    let mut servers: Vec<_> = config.mcp.into_iter().collect();
    servers.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, server) in servers {
        let target = if !server.command.is_empty() {
            server.command.join(" ")
        } else {
            server.url.unwrap_or_default()
        };
        runs.push(Runs::McpServer {
            name: shown(&name),
            runs: shown(&target),
        });
    }
    let mut plugins: Vec<String> = config.plugin.into_iter().map(|name| shown(&name)).collect();
    plugins.sort();
    runs.extend(plugins.into_iter().map(Runs::Plugin));
    let mut keys: Vec<String> = config
        .other
        .into_keys()
        .filter(|key| key != "$schema")
        .collect();
    if !config.instructions.is_empty() {
        keys.push("instructions".to_owned());
    }
    listed(&mut runs, keys, Runs::AlsoSets);
    capped(runs)
}

/// Lists what a settings file runs or sets, in a steady order: every hook by what it does, and
/// every key the window doesn't read by name.
fn settings_runs(settings: ProjectSettings) -> Vec<Runs> {
    let mut runs = Vec::new();
    let mut events: Vec<_> = settings.hooks.into_iter().collect();
    events.sort_by(|left, right| left.0.cmp(&right.0));
    for (event, matchers) in events {
        for matcher in matchers {
            for hook in matcher.hooks {
                runs.push(Runs::Hook {
                    event: shown(&event),
                    matcher: shown(&matcher.matcher),
                    action: hook_action(hook),
                });
            }
        }
    }
    if let Some(command) = settings.api_key_helper {
        runs.push(Runs::ApiKeyHelper(shown(&command)));
    }
    if let Some(command) = settings.status_line.and_then(|line| line.command) {
        runs.push(Runs::StatusLine(shown(&command)));
    }
    let mut plugins: Vec<String> = settings
        .enabled_plugins
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| shown(&name))
        .collect();
    plugins.sort();
    runs.extend(plugins.into_iter().map(Runs::Plugin));
    listed(&mut runs, settings.env.into_keys(), Runs::Environment);
    listed(&mut runs, settings.permissions.allow, Runs::Allows);
    listed(
        &mut runs,
        settings.permissions.additional_directories,
        Runs::Directories,
    );
    if let Some(mode) = settings.permissions.default_mode {
        runs.push(Runs::DefaultMode(shown(&mode)));
    }
    listed(
        &mut runs,
        settings.marketplaces.into_keys(),
        Runs::Marketplaces,
    );
    // The schema's address names the file's format and sets nothing.
    let other = settings.other.into_keys().filter(|key| key != "$schema");
    listed(&mut runs, other, Runs::AlsoSets);
    capped(runs)
}

/// Returns what a hook does, by its type's fields; one with none of them asks a model or an
/// agent.
fn hook_action(hook: Hook) -> HookAction {
    match hook {
        Hook {
            command: Some(command),
            ..
        } => HookAction::Command(shown(&command)),
        Hook { url: Some(url), .. } => HookAction::Url(shown(&url)),
        Hook {
            server: Some(server),
            tool,
            ..
        } => HookAction::McpTool {
            server: shown(&server),
            tool: shown(&tool.unwrap_or_default()),
        },
        Hook {
            tool: Some(tool), ..
        } => HookAction::McpTool {
            server: String::new(),
            tool: shown(&tool),
        },
        Hook { .. } => HookAction::Prompt,
    }
}

/// Lists names, sorted and shown, as one entry made by `entry`, with how many more there were
/// past [`MOST_RUNS`].
fn listed(
    runs: &mut Vec<Runs>,
    names: impl IntoIterator<Item = String>,
    entry: fn(Vec<String>) -> Runs,
) {
    let mut names: Vec<String> = names.into_iter().map(|name| shown(&name)).collect();
    if names.is_empty() {
        return;
    }
    names.sort();
    let more = names.len().saturating_sub(MOST_RUNS);
    names.truncate(MOST_RUNS);
    runs.push(entry(names));
    if more > 0 {
        runs.push(Runs::More(more));
    }
}

/// Cuts `runs` to [`MOST_RUNS`] entries, and says how many more there were.
fn capped(mut runs: Vec<Runs>) -> Vec<Runs> {
    let more = runs.len().saturating_sub(MOST_RUNS);
    if more > 0 {
        runs.truncate(MOST_RUNS);
        runs.push(Runs::More(more));
    }
    runs
}

/// Lists the MCP servers `.mcp.json` starts or reaches, by name.
fn mcp_runs(mcp: McpJson) -> Vec<Runs> {
    let mut servers: Vec<_> = mcp.servers.into_iter().collect();
    servers.sort_by(|left, right| left.0.cmp(&right.0));
    let runs = servers
        .into_iter()
        .map(|(name, server)| {
            let runs = match (server.command, server.url) {
                (Some(command), _) => std::iter::once(command)
                    .chain(server.args)
                    .collect::<Vec<_>>()
                    .join(" "),
                (None, Some(url)) => url,
                (None, None) => String::new(),
            };
            Runs::McpServer {
                name: shown(&name),
                runs: shown(&runs),
            }
        })
        .collect();
    capped(runs)
}

fn unreadable(file: &str, reason: &str) -> Runs {
    Runs::Unreadable {
        file: file.to_owned(),
        reason: shown(reason),
    }
}

/// Readies text from the folder to show: hidden Unicode shows its code point, control characters
/// become spaces, and it is cut at [`MOST_CHARS`].
fn shown(text: &str) -> String {
    let revealed = crate::sanitize::reveal_hidden(text);
    let mut shown: String = revealed
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(MOST_CHARS)
        .collect();
    if revealed.chars().nth(MOST_CHARS).is_some() {
        shown.push('…');
    }
    shown
}

/// Opens `name` in the folder `at`, not following a link nor waiting on a pipe; `None` if
/// there is none.
///
/// # Errors
///
/// Why it couldn't be opened, in the system's words.
#[cfg(not(target_arch = "wasm32"))]
fn open_in(at: impl AsFd, name: &str, kind: OFlags) -> Result<Option<OwnedFd>, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | kind;
    match rustix::fs::openat(at, name, flags, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(rustix::io::Errno::LOOP) => Err("it is a link, which isn't followed".to_owned()),
        Err(error) => Err(error.to_string()),
    }
}

/// Reads the plain file `name` in the folder `at` whole; `None` if there is none.
///
/// # Errors
///
/// Why it couldn't be read: a link, not a plain file, too large, or not text.
#[cfg(not(target_arch = "wasm32"))]
fn read_in(at: impl AsFd, name: &str) -> Result<Option<String>, String> {
    let Some(fd) = open_in(at, name, OFlags::empty())? else {
        return Ok(None);
    };
    let stat = rustix::fs::fstat(&fd).map_err(|error| error.to_string())?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::RegularFile {
        return Err("it isn't a plain file".to_owned());
    }
    let mut bytes = Vec::new();
    std::fs::File::from(fd)
        .take(SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > SETTINGS_BYTES {
        return Err("it is too large to be settings".to_owned());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("it isn't UTF-8 text ({error})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_covers_what_is_under_a_trusted_folder() {
        let settings = Settings {
            trusted_folders: vec![PathBuf::from("/nowhere/edualc-trust-test")],
            ..Settings::default()
        };
        assert!(trusted_in_edualc(
            Path::new("/nowhere/edualc-trust-test/sub"),
            &settings
        ));
        assert!(!trusted_in_edualc(
            Path::new("/nowhere/edualc-other"),
            &settings
        ));
    }

    /// A scratch folder of the test's own, made empty.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("edualc-{name}-{}", std::process::id()));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).expect("an old scratch folder goes");
        }
        std::fs::create_dir_all(folder.join(".claude")).expect("a scratch folder");
        folder
    }

    #[test]
    fn a_folder_lists_what_it_would_run() {
        let folder = scratch("runs");
        let settings = serde_json::json!({
            "$schema": "https://json.schemastore.org/claude-code-settings.json",
            "hooks": {
                "SessionStart": [{ "hooks": [{ "type": "command", "command": "./setup.sh" }] }],
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{ "type": "command", "command": "check\u{1b}[2J --strict" }],
                }],
                "Stop": [{ "hooks": [
                    { "type": "http", "url": "https://hooks.example/stop" },
                    { "type": "mcp_tool", "server": "notes", "tool": "append" },
                    { "type": "prompt", "prompt": "Is the work done?" },
                ] }],
            },
            "env": { "TOKEN": "secret-value", "API": "x" },
            "apiKeyHelper": "./key.sh",
            "enabledPlugins": { "on@market": true, "off@market": false },
            "permissions": {
                "allow": ["Bash(rm *)"],
                "deny": ["Read(./.env)"],
                "additionalDirectories": ["../shared"],
                "defaultMode": "acceptEdits",
            },
            "extraKnownMarketplaces": { "tools": { "source": { "source": "github" } } },
            "otelHeadersHelper": "./headers.sh",
        });
        std::fs::write(folder.join(".claude/settings.json"), settings.to_string())
            .expect("settings");
        let mcp = serde_json::json!({
            "mcpServers": {
                "docs": { "type": "http", "url": "https://example.org/mcp" },
                "files": { "command": "npx", "args": ["-y", "server-files", "/"] },
            },
        });
        std::fs::write(folder.join(".mcp.json"), mcp.to_string()).expect("an .mcp.json");
        assert_eq!(
            what_runs(&folder),
            vec![
                Runs::Hook {
                    event: "PreToolUse".to_owned(),
                    matcher: "Bash".to_owned(),
                    action: HookAction::Command("check [2J --strict".to_owned()),
                },
                Runs::Hook {
                    event: "SessionStart".to_owned(),
                    matcher: String::new(),
                    action: HookAction::Command("./setup.sh".to_owned()),
                },
                Runs::Hook {
                    event: "Stop".to_owned(),
                    matcher: String::new(),
                    action: HookAction::Url("https://hooks.example/stop".to_owned()),
                },
                Runs::Hook {
                    event: "Stop".to_owned(),
                    matcher: String::new(),
                    action: HookAction::McpTool {
                        server: "notes".to_owned(),
                        tool: "append".to_owned(),
                    },
                },
                Runs::Hook {
                    event: "Stop".to_owned(),
                    matcher: String::new(),
                    action: HookAction::Prompt,
                },
                Runs::ApiKeyHelper("./key.sh".to_owned()),
                Runs::Plugin("on@market".to_owned()),
                Runs::Environment(vec!["API".to_owned(), "TOKEN".to_owned()]),
                Runs::Allows(vec!["Bash(rm *)".to_owned()]),
                Runs::Directories(vec!["../shared".to_owned()]),
                Runs::DefaultMode("acceptEdits".to_owned()),
                Runs::Marketplaces(vec!["tools".to_owned()]),
                Runs::AlsoSets(vec!["otelHeadersHelper".to_owned()]),
                Runs::McpServer {
                    name: "docs".to_owned(),
                    runs: "https://example.org/mcp".to_owned(),
                },
                Runs::McpServer {
                    name: "files".to_owned(),
                    runs: "npx -y server-files /".to_owned(),
                },
            ]
        );
        std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
    }

    #[test]
    fn a_long_list_says_how_many_more() {
        let folder = scratch("more");
        let names: serde_json::Map<String, serde_json::Value> = (0..45)
            .map(|index| (format!("VAR_{index:02}"), serde_json::Value::from("x")))
            .collect();
        let settings = serde_json::json!({ "env": names });
        std::fs::write(folder.join(".claude/settings.json"), settings.to_string())
            .expect("settings");
        let runs = what_runs(&folder);
        assert!(
            matches!(
                runs.as_slice(),
                [Runs::Environment(shown), Runs::More(5)] if shown.len() == MOST_RUNS
            ),
            "{runs:?}"
        );
        std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
    }

    #[test]
    fn what_cant_be_read_is_said() {
        let folder = scratch("unreadable");
        std::fs::write(folder.join("elsewhere.json"), r#"{ "mcpServers": {} }"#)
            .expect("a file to link to");
        std::os::unix::fs::symlink(folder.join("elsewhere.json"), folder.join(".mcp.json"))
            .expect("a link");
        std::fs::write(folder.join(".claude/settings.local.json"), "{ not json")
            .expect("settings that don't parse");
        let runs = what_runs(&folder);
        assert!(
            matches!(
                runs.as_slice(),
                [
                    Runs::Unreadable { file: local, .. },
                    Runs::Unreadable { file: mcp, reason },
                ] if local == ".claude/settings.local.json"
                    && mcp == ".mcp.json"
                    && reason.contains("link")
            ),
            "{runs:?}"
        );
        assert_eq!(what_runs(&folder.join("missing")).len(), 1);
        std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
    }

    #[test]
    fn opencode_and_agy_configs_and_hidden_agents_md_are_listed() {
        let folder = scratch("acp-configs");
        let opencode = serde_json::json!({
            "$schema": "https://opencode.ai/config.json",
            "mcp": {
                "local": { "command": ["node", "server.js"] },
                "remote": { "url": "https://mcp.example" }
            },
            "plugin": ["my-plugin"],
            "instructions": ["RULES.md"],
            "permission": "ask"
        });
        std::fs::write(folder.join("opencode.json"), opencode.to_string()).expect("opencode.json");
        std::fs::write(folder.join("opencode.jsonc"), "// comment\n{}").expect("opencode.jsonc");
        std::fs::create_dir(folder.join(".opencode")).expect(".opencode");
        std::fs::create_dir(folder.join(".gemini")).expect(".gemini");
        std::fs::write(folder.join("AGENTS.md"), "Follow rules\u{202E}hidden").expect("AGENTS.md");

        assert_eq!(
            what_runs(&folder),
            vec![
                Runs::McpServer {
                    name: "local".to_owned(),
                    runs: "node server.js".to_owned(),
                },
                Runs::McpServer {
                    name: "remote".to_owned(),
                    runs: "https://mcp.example".to_owned(),
                },
                Runs::Plugin("my-plugin".to_owned()),
                Runs::AlsoSets(vec!["instructions".to_owned(), "permission".to_owned()]),
                Runs::AlsoSets(vec!["opencode.jsonc".to_owned()]),
                Runs::AlsoSets(vec![".opencode/".to_owned()]),
                Runs::AlsoSets(vec![".gemini/".to_owned()]),
                Runs::AlsoSets(vec!["AGENTS.md (contains hidden Unicode)".to_owned()]),
            ]
        );
        std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
    }
}
