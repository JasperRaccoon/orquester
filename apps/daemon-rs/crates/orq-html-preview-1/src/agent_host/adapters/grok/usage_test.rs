//! Port of apps/daemon/src/agent-host/adapters/grok/usage.test.ts
//!
//! Token usage and cost: the spec says Grok emits none; the CLI emits it in four places. These tests pin the captured prompt result and fallback
//! sources that contribute to the user-visible usage meter.
use super::fixtures::{prompt_results, read_capture};
use orq_adapter_grok_1::agent_host::adapters::grok::usage::{
    PromptResultUsage, parse_prompt_result_usage, parse_response_completed_usage, parse_xai_usage, turn_token_usage,
};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::{context_tokens_of, context_window_from_model_state};
use orq_api_agent_chat_13::api_pkg::agent_chat::{TurnTokenUsageScope, TurnTokenUsageStatus};
use serde_json::{Value, json};

/// costUsdTicks is USD x 1e9
#[test]
fn cost_usd_ticks_is_usd_x_1e9() {
    let parse_cost = |ticks: Option<i64>| {
        let mut meta = json!({ "usage": { "inputTokens": 1, "outputTokens": 1 } });
        if let Some(ticks) = ticks {
            meta["usage"]["costUsdTicks"] = ticks.into();
        }
        parse_prompt_result_usage(Some(&meta)).cost_usd
    };
    assert_eq!(parse_cost(Some(121_754_000)), Some(0.121754));
    assert_eq!(parse_cost(None), None);
    assert_eq!(parse_cost(Some(-1)), None);
}

/// the recorded prompt result parses into a complete TurnTokenUsage
#[test]
fn the_recorded_prompt_result_parses() {
    let results = prompt_results(&read_capture("02-prompt-plain-text.ndjson"));
    let parsed = parse_prompt_result_usage(results[0].get("_meta"));
    assert_eq!(parsed.context_tokens, Some(22_460));
    assert_eq!(parsed.model_id.as_deref(), Some("grok-4.6"));
    assert_eq!(format!("{:.6}", parsed.cost_usd.unwrap()), "0.121754");

    let usage = turn_token_usage(parsed.usage.as_ref(), false);
    assert_eq!(usage.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!(usage.input_tokens, Some(22_423));
    assert_eq!(usage.output_tokens, Some(30));
    assert_eq!(usage.cached_input_tokens, Some(6_144));
    assert_eq!(usage.reasoning_tokens, Some(29));
    assert!(!usage.has_subagents);
    assert_eq!(usage.usage_scope, TurnTokenUsageScope::MainAgent);
}

/// a locally handled slash command reports totalTokens 0, which is NOT a context size
#[test]
fn total_tokens_zero_is_not_a_context_size() {
    let results = prompt_results(&read_capture("10-compact-and-context.ndjson"));
    let compact = parse_prompt_result_usage(results[1].get("_meta"));
    assert_eq!(compact.context_tokens, None, "0 must never blank the meter");
    assert_eq!(turn_token_usage(compact.usage.as_ref(), false).usage_status, TurnTokenUsageStatus::Unavailable);
}

/// contextTokensOf reads the running size from a chunk's _meta and rejects 0
#[test]
fn context_tokens_of_a_chunk() {
    assert_eq!(context_tokens_of(Some(&json!({ "totalTokens": 1711 }))), Some(1711));
    assert_eq!(context_tokens_of(Some(&json!({ "totalTokens": 0 }))), None);
    assert_eq!(context_tokens_of(Some(&json!({}))), None);
    assert_eq!(context_tokens_of(Some(&Value::Null)), None);
}

/// the context WINDOW comes from the model state and is 500k on 1.0.34
#[test]
fn the_context_window_comes_from_the_model_state() {
    let entries = read_capture("01-initialize.ndjson");
    let meta = entries.iter().find_map(|entry| entry.frame.get("result")?.get("_meta")).unwrap();
    let model_state = meta.get("modelState");
    assert_eq!(context_window_from_model_state(model_state, Some("grok-4.6")), Some(500_000));
    assert_eq!(context_window_from_model_state(model_state, Some("grok-4.5")), Some(500_000));
    // An unknown model falls back to the first window rather than losing the meter.
    assert_eq!(context_window_from_model_state(model_state, Some("nope")), Some(500_000));
    assert_eq!(context_window_from_model_state(None, None), None);
}

/// response_completed's snake_case per-call usage normalises to the same shape
#[test]
fn response_completed_usage_normalises() {
    let usage = json!({
        "input_tokens": 16_279,
        "output_tokens": 30,
        "cache_read_input_tokens": 6_144,
        "cache_creation_input_tokens": 0,
        "reasoning_tokens": 29,
    });
    let parsed = parse_response_completed_usage(Some(&usage)).unwrap();
    assert_eq!(parsed.input_tokens, 16_279);
    assert_eq!(parsed.cached_read_tokens, Some(6_144));
    assert_eq!(parsed.reasoning_tokens, Some(29));
}

/// a malformed usage block is undefined rather than a throw
#[test]
fn a_malformed_usage_block_is_none() {
    assert_eq!(parse_xai_usage(Some(&Value::Null)), None);
    assert_eq!(parse_xai_usage(Some(&json!({ "nothing": 1 }))), None);
    assert_eq!(parse_response_completed_usage(Some(&json!("nope"))), None);
    assert_eq!(parse_prompt_result_usage(None), PromptResultUsage::default());
}
