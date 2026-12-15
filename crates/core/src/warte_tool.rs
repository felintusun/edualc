//! Warte's own tools, which the programs call by these names.

/// A tool of Warte's, by the name a program calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::Display)]
pub enum WarteTool {
    /// Sends a message to another session; an agy session calls it as an MCP tool.
    #[strum(serialize = "mcp__warte__send_message")]
    SendMessage,
    /// Lists the sessions running; an agy session calls it as an MCP tool.
    #[strum(serialize = "mcp__warte__list_sessions")]
    ListSessions,
    /// Starts a new session in Warte's daemon; an ACP session calls it as an MCP tool.
    #[strum(serialize = "mcp__warte__start_session")]
    StartSession,
    /// Not a tool: Warte asks under this name whether another session's message may come in
    /// (see [`crate::external::tool_input::IncomingMessageInput`]).
    #[strum(serialize = "warte_incoming_message")]
    IncomingMessage,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::wire::ToolName;

    #[test]
    fn wartes_tools_keep_their_names_in_calls() {
        for (tool, name) in [
            (WarteTool::SendMessage, "mcp__warte__send_message"),
            (WarteTool::ListSessions, "mcp__warte__list_sessions"),
            (WarteTool::StartSession, "mcp__warte__start_session"),
            (WarteTool::IncomingMessage, "warte_incoming_message"),
        ] {
            let read = ToolName::from(name.to_owned());
            assert_eq!(read, ToolName::Warte(tool));
            assert_eq!(String::from(read), name);
        }
        for other in ["Warte", "{0}", "SendMessage"] {
            assert_ne!(
                std::mem::discriminant(&ToolName::from(other.to_owned())),
                std::mem::discriminant(&ToolName::Warte(WarteTool::SendMessage)),
                "{other}"
            );
        }
    }
}
