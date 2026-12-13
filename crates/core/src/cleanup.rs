//! Prompts for provider-native session cleanup sessions.

use std::path::Path;

use crate::provider::Backend;

/// A running session in the project that a cleanup session must leave alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningSession<'a> {
    pub id: &'a str,
    pub title: &'a str,
}

/// Returns the initial prompt for a session that reviews a project's older sessions for
/// `backend`, proposes what to remove, and cleans up only after you approve.
pub fn prompt(backend: Backend, folder: &Path, running: &[RunningSession<'_>]) -> String {
    let mut text = format!(
        "Review older {} sessions for the project at `{}` and propose what to clean up.\n",
        backend.program(),
        folder.display()
    );
    text.push_str("\nRules:\n");
    text.push_str("- Only inspect sessions belonging to this project.\n");
    text.push_str("- Never modify or delete this cleanup session itself.\n");
    if running.is_empty() {
        text.push_str("- Never modify or delete any currently running session.\n");
    } else {
        text.push_str("- Never modify or delete these currently running sessions:\n");
        for session in running {
            text.push_str("  - ");
            text.push_str(session.title);
            text.push_str(" (`");
            text.push_str(session.id);
            text.push_str("`)\n");
        }
    }
    text.push_str(
        "- First inspect the sessions and present a grouped proposal (for example: empty or aborted runs, stale worktrees, old finished tasks) with each session's title, age, and why you suggest removing or keeping it.\n",
    );
    text.push_str(
        "- Wait for my explicit approval (or edits to the list) before archiving, compacting, or deleting anything.\n\n",
    );
    text.push_str(provider_steps(backend));
    text
}

fn provider_steps(backend: Backend) -> &'static str {
    match backend {
        Backend::Agy => {
            "How to inspect and clean up agy sessions:\n\
             - Use agy's own `conversations` skill (`ConversationService`) or `agy conversations list` to inspect conversations for this project.\n\
             - Prefer archiving (`UpdateConversation` with `archived: true`) or compacting (`agy conversations compact`) when history may still be useful, and delete only what I approve using `DeleteConversation` or `agy conversations clean --dry-run` followed by `agy conversations clean <id...>`.\n\
             - Do not delete raw files under `~/.gemini` directly."
        }
        Backend::Opencode => {
            "How to inspect and clean up opencode sessions:\n\
             - Run `opencode session list --format json` in this project to inspect saved sessions.\n\
             - After I approve specific sessions, remove them with `opencode session delete <sessionID>` (which removes child sessions too).\n\
             - Do not edit or delete files under `~/.local/share/opencode` directly."
        }
        Backend::Cursor => {
            "How to inspect and clean up Cursor CLI sessions:\n\
             - Run `cursor-agent ls` to see this project's chats, or read them where Cursor keeps them: `chats/<MD5 of the project's absolute path>/<chat id>/store.db` in Cursor's config folder (`$CURSOR_CONFIG_DIR`, else `~/.cursor`).\n\
             - Each chat's transcript, notes and large tool output are under `projects/<the project's path, non-alphanumerics as dashes>/` (`agent-transcripts/`, `agent-notes/`, `agent-tools/`) in Cursor's data folder (`$CURSOR_DATA_DIR`, else `~/.cursor`).\n\
             - Cursor's CLI has no command to delete a chat. For each chat I approve removing, list every file and folder that belongs to it first, then remove them together; leave anything you can't tie to an approved chat."
        }
        Backend::Claude => {
            "How to inspect and clean up Claude Code sessions:\n\
             - Inspect this project's saved transcripts under `~/.claude/projects/`.\n\
             - Claude Code has no single-session delete CLI. Offer the options that fit best:\n\
               1. Tightening `cleanupPeriodDays` in `~/.claude/settings.json` so Claude Code sweeps old sessions automatically on startup.\n\
               2. `claude purge --dry-run` / `claude purge --interactive` only if I want to clear all Claude Code data for this project.\n\
               3. For specific sessions I approve removing individually, list every associated local artifact first (the `.jsonl` transcript, its `<id>/` subagent directory, and `~/.claude/file-history/<id>/` if present) before removing them together."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_name_provider_folder_running_sessions_and_native_tools() {
        let running = [RunningSession {
            id: "00000000-0000-4000-8000-000000000001",
            title: "Active work",
        }];
        let folder = Path::new("/code/demo");

        let agy = prompt(Backend::Agy, folder, &running);
        assert!(agy.contains("/code/demo"));
        assert!(agy.contains("Active work"));
        assert!(agy.contains("agy conversations clean"));
        assert!(agy.contains("Wait for my explicit approval"));

        let opencode = prompt(Backend::Opencode, folder, &[]);
        assert!(opencode.contains("opencode session list --format json"));
        assert!(opencode.contains("opencode session delete"));
        assert!(opencode.contains("Never modify or delete any currently running session."));

        let cursor = prompt(Backend::Cursor, folder, &[]);
        assert!(cursor.contains("Cursor CLI sessions"));
        assert!(cursor.contains("CURSOR_CONFIG_DIR"));

        let claude = prompt(Backend::Claude, folder, &running);
        assert!(claude.contains("cleanupPeriodDays"));
        assert!(claude.contains("claude purge --dry-run"));
        assert!(claude.contains("file-history"));
    }
}
