//! Which tools a mode offers (Go `tool_catalog.go`).

use cursor_proto::agent::v1::AgentMode;

const AGENT: &[&str] = &[
    "AskQuestion",
    "CallMcpTool",
    "Delete",
    "FetchMcpResource",
    "GenerateImage",
    "Glob",
    "Grep",
    "Ls",
    "PatchEdit",
    "Read",
    "ReadLints",
    "Shell",
    "AwaitShell",
    "WriteShellStdin",
    "ForceBackgroundShell",
    "SwitchMode",
    "Task",
    "TodoWrite",
    "ReadTodos",
    "GitDiff",
    "GetMcpTools",
    "SearchConversations",
    "WebFetch",
    "WebSearch",
    "Write",
    "Fetch",
    "RecordScreen",
    "ComputerUse",
    "ForceBackgroundSubagent",
    "SubagentAwait",
    "CreatePr",
    "UpdatePr",
    "SeeImage",
    "send_final_summary",
];

const MULTITASK: &[&str] = &[
    "AskQuestion",
    "CallMcpTool",
    "Delete",
    "FetchMcpResource",
    "GenerateImage",
    "Glob",
    "Grep",
    "Ls",
    "PatchEdit",
    "Read",
    "ReadLints",
    "Shell",
    "AwaitShell",
    "WriteShellStdin",
    "ForceBackgroundShell",
    "SwitchMode",
    "Task",
    "TodoWrite",
    "ReadTodos",
    "GitDiff",
    "GetMcpTools",
    "SearchConversations",
    "WebFetch",
    "WebSearch",
    "Write",
    "Fetch",
    "RecordScreen",
    "ComputerUse",
    "ForceBackgroundSubagent",
    "SubagentAwait",
    "CreatePr",
    "UpdatePr",
    "SeeImage",
];

const DEBUG: &[&str] = &[
    "AskQuestion",
    "CallMcpTool",
    "Delete",
    "FetchMcpResource",
    "Glob",
    "Grep",
    "Ls",
    "PatchEdit",
    "Read",
    "ReadLints",
    "Shell",
    "AwaitShell",
    "WriteShellStdin",
    "ForceBackgroundShell",
    "Task",
    "TodoWrite",
    "ReadTodos",
    "GitDiff",
    "GetMcpTools",
    "SearchConversations",
    "WebFetch",
    "WebSearch",
    "Write",
    "Fetch",
    "RecordScreen",
    "ComputerUse",
    "ForceBackgroundSubagent",
    "SubagentAwait",
    "CreatePr",
    "UpdatePr",
];

const ASK: &[&str] = &[
    "AskQuestion",
    "CallMcpTool",
    "Delete",
    "FetchMcpResource",
    "Glob",
    "Grep",
    "Ls",
    "PatchEdit",
    "Read",
    "ReadLints",
    "Shell",
    "AwaitShell",
    "WriteShellStdin",
    "ForceBackgroundShell",
    "Task",
    "TodoWrite",
    "ReadTodos",
    "GitDiff",
    "GetMcpTools",
    "SearchConversations",
    "WebFetch",
    "WebSearch",
    "Write",
    "Fetch",
    "RecordScreen",
    "ComputerUse",
    "ForceBackgroundSubagent",
    "SubagentAwait",
    "CreatePr",
    "UpdatePr",
    "SeeImage",
];

const PLAN: &[&str] = &[
    "AskQuestion",
    "CallMcpTool",
    "CreatePlan",
    "FetchMcpResource",
    "Glob",
    "Grep",
    "Ls",
    "Read",
    "ReadLints",
    "Shell",
    "AwaitShell",
    "WriteShellStdin",
    "ForceBackgroundShell",
    "Task",
    "TodoWrite",
    "ReadTodos",
    "GitDiff",
    "GetMcpTools",
    "SearchConversations",
    "WebFetch",
    "WebSearch",
    "SeeImage",
    "SubagentAwait",
];

/// A child conversation (a task given to a subagent) never gets these: it
/// must not start more children, ask the user, search conversations the
/// client will not serve it, or end with a short summary instead of its full
/// answer.
const CHILD_DISALLOWED: &[&str] = &[
    "AskQuestion",
    "Task",
    "ForceBackgroundSubagent",
    "SubagentAwait",
    "send_final_summary",
    "SearchConversations",
];

/// Offered to a child conversation only: they write to the parent's task
/// card, which a top-level conversation does not have.
const CHILD_ONLY: &[&str] = &["UpdateCurrentStep"];

fn for_mode(mode: AgentMode) -> Option<&'static [&'static str]> {
    match mode {
        AgentMode::Agent => Some(AGENT),
        AgentMode::Ask => Some(ASK),
        AgentMode::Plan => Some(PLAN),
        AgentMode::Debug => Some(DEBUG),
        AgentMode::Multitask => Some(MULTITASK),
        _ => None,
    }
}

/// Whether a conversation with this subagent type (empty for a top-level
/// one) in this mode may call the tool. A child conversation does not go by
/// its mode: it gets the agent's tools less those children must not have.
pub fn is_allowed_in_mode(mode: AgentMode, subagent_type: &str, tool_name: &str) -> bool {
    let tool = tool_name.trim();
    if tool.is_empty() {
        return false;
    }
    if !subagent_type.trim().is_empty() {
        if CHILD_DISALLOWED.contains(&tool) {
            return false;
        }
        return CHILD_ONLY.contains(&tool) || AGENT.contains(&tool);
    }
    for_mode(mode).is_some_and(|tools| tools.contains(&tool))
}

/// Whether the tool is one of those built in, in some mode.
pub fn is_known_built_in(tool_name: &str) -> bool {
    let tool = tool_name.trim();
    [AGENT, CHILD_ONLY, MULTITASK, DEBUG, ASK, PLAN]
        .iter()
        .any(|tools| tools.contains(&tool))
}
