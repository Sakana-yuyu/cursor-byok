//! The storage guards Go applies before a message or context is written:
//! per-item caps, total budgets, count caps, and the head-and-tail cut.

use cursor_backend::prompt_guard::{
    guard_agent_skills, guard_selected_cursor_commands, guard_skill_descriptors, guard_string_map,
    guard_string_slice, normalize_user_message_for_storage,
};
use cursor_proto::agent::v1::{
    AgentSkill, SelectedContext, SelectedCursorCommand, SelectedFile, SkillDescriptor, UserMessage,
};

fn chars(c: char, n: usize) -> String {
    std::iter::repeat_n(c, n).collect()
}

#[test]
fn user_message_text_is_cut_head_and_tail() {
    let mut message = UserMessage {
        text: chars('x', 40_000),
        ..Default::default()
    };
    let normalized = normalize_user_message_for_storage(&message);
    let total = normalized.text.chars().count();
    assert!(total <= 32_000, "the cut answer fits the cap, got {total}");
    assert!(
        normalized
            .text
            .contains("[truncated: user_message.text exceeded 32000 chars; kept head and tail from 40000 chars]"),
        "Go's notice names the label, the cap and the original length"
    );
    assert!(normalized.text.starts_with('x'));
    assert!(normalized.text.ends_with('x'));
    // Untouched when short.
    message.text = "hello".into();
    assert_eq!(normalize_user_message_for_storage(&message).text, "hello");
}

#[test]
fn rich_text_and_reminder_only_rewrite_when_present() {
    let message = UserMessage {
        text: "t".into(),
        rich_text: Some("   ".into()),
        subagent_system_reminder: Some("  short  ".into()),
        ..Default::default()
    };
    let normalized = normalize_user_message_for_storage(&message);
    assert_eq!(
        normalized.rich_text.as_deref(),
        Some("   "),
        "whitespace-only rich text is left alone"
    );
    assert_eq!(
        normalized.subagent_system_reminder.as_deref(),
        Some("short"),
        "a present reminder is trimmed before storage"
    );
}

#[test]
fn selected_files_budget_spends_across_files() {
    let file = |content: String| SelectedFile {
        content,
        path: "p".into(),
        ..Default::default()
    };
    let message = UserMessage {
        text: "t".into(),
        selected_context: Some(SelectedContext {
            files: vec![
                file(chars('a', 20_000)),
                file("".into()),
                file(chars('b', 20_000)),
                file(chars('c', 20_000)),
                file(chars('d', 20_000)),
                file(chars('e', 20_000)),
            ],
            ..Default::default()
        }),
        ..Default::default()
    };
    let normalized = normalize_user_message_for_storage(&message);
    let files = &normalized.selected_context.as_ref().unwrap().files;
    assert_eq!(
        files.len(),
        4,
        "four files at the 16k cap exactly spend the 64k total; the fifth drops"
    );
    assert!(
        !files.iter().any(|f| f.content.starts_with('e')),
        "the file past the budget never enters"
    );
    assert!(
        !files.iter().any(|f| f.content.is_empty()),
        "empty-content files drop out"
    );
    for f in files {
        assert!(
            f.content.chars().count() <= 16_001 + 200,
            "each file fits its own cap"
        );
    }
}

#[test]
fn cursor_commands_cap_names_and_count() {
    let command = |name: &str, content: &str| SelectedCursorCommand {
        name: name.into(),
        content: content.into(),
        ..Default::default()
    };
    let mut commands: Vec<_> = (0..12)
        .map(|i| command("n", &format!("content-{i}")))
        .collect();
    commands.push(command(&chars('N', 300), "content"));
    let guarded = guard_selected_cursor_commands(&commands);
    assert_eq!(guarded.len(), 8, "at most eight commands survive");
    let long = guard_selected_cursor_commands(&[command(&chars('N', 300), "content")]);
    assert!(
        long[0].name.chars().count() <= 256 + 200,
        "the name fits its cap"
    );
}

#[test]
fn skill_descriptions_share_a_total_budget() {
    let descriptor = |description: String| SkillDescriptor {
        description,
        ..Default::default()
    };
    let descriptors: Vec<_> = (0..32).map(|_| descriptor(chars('d', 800))).collect();
    let guarded = guard_skill_descriptors(&descriptors);
    let total: usize = guarded.iter().map(|d| d.description.chars().count()).sum();
    assert!(
        total <= 16_000 + 100,
        "descriptions together fit the 16k total, got {total}"
    );
    assert!(guarded.len() <= 32);
}

#[test]
fn agent_skills_keep_everything_but_cut_content() {
    let skill = |content: String| AgentSkill {
        content,
        ..Default::default()
    };
    let guarded = guard_agent_skills(&vec![skill(chars('c', 8_000)); 20]);
    assert_eq!(guarded.len(), 16, "at most sixteen skills");
    for skill in &guarded {
        assert!(
            skill.content.chars().count() <= 6_000 + 200,
            "content is cut to its cap"
        );
    }
}

#[test]
fn string_maps_sort_keys_and_drop_blanks() {
    let mut input = std::collections::BTreeMap::new();
    input.insert("  ".into(), "v".into());
    input.insert("b".into(), "  ".into());
    input.insert("z".into(), "last".into());
    input.insert("a".into(), "first".into());
    let guarded = guard_string_map(&input, "label", 1_000, 1_000, 10);
    assert_eq!(guarded.len(), 2);
    let keys: Vec<_> = guarded.keys().cloned().collect();
    assert_eq!(keys, vec!["a", "z"], "sorted, blanks gone");
}

#[test]
fn string_slices_cap_count_and_budget() {
    let input: Vec<String> = (0..30).map(|i| format!("item-{i}")).collect();
    let guarded = guard_string_slice(&input, "label", 100, 1_000, 5);
    assert_eq!(guarded.len(), 5, "the count cap bites first");
}
