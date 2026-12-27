use cursor_core::skills::sync_to_cursor_skills_dir;

#[test]
fn sync_writes_bundled_skills_under_the_target_directory() {
    let dir = std::env::temp_dir().join(format!("cursor-core-skills-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let first = sync_to_cursor_skills_dir(dir.to_string_lossy().into_owned()).expect("sync");
    let first = serde_json::to_value(first).expect("serialize");

    assert!(first["Total"].as_u64().unwrap() > 0, "{first}");
    assert_eq!(first["Failed"], 0, "{first}");
    assert!(std::fs::read_dir(&dir).unwrap().next().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}
