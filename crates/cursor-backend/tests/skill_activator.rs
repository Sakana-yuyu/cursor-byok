//! Checks word splitting and which skills get activated against Go.

use std::collections::{HashMap, HashSet};

use cursor_backend::skill_activator::*;
use cursor_backend::skill_store::{GlobalSkill, path_key, scan_legacy_root};
use serde_json::Value;

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The legacy-folder part of Go's scan: enabled skills only, a name once,
/// ordered by name.
fn scan(root: &std::path::Path, enabled: &HashMap<String, bool>) -> Vec<GlobalSkill> {
    let mut seen = HashSet::new();
    let mut skills: Vec<GlobalSkill> = scan_legacy_root(root)
        .unwrap()
        .into_iter()
        .filter(|skill| {
            let key = skill.name.trim().to_lowercase();
            !key.is_empty() && enabled.get(&key).copied().unwrap_or(false) && seen.insert(key)
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

#[test]
fn recorded_cases_match_go() {
    let (mut tokens, mut activations, mut mentions, mut cuts) = (0, 0, 0, 0);
    let activator = SkillActivator::new();
    for (i, line) in include_str!("golden/skill_activator.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("row {i}");
        match row["kind"].as_str().unwrap() {
            "tokenize" => {
                let text = row["text"].as_str().unwrap();
                assert_eq!(tokenize(text), strings(&row["tokens"]), "{at}: {text:?}");
                tokens += 1;
            }
            "cut" => {
                let text = row["text"].as_str().unwrap();
                assert_eq!(
                    cursor_backend::skill_segment::cut(text),
                    strings(&row["words"]),
                    "{at}: {text:?}"
                );
                assert_eq!(tokenize(text), strings(&row["tokens"]), "{at}: {text:?}");
                cuts += 1;
            }
            "mention" => {
                let got = mention_offset(
                    row["query"].as_str().unwrap(),
                    row["name"].as_str().unwrap(),
                );
                assert_eq!(
                    got.map(|n| n as i64).unwrap_or(-1),
                    row["offset"].as_i64().unwrap(),
                    "{at}"
                );
                mentions += 1;
            }
            _ => {
                let root = std::env::temp_dir().join(format!("skills-act-{}", activations));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                for made in row["skills"].as_array().unwrap() {
                    let dir = root.join(made["dir"].as_str().unwrap());
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("SKILL.md"), made["content"].as_str().unwrap())
                        .unwrap();
                }
                let enabled: HashMap<String, bool> = row["enabled"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
                    .collect();
                let scanned = scan(&root, &enabled);
                let names: Vec<String> = scanned.iter().map(|s| s.name.clone()).collect();
                assert_eq!(names, strings(&row["scanned"]), "{at}");
                for query in row["queries"].as_array().unwrap() {
                    let excluded: HashSet<String> =
                        strings(&query["excluded"]).into_iter().collect();
                    let got = activator.activate(
                        scanned.clone(),
                        query["query"].as_str().unwrap(),
                        &strings(&query["parent"]),
                        &excluded,
                    );
                    let got: Vec<String> = got.into_iter().map(|s| s.name).collect();
                    assert_eq!(
                        got,
                        strings(&query["activated"]),
                        "{at}: {}",
                        query["query"]
                    );
                }
                let _ = std::fs::remove_dir_all(&root);
                activations += 1;
            }
        }
    }
    assert_eq!((tokens, activations, mentions, cuts), (400, 400, 8, 700));
    assert_eq!(path_key("A"), if cfg!(windows) { "a" } else { "A" });
}
