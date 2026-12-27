//! The request-context normalization Go applies before storage: the
//! static half on turn one, the realtime half afterwards, and the skill
//! descriptors merged out of three different doors.

use cursor_backend::request_context::{
    collect_skill_descriptors, filter_non_skill_rules, infer_skill_name, infer_skill_package_type,
    is_skill_file_path, normalize_request_context_for_storage_mode,
};
use cursor_proto::agent::v1::cursor_rule_type::Type as CursorRuleTypeKind;
use cursor_proto::agent::v1::{
    AgentSkill, CursorRule, CursorRuleType, CursorRuleTypeAgentFetched, McpFileSystemOptions,
    PackageType, RequestContext, SkillDescriptor, SkillOptions,
};

fn skill_rule(path: &str, description: &str) -> CursorRule {
    CursorRule {
        full_path: path.into(),
        content: "body".into(),
        r#type: Some(CursorRuleType {
            r#type: Some(CursorRuleTypeKind::AgentFetched(
                CursorRuleTypeAgentFetched {
                    description: description.into(),
                },
            )),
        }),
        ..Default::default()
    }
}

#[test]
fn static_normalization_collects_skills_out_of_rules() {
    let context = RequestContext {
        rules: vec![
            skill_rule("/repo/.agents/skills/review/SKILL.md", "reviews code"),
            CursorRule {
                full_path: "/repo/.cursor/rules/style.mdc".into(),
                content: "style rule".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let normalized = normalize_request_context_for_storage_mode(&context, true)
        .expect("a static context always normalizes");
    assert_eq!(
        normalized.rules.len(),
        1,
        "the SKILL.md rule leaves the rules list"
    );
    assert_eq!(
        normalized.rules[0].full_path,
        "/repo/.cursor/rules/style.mdc"
    );
    let descriptors = &normalized
        .skill_options
        .as_ref()
        .expect("the skill becomes a descriptor")
        .skill_descriptors;
    assert_eq!(descriptors.len(), 1);
    assert_eq!(
        descriptors[0].name, "review",
        "the SKILL.md parent folder names it"
    );
    assert_eq!(descriptors[0].description, "reviews code");
    assert_eq!(
        descriptors[0].package_type,
        PackageType::CursorProject as i32,
        "the .agents/skills path marks a project skill"
    );
    assert!(
        normalized.agent_skills.is_empty(),
        "agent skills are consumed"
    );
}

#[test]
fn descriptors_merge_across_the_three_doors() {
    let context = RequestContext {
        skill_options: Some(SkillOptions {
            skill_descriptors: vec![SkillDescriptor {
                readme_file_path: "/repo/.agents/skills/review/SKILL.md".into(),
                description: "from options".into(),
                enabled: false,
                ..Default::default()
            }],
        }),
        agent_skills: vec![AgentSkill {
            full_path: "/repo/.agents/skills/review/SKILL.md".into(),
            description: "from the skill itself".into(),
            parse_error: None,
            ..Default::default()
        }],
        rules: vec![],
        ..Default::default()
    };
    let descriptors = collect_skill_descriptors(&context);
    assert_eq!(descriptors.len(), 1, "same readme path merges into one");
    assert_eq!(
        descriptors[0].description, "from options",
        "the first non-empty description wins"
    );
    assert!(
        descriptors[0].enabled,
        "an enabled candidate re-enables the merged descriptor"
    );
}

#[test]
fn descriptors_without_description_or_readme_drop() {
    let context = RequestContext {
        skill_options: Some(SkillOptions {
            skill_descriptors: vec![
                SkillDescriptor {
                    readme_file_path: "/x/SKILL.md".into(),
                    description: "".into(),
                    ..Default::default()
                },
                SkillDescriptor {
                    description: "has description but no path".into(),
                    ..Default::default()
                },
            ],
        }),
        ..Default::default()
    };
    assert!(
        collect_skill_descriptors(&context).is_empty(),
        "Go: readme path and description are both required"
    );
}

#[test]
fn realtime_normalization_keeps_only_what_changes() {
    let context = RequestContext {
        rules: vec![
            skill_rule("/repo/.agents/skills/review/SKILL.md", "reviews"),
            CursorRule {
                full_path: "style.mdc".into(),
                content: "style".into(),
                ..Default::default()
            },
        ],
        user_intent_summary: Some("  the user wants tests  ".into()),
        mcp_file_system_options: Some(McpFileSystemOptions {
            workspace_project_dir: "  /repo  ".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let normalized = normalize_request_context_for_storage_mode(&context, false)
        .expect("realtime content exists");
    assert!(
        normalized.skill_options.is_none(),
        "skills never ride the realtime half"
    );
    assert_eq!(normalized.rules.len(), 1, "skill rules filter out");
    assert_eq!(
        normalized.user_intent_summary.as_deref(),
        Some("the user wants tests"),
        "realtime strings are trimmed"
    );
    assert_eq!(
        normalized
            .mcp_file_system_options
            .as_ref()
            .unwrap()
            .workspace_project_dir,
        "/repo",
        "the workspace marker is trimmed"
    );
}

#[test]
fn empty_realtime_content_means_no_entry() {
    let context = RequestContext::default();
    assert!(
        normalize_request_context_for_storage_mode(&context, false).is_none(),
        "nothing real means no entry at all"
    );
}

#[test]
fn skill_path_inference_matches_go() {
    assert!(is_skill_file_path("/repo/x/SKILL.md"));
    assert!(is_skill_file_path("/repo/x/skill.MD"), "case aside");
    assert!(!is_skill_file_path("/repo/x/SKILL.md.bak"));
    assert_eq!(infer_skill_name("/repo/skills/review/SKILL.md"), "review");
    assert_eq!(infer_skill_name("/repo/notes.md"), "notes");
    assert_eq!(
        infer_skill_package_type("/repo/.agents/skills/x/SKILL.md"),
        PackageType::CursorProject
    );
    assert_eq!(
        infer_skill_package_type("/home/u/.cursor/skills/x/SKILL.md"),
        PackageType::CursorPersonal
    );
    assert_eq!(
        infer_skill_package_type("/repo/random/SKILL.md"),
        PackageType::Unspecified
    );
}

#[test]
fn non_skill_rules_filter_keeps_order() {
    let rules = vec![
        CursorRule {
            full_path: "a.mdc".into(),
            ..Default::default()
        },
        skill_rule("/x/SKILL.md", "d"),
        CursorRule {
            full_path: "b.mdc".into(),
            ..Default::default()
        },
    ];
    let kept = filter_non_skill_rules(&rules);
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].full_path, "a.mdc");
    assert_eq!(kept[1].full_path, "b.mdc");
}
