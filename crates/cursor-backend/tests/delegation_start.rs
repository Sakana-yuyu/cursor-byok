use cursor_backend::delegation_start::*;
use cursor_proto::agent::v1::SubagentRunStatus as S;

#[test]
fn which_requests_and_tools_delegate() {
    for tool in ["Ls", " Glob ", "Grep", "Read", "ReadLints"] {
        assert!(is_exploration_tool(tool), "{tool}");
    }
    for tool in ["Task", "Shell", "read", ""] {
        assert!(!is_exploration_tool(tool), "{tool}");
    }
    assert!(!is_automatic_request("hello"));
    assert!(!is_automatic_request(" 一二三四五六七八九十一 "));
    assert!(!is_automatic_request("12345678901"));
    assert!(is_automatic_request("123456789012"));
    assert!(is_automatic_request(" 一二三四五六七八九十一二 "));
    assert!(is_automatic_request("HELLO THERE FRIEND"));
}

#[test]
fn the_synthetic_task_has_sorted_escaped_arguments() {
    assert_eq!(
        automatic_task_args("find <a> & b"),
        r#"{"description":"Automatically delegated Multitask exploration","prompt":"find \u003ca\u003e \u0026 b","readonly":true,"subagent_type":"explore"}"#
    );
}

#[test]
fn a_batch_result_becomes_a_card_state() {
    assert_eq!(result_run_status(r#"{"status":"completed"}"#), S::Success);
    assert_eq!(
        result_run_status(r#"{"status":" partial_success "}"#),
        S::Success
    );
    assert_eq!(result_run_status(r#"{"status":"canceled"}"#), S::Aborted);
    assert_eq!(result_run_status(r#"{"status":"failed"}"#), S::Error);
    assert_eq!(result_run_status("not json"), S::Error);
    assert_eq!(result_run_status(r#"{"status":5}"#), S::Error);
    assert_eq!(
        result_run_detail(r#"{"status":"completed","error":"x"}"#),
        ""
    );
    assert_eq!(
        result_run_detail(r#"{"status":"failed","error":" bad 12345 at src/a/b.rs "}"#),
        "bad <n> at src/a/b.rs"
    );
    assert_eq!(result_run_detail("junk"), "");
}
