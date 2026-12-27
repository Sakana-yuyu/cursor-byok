//! Provider-safe tool call IDs.
//!
//! IDs such as `functions.Shell:0` repeat across turns, so they are prefixed
//! with a hash of the model call, within the providers' 64 character limit.

use sha2::{Digest as _, Sha256};

const MAX_LENGTH: usize = 64;
const HASH_LENGTH: usize = 12;

fn short_hash(value: &str) -> String {
    let mut hash = hex::encode(Sha256::digest(value.trim()));
    hash.truncate(HASH_LENGTH);
    hash
}

fn build(namespace: &str, raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if namespace.is_empty() && raw.len() <= MAX_LENGTH && !raw.contains("::") {
        return raw.to_string();
    }
    let prefix = if namespace.is_empty() {
        "tc".to_string()
    } else {
        format!("tc_{namespace}")
    };
    let candidate = format!("{prefix}_{raw}");
    if candidate.len() <= MAX_LENGTH {
        return candidate;
    }
    let hash = short_hash(raw);
    let remaining = MAX_LENGTH.saturating_sub(prefix.len() + hash.len() + 2);
    if remaining == 0 {
        return format!("{prefix}_{hash}");
    }
    // Keep the tail, without cutting a character in half.
    let mut start = raw.len().saturating_sub(remaining);
    while !raw.is_char_boundary(start) {
        start += 1;
    }
    format!("{prefix}_{hash}_{}", &raw[start..])
}

/// Shortens a stored ID to what providers accept, including the legacy
/// `<model call>::<raw id>` form found in old conversations.
/// The provider's part of the `<model call>::<raw id>` form found in old
/// conversations.
pub(super) fn raw_of_legacy_id(id: &str) -> Option<&str> {
    let (namespace, raw) = id.split_once("::")?;
    let raw = raw.trim();
    (!namespace.trim().is_empty() && !raw.is_empty()).then_some(raw)
}

pub fn provider_tool_call_id(id: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        return String::new();
    }
    if let Some((namespace, raw)) = id.split_once("::") {
        let (namespace, raw) = (namespace.trim(), raw.trim());
        if !namespace.is_empty() && !raw.is_empty() {
            return build(&short_hash(namespace), raw);
        }
    }
    if id.len() <= MAX_LENGTH {
        id.to_string()
    } else {
        build("", id)
    }
}

/// Scopes a provider's raw tool call ID to one model call.
pub fn namespace_tool_call_id(model_call_id: &str, raw: &str) -> String {
    let (model, raw) = (model_call_id.trim(), raw.trim());
    if raw.is_empty() {
        String::new()
    } else if raw.contains("::") || model.is_empty() {
        provider_tool_call_id(raw)
    } else {
        build(&short_hash(model), raw)
    }
}
