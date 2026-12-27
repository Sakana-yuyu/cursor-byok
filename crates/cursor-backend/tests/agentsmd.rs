//! Replays recorded notes-file scenarios and compares them with Go.

use std::path::PathBuf;

use cursor_backend::agentsmd::*;
use cursor_proto::agent::v1::{
    CursorRule, McpFileSystemOptions, RequestContext, RequestContextEnv,
};
use serde_json::{Value, json};

fn content(kind: &str) -> String {
    match kind {
        "empty" => String::new(),
        "ws" => " \n\t ".into(),
        "text" => "  # Rules\nbe nice  \n".into(),
        "long" => "规则abc\n".repeat(3000),
        "huge" => "x".repeat(30000),
        _ => "short".into(),
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| v.as_str().unwrap_or_default().to_string())
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("agentsmd-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn matches_go() {
    let text = include_str!("golden/agentsmd.jsonl");
    let base = scratch("golden");
    let mut rows = 0;
    for (index, line) in text.lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        let root = base.join(index.to_string());
        std::fs::create_dir_all(&root).unwrap();
        for (name, kind) in row["files"].as_object().unwrap() {
            let path = root.join(name);
            let kind = kind.as_str().unwrap();
            if kind == "dir" {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, content(kind)).unwrap();
            }
        }
        let root_text = root.to_string_lossy().to_string();
        let mut context = RequestContext::default();
        match row["env"].as_str().unwrap() {
            "project" => {
                context.env = Some(RequestContextEnv {
                    project_folder: root_text.clone(),
                    workspace_paths: vec!["/other".into()],
                    ..Default::default()
                })
            }
            "padded" => {
                context.env = Some(RequestContextEnv {
                    project_folder: format!(" {root_text}\t"),
                    ..Default::default()
                })
            }
            "padmcp" => {
                context.mcp_file_system_options = Some(McpFileSystemOptions {
                    workspace_project_dir: format!("\n{root_text} "),
                    ..Default::default()
                })
            }
            "ws" => {
                context.env = Some(RequestContextEnv {
                    workspace_paths: vec!["".into(), " ".into(), root_text.clone()],
                    ..Default::default()
                })
            }
            "blank" => {
                context.env = Some(RequestContextEnv {
                    project_folder: "  ".into(),
                    workspace_paths: vec!["  ".into()],
                    ..Default::default()
                })
            }
            "mcp" => {
                context.mcp_file_system_options = Some(McpFileSystemOptions {
                    workspace_project_dir: root_text.clone(),
                    ..Default::default()
                })
            }
            "envempty" => {
                context.env = Some(RequestContextEnv::default());
                context.mcp_file_system_options = Some(McpFileSystemOptions {
                    workspace_project_dir: root_text.clone(),
                    ..Default::default()
                });
            }
            "both" => {
                context.env = Some(RequestContextEnv {
                    project_folder: root_text.clone(),
                    ..Default::default()
                });
                context.mcp_file_system_options = Some(McpFileSystemOptions {
                    workspace_project_dir: "/zzz".into(),
                    ..Default::default()
                });
            }
            _ => {}
        }
        context.rules_info_complete = match row["complete"].as_str().unwrap() {
            "false" => Some(false),
            "true" => Some(true),
            _ => None,
        };
        for rule in strings(&row["rules"]) {
            if let Some(name) = rule.strip_prefix('~') {
                context.rules.push(CursorRule {
                    full_path: format!("  {} ", root.join(name).to_string_lossy()),
                    content: "c".into(),
                    ..Default::default()
                });
                continue;
            }
            context.rules.push(match rule.strip_prefix('@') {
                Some(name) => CursorRule {
                    full_path: root.join(name).to_string_lossy().to_string(),
                    content: "c".into(),
                    ..Default::default()
                },
                None => CursorRule {
                    full_path: rule,
                    ..Default::default()
                },
            });
        }
        for (k, c) in strings(&row["nonfile"]).into_iter().enumerate() {
            let body = match c.as_str() {
                "long" => "y".repeat(7000),
                "cjk" => "中".repeat(7000),
                _ => c,
            };
            context.non_file_rules.push(CursorRule {
                full_path: format!("n{}", (b'a' + (k % 26) as u8) as char),
                content: body,
                ..Default::default()
            });
        }
        add_agents_files(&mut context);
        let got: Vec<Value> = context
            .non_file_rules
            .iter()
            .map(|r| {
                let path = r.full_path.replace(&root_text, "ROOT").replace('\\', "/");
                json!([path, r.content])
            })
            .collect();
        let want = if row["out"].is_null() {
            json!([])
        } else {
            row["out"].clone()
        };
        assert_eq!(
            Value::Array(got),
            want,
            "case {index}: {}",
            &line[..line.len().min(300)]
        );
    }
    assert_eq!(rows, 400);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn nothing_is_added_without_a_root() {
    let mut context = RequestContext::default();
    assert_eq!(add_agents_files(&mut context), 0);
    assert!(workspace_root(&context).is_empty());
}
