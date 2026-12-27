//! How a delegated worker's tool call is answered, against fakes for the MCP
//! runtime and the Cursor bridge.

use std::collections::HashMap;

use cursor_backend::delegated_exec::{CursorBridge, Env, McpRuntime, execute_tool};
use cursor_backend::delegated_tools::Invocation;
use cursor_backend::history::ConversationFile;
use serde_json::{Value, json};

#[derive(Default)]
struct Mcp {
    calls: Vec<String>,
    reply: Option<Result<Value, String>>,
}

impl McpRuntime for Mcp {
    fn resolve_scope(&self, workspace_hint: &str, server: &str) -> String {
        format!("scope({workspace_hint},{server})")
    }
    fn call_tool(
        &mut self,
        scope: &str,
        server: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        self.calls
            .push(format!("call {scope} {server} {tool} {args}"));
        self.reply.clone().unwrap_or(Ok(json!({"ok": true})))
    }
    fn list_resources(&mut self, scope: &str, server: &str) -> Result<Value, String> {
        self.calls.push(format!("list {scope} {server}"));
        self.reply.clone().unwrap_or(Ok(json!([])))
    }
    fn read_resource(&mut self, scope: &str, server: &str, uri: &str) -> Result<Value, String> {
        self.calls.push(format!("read {scope} {server} {uri}"));
        self.reply.clone().unwrap_or(Ok(json!("body")))
    }
}

#[derive(Default)]
struct Bridge {
    seen: Vec<String>,
    reply: Option<(String, Option<String>)>,
}

impl CursorBridge for Bridge {
    fn execute(&mut self, invocation: &Invocation) -> (String, Option<String>) {
        self.seen.push(invocation.tool_name.clone());
        self.reply.clone().unwrap_or(("bridged".into(), None))
    }
}

fn call(tool: &str, args: &str) -> Invocation {
    Invocation {
        call_id: "c".into(),
        tool_name: tool.into(),
        args_json: args.into(),
        ..Invocation::default()
    }
}

fn conversation_with_mcp() -> ConversationFile {
    ConversationFile {
        mcp_tools_initialized: true,
        mcp_tools: vec![cursor_proto::agent::v1::McpToolDefinition {
            name: "srv-read".into(),
            provider_identifier: "srv".into(),
            tool_name: "read".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn run(
    mcp: Option<&mut Mcp>,
    bridge: Option<&mut Bridge>,
    permissions: &HashMap<String, bool>,
    conversation: &ConversationFile,
    invocation: &Invocation,
    workspace: &str,
) -> String {
    let mut env = Env {
        workspace_hint: workspace,
        mcp: mcp.map(|m| m as &mut dyn McpRuntime),
        bridge: bridge.map(|b| b as &mut dyn CursorBridge),
        cancelled: &|| None,
    };
    execute_tool(&mut env, permissions, conversation, invocation)
}

fn plain(mcp: &mut Mcp, bridge: &mut Bridge, invocation: &Invocation) -> String {
    run(
        Some(mcp),
        Some(bridge),
        &HashMap::new(),
        &ConversationFile::default(),
        invocation,
        "W",
    )
}

#[test]
fn nested_tasks_and_terminal_tools_are_turned_away_first() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    for tool in ["Task", " Task ", "Shell", "AwaitShell", "WriteShellStdin"] {
        let out = plain(&mut mcp, &mut bridge, &call(tool, "{}"));
        assert!(
            out.starts_with("工具不可用：委派 worker 不能"),
            "{tool}: {out}"
        );
    }
    // Before routing and before the permission check.
    let denied: HashMap<String, bool> = [("Task".to_string(), false)].into();
    let out = run(
        None,
        None,
        &denied,
        &ConversationFile::default(),
        &call("Task", "{}"),
        "W",
    );
    assert!(out.contains("不能嵌套调用 Task"));
    assert!(mcp.calls.is_empty() && bridge.seen.is_empty());
}

#[test]
fn an_mcp_tool_is_routed_and_checked_as_call_mcp_tool() {
    let conversation = conversation_with_mcp();
    let mut mcp = Mcp::default();
    let out = run(
        Some(&mut mcp),
        None,
        &HashMap::new(),
        &conversation,
        &call(" srv-read ", "{\"b\":2,\"a\":1}"),
        "W",
    );
    assert_eq!(out, "{\"ok\":true}");
    assert_eq!(
        mcp.calls,
        vec!["call scope(W,srv) srv read {\"a\":1,\"b\":2}"]
    );

    let denied: HashMap<String, bool> = [("CallMcpTool".to_string(), false)].into();
    let out = run(
        Some(&mut mcp),
        None,
        &denied,
        &conversation,
        &call(" srv-read ", "{}"),
        "W",
    );
    assert_eq!(out, "tool permission denied: srv-read");
    // The name it was given is not what is checked.
    let denied: HashMap<String, bool> = [("srv-read".to_string(), false)].into();
    let out = run(
        Some(&mut mcp),
        None,
        &denied,
        &conversation,
        &call("srv-read", "{}"),
        "W",
    );
    assert_eq!(out, "{\"ok\":true}");
}

#[test]
fn a_call_that_cannot_be_routed_says_so() {
    let conversation = conversation_with_mcp();
    let out = run(
        None,
        None,
        &HashMap::new(),
        &conversation,
        &call("srv-read", "[1]"),
        "W",
    );
    assert_eq!(
        out,
        "tool routing failed: decode MCP tool \"srv-read\" arguments: json: cannot unmarshal array into Go value of type map[string]interface {}"
    );
}

#[test]
fn permission_is_by_the_name_the_model_used() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    let denied: HashMap<String, bool> = [("Edit".to_string(), false)].into();
    let out = run(
        Some(&mut mcp),
        Some(&mut bridge),
        &denied,
        &ConversationFile::default(),
        &call(" Edit ", "{}"),
        "W",
    );
    assert_eq!(out, "tool permission denied: Edit");
    assert!(bridge.seen.is_empty());
}

#[test]
fn without_an_mcp_runtime_nothing_runs() {
    let out = run(
        None,
        None,
        &HashMap::new(),
        &ConversationFile::default(),
        &call("Read", "{}"),
        "W",
    );
    assert_eq!(
        out,
        "tool execution failed: local delegated tool runtime is unavailable"
    );
}

#[test]
fn call_mcp_tool_reads_its_server_and_tool_from_the_payload() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    let cases = [
        (
            "{\"server\":\" s \",\"toolName\":\" t \",\"arguments\":{\"x\":1}}",
            "call scope(W,s) s t {\"x\":1}",
        ),
        (
            "{\"providerIdentifier\":\"p\",\"name\":\"p-do\"}",
            "call scope(W,p) p do {}",
        ),
        ("{\"name\":\"srv-act\"}", "call scope(W,srv) srv act {}"),
        ("{\"name\":\"plain\"}", "call scope(W,)  plain {}"),
        (
            "{\"server\":\"s\",\"name\":\"s-a\",\"toolName\":\"\"}",
            "call scope(W,s) s a {}",
        ),
        (
            "{\"server\":\"s\",\"toolName\":\"t\",\"arguments\":\"{\\\"k\\\":2}\"}",
            "call scope(W,s) s t {\"k\":2}",
        ),
        (
            "{\"server\":\"s\",\"toolName\":\"t\",\"args\":{\"k\":3}}",
            "call scope(W,s) s t {\"k\":3}",
        ),
        ("", ""),
    ];
    for (args, expected) in cases {
        mcp.calls.clear();
        let out = plain(&mut mcp, &mut bridge, &call("CallMcpTool", args));
        if args.is_empty() {
            assert_eq!(mcp.calls, vec!["call scope(W,)   {}"], "{args}");
        } else {
            assert_eq!(mcp.calls, vec![expected.to_string()], "{args}: {out}");
        }
    }
    let out = plain(&mut mcp, &mut bridge, &call("CallMcpTool", "{bad"));
    assert!(out.starts_with("tool execution failed: "), "{out}");
}

#[test]
fn an_mcp_failure_is_reported_as_an_execution_failure() {
    let mut mcp = Mcp {
        reply: Some(Err("server down".into())),
        ..Mcp::default()
    };
    let mut bridge = Bridge::default();
    let out = plain(
        &mut mcp,
        &mut bridge,
        &call("CallMcpTool", "{\"server\":\"s\",\"toolName\":\"t\"}"),
    );
    assert_eq!(out, "tool execution failed: server down");
}

#[test]
fn resources_are_listed_and_read_by_server() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    assert_eq!(
        plain(
            &mut mcp,
            &mut bridge,
            &call("ListMcpResources", "{\"server\":\" a \"}")
        ),
        "[]"
    );
    assert_eq!(
        plain(
            &mut mcp,
            &mut bridge,
            &call(
                "FetchMcpResource",
                "{\"server\":\" a \",\"URI\":\" file:///x \"}"
            )
        ),
        "\"body\""
    );
    assert_eq!(
        mcp.calls,
        vec!["list scope(W,a) a", "read scope(W,a) a file:///x"]
    );
    for (tool, args, expected) in [
        (
            "ListMcpResources",
            "",
            "tool execution failed: unexpected end of JSON input",
        ),
        (
            "ListMcpResources",
            "{\"server\":5}",
            "tool execution failed: json: cannot unmarshal number into Go struct field .server of type string",
        ),
        (
            "ListMcpResources",
            "[1]",
            "tool execution failed: json: cannot unmarshal array into Go value of type struct { Server string \"json:\\\"server\\\"\" }",
        ),
        (
            "FetchMcpResource",
            "true",
            "tool execution failed: json: cannot unmarshal bool into Go value of type struct { Server string \"json:\\\"server\\\"\"; URI string \"json:\\\"uri\\\"\" }",
        ),
    ] {
        assert_eq!(plain(&mut mcp, &mut bridge, &call(tool, args)), expected);
    }
}

#[test]
fn read_only_queries_run_inside_the_workspace() {
    let dir = std::env::temp_dir().join(format!("delegated-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    let workspace = dir.to_string_lossy().into_owned();
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    let mut env = Env {
        workspace_hint: &workspace,
        mcp: Some(&mut mcp),
        bridge: Some(&mut bridge),
        cancelled: &|| None,
    };
    let conversation = ConversationFile::default();
    let out = execute_tool(
        &mut env,
        &HashMap::new(),
        &conversation,
        &call("Read", "{\"path\":\"a.txt\"}"),
    );
    assert!(out.ends_with("：\nhello"), "{out}");
    let out = execute_tool(
        &mut env,
        &HashMap::new(),
        &conversation,
        &call("Read", "{\"path\":\"..\\\\x\"}"),
    );
    assert!(
        out.starts_with("tool execution failed: path escapes workspace: "),
        "{out}"
    );
    assert!(bridge.seen.is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn other_tools_go_to_the_cursor_bridge() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    assert_eq!(
        plain(&mut mcp, &mut bridge, &call(" Write ", "{}")),
        "bridged"
    );
    assert_eq!(bridge.seen, vec![" Write "]);
    bridge.reply = Some(("partial".into(), Some("no client".into())));
    assert_eq!(
        plain(&mut mcp, &mut bridge, &call("Write", "{}")),
        "tool execution failed: no client"
    );
    let out = run(
        Some(&mut mcp),
        None,
        &HashMap::new(),
        &ConversationFile::default(),
        &call(" Write ", "{}"),
        "W",
    );
    assert_eq!(
        out,
        "tool execution failed: tool \"Write\" requires the Cursor delegated exec bridge"
    );
}

#[test]
fn output_is_trimmed_and_cut_to_what_the_model_is_shown() {
    let mut mcp = Mcp {
        reply: Some(Ok(Value::String(format!("  {}  ", "x".repeat(40_000))))),
        ..Mcp::default()
    };
    let mut bridge = Bridge::default();
    let out = plain(
        &mut mcp,
        &mut bridge,
        &call("CallMcpTool", "{\"server\":\"s\",\"toolName\":\"t\"}"),
    );
    assert!(out.len() <= 32 * 1024, "{}", out.len());
    assert!(
        out.contains("[truncated: CallMcpTool result exceeded 32768 bytes"),
        "{}",
        &out[out.len() - 120..]
    );
    bridge.reply = Some(("  spaced  \n".into(), None));
    assert_eq!(plain(&mut mcp, &mut bridge, &call("Write", "{}")), "spaced");
}

#[test]
fn precedence_of_what_names_the_server_and_the_tool() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    let cases = [
        (
            "{\"server\":\"a\",\"providerIdentifier\":\"b\",\"toolName\":\"t\"}",
            "call scope(W,a) a t {}",
        ),
        (
            "{\"providerIdentifier\":\"p\",\"name\":\"q-do\"}",
            "call scope(W,p) p q-do {}",
        ),
        (
            "{\"server\":\"s\",\"toolName\":\"t\",\"name\":\"s-a\"}",
            "call scope(W,s) s t {}",
        ),
    ];
    for (args, expected) in cases {
        mcp.calls.clear();
        plain(&mut mcp, &mut bridge, &call("CallMcpTool", args));
        assert_eq!(mcp.calls, vec![expected.to_string()], "{args}");
    }
}

#[test]
fn read_lints_is_answered_here_and_extra_fields_are_ignored() {
    let mut mcp = Mcp::default();
    let mut bridge = Bridge::default();
    let out = plain(&mut mcp, &mut bridge, &call("ReadLints", "{}"));
    assert_eq!(out, "（本地委派 worker 不提供 lint 诊断数据）");
    assert!(bridge.seen.is_empty());
    let out = plain(
        &mut mcp,
        &mut bridge,
        &call("ListMcpResources", "{\"server\":\"a\",\"uri\":5}"),
    );
    assert_eq!(out, "[]");
}

#[test]
fn the_cut_follows_the_name_the_model_used_and_json_is_written_as_go_does() {
    let conversation = conversation_with_mcp();
    let mut mcp = Mcp {
        reply: Some(Ok(Value::String("y".repeat(40_000)))),
        ..Mcp::default()
    };
    // Routed as CallMcpTool, but cut as the tool it was called by: no limit.
    let out = run(
        Some(&mut mcp),
        None,
        &HashMap::new(),
        &conversation,
        &call("srv-read", "{}"),
        "W",
    );
    assert_eq!(out.len(), 40_002);
    mcp.reply = Some(Ok(json!({"a": "<&>", "n": 1.0, "big": 1e21})));
    let out = run(
        Some(&mut mcp),
        None,
        &HashMap::new(),
        &conversation,
        &call("srv-read", "{}"),
        "W",
    );
    assert_eq!(
        out,
        "{\"a\":\"\\u003c\\u0026\\u003e\",\"big\":1e+21,\"n\":1}"
    );
}
