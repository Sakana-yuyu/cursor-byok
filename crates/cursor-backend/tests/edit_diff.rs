//! Checks the edit diff against what the Go service made for the same texts.

use cursor_backend::edit_diff::compute_edit_diff;
use serde_json::Value;

#[test]
fn diffs_match_go() {
    let mut count = 0;
    for line in include_str!("golden/edit_diff.jsonl").lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let (diff, added, removed) = compute_edit_diff(
            row["before"].as_str().unwrap(),
            row["after"].as_str().unwrap(),
        );
        assert_eq!(diff, row["diff"].as_str().unwrap(), "{row}");
        assert_eq!(added as i64, row["added"].as_i64().unwrap(), "{row}");
        assert_eq!(removed as i64, row["removed"].as_i64().unwrap(), "{row}");
        count += 1;
    }
    assert_eq!(count, 3305);
}

#[test]
fn an_edit_with_only_full_contents_is_replayed_as_a_diff() {
    use cursor_backend::tool_result_replay::limit_result;

    let content =
        r#"{"success":{"beforeFullFileContent":"a\nb\nc\n","afterFullFileContent":"a\nB\nc\n"}}"#;
    let (diff, added, removed) = compute_edit_diff("a\nb\nc\n", "a\nB\nc\n");
    assert_eq!((added, removed), (1, 1));
    assert_eq!(diff, "@@ -1,6 +1,6 @@\n a%0A\n-b%0A\n+B%0A\n c%0A\n");
    let shown = limit_result("Edit", content, "", false, false);
    let value: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(value["success"]["diff_string"], diff.trim());
    // No change at all leaves the file's new content to show.
    let same = r#"{"success":{"beforeFullFileContent":"x\n","afterFullFileContent":"x\n"}}"#;
    let shown: Value = serde_json::from_str(&limit_result("Edit", same, "", false, false)).unwrap();
    assert_eq!(shown["success"]["after_full_file_content"], "x");
}
