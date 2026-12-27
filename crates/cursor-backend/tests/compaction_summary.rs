//! Checks what the summarizing model is asked, and its budget, against Go.

use cursor_backend::compaction_entries::{Plan, TurnSummary};
use cursor_backend::compaction_summary::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn text(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_owned()
}

#[test]
fn summary_requests_match_go() {
    let mut errors = 0;
    let mut count = 0;
    for line in include_str!("golden/compaction_summary.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let plan = Plan {
            existing_summary: text(&row, "existing"),
            hook_message: text(&row, "hook"),
            manual_instruction: text(&row, "manual"),
            context_window_size: row["window"].as_i64().unwrap(),
            compacted_turns: row["turns"]
                .as_array()
                .map(|turns| {
                    turns
                        .iter()
                        .map(|t| TurnSummary {
                            user_text: text(t, "UserText"),
                            steps: t["Steps"]
                                .as_array()
                                .map(|s| s.iter().map(|x| x.as_str().unwrap().to_owned()).collect())
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..Default::default()
        };
        let messages = summary_messages(&plan).unwrap();
        assert_eq!(messages[0].role, row["roles"][0].as_str().unwrap());
        assert_eq!(messages[1].role, row["roles"][1].as_str().unwrap());
        assert_eq!(
            format!("{:x}", Sha256::digest(messages[0].content.as_bytes())),
            text(&row, "system_sha")
        );
        assert_eq!(messages[1].content, text(&row, "user"), "{row}");
        match summary_max_tokens(&plan, &messages) {
            Ok(tokens) => {
                assert!(row.get("err").is_none(), "{row}");
                assert_eq!(tokens, row["max_tokens"].as_i64().unwrap(), "{row}");
            }
            Err(error) => {
                errors += 1;
                assert_eq!(error.to_string(), text(&row, "err"));
                assert_eq!(error.code, text(&row, "err_code"));
            }
        }
        count += 1;
    }
    assert_eq!(count, 600);
    assert!(errors > 50);
}

#[test]
fn a_summary_is_gathered_from_the_stream() {
    let mut collector = Collector::new("auto");
    assert_eq!(
        collector.handle(Event::TextDelta("  ".into())),
        Reaction::Nothing
    );
    assert_eq!(collector.handle(Event::ThinkingDelta), Reaction::Nothing);
    assert_eq!(
        collector.handle(Event::TextDelta("Done ".into())),
        Reaction::Show("  Done ".into())
    );
    assert_eq!(
        collector.handle(Event::TextDelta("so far.".into())),
        Reaction::Show("  Done so far.".into())
    );
    let usage = Usage {
        input_tokens: 10,
        usage_present: true,
        ..Default::default()
    };
    assert_eq!(
        collector.handle(Event::TurnFinished(usage.clone())),
        Reaction::Nothing
    );
    assert_eq!(collector.usage, usage);
    assert_eq!(collector.summary(), "Done so far.");
    assert!(
        matches!(collector.handle(Event::ToolLikeCompleted), Reaction::Fail(m) if m.contains("must not invoke tools"))
    );
    assert_eq!(
        collector.handle(Event::ProviderError(None)),
        Reaction::ProviderFailed("provider error".into())
    );
    assert_eq!(
        collector.handle(Event::ProviderError(Some("boom".into()))),
        Reaction::ProviderFailed("boom".into())
    );
}

#[test]
fn quiet_maintenance_shows_nothing() {
    let mut collector = Collector::new(PROJECTION_TRIGGER);
    assert_eq!(
        collector.handle(Event::TextDelta("text".into())),
        Reaction::Nothing
    );
    assert_eq!(collector.summary(), "text");
}

#[test]
fn a_terminal_error_names_itself() {
    let error = TerminalError {
        code: " c ".into(),
        message: " ".into(),
    };
    assert_eq!(error.to_string(), "c");
    let error = TerminalError {
        code: String::new(),
        message: String::new(),
    };
    assert_eq!(error.to_string(), "compaction failed");
}
