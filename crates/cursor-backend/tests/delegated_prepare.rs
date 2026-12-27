//! Preparing a delegated worker: its conversation, the compiled prompt cut
//! down for a provider, and the tools it may use.

use std::cell::RefCell;
use std::collections::HashMap;

use cursor_backend::delegated_loop::PrepareStage;
use cursor_backend::delegated_pass::Identity;
use cursor_backend::delegated_prepare::{
    COMPILED_MESSAGE_CHARS, Compiled, Compiler, Request, guard_compiled, prepare,
};
use cursor_backend::history::{ConversationFile, HistoryEntry};
use cursor_backend::model::types::{ContentPart, Message};
use cursor_proto::agent::v1::AgentMode;
use serde_json::value::RawValue;

fn tool(name: &str) -> String {
    format!(r#"{{"type":"function","function":{{"name":"{name}"}}}}"#)
}

fn message(role: &str, content: &str) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Message::default()
    }
}

#[derive(Default)]
struct Fake {
    compiled: Option<Compiled>,
    error: Option<String>,
    seen: RefCell<Vec<(String, AgentMode, String, String)>>,
}

impl Compiler for Fake {
    fn compile(
        &self,
        conversation: &ConversationFile,
        mode: AgentMode,
        latest_user_text: &str,
        model_name: &str,
    ) -> Result<Compiled, String> {
        self.seen.borrow_mut().push((
            conversation.conversation_id.clone(),
            mode,
            latest_user_text.into(),
            model_name.into(),
        ));
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.compiled.clone().unwrap()),
        }
    }
}

fn request() -> Request {
    Request {
        prompt: "  find it  ".into(),
        model_id: "m".into(),
        model_name: " gpt ".into(),
        conversation_id: "parent".into(),
        parent_tool_call: "call_1".into(),
        ..Request::default()
    }
}

fn compiled() -> Compiled {
    Compiled {
        messages: vec![message("system", "rules"), message("user", "hello")],
        tools: vec![tool("Read"), tool("Task"), tool("Grep")],
        stable_message_count: 2,
    }
}

#[test]
fn prepares_conversation_messages_and_tools() {
    let fake = Fake {
        compiled: Some(compiled()),
        ..Fake::default()
    };
    let identity = Identity::new("task", 3);
    let (conversation, prepared, stable) = prepare(
        &fake,
        Ok(None),
        &request(),
        &identity,
        &HashMap::new(),
        1000,
    )
    .unwrap();
    assert_eq!(conversation.conversation_id, identity.conversation_id);
    assert_eq!(conversation.parent_conversation_id, "parent");
    assert_eq!(conversation.token_details_max_tokens, 1000);
    assert_eq!(stable, 2);
    assert_eq!(prepared.messages.len(), 2);
    assert!(!prepared.tools.contains(&tool("Task")));
    assert!(prepared.tools.contains(&tool("Read")));
    let seen = fake.seen.borrow();
    assert_eq!(
        seen[0],
        (
            identity.conversation_id.clone(),
            AgentMode::Agent,
            "find it".into(),
            "gpt".into()
        )
    );
}

#[test]
fn keeps_the_mode_the_task_names() {
    let fake = Fake {
        compiled: Some(compiled()),
        ..Fake::default()
    };
    let mut asked = request();
    asked.mode = Some(AgentMode::Ask);
    prepare(
        &fake,
        Ok(None),
        &asked,
        &Identity::new("t", 1),
        &HashMap::new(),
        0,
    )
    .unwrap();
    assert_eq!(fake.seen.borrow()[0].1, AgentMode::Ask);
    asked.mode = Some(AgentMode::Unspecified);
    prepare(
        &fake,
        Ok(None),
        &asked,
        &Identity::new("t", 1),
        &HashMap::new(),
        0,
    )
    .unwrap();
    assert_eq!(fake.seen.borrow()[1].1, AgentMode::Agent);
}

#[test]
fn reports_where_preparing_failed() {
    let identity = Identity::new("t", 1);
    let fake = Fake {
        compiled: Some(compiled()),
        ..Fake::default()
    };
    let failed = prepare(
        &fake,
        Err("disk".into()),
        &request(),
        &identity,
        &HashMap::new(),
        0,
    )
    .unwrap_err();
    assert_eq!(
        failed,
        (
            PrepareStage::Conversation,
            "load delegated parent conversation: disk".to_string()
        )
    );
    assert!(fake.seen.borrow().is_empty());

    let broken = Fake {
        error: Some("no prompt".into()),
        ..Fake::default()
    };
    let failed = prepare(&broken, Ok(None), &request(), &identity, &HashMap::new(), 0).unwrap_err();
    assert_eq!(failed, (PrepareStage::Compile, "no prompt".to_string()));

    let bad = Fake {
        compiled: Some(Compiled {
            tools: vec!["{".into()],
            ..compiled()
        }),
        ..Fake::default()
    };
    let failed = prepare(&bad, Ok(None), &request(), &identity, &HashMap::new(), 0).unwrap_err();
    assert_eq!(failed.0, PrepareStage::ToolFiltering);
    assert!(failed.1.starts_with("decode tool descriptor failed"));
    let mut parent = ConversationFile::default();
    parent.entries.push(HistoryEntry {
        kind: "request_context".into(),
        payload: Some(RawValue::from_string("[1]".into()).unwrap()),
        ..HistoryEntry::default()
    });
    let failed = prepare(
        &fake,
        Ok(Some(parent)),
        &request(),
        &identity,
        &HashMap::new(),
        0,
    )
    .unwrap_err();
    assert_eq!(failed.0, PrepareStage::McpDiscovery);
    assert!(failed.1.starts_with("decode request context MCP tools"));
}

#[test]
fn whitelist_and_permissions_narrow_the_tools() {
    let identity = Identity::new("t", 1);
    let fake = Fake {
        compiled: Some(compiled()),
        ..Fake::default()
    };
    let mut asked = request();
    asked.tool_whitelist = vec!["Read".into()];
    let (_, prepared, _) = prepare(&fake, Ok(None), &asked, &identity, &HashMap::new(), 0).unwrap();
    assert_eq!(prepared.tools, vec![tool("Read")]);

    let denied = HashMap::from([("Read".to_string(), false)]);
    let (_, prepared, _) = prepare(&fake, Ok(None), &request(), &identity, &denied, 0).unwrap();
    assert_eq!(prepared.tools, vec![tool("Grep")]);
}

#[test]
fn guard_cuts_long_text_but_never_the_system_prompt() {
    let long = "x".repeat(COMPILED_MESSAGE_CHARS + 500);
    let mut with_parts = message("assistant", "");
    with_parts.content_parts = vec![
        ContentPart {
            part_type: "text".into(),
            text: long.clone(),
            image: None,
        },
        ContentPart {
            part_type: "text".into(),
            text: "  ".into(),
            image: None,
        },
    ];
    let guarded = guard_compiled(vec![
        message("system", &long),
        message(" ", &long),
        message("user", "short"),
        with_parts,
    ]);
    assert_eq!(guarded[0].content, long);
    assert!(guarded[1].content.contains("compiled.message exceeded"));
    assert_eq!(guarded[1].content.chars().count(), COMPILED_MESSAGE_CHARS);
    assert_eq!(guarded[2].content, "short");
    assert!(
        guarded[3].content_parts[0]
            .text
            .contains("compiled.content_part exceeded")
    );
    assert_eq!(guarded[3].content_parts[1].text, "  ");
    let blank = " ".repeat(120_001);
    let mut spaces = message("user", "");
    spaces.content_parts = vec![ContentPart {
        part_type: "text".into(),
        text: blank.clone(),
        image: None,
    }];
    assert_eq!(guard_compiled(vec![spaces])[0].content_parts[0].text, blank);
    let edge = "y".repeat(120_000);
    assert_eq!(
        guard_compiled(vec![message("user", &edge)])[0].content,
        edge
    );
    let over = "y".repeat(120_001);
    assert_ne!(
        guard_compiled(vec![message("user", &over)])[0].content,
        over
    );
    let user = guard_compiled(vec![message("user", &long)]);
    assert!(user[0].content.contains("compiled.user exceeded"));
}
