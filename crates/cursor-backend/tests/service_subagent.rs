//! The subagent model overrides, against the Go parse and lookup rules.

use cursor_backend::service_subagent::{
    clone_subagent_model_overrides, lookup_override, parse_subagent_model_overrides,
    resolve_task_model, summarize_overrides,
};
use cursor_proto::agent::v1::subagent_model_override::Selection;
use cursor_proto::agent::v1::{RequestedModel, SubagentModelOverride};

fn model_override(subagent_type: &str, model_id: &str) -> SubagentModelOverride {
    SubagentModelOverride {
        subagent_type: subagent_type.into(),
        selection: Some(Selection::Model(RequestedModel {
            model_id: model_id.into(),
            ..Default::default()
        })),
    }
}

#[test]
fn valid_overrides_parse_into_their_type() {
    let parsed = parse_subagent_model_overrides(&[
        model_override("explore", "gpt-5"),
        SubagentModelOverride {
            subagent_type: "shell".into(),
            selection: Some(Selection::Inherit(true)),
        },
        SubagentModelOverride {
            subagent_type: "browserUse".into(),
            selection: Some(Selection::Disabled(true)),
        },
    ]);
    assert_eq!(parsed.raw_count, 3);
    assert!(parsed.ignored.is_empty());
    assert_eq!(parsed.overrides["explore"].selection, "model");
    assert_eq!(parsed.overrides["explore"].model_id, "gpt-5");
    assert_eq!(parsed.overrides["shell"].selection, "inherit");
    assert_eq!(parsed.overrides["browserUse"].selection, "disabled");
}

#[test]
fn bad_entries_are_reported_and_skipped() {
    let parsed = parse_subagent_model_overrides(&[
        SubagentModelOverride {
            subagent_type: "  ".into(),
            selection: Some(Selection::Inherit(true)),
        },
        model_override("explore", ""),
        SubagentModelOverride {
            subagent_type: "shell".into(),
            selection: None,
        },
    ]);
    let reasons: Vec<&str> = parsed.ignored.iter().map(|entry| entry.reason).collect();
    assert_eq!(
        reasons,
        ["empty_subagent_type", "empty_model_id", "unknown_selection"]
    );
    assert!(parsed.overrides.is_empty());
    assert_eq!(parsed.raw_count, 3);
}

#[test]
fn a_duplicate_is_reported_and_still_overrides() {
    let parsed = parse_subagent_model_overrides(&[
        model_override("explore", "first"),
        model_override("explore", "second"),
    ]);
    assert_eq!(parsed.ignored.len(), 1);
    assert_eq!(parsed.ignored[0].reason, "duplicate_overrides_previous");
    assert_eq!(parsed.ignored[0].index, 1);
    assert_eq!(
        parsed.overrides["explore"].model_id, "second",
        "Go's missing continue means the duplicate still lands"
    );
}

#[test]
fn lookup_walks_the_alias_order() {
    let parsed = parse_subagent_model_overrides(&[model_override("explore", "gpt-5")]);
    // Exact key.
    let (selection, key) = lookup_override(&parsed.overrides, "explore").unwrap();
    assert_eq!(selection.model_id, "gpt-5");
    assert_eq!(key, "explore");
    // generalPurpose aliases to explore.
    let (_, key) = lookup_override(&parsed.overrides, "generalPurpose").unwrap();
    assert_eq!(key, "explore");
    // Unknown type misses; empty type misses.
    assert!(lookup_override(&parsed.overrides, "shell").is_none());
    assert!(lookup_override(&parsed.overrides, "").is_none());
}

#[test]
fn task_model_resolution_follows_the_selection() {
    let parsed = parse_subagent_model_overrides(&[
        model_override("explore", "override-model"),
        SubagentModelOverride {
            subagent_type: "shell".into(),
            selection: Some(Selection::Inherit(true)),
        },
        SubagentModelOverride {
            subagent_type: "browserUse".into(),
            selection: Some(Selection::Disabled(true)),
        },
    ]);
    // A model override wins over the task's own request.
    let resolution = resolve_task_model(&parsed.overrides, "explore", "task-model", "parent");
    assert_eq!(resolution.effective_model_id, "override-model");
    assert_eq!(resolution.selection, "model");
    assert!(resolution.override_hit);
    // Inherit takes the parent.
    let resolution = resolve_task_model(&parsed.overrides, "shell", "task-model", "parent");
    assert_eq!(resolution.effective_model_id, "parent");
    assert_eq!(resolution.selection, "inherit");
    // Disabled empties the model and stays empty.
    let resolution = resolve_task_model(&parsed.overrides, "browserUse", "task-model", "parent");
    assert!(resolution.disabled);
    assert_eq!(resolution.effective_model_id, "");
    // No override: the task's own model stands, falling back to the parent.
    let resolution = resolve_task_model(&parsed.overrides, "unknown", "task-model", "parent");
    assert_eq!(resolution.effective_model_id, "task-model");
    assert_eq!(resolution.selection, "none");
    let resolution = resolve_task_model(&parsed.overrides, "unknown", "", "parent");
    assert_eq!(resolution.effective_model_id, "parent");
}

#[test]
fn clone_trims_keys_and_summaries_omit_zero_fields() {
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert(
        " explore ".to_owned(),
        cursor_backend::service_subagent::OverrideSelection {
            subagent_type: "explore".into(),
            selection: "model".into(),
            model_id: "gpt-5".into(),
            max_mode: false,
            parameter_count: 0,
            built_in_model: false,
            is_variant_string_representation: false,
        },
    );
    let cloned = clone_subagent_model_overrides(&overrides);
    assert!(cloned.contains_key("explore"));
    let summaries = summarize_overrides(&cloned);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0]["model_id"], "gpt-5");
    assert!(
        summaries[0].get("max_mode").is_none(),
        "false zero fields are omitted"
    );
    assert!(summaries[0].get("parameter_count").is_none());
}
