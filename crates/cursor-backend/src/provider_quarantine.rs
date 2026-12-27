//! Per-stream HTTP 400 tool-schema quarantine & retry tracker (Go `tool_schema_recovery.go`).

use crate::provider_errors::{self, HttpStatusFacts, Recovery400};

#[derive(Debug, Default, Clone)]
pub struct ToolQuarantine {
    quarantined: Vec<String>,
    retries: u32,
}

impl ToolQuarantine {
    pub const MAX_RETRIES: u32 = 2;

    /// Inspects a 400 provider error; if it names a tool that can be quarantined
    /// and retries remain, adds it to the quarantine list and returns `true`.
    pub fn try_quarantine_from_error(
        &mut self,
        facts: &HttpStatusFacts,
        offered_descriptors: &[String],
    ) -> bool {
        if self.retries >= Self::MAX_RETRIES {
            return false;
        }
        if provider_errors::classify_400_recovery(Some(facts)) != Some(Recovery400::ToolSchema) {
            return false;
        }
        let Some(name) = provider_errors::tool_schema_400_tool_name(facts) else {
            return false;
        };
        let offered_names = provider_errors::descriptor_names(offered_descriptors);
        let offered = offered_names.iter().any(|n| n.eq_ignore_ascii_case(&name));
        if !offered {
            return false;
        }
        if self
            .quarantined
            .iter()
            .any(|q| q.eq_ignore_ascii_case(&name))
        {
            return false;
        }
        self.quarantined.push(name);
        self.retries += 1;
        true
    }

    /// Removes quarantined tools from the serialized tool descriptors before retrying.
    pub fn filter_tools(&self, descriptors: &[String]) -> Vec<String> {
        provider_errors::filter_descriptors_by_names(descriptors, &self.quarantined)
    }

    pub fn quarantined_names(&self) -> &[String] {
        &self.quarantined
    }
}
