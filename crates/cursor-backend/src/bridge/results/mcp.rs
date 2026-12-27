//! Results from MCP servers: tool calls, resources and the client's view of the
//! servers themselves.

use cursor_proto::agent::v1 as agent;
use regex::{Regex, RegexBuilder};

use agent::list_mcp_resources_exec_result::{McpResource, Result as List};
use agent::mcp_tool_result::Result as Tool;
use agent::mcp_tool_result_content_item::Content as Item;
use agent::read_mcp_resource_exec_result::Result as Resource;
use agent::read_mcp_resource_success::Content as Body;

use super::super::args::{self, Args};
use super::super::{ToolInvocation, field};
use super::{Card, prefix, truncate};

/// Most that one result may replay to the model.
const BYTES: usize = 32 * 1024;
const CONTENT_ITEMS: usize = 20;
const RESOURCES: usize = 200;
const RESOURCE_DESCRIPTION: usize = 1024;
const RECOVERY_SCHEMA: usize = 8 * 1024;
const RECOVERY_TOOLS: usize = 50;
const SERVERS: usize = 50;
const SERVER_TOOLS: usize = 200;
const TOOL_SCHEMA: usize = 4 * 1024;
const CATALOG_DESCRIPTION: usize = 200;
const DETAIL_DESCRIPTION: usize = 4 * 1024;

fn notice(what: &str, limit: usize, shown: usize, original: usize) -> String {
    format!(
        "[truncated: {what} result exceeded {limit} bytes; showing {shown} of {original} bytes]"
    )
}

/// Compact protobuf JSON of `google.protobuf` values, for measuring and for
/// showing schemas. `None` where a value holds nothing JSON can say.
mod protojson {
    use prost_types::value::Kind;

    pub fn string(text: &str) -> String {
        serde_json::Value::from(text).to_string()
    }

    fn number(n: f64) -> Option<String> {
        if !n.is_finite() {
            return None;
        }
        if n == 0.0 || (1e-6..1e21).contains(&n.abs()) {
            return Some(n.to_string());
        }
        let text = format!("{n:e}");
        Some(match text.split_once('e') {
            Some((digits, exponent)) if !exponent.starts_with('-') => {
                format!("{digits}e+{exponent}")
            }
            _ => text,
        })
    }

    pub fn value(value: &prost_types::Value) -> Option<String> {
        Some(match value.kind.as_ref()? {
            Kind::NullValue(_) => "null".into(),
            Kind::BoolValue(flag) => flag.to_string(),
            Kind::NumberValue(n) => number(*n)?,
            Kind::StringValue(text) => string(text),
            Kind::ListValue(list) => {
                let items: Option<Vec<_>> = list.values.iter().map(self::value).collect();
                format!("[{}]", items?.join(","))
            }
            Kind::StructValue(fields) => object(fields)?,
        })
    }

    pub fn object(fields: &prost_types::Struct) -> Option<String> {
        let fields: Option<Vec<_>> = fields
            .fields
            .iter()
            .map(|(key, item)| Some(format!("{}:{}", string(key), value(item)?)))
            .collect();
        Some(format!("{{{}}}", fields?.join(",")))
    }
}

fn added(text: String, line: &str) -> String {
    let line = line.trim();
    if line.is_empty() {
        text
    } else if text.trim().is_empty() {
        line.to_string()
    } else {
        format!("{text}\n{line}")
    }
}

/// What the client learned about a tool definition that no longer fits.
fn recovery(recovery: Option<&agent::McpRecovery>) -> String {
    use agent::mcp_recovery::Outcome;

    let Some(recovery) = recovery else {
        return String::new();
    };
    let mut lines = Vec::new();
    lines.extend(
        match Outcome::try_from(recovery.outcome) {
            Ok(Outcome::Changed) => {
                Some("The MCP tool definition has changed; retry with the updated input schema.")
            }
            Ok(Outcome::Removed) => Some("The MCP tool no longer exists on this server."),
            Ok(Outcome::Unchanged) => {
                Some("The MCP tool definition is unchanged; check the arguments before retrying.")
            }
            Ok(Outcome::RefreshFailed) => Some("Refreshing the MCP tool definitions failed."),
            _ => None,
        }
        .map(String::from),
    );
    let schema = recovery
        .fresh_input_schema_json
        .as_deref()
        .unwrap_or_default()
        .trim();
    if !schema.is_empty() {
        lines.push(format!(
            "Updated input schema: {}",
            truncate("MCP input schema", schema, RECOVERY_SCHEMA)
        ));
    }
    let tools = &recovery.available_tools;
    if !tools.is_empty() {
        let shown = &tools[..tools.len().min(RECOVERY_TOOLS)];
        let mut line = format!("Available tools: {}", shown.join(", "));
        if tools.len() > shown.len() {
            line.push_str(&format!(" (and {} more)", tools.len() - shown.len()));
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn policy(reason: Option<i32>) -> &'static str {
    use agent::McpPolicyBlockedReason as Reason;

    match Reason::try_from(reason.unwrap_or_default()) {
        Ok(Reason::McpServersOff) => "Policy blocked reason: MCP servers are turned off by policy.",
        Ok(Reason::McpAllowlist) => "Policy blocked reason: MCP server is not on the allowlist.",
        Ok(Reason::CloudAgentAllowlist) => {
            "Policy blocked reason: MCP server is not on the cloud agent allowlist."
        }
        Ok(Reason::Denylist) => "Policy blocked reason: MCP server is on the denylist.",
        Ok(Reason::AppliesTo) => {
            "Policy blocked reason: MCP server policy does not apply to this context."
        }
        Ok(Reason::ToolAccess) => {
            "Policy blocked reason: access to this MCP tool is blocked by policy."
        }
        _ => "",
    }
}

/// The client's answer in the shape the chat keeps.
fn converted(result: Option<&agent::McpResult>) -> agent::McpToolResult {
    use agent::mcp_result::Result as In;

    let failed = |error: String| {
        Tool::Error(agent::McpToolError {
            error,
            ..Default::default()
        })
    };
    let result = match result.map(|r| r.result.as_ref()) {
        None => failed("mcp result missing".into()),
        Some(Some(In::Success(s))) => Tool::Success(s.clone()),
        Some(Some(In::Error(e))) => {
            let mut text = e.error.clone();
            // The chat has nowhere else to say these, and the model needs them.
            if e.needs_auth == Some(true) {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str("MCP authentication required (needs_auth=true).");
            }
            if let Some(status) = e.http_status.filter(|&s| s > 0) {
                text = added(text, &format!("HTTP status: {status}"));
            }
            if let Some(delay) = e.retry_after_ms.filter(|&d| d > 0) {
                text = added(text, &format!("Retry after: {delay}ms"));
            }
            text = added(text, policy(e.policy_blocked_reason));
            text = added(text, &recovery(e.recovery.as_ref()));
            failed(text)
        }
        Some(Some(In::Rejected(e))) => Tool::Rejected(e.clone()),
        Some(Some(In::PermissionDenied(e))) => Tool::PermissionDenied(e.clone()),
        Some(Some(In::ToolNotFound(e))) => failed(added(
            format!("tool not found: {}", e.name),
            &recovery(e.recovery.as_ref()),
        )),
        Some(_) => failed("unknown mcp result".into()),
    };
    agent::McpToolResult {
        result: Some(result),
    }
}

fn text_item(text: String) -> agent::McpToolResultContentItem {
    agent::McpToolResultContentItem {
        content: Some(Item::Text(agent::McpTextContent {
            text,
            ..Default::default()
        })),
    }
}

/// Cuts everything oversized in a successful answer, and says what was cut.
fn shorten(success: &mut agent::McpSuccess) {
    let mut notices = Vec::new();
    if let Some(length) = success
        .structured_content
        .as_ref()
        .and_then(protojson::object)
        .map(|json| json.len())
        .filter(|&length| length > BYTES)
    {
        use prost_types::value::Kind;
        let field = |name: &str, kind| (name.to_string(), prost_types::Value { kind: Some(kind) });
        success.structured_content = Some(prost_types::Struct {
            fields: [
                field("_truncated", Kind::BoolValue(true)),
                field("original_json_bytes", Kind::NumberValue(length as f64)),
                field("limit_bytes", Kind::NumberValue(BYTES as f64)),
            ]
            .into(),
        });
        notices.push(notice("MCP structured_content", BYTES, 0, length));
    }
    if let Some(document) = &mut success.mcp_app_document {
        let original = document.text.len();
        if original > BYTES {
            document.text = truncate("MCP app_document text", &document.text, BYTES);
            notices.push(notice(
                "MCP app_document text",
                BYTES,
                document.text.len(),
                original,
            ));
        }
        if let Some(meta) = &mut document.meta_json
            && meta.len() > BYTES
        {
            let original = meta.len();
            *meta = truncate("MCP app_document meta_json", meta, BYTES);
            notices.push(notice(
                "MCP app_document meta_json",
                BYTES,
                meta.len(),
                original,
            ));
        }
    }

    let mut content = std::mem::take(&mut success.content);
    if content.len() > CONTENT_ITEMS {
        notices.push(format!(
            "[truncated: MCP content items exceeded {CONTENT_ITEMS} items; showing {CONTENT_ITEMS} of {} items]",
            content.len()
        ));
        content.truncate(CONTENT_ITEMS);
    }
    let (mut shown, mut original, mut cut) = (0, 0, false);
    let mut kept = Vec::with_capacity(content.len());
    for mut item in content {
        match &mut item.content {
            Some(Item::Text(text)) => {
                let length = text.text.len();
                original += length;
                let one = truncate("MCP content item", &text.text, BYTES);
                let remaining = BYTES.saturating_sub(shown);
                if remaining == 0 {
                    cut = true;
                    continue;
                }
                text.text = truncate("MCP text", &one, remaining);
                cut |= text.text.len() < length;
                shown += text.text.len();
            }
            Some(Item::Image(image)) if image.data.len() > BYTES => {
                let length = image.data.len();
                image.data.truncate(BYTES);
                notices.push(notice("MCP image data", BYTES, BYTES, length));
            }
            _ => {}
        }
        kept.push(item);
    }
    if cut {
        notices.push(notice("MCP text", BYTES, shown, original));
    }
    kept.extend(notices.into_iter().map(text_item));
    success.content = kept;
}

pub(super) fn call(
    arguments: &str,
    tool_call_id: &str,
    result: Option<&agent::McpResult>,
) -> (String, Card) {
    let mut result = converted(result);
    if let Some(Tool::Success(success)) = &mut result.result {
        shorten(success);
    }
    let payload = match &result.result {
        Some(Tool::Success(s)) => format!("mcp success content={}", s.content.len()),
        Some(Tool::Error(e)) => e.error.clone(),
        Some(Tool::Rejected(e)) => e.reason.clone(),
        Some(Tool::PermissionDenied(e)) => e.error.clone(),
        _ => "unknown mcp result".into(),
    };
    let invocation = ToolInvocation {
        call_id: tool_call_id.into(),
        name: String::new(),
        arguments: arguments.into(),
    };
    let call = agent::McpToolCall {
        args: Some(
            super::super::mcp(&invocation).unwrap_or_else(|_| agent::McpArgs {
                tool_call_id: tool_call_id.into(),
                ..Default::default()
            }),
        ),
        result: Some(result),
        ..Default::default()
    };
    (payload, Card::McpToolCall(call))
}

/// A string argument for display: a wrongly typed one shows as empty.
fn shown(args: &Args, name: &str) -> String {
    field(args, name)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn resource_json(resource: &McpResource) -> String {
    let mut fields = Vec::new();
    let mut add = |name: &str, text: &str| {
        fields.push(format!("\"{name}\":{}", protojson::string(text)));
    };
    if !resource.uri.is_empty() {
        add("uri", &resource.uri);
    }
    for (name, text) in [
        ("name", &resource.name),
        ("description", &resource.description),
        ("mimeType", &resource.mime_type),
    ] {
        if let Some(text) = text {
            add(name, text);
        }
    }
    if !resource.server.is_empty() {
        add("server", &resource.server);
    }
    if !resource.annotations.is_empty() {
        let mut pairs: Vec<_> = resource.annotations.iter().collect();
        pairs.sort();
        let pairs: Vec<_> = pairs
            .into_iter()
            .map(|(k, v)| format!("{}:{}", protojson::string(k), protojson::string(v)))
            .collect();
        fields.push(format!("\"annotations\":{{{}}}", pairs.join(",")));
    }
    format!("{{{}}}", fields.join(","))
}

fn shorten_list(resources: &mut Vec<McpResource>) {
    let original = resources.len();
    resources.truncate(RESOURCES);
    for resource in resources.iter_mut() {
        resource.description = resource
            .description
            .take()
            .map(|d| truncate("MCP resource description", &d, RESOURCE_DESCRIPTION))
            .filter(|d| !d.is_empty());
    }
    // Drop from the end until the whole answer, as JSON, fits.
    let lengths: Vec<_> = resources.iter().map(|r| resource_json(r).len()).collect();
    let around = r#"{"success":{"resources":[]}}"#.len();
    let mut total = around + lengths.iter().sum::<usize>() + lengths.len().saturating_sub(1);
    let mut kept = lengths.len();
    while kept > 0 && total > BYTES {
        kept -= 1;
        total -= lengths[kept] + usize::from(kept > 0);
    }
    resources.truncate(kept);
    if kept < original {
        let (limit, unit) = if kept < RESOURCES {
            (BYTES, "bytes")
        } else {
            (RESOURCES, "resources")
        };
        resources.push(McpResource {
            uri: "truncated:list-mcp-resources".into(),
            name: Some("truncated".into()),
            description: Some(format!(
                "[truncated: ListMcpResources result exceeded {limit} {unit}; showing {kept} of {original} resources]"
            )),
            ..Default::default()
        });
    }
}

pub(super) fn list(
    args: &Args,
    result: Option<&agent::ListMcpResourcesExecResult>,
) -> (String, Card) {
    let mut result = result.cloned();
    if let Some(List::Success(s)) = result.as_mut().and_then(|r| r.result.as_mut()) {
        shorten_list(&mut s.resources);
    }
    let payload = match result.as_ref().map(|r| r.result.as_ref()) {
        None => "list mcp resources result missing".into(),
        Some(Some(List::Success(s))) => {
            format!("list mcp resources success count={}", s.resources.len())
        }
        Some(Some(List::Error(e))) => e.error.clone(),
        Some(Some(List::Rejected(e))) => e.reason.clone(),
        Some(None) => "unknown list mcp resources result".into(),
    };
    let server = shown(args, "server");
    let call = agent::ListMcpResourcesToolCall {
        args: Some(agent::ListMcpResourcesExecArgs {
            server: (!server.is_empty()).then_some(server),
        }),
        result,
    };
    (payload, Card::ListMcpResourcesToolCall(call))
}

pub(super) fn read(
    args: &Args,
    result: Option<&agent::ReadMcpResourceExecResult>,
) -> (String, Card) {
    let mut result = result.cloned();
    if let Some(Resource::Success(s)) = result.as_mut().and_then(|r| r.result.as_mut()) {
        match &s.content {
            Some(Body::Text(text)) if !text.is_empty() => {
                s.content = Some(Body::Text(truncate("FetchMcpResource", text, BYTES)));
            }
            Some(Body::Blob(blob)) if blob.len() > BYTES => {
                s.content = Some(Body::Text(notice(
                    "FetchMcpResource blob",
                    BYTES,
                    0,
                    blob.len(),
                )));
            }
            _ => {}
        }
    }
    let payload = match result.as_ref().map(|r| r.result.as_ref()) {
        None => "read mcp resource result missing".into(),
        Some(Some(Resource::Success(s))) => match &s.content {
            Some(Body::Text(text)) if !text.trim().is_empty() => text.trim().to_string(),
            Some(Body::Blob(blob)) if !blob.is_empty() => {
                format!("read mcp resource blob={}", blob.len())
            }
            _ => format!("read mcp resource success uri={}", s.uri),
        },
        Some(Some(Resource::Error(e))) => e.error.clone(),
        Some(Some(Resource::Rejected(e))) => e.reason.clone(),
        Some(Some(Resource::NotFound(e))) => format!("mcp resource not found: {}", e.uri),
        Some(None) => "unknown read mcp resource result".into(),
    };
    let download = shown(args, "downloadPath");
    let call = agent::ReadMcpResourceToolCall {
        args: Some(agent::ReadMcpResourceExecArgs {
            server: shown(args, "server"),
            uri: shown(args, "uri"),
            download_path: (!download.is_empty()).then_some(download),
            ..Default::default()
        }),
        result,
    };
    (payload, Card::ReadMcpResourceToolCall(call))
}

/// What a `GetMcpTools` call asked for.
struct Query {
    server: String,
    tool_name: String,
    pattern: String,
}

impl Query {
    fn new(args: &Args) -> Self {
        let text = |keys: &[&str]| args::string(args, keys).trim().to_string();
        Self {
            server: text(&["server", "server_identifier", "serverIdentifier"]),
            tool_name: text(&["tool_name", "toolName"]),
            pattern: text(&["pattern"]),
        }
    }

    fn described(&self) -> String {
        let parts: Vec<_> = [
            ("server", &self.server),
            ("tool_name", &self.tool_name),
            ("pattern", &self.pattern),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!(" (filter: {})", parts.join(" "))
        }
    }
}

fn tool_name(tool: &agent::McpToolDefinition) -> &str {
    match tool.tool_name.trim() {
        "" => tool.name.trim(),
        name => name,
    }
}

/// The server with the tools the query selects, or nothing if it is not wanted.
fn selected(
    server: &agent::McpStateServer,
    query: &Query,
    pattern: Option<&Regex>,
) -> Option<agent::McpStateServer> {
    let identifier = server.server_identifier.trim();
    let name = server.server_name.trim();
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    if !query.server.is_empty() && !same(identifier, &query.server) && !same(name, &query.server) {
        return None;
    }
    let matching = |text: &str| pattern.is_none_or(|p| p.is_match(text));
    let server_matches = matching(identifier) || matching(name);
    let mut tools: Vec<_> = server
        .tools
        .iter()
        .filter(|tool| query.tool_name.is_empty() || same(tool_name(tool), &query.tool_name))
        .filter(|tool| server_matches || matching(tool_name(tool)))
        .cloned()
        .collect();
    // A server asked for by name reports its error even with no tools.
    let broken = !query.server.is_empty()
        && !server
            .error_message
            .as_deref()
            .unwrap_or_default()
            .trim()
            .is_empty();
    if tools.is_empty() && (!server_matches || !query.tool_name.is_empty()) && !broken {
        return None;
    }
    tools.truncate(SERVER_TOOLS);
    Some(agent::McpStateServer {
        tools,
        ..server.clone()
    })
}

fn schema(tool: &agent::McpToolDefinition) -> String {
    match tool.input_schema_json.as_deref().unwrap_or_default().trim() {
        "" => tool
            .input_schema
            .as_ref()
            .and_then(protojson::value)
            .unwrap_or_default(),
        text => text.to_string(),
    }
}

fn render_tool(tool: &agent::McpToolDefinition, detailed: bool) -> String {
    let mut text = format!("  {}", tool_name(tool));
    let description = tool.description.trim();
    if !description.is_empty() {
        text.push_str(": ");
        if detailed {
            text.push_str(&truncate(
                "GetMcpTools description",
                description,
                DETAIL_DESCRIPTION,
            ));
        } else {
            let line = description.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.len() <= CATALOG_DESCRIPTION {
                text.push_str(&line);
            } else {
                text.push_str(prefix(&line, CATALOG_DESCRIPTION));
                text.push_str("... [truncated]");
            }
        }
    }
    if detailed {
        let schema = schema(tool);
        if !schema.is_empty() {
            text.push_str("\n    input_schema: ");
            text.push_str(&truncate("GetMcpTools input_schema", &schema, TOOL_SCHEMA));
        }
    }
    text
}

fn render_server(server: &agent::McpStateServer, detailed: bool) -> String {
    let trimmed = |text: &Option<String>| text.as_deref().unwrap_or_default().trim().to_string();
    let identifier = server.server_identifier.trim();
    let name = match server.server_name.trim() {
        "" => identifier,
        name => name,
    };
    let mut attributes = vec![format!("id={identifier}")];
    for (label, value) in [("status", &server.status), ("plugin", &server.plugin)] {
        let value = trimmed(value);
        if !value.is_empty() {
            attributes.push(format!("{label}={value}"));
        }
    }
    attributes.push(format!("tools={}", server.tools.len()));
    let mut text = format!("{name} ({})", attributes.join(", "));
    let error = trimmed(&server.error_message);
    if !error.is_empty() {
        text.push_str("\n  error: ");
        text.push_str(&truncate(
            "GetMcpTools server error",
            &error,
            DETAIL_DESCRIPTION,
        ));
    }
    if detailed {
        let mut instructions: Vec<_> = server
            .instructions
            .iter()
            .map(|i| i.instructions.trim())
            .filter(|i| !i.is_empty())
            .collect();
        if !instructions.is_empty() {
            instructions.sort_unstable();
            text.push_str("\n  instructions: ");
            text.push_str(&truncate(
                "GetMcpTools instructions",
                &instructions.join(" "),
                DETAIL_DESCRIPTION,
            ));
        }
    }
    for tool in &server.tools {
        text.push('\n');
        text.push_str(&render_tool(tool, detailed));
    }
    text
}

fn catalog(servers: &[agent::McpStateServer], query: &Query) -> String {
    let pattern = (!query.pattern.is_empty())
        .then(|| {
            RegexBuilder::new(&query.pattern)
                .case_insensitive(true)
                .build()
                .ok()
        })
        .flatten();
    let matched: Vec<_> = servers
        .iter()
        .filter_map(|server| selected(server, query, pattern.as_ref()))
        .collect();
    let header = format!(
        "mcp state: loaded servers={}, matched servers={} tools={}{}",
        servers.len(),
        matched.len(),
        matched.iter().map(|s| s.tools.len()).sum::<usize>(),
        query.described()
    );
    if matched.is_empty() {
        return format!(
            "{header}\n\nNo loaded MCP server matched this query. Widen it with pattern= or call GetMcpTools with no arguments to see the full catalog."
        );
    }
    let listed = matched.len().min(SERVERS);
    let body = matched[..listed]
        .iter()
        .map(|server| render_server(server, !query.server.is_empty()))
        .collect::<Vec<_>>()
        .join("\n\n");
    // Notes go first: cutting the whole answer takes its end.
    let mut notes = Vec::new();
    if matched.len() > listed {
        notes.push(format!(
            "[truncated: listed {listed} of {} servers]",
            matched.len()
        ));
    }
    let cut = !notes.is_empty();
    notes.push("[hint: pass server=<identifier> for one server's full tool schemas, or pattern=<regex> to search server and tool names]".into());
    let lead = format!("{header}\n{}\n\n", notes.join("\n"));
    let budget = BYTES.saturating_sub(lead.len()).max(1024);
    let shown = truncate("GetMcpTools", &body, budget);
    if !cut && shown == body {
        format!("{header}\n\n{body}")
    } else {
        format!("{lead}{shown}")
    }
}

pub(super) fn state(
    args: &Args,
    tool_call_id: &str,
    result: Option<&agent::McpStateExecResult>,
) -> (String, Card) {
    use agent::get_mcp_tools_agent_result::Result as Out;
    use agent::mcp_state_exec_result::Result as In;

    let query = Query::new(args);
    let failure = match result.and_then(|r| r.result.as_ref()) {
        Some(In::Error(e)) => Some(format!("mcp state query failed: {}", e.error.trim())),
        Some(In::Rejected(e)) => Some(format!("mcp state query rejected: {}", e.reason.trim())),
        _ => None,
    };
    let payload = match (&failure, result) {
        (Some(failure), _) => failure.clone(),
        (None, None) => "mcp state result missing".into(),
        (None, Some(result)) => {
            let servers = match &result.result {
                Some(In::Success(s)) => s.servers.as_slice(),
                _ => &[],
            };
            catalog(servers, &query)
        }
    };
    let outcome = match failure {
        Some(error) => Out::Error(agent::GetMcpToolsError { error }),
        None => Out::Success(agent::GetMcpToolsSuccess {
            content: payload.clone(),
            ..Default::default()
        }),
    };
    let optional = |text: String| (!text.is_empty()).then_some(text);
    let call = agent::GetMcpToolsToolCall {
        args: Some(agent::GetMcpToolsArgs {
            server: optional(query.server),
            tool_name: optional(query.tool_name),
            pattern: optional(query.pattern),
            tool_call_id: tool_call_id.into(),
        }),
        result: Some(agent::GetMcpToolsAgentResult {
            result: Some(outcome),
        }),
    };
    (payload, Card::GetMcpToolsToolCall(call))
}
