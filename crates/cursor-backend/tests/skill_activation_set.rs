//! The activation-set carry-over between a conversation and its subagents
//! (Go `readParentActivatedSkills` / `writeActivatedSkillsToConversation`).

use cursor_backend::history::{ConversationFile, ConversationFileStore};
use cursor_backend::skill_store::*;
use cursor_proto::agent::v1::AgentMode;

fn harness(name: &str) -> (std::path::PathBuf, ConversationFileStore) {
    let root = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    (root.clone(), ConversationFileStore::new(root))
}

#[test]
fn the_write_lands_in_memory_and_on_disk() {
    let (root, store) = harness("skill-as-write");
    store.create("conv", AgentMode::Agent).unwrap();
    let mut conversation = store.load("conv").unwrap().unwrap();
    write_activated_skills_to_conversation(
        &store,
        &mut conversation,
        vec!["find-skills".into(), "rust-anything".into()],
    );
    assert_eq!(
        conversation.last_activated_skills,
        vec!["find-skills", "rust-anything"],
        "the in-memory conversation carries the names"
    );
    let reloaded = store.load("conv").unwrap().unwrap();
    assert_eq!(
        reloaded.last_activated_skills,
        vec!["find-skills", "rust-anything"],
        "the persisted metadata carries them for a later subagent"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_child_reads_the_parents_set() {
    let (root, store) = harness("skill-as-read");
    store.create("parent", AgentMode::Agent).unwrap();
    let mut parent = store.load("parent").unwrap().unwrap();
    write_activated_skills_to_conversation(&store, &mut parent, vec!["skill-a".into()]);
    let child = ConversationFile {
        parent_conversation_id: "parent".into(),
        ..ConversationFile {
            conversation_id: "child".into(),
            ..Default::default()
        }
    };
    assert_eq!(
        read_parent_activated_skills(&store, &child),
        vec!["skill-a"]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn missing_links_degrade_to_an_empty_set() {
    let (root, store) = harness("skill-as-missing");
    // No parent id at all.
    let orphan = ConversationFile {
        conversation_id: "orphan".into(),
        ..Default::default()
    };
    assert!(read_parent_activated_skills(&store, &orphan).is_empty());
    // A parent id that does not exist on disk.
    let dangling = ConversationFile {
        parent_conversation_id: "ghost".into(),
        ..ConversationFile {
            conversation_id: "child".into(),
            ..Default::default()
        }
    };
    assert!(read_parent_activated_skills(&store, &dangling).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_write_is_best_effort_for_a_store_miss() {
    let (root, store) = harness("skill-as-nopanic");
    // The conversation was never created in the store: the write must not
    // fail the compile — the in-memory names still land.
    let mut conversation = ConversationFile {
        conversation_id: "ghost".into(),
        ..Default::default()
    };
    write_activated_skills_to_conversation(&store, &mut conversation, vec!["x".into()]);
    assert_eq!(conversation.last_activated_skills, vec!["x"]);
    // And a blank conversation id is an outright no-op.
    let mut blank = ConversationFile::default();
    write_activated_skills_to_conversation(&store, &mut blank, vec!["x".into()]);
    assert!(blank.last_activated_skills.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}
