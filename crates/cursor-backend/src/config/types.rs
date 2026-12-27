//! The persisted configuration schema.
//!
//! Field names follow the Go `json`/`yaml` tags so both implementations read
//! the same `config.yaml`. A YAML null anywhere means "not set", as it does
//! when Go decodes into a plain struct.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Declares config structs whose fields all default and accept null.
macro_rules! config_struct {
    ($(
        $(#[$meta:meta])*
        pub struct $name:ident {
            $( $(#[$field_meta:meta])* pub $field:ident: $type:ty, )*
        }
    )*) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        pub struct $name {
            $( $(#[$field_meta])* #[serde(deserialize_with = "nullable")] pub $field: $type, )*
        }
    )*};
}

config_struct! {
    /// Manual or catalog-probed prices. Go declares no YAML tags here, so the
    /// file uses lower-cased names (see `store`).
    pub struct ModelPricing {
        #[serde(skip_serializing_if = "Option::is_none")]
        pub input: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub output: Option<f64>,
        #[serde(alias = "cacheread", skip_serializing_if = "Option::is_none")]
        pub cache_read: Option<f64>,
        #[serde(alias = "cachewrite", skip_serializing_if = "Option::is_none")]
        pub cache_write: Option<f64>,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub currency: String,
        pub known: bool,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub source: String,
    }

    pub struct ModelAdapterConfig {
        #[serde(skip_serializing_if = "String::is_empty")]
        pub id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub source: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub credential_scope: String,
        pub display_name: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub group_name: String,
        #[serde(rename = "type")]
        pub kind: String,
        #[serde(rename = "supplierID", skip_serializing_if = "String::is_empty")]
        pub supplier_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub protocol_mode: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub protocol_group: String,
        #[serde(rename = "baseURL")]
        pub base_url: String,
        #[serde(rename = "apiKey")]
        pub api_key: String,
        #[serde(rename = "apiKeys", skip_serializing_if = "Vec::is_empty")]
        pub api_keys: Vec<String>,
        pub tooltip_data: String,
        #[serde(rename = "modelID")]
        pub model_id: String,
        pub reasoning_effort: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub custom_thinking_efforts: Vec<String>,
        #[serde(rename = "openAIEndpoint")]
        pub open_ai_endpoint: String,
        #[serde(rename = "openAIRequestGroup", skip_serializing_if = "String::is_empty")]
        pub open_ai_request_group: String,
        #[serde(rename = "openAIExtraParamsEnabled")]
        pub open_ai_extra_params_enabled: bool,
        #[serde(rename = "openAIExtraParamsJSON")]
        pub open_ai_extra_params_json: String,
        pub custom_headers_enabled: bool,
        #[serde(rename = "customHeadersJSON")]
        pub custom_headers_json: String,
        pub anthropic_extra_params_enabled: bool,
        #[serde(rename = "anthropicExtraParamsJSON")]
        pub anthropic_extra_params_json: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub anthropic_auth_mode: String,
        pub context_window_tokens: i64,
        pub max_completion_tokens: i64,
        pub anthropic_max_tokens: i64,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub anthropic_thinking_effort: String,
        pub thinking_budget_tokens: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub pricing: Option<ModelPricing>,
        #[serde(skip_serializing_if = "is_false")]
        pub fast_mode: bool,
        #[serde(rename = "openAIServiceTier", skip_serializing_if = "String::is_empty")]
        pub open_ai_service_tier: String,
        #[serde(rename = "modelCatalogURL", skip_serializing_if = "String::is_empty")]
        pub model_catalog_url: String,
        #[serde(rename = "balanceQueryURL", skip_serializing_if = "String::is_empty")]
        pub balance_query_url: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub balance_query_field: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub balance_query_headers: BTreeMap<String, String>,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub balance_profile: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub balance_access_token: String,
        #[serde(rename = "balanceUserID", skip_serializing_if = "String::is_empty")]
        pub balance_user_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub balance_coding_plan_provider: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub compatibility_kind: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub tool_call_mode: String,
        #[serde(skip_serializing_if = "is_zero")]
        pub max_concurrency_per_key: i64,
        #[serde(skip_serializing_if = "is_false")]
        pub disabled: bool,
    }

    pub struct CapabilityRule {
        pub capability: String,
        pub required: bool,
        #[serde(alias = "preferredchannelids", skip_serializing_if = "Vec::is_empty")]
        pub preferred_channel_ids: Vec<String>,
    }

    /// The routing policy. Like `ModelPricing` it is stored with lower-cased
    /// YAML names.
    pub struct RoutingPolicy {
        pub enabled: bool,
        pub strategy: String,
        #[serde(alias = "sessionaffinity")]
        pub session_affinity: bool,
        #[serde(alias = "maxfailoverattempts")]
        pub max_failover_attempts: i64,
        #[serde(alias = "dailybudgetmicrosusd")]
        pub daily_budget_micros_usd: i64,
        #[serde(alias = "sessionbudgetmicrosusd")]
        pub session_budget_micros_usd: i64,
        #[serde(alias = "minimumbalancemicrosusd")]
        pub minimum_balance_micros_usd: i64,
        #[serde(alias = "maximumthinkingeffort")]
        pub maximum_thinking_effort: String,
        #[serde(alias = "latencyweight")]
        pub latency_weight: i64,
        #[serde(alias = "costweight")]
        pub cost_weight: i64,
        #[serde(alias = "reliabilityweight")]
        pub reliability_weight: i64,
        #[serde(alias = "balanceweight")]
        pub balance_weight: i64,
        #[serde(alias = "capabilityrules")]
        pub capability_rules: Vec<CapabilityRule>,
    }

    pub struct RoutingConfig {
        pub mode: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub grok_build_profile: String,
        #[serde(rename = "grokBuildLocalModelID", skip_serializing_if = "String::is_empty")]
        pub grok_build_local_model_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub grok_build_local_effort: String,
        #[serde(skip_serializing_if = "is_false")]
        pub grok_build_local_auto: bool,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub grok_build_mode: String,
        #[serde(rename = "grokBuildModelID", skip_serializing_if = "String::is_empty")]
        pub grok_build_model_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub grok_build_effort: String,
        #[serde(skip_serializing_if = "is_false")]
        pub grok_build_chat_picker: bool,
        pub policy: RoutingPolicy,
    }

    pub struct ComputerUseConfig {
        pub mode: String,
        pub browser_start_url: String,
    }

    pub struct TabServerConfig {
        #[serde(rename = "baseURL", skip_serializing_if = "String::is_empty")]
        pub base_url: String,
    }

    pub struct HomeMetricsConfig {
        pub include_cache_write_in_hit_rate: bool,
    }

    pub struct BillingQueryConfig {
        pub enabled: bool,
    }

    pub struct ExternalApiConfig {
        pub enabled: bool,
        #[serde(rename = "apiKey", skip_serializing_if = "String::is_empty")]
        pub api_key: String,
    }

    pub struct LocalResponseCacheConfig {
        pub enabled: bool,
        #[serde(skip_serializing_if = "is_zero")]
        pub ttl_seconds: i64,
        #[serde(skip_serializing_if = "is_zero")]
        pub max_entries: i64,
        #[serde(skip_serializing_if = "is_false")]
        pub persist: bool,
    }

    pub struct SkillMcpScanConfig {
        pub enabled: bool,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub skill_sources: BTreeMap<String, bool>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub mcp_sources: BTreeMap<String, bool>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub enabled_skills: BTreeMap<String, bool>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub disabled_skills: BTreeMap<String, bool>,
        #[serde(rename = "disabledMcpServers", skip_serializing_if = "BTreeMap::is_empty")]
        pub disabled_mcp_servers: BTreeMap<String, bool>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub skill_summaries: BTreeMap<String, String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub mcp_summaries: BTreeMap<String, String>,
    }

    pub struct MirrorCaptureConfig {
        pub enabled: bool,
        pub protocol_fidelity: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub hosts: Vec<String>,
    }

    pub struct McpTrustRecord {
        pub runtime_scope: String,
        pub identifier: String,
        pub fingerprint: String,
    }

    pub struct DelegationModelGroup {
        pub id: String,
        pub name: String,
        pub enabled: bool,
        #[serde(rename = "modelIDs")]
        pub model_ids: Vec<String>,
        #[serde(rename = "defaultModelID", skip_serializing_if = "String::is_empty")]
        pub default_model_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub execution_mode: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub tool_permissions: BTreeMap<String, bool>,
    }

    pub struct DelegationSupervisionConfig {
        pub enabled: bool,
        #[serde(rename = "supervisorModelID", skip_serializing_if = "String::is_empty")]
        pub supervisor_model_id: String,
        #[serde(rename = "reviewerModelID", skip_serializing_if = "String::is_empty")]
        pub reviewer_model_id: String,
        #[serde(rename = "workerGroupID", skip_serializing_if = "String::is_empty")]
        pub worker_group_id: String,
        #[serde(skip_serializing_if = "is_zero")]
        pub max_corrections: i64,
        #[serde(skip_serializing_if = "is_zero")]
        pub max_retries: i64,
        #[serde(skip_serializing_if = "is_zero")]
        pub max_rounds: i64,
        #[serde(skip_serializing_if = "is_false")]
        pub allow_reassign: bool,
        #[serde(skip_serializing_if = "is_false")]
        pub allow_escalate: bool,
        #[serde(skip_serializing_if = "is_false")]
        pub strict_unavailable: bool,
    }

    pub struct VisionDelegationConfig {
        pub enabled: bool,
        #[serde(rename = "visionModelID", skip_serializing_if = "String::is_empty")]
        pub vision_model_id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub mode: String,
    }

    pub struct SubagentProfileOverride {
        pub subagent_type: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub prompt_fragment: String,
    }

    pub struct DelegationExecutorConfig {
        pub id: String,
        pub kind: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub display_name: String,
        pub enabled: bool,
        pub priority: i64,
        #[serde(skip_serializing_if = "String::is_empty")]
        pub executable: String,
        #[serde(skip_serializing_if = "is_zero")]
        pub probe_timeout_seconds: i64,
        #[serde(skip_serializing_if = "is_zero")]
        pub execution_timeout_seconds: i64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub environment_variables: Vec<String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        pub options: BTreeMap<String, String>,
    }

    pub struct DelegationConfig {
        pub enabled: bool,
        pub max_concurrency: i64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub groups: Vec<DelegationModelGroup>,
        pub supervision: DelegationSupervisionConfig,
        pub vision_delegation: VisionDelegationConfig,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub subagent_profiles: Vec<SubagentProfileOverride>,
        #[serde(skip_serializing_if = "is_zero")]
        pub executor_failover_limit: i64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub executors: Vec<DelegationExecutorConfig>,
    }

    pub struct Config {
        pub log: bool,
        pub mirror_capture: MirrorCaptureConfig,
        pub debug_log_max_bytes: i64,
        pub provider_stream_idle_timeout: i64,
        pub turn_stale_timeout: i64,
        pub native_delegation_progress_timeout: i64,
        pub auto_match_context_window: bool,
        pub auto_disable_failed_models: bool,
        pub backend_listen_addr: String,
        pub proxy_listen_addr: String,
        pub allow_non_loopback_listen: bool,
        pub model_adapters: Vec<ModelAdapterConfig>,
        pub routing: RoutingConfig,
        pub home_metrics: HomeMetricsConfig,
        pub billing_query: BillingQueryConfig,
        pub external_api: ExternalApiConfig,
        pub local_response_cache: LocalResponseCacheConfig,
        pub skill_mcp_scan: SkillMcpScanConfig,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pub mcp_trust_grants: Vec<McpTrustRecord>,
        pub delegation: DelegationConfig,
        pub computer_use: ComputerUseConfig,
        pub tab_server: TabServerConfig,
        pub last_agent_model_hash: String,
    }
}
