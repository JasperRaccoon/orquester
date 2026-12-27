//! Port of apps/daemon/src/agent-host/adapters/grok/acp/redact.ts
//!
//! ACP client: raw-frame redaction before anything is logged (spec §3.1 Observability, §10 "`raw.ndjson` is as sensitive as the
//! repository").
//!
//! Grok is the one provider whose raw stream is a **credential sink**. Straight after `initialize`, unprompted, the agent pushes every MCP
//! server it discovered *including each server's environment* (the Grok fixtures' README, observation 1):
//!
//! ```json
//! {"method":"_x.ai/mcp/servers_updated","params":{"mcpServers":[
//!   {"name":"jira-cloud","env":[{"name":"JIRA_API_TOKEN","value":"<the real token>"}]}]}}
//! ```
//!
//! So the frame is redacted **before the line is written**, not after. Two layers:
//! 1. every string goes through [`redact_stderr`](orq_agent_host_support_1::agent_host::support::stderr::redact_stderr) (home paths → `~`,
//!    `Authorization`/`x-api-key` values, `Bearer`, `sk-`/`ghp_`/`xox*` shapes), the redactor the stderr tail uses; and
//! 2. structural rules for the shapes only Grok has: every MCP server `env` value, the `authenticate` result's `_meta.email`, and
//!    `_meta.agentId` (a stable per-host identifier: observation 31 says keep it out of logs).
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr};
use serde_json::{Map, Value};

/// Sentinel written in place of a redacted value. Matches the fixtures.
const REDACTED: &str = "<redacted>";
/// Depth past which a frame is replaced by a marker rather than walked.
const MAX_DEPTH: usize = 24;
/// Arrays longer than this keep their head; the rest becomes one marker.
const MAX_ARRAY_ITEMS: usize = 256;

/// Keys whose value is an environment block, in either spelling, or an HTTP MCP server's `headers`: the same `{name, value}` shape carrying
/// the same kind of secret (the host's own session-tool credential rides one, `session_tools.rs`).
const ENV_CONTAINER_KEYS: [&str; 7] = ["env", "environment", "envvars", "env_vars", "headers", "http_headers", "httpheaders"];

/// Keys whose value is a credential wherever it appears. `value` is NOT in the list, it is far too common: MCP env is handled structurally.
const SECRET_KEYS: [&str; 15] = [
    "apikey", "api_key", "accesstoken", "access_token", "refreshtoken", "refresh_token", "idtoken", "id_token", "authorization", "password",
    "secret", "token", "x-api-key", "email", "agentid",
];

/// [`redact_acp_frame`]'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct RedactAcpOptions<'a> {
    /// Absolute home dirs collapsed to `~`. Longest first is handled inside.
    pub home_dirs: &'a [String],
}

/// Deep-copy a frame with every credential-shaped value masked. Pure, and it never fails: a raw writer that throws is a raw writer that
/// takes a turn down with it.
pub fn redact_acp_frame(frame: &Value, options: RedactAcpOptions<'_>) -> Value {
    walk(frame, options, 0, false)
}

fn walk(value: &Value, options: RedactAcpOptions<'_>, depth: usize, in_mcp_env: bool) -> Value {
    if depth > MAX_DEPTH {
        return "<depth limit>".into();
    }
    let source = match value {
        Value::String(text) => return redact_stderr(text, RedactOptions { home_dirs: options.home_dirs, ..Default::default() }).into(),
        Value::Array(items) => {
            let mut head: Vec<Value> = items.iter().take(MAX_ARRAY_ITEMS).map(|item| walk(item, options, depth + 1, in_mcp_env)).collect();
            if items.len() > MAX_ARRAY_ITEMS {
                head.push(format!("<{} more items>", items.len() - MAX_ARRAY_ITEMS).into());
            }
            return head.into();
        }
        Value::Object(source) => source,
        Value::Null | Value::Bool(_) | Value::Number(_) => return value.clone(),
    };

    let mut out = Map::new();
    for (key, item) in source {
        let lower = key.to_lowercase();
        // An MCP server's `env` carries the host's real credentials: the whole reason this module exists. Grok's ACP frames use an array of
        // `{name, value}` pairs; `~/.claude.json`, which Grok reads through its Claude-compat layer, stores the SAME thing as an object map
        // (R4 #13).
        let masked = match item {
            Value::Array(entries) if ENV_CONTAINER_KEYS.contains(&lower.as_str()) => {
                Some(entries.iter().map(|entry| walk(entry, options, depth + 1, true)).collect())
            }
            Value::Object(entries) if ENV_CONTAINER_KEYS.contains(&lower.as_str()) => {
                Some(Value::Object(entries.keys().map(|name| (name.clone(), REDACTED.into())).collect()))
            }
            _ if in_mcp_env && lower == "value" => Some(REDACTED.into()),
            Value::String(_) | Value::Number(_) if SECRET_KEYS.contains(&lower.as_str()) => Some(REDACTED.into()),
            _ => None,
        };
        out.insert(key.clone(), masked.unwrap_or_else(|| walk(item, options, depth + 1, in_mcp_env)));
    }
    Value::Object(out)
}

#[cfg(test)]
#[path = "redact_test.rs"]
mod redact_test;
