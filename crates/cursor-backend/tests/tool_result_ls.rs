//! The historical Ls tree summary Go computes from the protobuf form
//! when no fallback text is stored.

use cursor_backend::tool_result_replay::limit_result;

const NOTICE: &str = "[历史 Ls 目录树已从 provider 回放中省略；如需精确内容请重新调用 Ls]";

// Go gates the historical compaction on the content exceeding the 8 KiB
// aggressive-stale threshold, so every tree here is padded past it; the
// declared numFiles keeps the padding out of the count.
fn pad() -> String {
    "x".repeat(9_000)
}

fn padding() -> serde_json::Value {
    // A long extension-count key: part of the tree, not part of the count.
    serde_json::json!({ pad(): 1 })
}

fn bare_result(path: &str, num_files: i32) -> String {
    serde_json::json!({
        "success": {
            "directoryTreeRoot": {
                "absPath": path,
                "numFiles": num_files,
                "fullSubtreeExtensionCounts": padding()
            }
        }
    })
    .to_string()
}

#[test]
fn a_bare_result_summarizes_path_and_count() {
    let content = bare_result("/repo/src", 42);
    let got = limit_result("Ls", &content, "", true, true);
    assert_eq!(
        got,
        format!("ls success path=/repo/src files=42\n\n{NOTICE}")
    );
}

#[test]
fn the_count_walks_the_tree_when_not_declared() {
    let content = serde_json::json!({
        "success": {
            "directoryTreeRoot": {
                "absPath": "/repo",
                "childrenFiles": [{"name": "a"}, {"name": "b"}],
                "childrenDirs": [
                    {"absPath": "/repo/x", "childrenFiles": [{"name": "c"}]},
                    {"absPath": "/repo/y", "childrenDirs": [
                        {"absPath": "/repo/y/z", "childrenFiles": [{"name": "d"}, {"name": "e"}]}
                    ]}
                ],
                "fullSubtreeExtensionCounts": padding()
            }
        }
    })
    .to_string();
    let got = limit_result("Ls", &content, "", true, true);
    assert_eq!(got, format!("ls success path=/repo files=5\n\n{NOTICE}"));
}

#[test]
fn a_wrapped_tool_call_prefers_the_args_path() {
    let content = serde_json::json!({
        "lsToolCall": {
            "args": {"path": "/asked/for"},
            "result": {
                "success": {
                    "directoryTreeRoot": {"absPath": "/actual/root", "numFiles": 3, "fullSubtreeExtensionCounts": padding()}
                }
            }
        }
    })
    .to_string();
    let got = limit_result("Ls", &content, "", true, true);
    assert_eq!(
        got,
        format!("ls success path=/asked/for files=3\n\n{NOTICE}"),
        "Go: firstNonEmpty(args path, root abs path)"
    );
}

#[test]
fn a_timeout_tree_is_summarized_too() {
    let content = serde_json::json!({
        "timeout": {
            "directoryTreeRoot": {"absPath": "/partial", "numFiles": 7, "fullSubtreeExtensionCounts": padding()}
        }
    })
    .to_string();
    let got = limit_result("Ls", &content, "", true, true);
    assert_eq!(got, format!("ls success path=/partial files=7\n\n{NOTICE}"));
}

#[test]
fn stored_fallback_text_wins_over_the_summary() {
    let content = bare_result("/repo/src", 42);
    let got = limit_result("Ls", &content, "ls /repo/src (42 files)", true, true);
    assert_eq!(
        got,
        format!("ls /repo/src (42 files)\n\n{NOTICE}"),
        "the stored fallback is the answer whenever it exists"
    );
}

#[test]
fn an_unparseable_result_falls_back_to_plain_truncation() {
    let got = limit_result("Ls", "not json at all", "", true, true);
    assert!(
        !got.contains("ls success"),
        "no summary without a parseable tree, got: {got}"
    );
    // An error-shaped result has no tree either.
    let error = serde_json::json!({"error": {"message": "denied"}}).to_string();
    let got = limit_result("Ls", &error, "", true, true);
    assert!(!got.contains("ls success"));
}

#[test]
fn non_ls_tools_are_not_touched() {
    let content = bare_result("/repo", 3);
    let got = limit_result("Read", &content, "", true, true);
    assert!(!got.contains("ls success"));
}
