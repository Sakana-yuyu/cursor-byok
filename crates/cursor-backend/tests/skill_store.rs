//! Checks skill manifests, the folder scan and the prompt section against Go.

use std::collections::HashSet;

use cursor_backend::skill_store::*;
use serde_json::Value;

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap().to_owned()
}

#[test]
fn manifests_match_go() {
    let mut manifests = 0;
    for (i, line) in include_str!("golden/skill_store.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row.get("content").is_none() {
            continue;
        }
        let at = format!("manifest {i}: {:?}", row["content"]);
        let content = s(&row, "content");
        let (fm, std) = extract_frontmatter(&content);
        assert_eq!(fm, s(&row, "fm"), "{at}");
        assert_eq!(std, row["std"].as_bool().unwrap(), "{at}");
        let root = std::env::temp_dir().join(format!("skill-man-{}-{i}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("SKILL.md");
        std::fs::write(&path, &content).unwrap();
        let (skill, ok) = read_skill_file(&path);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(ok, row["ok"].as_bool().unwrap(), "{at}");
        assert_eq!(skill.name, s(&row, "name"), "{at}");
        assert_eq!(skill.description, s(&row, "description"), "{at}");
        assert_eq!(skill.version, s(&row, "version"), "{at}");
        assert_eq!(skill.content_hash, s(&row, "hash"), "{at}");
        let want: Vec<(String, String)> = row["diag"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (s(d, "code"), s(d, "message")))
            .collect();
        let got: Vec<(String, String)> = skill
            .diagnostics
            .iter()
            .map(|d| (d.code.clone(), d.message.clone()))
            .collect();
        assert_eq!(got, want, "{at}");
        assert!(skill.full_path.ends_with("SKILL.md"), "{at}");
        manifests += 1;
    }
    assert_eq!(manifests, 900);
}

#[test]
fn folder_scans_match_go() {
    let mut scans = 0;
    for (i, line) in include_str!("golden/skill_store.jsonl").lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let Some(entries) = row.get("entries") else {
            continue;
        };
        let at = format!("scan {i}");
        let root = std::env::temp_dir().join(format!("skill-scan-{}-{i}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for entry in entries.as_array().unwrap() {
            let dir = root.join(entry["dir"].as_str().unwrap());
            if entry.get("file").is_some() {
                let _ = std::fs::write(&dir, "file");
            } else if entry.get("empty").is_some() {
                let _ = std::fs::create_dir_all(&dir);
            } else {
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join("SKILL.md"), s(entry, "content"));
            }
        }
        let skills = scan_legacy_root(&root).unwrap();
        let prefix = root.to_string_lossy().into_owned();
        let want = row["skills"].as_array().cloned().unwrap_or_default();
        assert_eq!(skills.len(), want.len(), "{at}");
        for (skill, want) in skills.iter().zip(&want) {
            assert_eq!(skill.name, s(want, "name"), "{at}");
            assert_eq!(skill.description, s(want, "description"), "{at}");
            assert_eq!(skill.version, s(want, "version"), "{at}");
            assert_eq!(skill.content_hash, s(want, "hash"), "{at}");
            let tail = skill
                .full_path
                .strip_prefix(&prefix)
                .unwrap()
                .replace('\\', "/");
            assert_eq!(tail, s(want, "path"), "{at}");
        }
        let (section, count) = agent_skills_section(&skills);
        assert_eq!(section.replace(&prefix, "ROOT"), s(&row, "section"), "{at}");
        assert_eq!(count as i64, row["count"].as_i64().unwrap(), "{at}");
        let mut excluded = HashSet::new();
        if row["excluded"].as_i64().unwrap() > 0 {
            excluded.insert(path_key(&skills[0].full_path));
        }
        let remaining = filter_excluding_paths(skills, &excluded).len();
        assert_eq!(remaining as i64, row["remaining"].as_i64().unwrap(), "{at}");
        let _ = std::fs::remove_dir_all(&root);
        scans += 1;
    }
    assert_eq!(scans, 120);
}

#[test]
fn settings_helpers() {
    use std::collections::HashMap;
    assert!(source_enabled(None, "cursor"));
    let mut sources = HashMap::new();
    sources.insert("cursor".to_owned(), false);
    assert!(!source_enabled(Some(&sources), " Cursor "));
    assert!(source_enabled(Some(&sources), "claude"));
    assert!(!has_enabled_setting(None));
    assert!(!has_enabled_setting(Some(&sources)));
    sources.insert("x".into(), true);
    assert!(has_enabled_setting(Some(&sources)));
    let mut raw = HashMap::new();
    raw.insert(" Foo ".to_owned(), true);
    raw.insert("  ".to_owned(), true);
    let cloned = clone_setting_map(&raw).unwrap();
    assert_eq!(cloned.len(), 1);
    assert!(cloned["foo"]);
    assert!(clone_setting_map(&HashMap::new()).is_none());
    assert_eq!(path_key("  "), "");
    assert_eq!(
        path_key("a/./b/../c"),
        if cfg!(windows) { "a\\c" } else { "a/c" }
    );
    assert_eq!(agent_skills_section(&[]), (String::new(), 0));
}

fn manifest(text: &str) -> (Metadata, Vec<Diagnostic>) {
    parse_manifest(text.as_bytes())
}

#[test]
fn manifest_edges() {
    // A lone quote stays as it is.
    assert_eq!(manifest("name: \"\ndescription: d\n---\n").0.name, "\"");
    // Fence lines may carry spaces; a version in quotes is trimmed.
    let (metadata, diagnostics) =
        manifest("---  \nname: n\ndescription: d\nversion: \" 4 \"\n  ---  \nbody");
    assert!(diagnostics.is_empty());
    assert_eq!(metadata.version, "4");
    assert_eq!(
        extract_frontmatter("  ---\r\na: 1\r\n---  \r\nz"),
        ("a: 1".into(), true)
    );
    // The limits are inclusive.
    let name = "n".repeat(MAX_NAME_BYTES);
    assert!(
        manifest(&format!("name: {name}\ndescription: d\n"))
            .1
            .is_empty()
    );
    let name = "n".repeat(MAX_NAME_BYTES + 1);
    assert_eq!(
        manifest(&format!("name: {name}\ndescription: d\n")).1[0].code,
        "name_too_large"
    );
    let description = "d".repeat(MAX_METADATA_BYTES);
    let (_, diagnostics) = manifest(&format!(
        "---\ndescription: {}\n---\n",
        &description[..MAX_METADATA_BYTES - 13]
    ));
    assert_eq!(diagnostics[0].code, "name_required");
    assert_eq!(diagnostics[1].code, "description_too_large");
    let (_, diagnostics) = manifest(&format!(
        "---\nname: n\nx: {}\n---\n",
        &description[..MAX_METADATA_BYTES - 3]
    ));
    assert_eq!(diagnostics[0].code, "metadata_too_large");
    // An empty header is valid YAML with nothing in it.
    assert_eq!(manifest("---\n---\n").1[0].code, "name_required");
}

#[test]
fn section_edges() {
    let skill = GlobalSkill {
        name: "tool".into(),
        full_path: "C:\\a&b\\SKILL.md".into(),
        ..GlobalSkill::default()
    };
    let (section, count) = agent_skills_section(&[skill]);
    assert_eq!(count, 1);
    assert!(section.contains("<agent_skill fullPath=\"C:\\a&amp;b\\SKILL.md\">tool</agent_skill>"));
    assert_eq!(path_key("."), ".");
    assert_eq!(
        path_key("../x"),
        if cfg!(windows) { "..\\x" } else { "../x" }
    );
    assert_eq!(
        path_key("a/../../x"),
        if cfg!(windows) { "..\\x" } else { "../x" }
    );
    if cfg!(windows) {
        assert_eq!(path_key("C:\\A\\B"), "c:\\a\\b");
    }
}
