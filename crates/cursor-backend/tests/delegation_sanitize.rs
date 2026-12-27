//! Worker text made safe to report, against Go's `sanitizeNarrativeText`.

use cursor_backend::delegation_sanitize::sanitize_text;
use serde_json::Value;

#[test]
fn sanitize_matches_go() {
    let golden = include_str!("golden/delegation_sanitize.jsonl");
    let mut failures = Vec::new();
    let mut checked = 0;
    for line in golden.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let text = row["text"].as_str().unwrap();
        let hint = row["hint"].as_str().unwrap();
        let want = row["out"].as_str().unwrap();
        let got = sanitize_text(text, hint);
        if got != want {
            failures.push(format!("{text:?} hint {hint:?}: ours {got:?} Go {want:?}"));
        }
        checked += 1;
    }
    assert!(checked > 4000);
    assert!(
        failures.is_empty(),
        "{} of {checked} differ:\n{}",
        failures.len(),
        failures
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn an_empty_error_is_a_stock_message() {
    use cursor_backend::delegation_sanitize::sanitize_error;
    assert_eq!(sanitize_error("  ", ""), "delegated operation failed");
    assert_eq!(sanitize_error(" boom 12345 ", ""), "boom <n>");
}
