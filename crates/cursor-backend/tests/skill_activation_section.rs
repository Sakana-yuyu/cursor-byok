//! `buildActivatedSkillsPromptSectionForWorkspaceExcluding`: the sparse
//! activation chain's assembly against Go's rules.

use std::collections::{HashMap, HashSet};

use cursor_backend::history::ConversationFileStore;
use cursor_backend::skill_activator::SkillActivator;
use cursor_backend::skill_multisource::ScanSettings;
use cursor_backend::skill_store::*;
use cursor_proto::agent::v1::AgentMode;

fn write_skill(root: &std::path::Path, source_dir: &str, name: &str, description: &str) {
    let dir = root.join(source_dir).join("skills").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\nbody\n"),
    )
    .unwrap();
}

fn harness(
    name: &str,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    ConversationFileStore,
) {
    let base = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&base);
    let (home, ws, store_root) = (base.join("home"), base.join("ws"), base.join("store"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    (
        home,
        ws,
        store_root.clone(),
        ConversationFileStore::new(store_root),
    )
}

fn settings() -> ScanSettings {
    ScanSettings {
        enabled: true,
        sources: None,
        enabled_skills: Some(HashMap::from([
            ("alpha".to_owned(), true),
            ("beta".to_owned(), true),
            ("find-skills".to_owned(), true),
        ])),
    }
}

#[test]
fn without_an_activator_everything_scanned_is_injected() {
    let (home, ws, _root, store) = harness("skill-sec-full");
    write_skill(&home, ".cursor", "alpha", "the alpha skill");
    let (section, count) = build_activated_skills_section(
        &store,
        Some(&home),
        ws.to_str().unwrap(),
        "",
        &settings(),
        None,
        "anything",
        None,
        &HashSet::new(),
    );
    assert_eq!(count, 1);
    assert!(section.contains("<agent_skills>"));
    assert!(section.contains("the alpha skill"));
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn the_activation_writes_the_set_back_for_subagents() {
    let (home, ws, _root, store) = harness("skill-sec-writeback");
    write_skill(&home, ".cursor", "alpha", "rust migration porting tasks");
    store.create("conv", AgentMode::Agent).unwrap();
    let mut conversation = store.load("conv").unwrap().unwrap();
    let activator = SkillActivator::new();
    let (section, count) = build_activated_skills_section(
        &store,
        Some(&home),
        ws.to_str().unwrap(),
        "",
        &settings(),
        Some(&activator),
        "alpha",
        Some(&mut conversation),
        &HashSet::new(),
    );
    // The query names the skill explicitly — it is activated.
    assert!(count >= 1, "the named skill activates, section: {section}");
    let reloaded = store.load("conv").unwrap().unwrap();
    assert!(
        reloaded
            .last_activated_skills
            .iter()
            .any(|name| name == "alpha"),
        "the activated set is written back: {:?}",
        reloaded.last_activated_skills
    );
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn a_child_conversation_does_not_write_back() {
    let (home, ws, _root, store) = harness("skill-sec-child");
    write_skill(&home, ".cursor", "alpha", "the alpha skill");
    store.create("child", AgentMode::Agent).unwrap();
    let mut child = store.load("child").unwrap().unwrap();
    child.subagent_type_name = "explore".into();
    let activator = SkillActivator::new();
    let _ = build_activated_skills_section(
        &store,
        Some(&home),
        ws.to_str().unwrap(),
        "",
        &settings(),
        Some(&activator),
        "alpha",
        Some(&mut child),
        &HashSet::new(),
    );
    let reloaded = store.load("child").unwrap().unwrap();
    assert!(
        reloaded.last_activated_skills.is_empty(),
        "a subagent conversation never writes its set back"
    );
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}

#[test]
fn no_activation_means_no_section() {
    let (home, ws, _root, store) = harness("skill-sec-empty");
    // Nothing scanned at all — the activator finds no candidates.
    let activator = SkillActivator::new();
    let (section, count) = build_activated_skills_section(
        &store,
        Some(&home),
        ws.to_str().unwrap(),
        "",
        &settings(),
        Some(&activator),
        "alpha",
        None,
        &HashSet::new(),
    );
    assert_eq!((section.as_str(), count), ("", 0));
    let _ = std::fs::remove_dir_all(home.parent().unwrap());
}
