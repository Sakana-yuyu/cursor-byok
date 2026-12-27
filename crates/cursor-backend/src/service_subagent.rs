//! The subagent model overrides a turn carries (Go
//! `backend/forwarder/service_subagent.go`): how the client's override
//! list parses into the per-type selections, and how a Task's effective
//! model resolves from them.
//!
//! Where the Go code keeps `map[string]any` observability payloads, the
//! port uses typed shapes; the ordering Go relies on (sorted summary
//! keys, the lookup's alias order) is kept exactly.

use std::collections::BTreeMap;

use cursor_proto::agent::v1::subagent_model_override::Selection;
use cursor_proto::agent::v1::{ModelDetails, RequestedModel, SubagentModelOverride};

/// One type's selection, flattened the way `runtimecore` stores it (Go
/// `SubagentModelOverrideSelection`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverrideSelection {
    pub subagent_type: String,
    /// `"model"`, `"inherit"` or `"disabled"`.
    pub selection: String,
    pub model_id: String,
    pub max_mode: bool,
    pub parameter_count: usize,
    pub built_in_model: bool,
    pub is_variant_string_representation: bool,
}

/// An override entry that did not parse, with the reason Go reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredOverride {
    pub index: usize,
    pub subagent_type: String,
    pub reason: &'static str,
}

/// Go `parsedSubagentModelOverrides`: the valid selections by type, the
/// entries that were dropped, and how many items the client sent.
#[derive(Debug, Clone, Default)]
pub struct ParsedOverrides {
    pub overrides: BTreeMap<String, OverrideSelection>,
    pub ignored: Vec<IgnoredOverride>,
    pub raw_count: usize,
}

/// Go `parseSubagentModelOverrides`. A duplicate type overrides the
/// previous entry *and* is reported — Go's `continue` is missing there,
/// so a duplicate with a valid selection replaces the earlier one.
pub fn parse_subagent_model_overrides(items: &[SubagentModelOverride]) -> ParsedOverrides {
    let mut parsed = ParsedOverrides {
        overrides: BTreeMap::new(),
        ignored: Vec::new(),
        raw_count: items.len(),
    };
    for (index, item) in items.iter().enumerate() {
        let subagent_type = item.subagent_type.trim().to_owned();
        if subagent_type.is_empty() {
            parsed.ignored.push(IgnoredOverride {
                index,
                subagent_type: String::new(),
                reason: "empty_subagent_type",
            });
            continue;
        }
        if parsed.overrides.contains_key(&subagent_type) {
            parsed.ignored.push(IgnoredOverride {
                index,
                subagent_type: subagent_type.clone(),
                reason: "duplicate_overrides_previous",
            });
        }
        match item.selection.as_ref() {
            Some(Selection::Model(model)) => {
                let model_id = model.model_id.trim().to_owned();
                if model_id.is_empty() {
                    parsed.ignored.push(IgnoredOverride {
                        index,
                        subagent_type,
                        reason: "empty_model_id",
                    });
                    continue;
                }
                parsed.overrides.insert(
                    subagent_type.clone(),
                    OverrideSelection {
                        subagent_type,
                        selection: "model".to_owned(),
                        model_id,
                        max_mode: model.max_mode,
                        parameter_count: model.parameters.len(),
                        built_in_model: model.built_in_model,
                        is_variant_string_representation: model.is_variant_string_representation,
                    },
                );
            }
            Some(Selection::Inherit(_)) => {
                parsed.overrides.insert(
                    subagent_type.clone(),
                    OverrideSelection {
                        subagent_type,
                        selection: "inherit".to_owned(),
                        ..Default::default()
                    },
                );
            }
            Some(Selection::Disabled(_)) => {
                parsed.overrides.insert(
                    subagent_type.clone(),
                    OverrideSelection {
                        subagent_type,
                        selection: "disabled".to_owned(),
                        ..Default::default()
                    },
                );
            }
            None => {
                parsed.ignored.push(IgnoredOverride {
                    index,
                    subagent_type,
                    reason: "unknown_selection",
                });
            }
        }
    }
    parsed
}

/// The lookup keys in the order Go tries them: the type itself, then its
/// known alias (Go `subagentModelOverrideLookupKeys`).
pub fn lookup_keys(subagent_type: &str) -> Vec<String> {
    let trimmed = subagent_type.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![trimmed.to_owned()];
    match trimmed {
        "generalPurpose" => keys.push("explore".to_owned()),
        "explore" => keys.push("generalPurpose".to_owned()),
        "browserUse" => keys.push("browser-use".to_owned()),
        "browser-use" => keys.push("browserUse".to_owned()),
        _ => {}
    }
    keys
}

/// The selection for a type, the key it matched, and whether it matched
/// (Go `LookupSubagentModelOverride`).
pub fn lookup_override<'a>(
    overrides: &'a BTreeMap<String, OverrideSelection>,
    subagent_type: &str,
) -> Option<(&'a OverrideSelection, String)> {
    if overrides.is_empty() {
        return None;
    }
    for key in lookup_keys(subagent_type) {
        if let Some(selection) = overrides.get(&key) {
            return Some((selection, key));
        }
    }
    None
}

/// The model a Task of this type effectively runs on, with the selection
/// and the disabled flag (Go `taskSubagentModelResolutionPayload`'s
/// decision half).
pub fn resolve_task_model(
    overrides: &BTreeMap<String, OverrideSelection>,
    subagent_type: &str,
    task_requested_model_id: &str,
    parent_model_id: &str,
) -> TaskModelResolution {
    let mut resolution = TaskModelResolution {
        effective_model_id: task_requested_model_id.trim().to_owned(),
        selection: "none".to_owned(),
        disabled: false,
        override_hit: false,
        matched_subagent_type: String::new(),
    };
    if let Some((selection, matched)) = lookup_override(overrides, subagent_type) {
        resolution.override_hit = true;
        resolution.matched_subagent_type = matched;
        resolution.selection = selection.selection.trim().to_owned();
        match resolution.selection.as_str() {
            "model" => resolution.effective_model_id = selection.model_id.trim().to_owned(),
            "inherit" => resolution.effective_model_id = parent_model_id.trim().to_owned(),
            "disabled" => {
                resolution.disabled = true;
                resolution.effective_model_id = String::new();
            }
            _ => {}
        }
    }
    if resolution.effective_model_id.is_empty() && !resolution.disabled {
        resolution.effective_model_id = parent_model_id.trim().to_owned();
    }
    resolution
}

/// How a Task's model resolves (Go's payload fields, typed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskModelResolution {
    pub effective_model_id: String,
    pub selection: String,
    pub disabled: bool,
    pub override_hit: bool,
    pub matched_subagent_type: String,
}

/// A copy of the overrides with each key trimmed; a later duplicate in
/// key order wins (Go `cloneSubagentModelOverrides` keeps whichever the
/// map iteration visits last, which is unspecified there).
pub fn clone_subagent_model_overrides(
    overrides: &BTreeMap<String, OverrideSelection>,
) -> BTreeMap<String, OverrideSelection> {
    if overrides.is_empty() {
        return BTreeMap::new();
    }
    overrides
        .iter()
        .map(|(key, value)| (key.trim().to_owned(), value.clone()))
        .collect()
}

/// A deep copy of the selected models the client sent (Go
/// `cloneSelectedSubagentModels`); prost messages clone deeply already.
pub fn clone_selected_subagent_models(items: &[RequestedModel]) -> Vec<RequestedModel> {
    if items.is_empty() {
        return Vec::new();
    }
    items.to_vec()
}

/// Go `cloneSelectedSubagentModelDetails`.
pub fn clone_selected_subagent_model_details(items: &[ModelDetails]) -> Vec<ModelDetails> {
    if items.is_empty() {
        return Vec::new();
    }
    items.to_vec()
}

/// The overrides as a sorted, flat summary list (Go
/// `subagentModelOverrideSummaries`) — zero fields are omitted the way
/// the Go payload omits them, and the order is deterministic because the
/// map is.
pub fn summarize_overrides(
    overrides: &BTreeMap<String, OverrideSelection>,
) -> Vec<serde_json::Value> {
    overrides
        .values()
        .map(|selection| {
            let mut summary = serde_json::json!({
                "subagent_type": selection.subagent_type.trim(),
                "selection": selection.selection.trim(),
            });
            if !selection.model_id.trim().is_empty() {
                summary["model_id"] = selection.model_id.trim().into();
            }
            if selection.max_mode {
                summary["max_mode"] = true.into();
            }
            if selection.parameter_count > 0 {
                summary["parameter_count"] = selection.parameter_count.into();
            }
            if selection.built_in_model {
                summary["built_in_model"] = true.into();
            }
            if selection.is_variant_string_representation {
                summary["is_variant_string_representation"] = true.into();
            }
            summary
        })
        .collect()
}
