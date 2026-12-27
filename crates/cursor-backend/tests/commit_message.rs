//! Replays recorded commit-message logic and compares it with Go.

use cursor_backend::commit_message::*;
use serde_json::Value;

fn s(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().map(s).collect())
        .unwrap_or_default()
}

#[test]
fn matches_go() {
    let mut rows = 0;
    for line in include_str!("golden/commit_message.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        rows += 1;
        match s(&row["kind"]).as_str() {
            "lang" => assert_eq!(
                language_hard_prompt(&s(&row["in"])),
                s(&row["out"]),
                "{line}"
            ),
            "text" => {
                let input = s(&row["in"]);
                assert_eq!(clean_generated(&input), s(&row["clean"]), "{line}");
                assert_eq!(strip_code_fence(&input), s(&row["fence"]), "{line}");
                assert_eq!(first_line(&input), s(&row["first"]), "{line}");
                assert_eq!(truncate_text(&input, 3), s(&row["t3"]), "{line}");
                assert_eq!(truncate_text(&input, 0), s(&row["t0"]), "{line}");
                assert_eq!(truncate_text(&input, 100), s(&row["t100"]), "{line}");
            }
            _ => {
                let input = list(&row["in"]);
                let diffs = truncate_diffs(
                    &input,
                    row["total"].as_u64().unwrap() as usize,
                    row["single"].as_u64().unwrap() as usize,
                );
                assert_eq!(diffs, list(&row["diffs"]), "{line}");
                let previous =
                    truncate_previous_commits(&input, row["limit"].as_u64().unwrap() as usize);
                assert_eq!(previous, list(&row["prev"]), "{line}");
                // The recorded request carries up to 12 earlier messages and no context.
                let all = truncate_previous_commits(&input, PREVIOUS_COMMIT_LIMIT);
                assert_eq!(user_prompt(&all, "", &diffs), s(&row["user"]), "{line}");
            }
        }
    }
    assert_eq!(rows, 2737);
}

#[test]
fn system_prompt_appends_the_language_rule() {
    assert_eq!(
        system_prompt("  base  ", "en-US").unwrap(),
        format!("base\n\n{}", language_hard_prompt("en-us"))
    );
    assert!(system_prompt(" \n", "en-US").is_err());
    assert!(user_prompt(&[], "{}", &["d".into()]).contains("Explicit context:\n{}\n\nDiffs:"));
}

// ---- the prompt build (Go `buildCommitMessagePrompt`) ----

use cursor_proto::aiserver::v1::ExplicitContext;

#[test]
fn no_context_marshals_to_nothing() {
    assert_eq!(marshal_explicit_context(None).unwrap(), "");
}

#[test]
fn the_context_marshal_uses_proto_names() {
    // Go marshals with UseProtoNames: repo_context, not repoContext.
    let context = ExplicitContext {
        context: "plain".into(),
        repo_context: Some("the repo".into()),
        mode_specific_context: Some("for this mode".into()),
        ..Default::default()
    };
    let json = marshal_explicit_context(Some(&context)).unwrap();
    let parsed: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["repo_context"], "the repo");
    assert_eq!(parsed["mode_specific_context"], "for this mode");
    assert!(parsed.get("repoContext").is_none());
}

#[test]
fn the_context_marshal_is_truncated_at_the_limit() {
    let context = ExplicitContext {
        context: "x".repeat(EXPLICIT_CONTEXT_LIMIT + 100),
        ..Default::default()
    };
    let json = marshal_explicit_context(Some(&context)).unwrap();
    assert!(json.len() < EXPLICIT_CONTEXT_LIMIT + 100);
    assert!(json.ends_with("...[truncated]"));
}

#[test]
fn the_build_reads_the_asset_and_assembles_both_messages() {
    let messages = build_prompt(
        "en-us",
        &["recent one".into()],
        Some(&ExplicitContext {
            context: "ctx".into(),
            ..Default::default()
        }),
        &["the diff".into()],
    )
    .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "system");
    assert!(
        !messages[0].content.is_empty(),
        "the embedded asset is read"
    );
    assert!(
        messages[0].content.contains("Mandatory language rule"),
        "the language rule is appended"
    );
    assert_eq!(messages[1].role, "user");
    assert!(
        messages[1]
            .content
            .contains("Recent commit messages:\n- recent one")
    );
    assert!(messages[1].content.contains("Explicit context:\n"));
    assert!(messages[1].content.contains("--- Diff 1 ---\nthe diff"));
}

#[test]
fn the_build_truncates_previous_commits_to_twelve() {
    let previous: Vec<String> = (1..20).map(|n| format!("commit {n}")).collect();
    let messages = build_prompt("auto", &previous, None, &["d".into()]).unwrap();
    assert!(messages[1].content.contains("- commit 12"));
    assert!(
        !messages[1].content.contains("commit 13"),
        "Go cuts the list at the twelfth"
    );
}
