//! Replays recorded skill folders and compares the scans with Go.

use std::collections::HashMap;
use std::path::PathBuf;

use cursor_backend::skill_multisource::*;
use serde_json::Value;

fn bool_map(value: &Value) -> Option<HashMap<String, bool>> {
    value.as_object().map(|m| {
        m.iter()
            .map(|(k, v)| (k.clone(), v.as_bool().unwrap()))
            .collect()
    })
}

#[test]
fn scans_match_go() {
    let mut rows = 0;
    for (i, line) in include_str!("golden/skill_multisource.jsonl")
        .lines()
        .enumerate()
    {
        let row: Value = serde_json::from_str(line).unwrap();
        let at = format!("scenario {i}");
        let base = std::env::temp_dir().join(format!("ms-rec-{i}"));
        let _ = std::fs::remove_dir_all(&base);
        let (home, ws, legacy) = (base.join("home"), base.join("ws"), base.join("legacy"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        for item in row["layout"].as_array().unwrap() {
            let root = match item["scope"].as_str().unwrap() {
                "home" => &home,
                "ws" => &ws,
                _ => &legacy,
            };
            let mut path: PathBuf = root.clone();
            for part in item["rel"].as_array().unwrap() {
                path.push(part.as_str().unwrap());
            }
            if item.get("file").is_some() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "x").unwrap();
            } else if item.get("empty").is_some() {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join("SKILL.md"), item["content"].as_str().unwrap()).unwrap();
            }
        }
        // Go made the legacy folder only when something went into it.
        let ws_arg = if row["use_ws"].as_bool().unwrap() {
            ws.to_string_lossy().into_owned()
        } else {
            String::new()
        };
        let short = |p: &str| {
            p.replace(&legacy.to_string_lossy().into_owned(), "LEGACY")
                .replace(&home.to_string_lossy().into_owned(), "HOME")
                .replace(&ws.to_string_lossy().into_owned(), "WS")
                .replace('\\', "/")
        };
        let conv = |list: &[SourcedSkill]| -> Vec<Value> {
            list.iter()
                .map(|s| {
                    let codes: Vec<String> = s.skill.diagnostics.iter().map(|d| d.code.clone()).collect();
                    serde_json::json!({
                        "name": s.skill.name,
                        "description": s.skill.description,
                        "source": s.source,
                        "path": short(&s.skill.full_path),
                        "hash": s.skill.content_hash,
                        "codes": if codes.is_empty() { Value::Null } else { serde_json::json!(codes) },
                    })
                })
                .collect()
        };
        let (all, diags) = scan_all(Some(&home), &ws_arg);
        assert_eq!(Value::Array(conv(&all)), row["all"].clone(), "{at} all");
        let want_diags = if row["diags"].is_null() {
            Value::Array(vec![])
        } else {
            row["diags"].clone()
        };
        assert_eq!(Value::Array(conv(&diags)), want_diags, "{at} diagnostics");
        let settings = ScanSettings {
            enabled: row["scan_enabled"].as_bool().unwrap(),
            sources: bool_map(&row["sources"]),
            enabled_skills: bool_map(&row["enabled"]),
        };
        let cands = scan_for_workspace(Some(&home), &ws_arg, &legacy.to_string_lossy(), &settings);
        let got: Vec<Value> = cands
            .iter()
            .map(|c| serde_json::json!({"name": c.name, "path": short(&c.full_path)}))
            .collect();
        let want = if row["cands"].is_null() {
            Value::Array(vec![])
        } else {
            row["cands"].clone()
        };
        assert_eq!(Value::Array(got), want, "{at} candidates");
        let _ = std::fs::remove_dir_all(&base);
        rows += 1;
    }
    assert_eq!(rows, 250);
}

#[test]
fn folder_list_edges() {
    assert!(ordered_scan_roots(Some(std::path::Path::new("  ")), "  ").is_empty());
    assert!(ordered_scan_roots(None, "").is_empty());
    let roots = ordered_scan_roots(Some(std::path::Path::new("H")), "W");
    // Workspace folders come first, the old BYOK folder last.
    assert_eq!(roots.first().unwrap().source, CURSOR);
    assert!(roots.first().unwrap().path.starts_with("W"));
    assert_eq!(roots.last().unwrap().source, BYOK);
    assert_eq!(roots.len(), 8 + 13);
}

mod cache {
    use cursor_backend::skill_multisource::*;
    use std::path::PathBuf;

    fn layout(base: &std::path::Path) -> (PathBuf, PathBuf) {
        let _ = std::fs::remove_dir_all(base);
        let home = base.join("home");
        let ws = base.join("ws");
        let skill = home.join(".cursor").join("skills").join("alpha");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: alpha\ndescription: the alpha skill\n---\nbody\n",
        )
        .unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        (home, ws)
    }

    #[test]
    fn a_second_scan_hits_the_cache() {
        let base = std::env::temp_dir().join("ms-cache-hit");
        let (home, ws) = layout(&base);
        invalidate_scan_cache();
        let first = scan_all_cached(Some(&home), ws.to_str().unwrap());
        let second = scan_all_cached(Some(&home), ws.to_str().unwrap());
        assert_eq!(first.0.len(), 1);
        assert_eq!(first, second);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_in_place_edit_invalidates() {
        let base = std::env::temp_dir().join("ms-cache-edit");
        let (home, ws) = layout(&base);
        invalidate_scan_cache();
        let first = scan_all_cached(Some(&home), ws.to_str().unwrap());
        // The fingerprint carries each SKILL.md's mtime and size: an edit
        // with a different size must miss the cache even within the same
        // millisecond.
        std::fs::write(
            home.join(".cursor")
                .join("skills")
                .join("alpha")
                .join("SKILL.md"),
            "---\nname: alpha\ndescription: the alpha skill, now longer\n---\nbody\n",
        )
        .unwrap();
        let second = scan_all_cached(Some(&home), ws.to_str().unwrap());
        assert_ne!(
            first.0[0].skill.description, second.0[0].skill.description,
            "the edited scan replaces the cached one"
        );
        assert!(second.0[0].skill.description.contains("now longer"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn invalidation_forces_a_rescan() {
        let base = std::env::temp_dir().join("ms-cache-inv");
        let (home, ws) = layout(&base);
        invalidate_scan_cache();
        let first = scan_all_cached(Some(&home), ws.to_str().unwrap());
        // Same content rewritten: the fingerprint is stable enough that a
        // hit would return identical data either way — what invalidation
        // proves is the slot is dropped, so the delete of the skill is seen.
        std::fs::remove_dir_all(home.join(".cursor").join("skills").join("alpha")).unwrap();
        invalidate_scan_cache();
        let second = scan_all_cached(Some(&home), ws.to_str().unwrap());
        assert_eq!(first.0.len(), 1);
        assert!(second.0.is_empty(), "the rescan sees the deletion");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_fingerprint_names_missing_roots() {
        let base = std::env::temp_dir().join("ms-cache-fp");
        let (home, ws) = layout(&base);
        let roots = ordered_scan_roots(Some(&home), ws.to_str().unwrap());
        let fingerprint = scan_fingerprint(&roots);
        assert!(fingerprint.contains("missing"), "uncreated tool folders");
        assert!(fingerprint.contains("SKILL.md"), "the skill file's stamp");
        assert!(
            fingerprint.ends_with(match std::env::consts::OS {
                "macos" => "darwin",
                os => os,
            }),
            "the Go OS name closes the key"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
