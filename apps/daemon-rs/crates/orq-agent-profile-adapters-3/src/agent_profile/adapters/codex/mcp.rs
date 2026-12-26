//! Port of apps/daemon/src/agent-profile/adapters/codex/mcp.ts
//!
//! Codex MCP servers: `[mcp_servers.<name>]` in `config.toml` (spec §3, §4.6).
//!
//! - stdio: `command`, `args`, `env` (a table: secret values), `env_vars` (names forwarded from the parent env), `cwd`;
//! - streamable HTTP: `url`, `bearer_token_env_var`, `http_headers` (a table: secret values), `env_http_headers` (header → env var
//!   name);
//! - both: `enabled`, `required`, `startup_timeout_sec`, `tool_timeout_sec`, `enabled_tools`, `disabled_tools`, and more this module
//!   does not own.
//!
//! A transport's field on the other transport is a load error in Codex ("url is not supported for stdio"), so switching transport drops
//! the old transport's fields. Every field this module does not own (`enabled`, `env_vars`, `env_http_headers`, anything newer)
//! survives an edit. Secret values never leave this module except through [`portable_from_entry`].
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::assert_mcp_server_name;
use orq_api_5::api_pkg::{
    MCP_ADVANCED_FIELDS, McpServerDraft, McpServerView, McpTransport, ProfileFieldSpec, ProfileFieldType, SecretEntryDraft, SecretEntryView,
};
use rt::json::{self, Map, Value};
use rt::{Result, str16};

/// A `[mcp_servers.<name>]` table.
pub type CodexMcpEntry = Map<String, Value>;

const STDIO_FIELDS: &[&str] = &["command", "args", "env", "env_vars", "cwd"];
const HTTP_FIELDS: &[&str] = &["url", "bearer_token_env_var", "http_headers", "env_http_headers"];
/// Advanced fields that belong to the HTTP transport only.
const HTTP_ONLY_ADVANCED: &[&str] = &["bearer_token_env_var"];

fn advanced_fields() -> &'static [ProfileFieldSpec] {
    MCP_ADVANCED_FIELDS.codex
}

/// The string values of a table; anything else reads as an empty one.
fn string_table(value: Option<&Value>) -> IndexMap<String, String> {
    let entries = json::record(value).into_iter().flatten();
    entries.filter_map(|(key, entry)| Some((key.clone(), entry.as_str()?.to_owned()))).collect()
}

fn secret_views(value: Option<&Value>) -> Option<Vec<SecretEntryView>> {
    let table = string_table(value);
    (!table.is_empty()).then(|| table.into_keys().map(|key| SecretEntryView { key, set: true }).collect())
}

/// `Http` when the entry has a `url`, else `Stdio`.
pub fn mcp_transport(entry: &CodexMcpEntry) -> McpTransport {
    if entry.get("url").is_some_and(Value::is_string) { McpTransport::Http } else { McpTransport::Stdio }
}

/// Codex's own flag: absent means on.
pub fn mcp_enabled(entry: &CodexMcpEntry) -> bool {
    entry.get("enabled") != Some(&Value::Bool(false))
}

fn advanced_of(entry: &CodexMcpEntry) -> Option<Map<String, Value>> {
    let set = |field: &ProfileFieldSpec| Some((field.key.to_owned(), entry.get(field.key).filter(|value| !value.is_null())?.clone()));
    let advanced: Map<String, Value> = advanced_fields().iter().filter_map(set).collect();
    (!advanced.is_empty()).then_some(advanced)
}

/// The editor's view: env and header VALUES replaced by `{key, set: true}`.
pub fn mcp_view(name: &str, entry: &CodexMcpEntry) -> McpServerView {
    let transport = mcp_transport(entry);
    let text = |field: &str| entry.get(field).and_then(Value::as_str).map(str::to_owned);
    let mut view = McpServerView { name: name.to_owned(), transport, advanced: advanced_of(entry), ..Default::default() };
    if transport == McpTransport::Stdio {
        view.command = text("command");
        let args = entry.get("args").and_then(Value::as_array);
        view.args = args.map(|args| args.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        view.cwd = text("cwd");
        view.env = secret_views(entry.get("env"));
    } else {
        view.url = text("url");
        view.headers = secret_views(entry.get("http_headers"));
    }
    view
}

/// Every secret value an entry holds (for redacting error text).
pub fn mcp_secret_values(entry: Option<&CodexMcpEntry>) -> Vec<String> {
    let Some(entry) = entry else { return Vec::new() };
    let values = ["env", "http_headers"].into_iter().flat_map(|field| string_table(entry.get(field)).into_values());
    values.filter(|value| !value.is_empty()).collect()
}

/// A draft's env or headers as the table to write; `what` names the kind in a refusal, which never names a value.
fn resolve_secrets(
    drafts: Option<&[SecretEntryDraft]>,
    current: &IndexMap<String, String>,
    what: &str,
    valid_key: impl Fn(&str) -> bool,
) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for draft in drafts.unwrap_or_default() {
        let key = draft.key();
        if !valid_key(key) {
            return Err(profile_errors::invalid_item(format!("{} is not a valid {what} name.", json::quote(key))).into());
        }
        if out.contains_key(key) {
            return Err(profile_errors::invalid_item(format!("The {what} \"{key}\" is listed twice.")).into());
        }
        let value = match draft {
            SecretEntryDraft::Keep { keep: true, .. } => current
                .get(key)
                .ok_or_else(|| profile_errors::invalid_item(format!("The {what} \"{key}\" has no saved value to keep.")))?,
            SecretEntryDraft::Value { value, .. } if value.contains('\0') => {
                return Err(profile_errors::invalid_item(format!("The {what} \"{key}\" holds a NUL byte.")).into());
            }
            SecretEntryDraft::Value { value, .. } => value,
            SecretEntryDraft::Keep { keep: false, .. } => {
                return Err(profile_errors::invalid_item(format!("The {what} \"{key}\" needs a value or \"keep\".")).into());
            }
        };
        out.insert(key.to_owned(), value.as_str().into());
    }
    json::order_keys(&mut out);
    Ok(out)
}

fn valid_advanced(kind: ProfileFieldType, value: &Value) -> bool {
    match kind {
        ProfileFieldType::Number => json::num(value).is_some_and(|value| value.is_finite() && value > 0.0),
        ProfileFieldType::Boolean => value.is_boolean(),
        ProfileFieldType::String => value.as_str().is_some_and(|value| !value.is_empty()),
        ProfileFieldType::StringList => value.as_array().is_some_and(|value| value.iter().all(Value::is_string)),
        ProfileFieldType::Text => false,
    }
}

fn set_or_delete(entry: &mut CodexMcpEntry, key: &str, value: Option<Value>) {
    match value {
        Some(value) => {
            entry.insert(key.to_owned(), value);
        }
        None => {
            json::delete(entry, key);
        }
    }
}

/// The `[mcp_servers.<name>]` table a draft makes, built on `existing` (an edit keeps every field it does not own). Validates
/// everything first; an env/header `keep` takes the value from `existing`. Codex has no SSE transport.
pub fn mcp_entry_from_draft(draft: &McpServerDraft, existing: Option<&CodexMcpEntry>) -> Result<CodexMcpEntry> {
    assert_mcp_server_name(&draft.name)?;
    if draft.transport == McpTransport::Sse {
        return Err(profile_errors::invalid_item("Codex has no SSE transport; use streamable HTTP.").into());
    }
    let mut entry = existing.cloned().unwrap_or_default();
    for field in advanced_fields() {
        json::delete(&mut entry, field.key);
    }
    let saved = |field: &str| string_table(existing.and_then(|existing| existing.get(field)));
    if draft.transport == McpTransport::Stdio {
        let command = str16::trim(draft.command.as_deref().unwrap_or_default());
        if command.is_empty() {
            return Err(profile_errors::invalid_item("A stdio MCP server needs a command.").into());
        }
        if draft.headers.as_ref().is_some_and(|headers| !headers.is_empty()) {
            return Err(profile_errors::invalid_item("Headers belong to an HTTP MCP server.").into());
        }
        let valid_name = |key: &str| rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(key);
        let env = resolve_secrets(draft.env.as_deref(), &saved("env"), "environment variable", valid_name)?;
        for field in HTTP_FIELDS {
            json::delete(&mut entry, field);
        }
        entry.insert("command".to_owned(), command.into());
        set_or_delete(&mut entry, "args", draft.args.as_deref().filter(|args| !args.is_empty()).map(Value::from));
        set_or_delete(&mut entry, "cwd", draft.cwd.as_deref().filter(|cwd| !str16::trim(cwd).is_empty()).map(Value::from));
        set_or_delete(&mut entry, "env", Some(env).filter(|env| !env.is_empty()).map(Value::Object));
    } else {
        let url = str16::trim(draft.url.as_deref().unwrap_or_default());
        if !rt::re!(r"^https?:\/\/\S+$", "i").test(url) {
            return Err(profile_errors::invalid_item("An HTTP MCP server needs an http:// or https:// URL.").into());
        }
        if draft.env.as_ref().is_some_and(|env| !env.is_empty()) {
            return Err(profile_errors::invalid_item("Environment variables belong to a stdio MCP server.").into());
        }
        let valid_name = |key: &str| !key.is_empty() && !rt::re!(r"[\s:]").test(key);
        let headers = resolve_secrets(draft.headers.as_deref(), &saved("http_headers"), "header", valid_name)?;
        for field in STDIO_FIELDS {
            json::delete(&mut entry, field);
        }
        entry.insert("url".to_owned(), url.into());
        set_or_delete(&mut entry, "http_headers", Some(headers).filter(|headers| !headers.is_empty()).map(Value::Object));
    }
    for (key, value) in draft.advanced.iter().flatten() {
        let Some(field) = advanced_fields().iter().find(|field| field.key == key).filter(|_| !value.is_null()) else { continue };
        if HTTP_ONLY_ADVANCED.contains(&key.as_str()) && draft.transport != McpTransport::Http {
            continue;
        }
        if !valid_advanced(field.r#type, value) {
            return Err(profile_errors::invalid_item(format!("\"{key}\" has an invalid value.")).into());
        }
        entry.insert(key.clone(), value.clone());
    }
    Ok(entry)
}

/// The server with its real secret values, for a copy to another agent.
pub fn portable_from_entry(name: &str, entry: &CodexMcpEntry) -> PortableMcpServer {
    let view = mcp_view(name, entry);
    let secrets = |field: &str| Some(string_table(entry.get(field))).filter(|table| !table.is_empty());
    let stdio = view.transport == McpTransport::Stdio;
    // Codex-only settings travel as advanced keys, so the converter names them in its "Dropped MCP settings …" note instead of losing
    // them silently.
    let mut advanced = view.advanced.unwrap_or_default();
    for key in ["env_vars", "env_http_headers"] {
        if let Some(value) = entry.get(key) {
            advanced.insert(key.to_owned(), value.clone());
        }
    }
    PortableMcpServer {
        name: name.to_owned(),
        transport: view.transport,
        command: view.command,
        args: view.args,
        cwd: view.cwd,
        env: if stdio { secrets("env") } else { None },
        url: view.url,
        headers: if stdio { None } else { secrets("http_headers") },
        advanced: Some(advanced).filter(|advanced| !advanced.is_empty()),
    }
}

/// A portable server (already converted for Codex) as a draft with real values.
pub fn draft_from_portable(server: &PortableMcpServer) -> McpServerDraft {
    let values = |table: &Option<IndexMap<String, String>>| {
        let table = table.as_ref()?;
        Some(table.iter().map(|(key, value)| SecretEntryDraft::Value { key: key.clone(), value: value.clone() }).collect())
    };
    McpServerDraft {
        name: server.name.clone(),
        transport: server.transport,
        command: server.command.clone(),
        args: server.args.clone(),
        cwd: server.cwd.clone(),
        url: server.url.clone(),
        env: values(&server.env),
        headers: values(&server.headers),
        advanced: server.advanced.clone(),
        run_in_box: None,
    }
}
