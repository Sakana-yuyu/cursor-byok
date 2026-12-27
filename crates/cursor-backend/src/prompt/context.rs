//! What the client says about the machine, the workspace and the person's own
//! rules and tools.

use std::collections::BTreeMap;

use cursor_proto::agent::v1 as agent;

use crate::model::go_json;
use crate::model::types::Message;

use super::{escape_xml, message};

/// Longest description of a custom subagent, in characters.
const DESCRIPTION_CHARS: usize = 800;

/// Keeps client-provided and scanned skill catalogs additive.
pub const SKILL_USAGE_INSTRUCTIONS: &str = "Skills provide specialized capabilities. All <agent_skills> and <available_skills> sections are additive catalogs, not mutually exclusive allowlists. When a skill is relevant or the user explicitly requests it (for example /skill-name or $skill-name), read its SKILL.md with the Read tool and follow its instructions. Reading and following SKILL.md is how skills are invoked; no separate skill tool or registration step is required. If an explicitly requested skill is absent from these catalogs, locate its SKILL.md in the workspace or configured skill directories and read it before deciding it is unavailable; do not reject it solely because it is missing from one list. Respect explicit disabled-skill settings. Use skills silently as part of your normal workflow; do not announce, list, or explain which skill you are using unless the user asks.";

/// The request context as one message. `today` is the local date, written like
/// `Monday Jan 2, 2006`.
pub fn request_context_messages(context: &agent::RequestContext, today: &str) -> Option<Message> {
    let sections: Vec<_> = [
        user_info(context, today),
        transcripts(context),
        rules(context),
        subagents(context),
        skills(context),
        mcp(context),
        tagged("user_intent_summary", &context.user_intent_summary),
        tagged(
            "hooks_additional_context",
            &context.hooks_additional_context,
        ),
        file_contents(context),
        tagged(
            "commit_attribution_message",
            &context.commit_attribution_message,
        ),
        tagged("pr_attribution_message", &context.pr_attribution_message),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!sections.is_empty()).then(|| message("user", sections.join("\n\n")))
}

fn tagged(tag: &str, text: &Option<String>) -> Option<String> {
    let text = text.as_deref()?.trim();
    (!text.is_empty()).then(|| format!("<{tag}>\n{text}\n</{tag}>"))
}

fn user_info(context: &agent::RequestContext, today: &str) -> Option<String> {
    let env = context.env.as_ref()?;
    let labelled = |label: &str, value: &str| {
        let value = value.trim();
        (!value.is_empty()).then(|| format!("{label}: {value}"))
    };
    let workspaces: Vec<_> = env
        .workspace_paths
        .iter()
        .map(|path| path.trim())
        .filter(|path| !path.is_empty())
        .collect();
    let workspaces = match workspaces.as_slice() {
        [] => String::new(),
        [only] => format!("Workspace Path: {only}"),
        several => format!("Workspace Paths:\n- {}", several.join("\n- ")),
    };
    let repository = match context.repository_info.first() {
        None => "Unknown",
        Some(first) if first.is_local => "Yes",
        Some(_) => "No",
    };
    let lines: Vec<_> = [
        labelled("OS Version", &env.os_version),
        labelled("Shell", &env.shell),
        // Kept even when every path is blank, as Go does.
        (!env.workspace_paths.is_empty()).then_some(workspaces),
        Some(format!("Is directory a git repo: {repository}")),
        Some(format!("Today's date: {today}")),
        labelled("Terminals folder", &env.terminals_folder),
    ]
    .into_iter()
    .flatten()
    .collect();
    Some(format!("<user_info>\n{}\n</user_info>", lines.join("\n\n")))
}

fn transcripts(context: &agent::RequestContext) -> Option<String> {
    let folder = context.env.as_ref()?.agent_transcripts_folder.trim();
    (!folder.is_empty()).then(|| {
        format!(
            "<agent_transcripts>\nAgent transcripts (past chats) live in {folder}. They have names like <uuid>.jsonl, cite them to the user as [<title for chat <=6 words>](<uuid excluding .jsonl>). NEVER cite subagent transcripts/IDs; you can only cite parent uuids. Don't discuss the folder structure.\n</agent_transcripts>"
        )
    })
}

fn rules(context: &agent::RequestContext) -> Option<String> {
    if context.rules.is_empty() && context.non_file_rules.is_empty() {
        return None;
    }
    let mut lines = vec![
        "<rules>".to_string(),
        "The rules section has a number of possible rules/memories/context that you should consider. In each subsection, we provide instructions about what information the subsection contains and how you should consider/follow the contents of the subsection.".into(),
        String::new(),
        r#"<user_rules description="These are rules set by the user that you should follow if appropriate.">"#.into(),
    ];
    let mut seen = Vec::new();
    for rule in context.rules.iter().chain(&context.non_file_rules) {
        let content = rule.content.trim();
        if !content.is_empty() && !seen.contains(&content) {
            seen.push(content);
            lines.push(format!("<user_rule>{content}</user_rule>"));
        }
    }
    lines.push("</user_rules>".into());
    lines.push("</rules>".into());
    Some(lines.join("\n"))
}

/// Names and summaries only: a subagent's prompt is loaded by the client when
/// it is started, and stays out of this conversation.
fn subagents(context: &agent::RequestContext) -> Option<String> {
    if context.custom_subagents.is_empty() {
        return None;
    }
    let mut lines = vec![
        "<custom_subagents>".to_string(),
        "The following custom subagents are available. Use the Task tool with the matching subagent type name when a task fits their purpose.".into(),
        String::new(),
    ];
    for subagent in &context.custom_subagents {
        let name = subagent.name.trim();
        if name.is_empty() {
            continue;
        }
        let mut entry = format!("- {name}");
        let description = subagent.description.trim();
        if !description.is_empty() {
            entry.push_str(": ");
            entry.push_str(&shortened(description));
        }
        if !subagent.tools.is_empty() {
            entry.push_str(&format!(" (tools: {})", subagent.tools.join(", ")));
        }
        lines.push(entry);
    }
    lines.push("</custom_subagents>".into());
    Some(lines.join("\n"))
}

fn shortened(text: &str) -> String {
    const NOTICE: &str = "\n\n[truncated]";
    if text.chars().count() <= DESCRIPTION_CHARS {
        return text.into();
    }
    let kept: String = text
        .chars()
        .take(DESCRIPTION_CHARS - NOTICE.len())
        .collect();
    kept + NOTICE
}

fn skills(context: &agent::RequestContext) -> Option<String> {
    let listed = context
        .agent_skills
        .iter()
        .map(|skill| (&skill.full_path, &skill.description));
    let described = context
        .skill_options
        .iter()
        .flat_map(|options| &options.skill_descriptors)
        .map(|skill| (&skill.readme_file_path, &skill.description));

    let mut seen = Vec::new();
    let mut entries = Vec::new();
    for (path, description) in listed.chain(described) {
        let (path, description) = (path.trim(), description.trim());
        if path.is_empty() || description.is_empty() || seen.contains(&path) {
            continue;
        }
        seen.push(path);
        entries.push(format!(
            "<agent_skill fullPath=\"{}\">{}</agent_skill>",
            escape_xml(path),
            escape_xml(description)
        ));
    }
    if entries.is_empty() {
        return None;
    }
    let mut lines = vec![
        "<agent_skills>".to_string(),
        SKILL_USAGE_INSTRUCTIONS.into(),
        String::new(),
        r#"<available_skills description="Skills the agent can use. Use the Read tool with the provided absolute path to fetch full contents.">"#.into(),
    ];
    lines.extend(entries);
    lines.push("</available_skills>".into());
    lines.push("</agent_skills>".into());
    Some(lines.join("\n\n"))
}

fn optional(text: &Option<String>) -> &str {
    text.as_deref().unwrap_or_default().trim()
}

fn mcp(context: &agent::RequestContext) -> Option<String> {
    let options = context.mcp_file_system_options.as_ref()?;
    if !options.enabled && options.mcp_descriptors.is_empty() {
        return None;
    }
    let mut root = options.workspace_project_dir.trim().to_string();
    if root.is_empty() {
        // Failing that, the folder that holds the first server's folder.
        root = options
            .mcp_descriptors
            .iter()
            .find_map(|server| {
                let folder = optional(&server.folder_path);
                let suffix = format!("/{}", server.server_identifier);
                (!folder.is_empty()).then(|| {
                    folder
                        .strip_suffix(&suffix)
                        .unwrap_or(folder)
                        .trim_end_matches('/')
                        .to_string()
                })
            })
            .unwrap_or_default();
    }
    if root.is_empty() {
        return None;
    }
    let root = format!("{}/mcps", root.trim_end_matches('/'));

    let mut servers = Vec::new();
    let mut descriptors = Vec::new();
    for server in &options.mcp_descriptors {
        let mut id = server.server_identifier.trim();
        if id.is_empty() {
            id = server.server_name.trim();
        }
        if id.is_empty() {
            continue;
        }
        let folder = match optional(&server.folder_path) {
            "" => format!("{root}/{id}"),
            folder => folder.to_string(),
        };
        servers.push(format!(
            "<mcp_file_system_server name=\"{}\" folderPath=\"{}\">{}</mcp_file_system_server>",
            escape_xml(id),
            escape_xml(&folder),
            escape_xml(id)
        ));
        descriptors.extend(server_descriptor(server, id, &folder));
    }
    if servers.is_empty() {
        return None;
    }
    let embedded = descriptors.join("\n\n");
    let embedded = match embedded.trim() {
        "" => String::new(),
        joined => format!(
            "\n\nEmbedded MCP descriptors:\n\n<mcp_embedded_descriptors>{joined}</mcp_embedded_descriptors>"
        ),
    };
    let servers = servers.join("\n\n");
    Some(format!(
        "<mcp_file_system>\n\n## MCP Tool Access\n\nYou have access to MCP tools through the MCP FileSystem. Embedded MCP tool descriptors below already satisfy the schema-discovery requirement when present. Only browse descriptor files under {root}/<server>/tools/ when a server below does not include the tool you need.\n\n## MCP Resource Access\n\nYou also have access to MCP resources through the MCP FileSystem. Resource descriptors live under {root}/<server>/resources/.\n\nAvailable MCP servers:\n\n<mcp_file_system_servers>{servers}</mcp_file_system_servers>{embedded}\n</mcp_file_system>"
    ))
}

fn server_descriptor(server: &agent::McpDescriptor, id: &str, folder: &str) -> Option<String> {
    let tools: Vec<_> = server
        .tools
        .iter()
        .filter_map(|tool| {
            let name = tool.tool_name.trim();
            if name.is_empty() {
                return None;
            }
            let mut entry = format!("<mcp_tool name=\"{}\">", escape_xml(name));
            let schema = tool
                .input_schema
                .as_ref()
                .and_then(json)
                .map(|schema| go_json::encode(&schema))
                .unwrap_or_default();
            for (tag, text) in [
                ("definition_path", optional(&tool.definition_path)),
                ("description", optional(&tool.description)),
                ("input_schema", schema.as_str()),
            ] {
                if !text.is_empty() {
                    entry.push_str(&format!("\n<{tag}>{}</{tag}>", escape_xml(text)));
                }
            }
            entry.push_str("\n</mcp_tool>");
            Some(entry)
        })
        .collect();
    let instructions = optional(&server.server_use_instructions);
    if tools.is_empty() && instructions.is_empty() {
        return None;
    }
    let name = match server.server_name.trim() {
        "" => id,
        name => name,
    };
    let mut lines = vec![format!(
        "<mcp_server_descriptor name=\"{}\" identifier=\"{}\" folderPath=\"{}\">",
        escape_xml(name),
        escape_xml(id),
        escape_xml(folder)
    )];
    if !instructions.is_empty() {
        lines.push(format!(
            "<server_use_instructions>{}</server_use_instructions>",
            escape_xml(instructions)
        ));
    }
    if !tools.is_empty() {
        lines.push("<tools>".into());
        lines.push(tools.join("\n"));
        lines.push("</tools>".into());
    }
    lines.push("</mcp_server_descriptor>".into());
    Some(lines.join("\n"))
}

/// A `google.protobuf.Value` as JSON; `None` where it holds nothing JSON can
/// say, such as no value at all.
fn json(value: &prost_types::Value) -> Option<serde_json::Value> {
    use prost_types::value::Kind;
    use serde_json::Value as Json;

    Some(match value.kind.as_ref()? {
        Kind::NullValue(_) => Json::Null,
        Kind::BoolValue(flag) => (*flag).into(),
        Kind::NumberValue(number) => Json::Number(serde_json::Number::from_f64(*number)?),
        Kind::StringValue(text) => text.as_str().into(),
        Kind::ListValue(list) => Json::Array(list.values.iter().map(json).collect::<Option<_>>()?),
        Kind::StructValue(fields) => Json::Object(
            fields
                .fields
                .iter()
                .map(|(key, value)| Some((key.clone(), json(value)?)))
                .collect::<Option<_>>()?,
        ),
    })
}

/// Attached files, ordered by path.
fn file_contents(context: &agent::RequestContext) -> Option<String> {
    let mut files = BTreeMap::new();
    let mut paths: Vec<_> = context.file_contents.keys().collect();
    // Of two paths that differ only in space around them, the first is taken.
    paths.sort();
    for path in paths {
        let content = &context.file_contents[path];
        let path = path.trim();
        if !path.is_empty() && !content.trim().is_empty() {
            files.entry(path).or_insert(content);
        }
    }
    let entries: Vec<_> = files
        .into_iter()
        .map(|(path, content)| format!("<file path={:?}>\n{content}\n</file>", escape_xml(path)))
        .collect();
    (!entries.is_empty()).then(|| {
        let entries = entries.join("\n\n");
        format!("<current_file_contents>\n{entries}\n</current_file_contents>")
    })
}
