//! Replays the behaviour recorded from the original Go packages.
#![allow(dead_code, clippy::all)]

mod support;
use support::*;

mod buildinfo {
    use super::*;

    fn dispatch(name: &str, _args: &[Value]) -> Result<Value, String> {
        match name {
            "CurrentVersion" => {
                let out = cursor_core::buildinfo::current_version()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("buildinfo", dispatch);
    }
}

mod controlcenter {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "NewError" => {
                let () = cursor_core::controlcenter::new_error(arg(args, 0)?, arg(args, 1)?)?;
                Ok(Value::Null)
            }
            "ClampLimit" => {
                let out = cursor_core::controlcenter::clamp_limit(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "EncodeOffsetCursor" => {
                let out = cursor_core::controlcenter::encode_offset_cursor(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "DecodeOffsetCursor" => {
                let out = cursor_core::controlcenter::decode_offset_cursor(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("controlcenter", dispatch);
    }
}

mod agentcore {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "DecodeMCPToolPayload" => {
                let out = cursor_core::agentcore::decode_mcp_tool_payload(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "InferMCPServerIdentifier" => {
                let out = cursor_core::agentcore::infer_mcp_server_identifier(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "InferMCPToolName" => {
                let out =
                    cursor_core::agentcore::infer_mcp_tool_name(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ResolveSubagentCapability" => {
                let out = cursor_core::agentcore::resolve_subagent_capability(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LookupSubagentProfile" => {
                let out = cursor_core::agentcore::lookup_subagent_profile(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ApplySubagentPromptFragment" => {
                let out = cursor_core::agentcore::apply_subagent_prompt_fragment(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LookupSubagentModelOverride" => {
                let out = cursor_core::agentcore::lookup_subagent_model_override(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("agentcore", dispatch);
    }
}

mod historymetrics {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "IsProviderCall" => {
                let out = cursor_core::historymetrics::is_provider_call(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "IsTurnFinalized" => {
                let out = cursor_core::historymetrics::is_turn_finalized(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "SummarizeEvents" => {
                let out =
                    cursor_core::historymetrics::summarize_events(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "SummarizeTurns" => {
                let out = cursor_core::historymetrics::summarize_turns(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "SummarizeProviderSpend" => {
                let out = cursor_core::historymetrics::summarize_provider_spend(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LoadRecentRequestCount" => {
                let out = cursor_core::historymetrics::load_recent_request_count(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LoadRecentTurnEvents" => {
                let out = cursor_core::historymetrics::load_recent_turn_events(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LoadRecentRequestDegradedCount" => {
                let out =
                    cursor_core::historymetrics::load_recent_request_degraded_count(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "LoadRecentRequestAbnormalCount" => {
                let out =
                    cursor_core::historymetrics::load_recent_request_abnormal_count(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ResetUsageFile" => {
                let () = cursor_core::historymetrics::reset_usage_file(arg(args, 0)?)?;
                Ok(Value::Null)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("historymetrics", dispatch);
    }
}

mod i18n {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "Normalize" => {
                let out = cursor_core::i18n::normalize(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "T" => {
                let out = cursor_core::i18n::t(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "CurrentLocale" => {
                let out = cursor_core::i18n::current_locale()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "SetCurrentLocale" => {
                let () = cursor_core::i18n::set_current_locale(arg(args, 0)?)?;
                Ok(Value::Null)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("i18n", dispatch);
    }
}

mod localcache {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "RecordHit" => {
                let () = cursor_core::localcache::record_hit(arg(args, 0)?, arg(args, 1)?)?;
                Ok(Value::Null)
            }
            "RecordMiss" => {
                let () = cursor_core::localcache::record_miss()?;
                Ok(Value::Null)
            }
            "Snapshot" => {
                let out = cursor_core::localcache::snapshot()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("localcache", dispatch);
    }
}

mod modelchannel {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "NormalizeAnthropicAuthMode" => {
                let out = cursor_core::modelchannel::normalize_anthropic_auth_mode(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "AnthropicAuthToken" => {
                let out = cursor_core::modelchannel::anthropic_auth_token(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeBaseURL" => {
                let out = cursor_core::modelchannel::normalize_base_url(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeOpenAIEndpoint" => {
                let out = cursor_core::modelchannel::normalize_open_ai_endpoint(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeOpenAIRequestGroup" => {
                let out = cursor_core::modelchannel::normalize_open_ai_request_group(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "OpenAIRequestGroupSupportsAdvancedFields" => {
                let out =
                    cursor_core::modelchannel::open_ai_request_group_supports_advanced_fields(
                        arg(args, 0)?,
                    )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "OpenAIEndpointShape" => {
                let out = cursor_core::modelchannel::open_ai_endpoint_shape(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "BuildLegacyChannelID" => {
                let out = cursor_core::modelchannel::build_legacy_channel_id(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "BuildChannelID" => {
                let out = cursor_core::modelchannel::build_channel_id(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                    arg(args, 4)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "BuildSourcedChannelID" => {
                let out = cursor_core::modelchannel::build_sourced_channel_id(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                    arg(args, 4)?,
                    arg(args, 5)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeProtocolMode" => {
                let out = cursor_core::modelchannel::normalize_protocol_mode(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeProtocolGroup" => {
                let out = cursor_core::modelchannel::normalize_protocol_group(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ClassifyProtocolGroup" => {
                let out = cursor_core::modelchannel::classify_protocol_group(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                    arg(args, 4)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ResolveProtocolGroup" => {
                let out = cursor_core::modelchannel::resolve_protocol_group(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                    arg(args, 3)?,
                    arg(args, 4)?,
                    arg(args, 5)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "OpenAIEndpointForProtocolGroup" => {
                let out = cursor_core::modelchannel::open_ai_endpoint_for_protocol_group(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "InferProviderType" => {
                let out =
                    cursor_core::modelchannel::infer_provider_type(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "IsMetaModelAlias" => {
                let out = cursor_core::modelchannel::is_meta_model_alias(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ResolveTransportPlan" => {
                let out = cursor_core::modelchannel::resolve_transport_plan(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "BaseURLWithoutKnownOpenAIEndpoint" => {
                let out = cursor_core::modelchannel::base_url_without_known_open_ai_endpoint(arg(
                    args, 0,
                )?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "SameEffectiveOrigin" => {
                let out =
                    cursor_core::modelchannel::same_effective_origin(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "URLPathForProtocol" => {
                let out = cursor_core::modelchannel::url_path_for_protocol(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "URLHostForProtocol" => {
                let out = cursor_core::modelchannel::url_host_for_protocol(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("modelchannel", dispatch);
    }
}

mod modelcontext {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "NormalizeModelID" => {
                let out = cursor_core::modelcontext::normalize_model_id(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "Lookup" => {
                let out = cursor_core::modelcontext::lookup(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "WindowTokens" => {
                let out = cursor_core::modelcontext::window_tokens(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MaxOutputTokens" => {
                let out = cursor_core::modelcontext::max_output_tokens(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "BuiltinPricingCurrencyForAdapter" => {
                let out = cursor_core::modelcontext::builtin_pricing_currency_for_adapter(
                    arg(args, 0)?,
                    arg(args, 1)?,
                    arg(args, 2)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "Resolve" => {
                let out = cursor_core::modelcontext::resolve(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ResolveContextBudget" => {
                let out = cursor_core::modelcontext::resolve_context_budget(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "IsStandardThinkingEffort" => {
                let out = cursor_core::modelcontext::is_standard_thinking_effort(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeCustomThinkingEffort" => {
                let out =
                    cursor_core::modelcontext::normalize_custom_thinking_effort(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeCustomThinkingEfforts" => {
                let out =
                    cursor_core::modelcontext::normalize_custom_thinking_efforts(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ContainsCustomThinkingEffort" => {
                let out = cursor_core::modelcontext::contains_custom_thinking_effort(
                    arg(args, 0)?,
                    arg(args, 1)?,
                )?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "FirstInvalidCustomThinkingEffort" => {
                let out =
                    cursor_core::modelcontext::first_invalid_custom_thinking_effort(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("modelcontext", dispatch);
    }
}

mod prompt {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "PromptPath" => {
                let out = cursor_core::prompt::prompt_path(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ToolsPath" => {
                let out = cursor_core::prompt::tools_path(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadPrompt" => {
                let out = cursor_core::prompt::read_prompt(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadPrompt" => {
                let out = cursor_core::prompt::must_read_prompt(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadTools" => {
                let out = cursor_core::prompt::read_tools(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadTools" => {
                let out = cursor_core::prompt::must_read_tools(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadDebugSystemReminder" => {
                let out = cursor_core::prompt::read_debug_system_reminder(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadDebugSystemReminder" => {
                let out = cursor_core::prompt::must_read_debug_system_reminder(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadPlanSystemReminder" => {
                let out = cursor_core::prompt::read_plan_system_reminder()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadPlanSystemReminder" => {
                let out = cursor_core::prompt::must_read_plan_system_reminder()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadCompactionPrompt" => {
                let out = cursor_core::prompt::read_compaction_prompt()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadCompactionPrompt" => {
                let out = cursor_core::prompt::must_read_compaction_prompt()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "ReadCommitPrompt" => {
                let out = cursor_core::prompt::read_commit_prompt()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MustReadCommitPrompt" => {
                let out = cursor_core::prompt::must_read_commit_prompt()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "RenderPromptTemplate" => {
                let out =
                    cursor_core::prompt::render_prompt_template(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("prompt", dispatch);
    }
}

mod promptinject {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "DefaultConfig" => {
                let out = cursor_core::promptinject::default_config()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeCommitMessageSource" => {
                let out =
                    cursor_core::promptinject::normalize_commit_message_source(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("promptinject", dispatch);
    }
}

mod routing {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "DefaultPolicy" => {
                let out = cursor_core::routing::default_policy()?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizePolicy" => {
                let out = cursor_core::routing::normalize_policy(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "Rank" => {
                let out = cursor_core::routing::rank(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "MergeCandidateMetrics" => {
                let out =
                    cursor_core::routing::merge_candidate_metrics(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("routing", dispatch);
    }
}

mod runtime {
    use super::*;

    fn dispatch(name: &str, args: &[Value]) -> Result<Value, String> {
        match name {
            "NormalizeModelSource" => {
                let out = cursor_core::runtime::normalize_model_source(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeCredentialScope" => {
                let out =
                    cursor_core::runtime::normalize_credential_scope(arg(args, 0)?, arg(args, 1)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            "NormalizeModelAdapterConfigs" => {
                let out = cursor_core::runtime::normalize_model_adapter_configs(arg(args, 0)?)?;
                Ok(serde_json::to_value(out).map_err(|e| e.to_string())?)
            }
            _ => Err(format!("no function `{name}`")),
        }
    }

    #[test]
    fn golden() {
        replay("runtime", dispatch);
    }
}
