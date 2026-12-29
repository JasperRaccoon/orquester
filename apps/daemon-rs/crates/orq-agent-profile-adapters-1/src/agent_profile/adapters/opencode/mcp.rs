//! Port of apps/daemon/src/agent-profile/adapters/opencode/mcp.ts
//!
//! OpenCode MCP entries (`mcp.<name>` in the config):
//!
//! ```text
//! local:  {type: "local",  command: [cmd, ...args], environment?, cwd?, enabled?, timeout?}
//! remote: {type: "remote", url, headers?, oauth?, enabled?, timeout?}
//! ```
//!
//! Both are `additionalProperties: false` in OpenCode's schema (one unknown key and the whole config fails to load), so only these keys are
//! ever written. An entry `{"enabled": false}` alone is an override for a server defined elsewhere.
//!
//! `environment` and `headers` values are secrets: they never leave this module in a view, only their keys.
use super::jsonc::JsonObject;
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::infra::names::is_inherited_key;
use orq_api_5::api_pkg::{McpServerDraft, McpServerView, McpTransport, SecretEntryDraft, SecretEntryView};
use rt::json::{self, Value};
use rt::str16;
use rt::url::Url;

rt::string_enum! {
    /// `entry.type` of a definition.
    pub enum McpEntryType { Local = "local", Remote = "remote" }
}

/// The entry's type when it is a definition; `None` for an override-only entry. An entry that is not an object has none either:
/// `value.as_object().and_then(mcp_entry_type)`.
pub fn mcp_entry_type(entry: &JsonObject) -> Option<McpEntryType> {
    entry.get("type").and_then(Value::as_str).and_then(McpEntryType::from_name)
}

fn string_record(value: Option<&Value>) -> IndexMap<String, String> {
    let entries = value.and_then(Value::as_object).into_iter().flatten();
    entries.filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect()
}

fn secret_keys(value: Option<&Value>) -> Option<Vec<SecretEntryView>> {
    let keys: Vec<_> = string_record(value).into_keys().map(|key| SecretEntryView { key, set: true }).collect();
    (!keys.is_empty()).then_some(keys)
}

fn text(entry: &JsonObject, key: &str) -> Option<String> {
    entry.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A local entry's `command` list as the command and, when there are any, its arguments; what is not a string is left out.
fn command_of(entry: &JsonObject) -> (Option<String>, Option<Vec<String>>) {
    let parts = entry.get("command").and_then(Value::as_array).into_iter().flatten();
    let mut parts = parts.filter_map(|part| part.as_str().map(str::to_owned));
    let command = parts.next();
    let args: Vec<String> = parts.collect();
    (command, (!args.is_empty()).then_some(args))
}

/// `{ timeout }` when the entry has a number for it.
fn advanced_of(entry: &JsonObject) -> Option<JsonObject> {
    let timeout = entry.get("timeout").filter(|timeout| timeout.is_number())?;
    Some([("timeout".to_owned(), timeout.clone())].into_iter().collect())
}

fn transport_of(entry: &JsonObject) -> McpTransport {
    if mcp_entry_type(entry) == Some(McpEntryType::Remote) { McpTransport::Http } else { McpTransport::Stdio }
}

/// The editor's view of an entry: secret values replaced by `{set: true}`.
pub fn mcp_view(name: &str, entry: &JsonObject) -> McpServerView {
    let mut view = McpServerView { name: name.to_owned(), transport: transport_of(entry), advanced: advanced_of(entry), ..Default::default() };
    match mcp_entry_type(entry) {
        Some(McpEntryType::Local) => {
            (view.command, view.args) = command_of(entry);
            view.cwd = text(entry, "cwd");
            view.env = secret_keys(entry.get("environment"));
        }
        Some(McpEntryType::Remote) => {
            view.url = text(entry, "url");
            view.headers = secret_keys(entry.get("headers"));
        }
        None => {}
    }
    view
}

/// The portable form (real secret values) of a definition.
pub fn mcp_portable(name: &str, entry: &JsonObject) -> PortableMcpServer {
    let mut server =
        PortableMcpServer { name: name.to_owned(), transport: transport_of(entry), advanced: advanced_of(entry), ..Default::default() };
    if mcp_entry_type(entry) == Some(McpEntryType::Local) {
        (server.command, server.args) = command_of(entry);
        server.cwd = text(entry, "cwd");
        server.env = Some(string_record(entry.get("environment"))).filter(|env| !env.is_empty());
    } else {
        server.url = text(entry, "url");
        server.headers = Some(string_record(entry.get("headers"))).filter(|headers| !headers.is_empty());
    }
    server
}

/// The label of the row's transport chip.
pub fn mcp_meta(entry: &JsonObject) -> IndexMap<String, String> {
    let (transport, key, detail) = match mcp_entry_type(entry) {
        Some(McpEntryType::Local) => {
            let command = entry.get("command").and_then(|command| command.get(0)?.as_str()).filter(|command| !command.is_empty());
            ("stdio", "command", command.map(str::to_owned))
        }
        Some(McpEntryType::Remote) => ("http", "url", text(entry, "url")),
        None => return IndexMap::new(),
    };
    let mut meta = IndexMap::from([("transport".to_owned(), transport.to_owned())]);
    if let Some(detail) = detail {
        meta.insert(key.to_owned(), detail);
    }
    meta
}

/// Resolves secret drafts against the values on disk: `{key, value}` sets, `{key, keep: true}` keeps the current value (refused when there is
/// none), a key left out is removed.
fn resolve_secrets(label: &str, drafts: Option<&[SecretEntryDraft]>, current: &IndexMap<String, String>) -> rt::Result<Option<Value>> {
    let Some(drafts) = drafts.filter(|drafts| !drafts.is_empty()) else { return Ok(None) };
    let mut out = JsonObject::new();
    for draft in drafts {
        let key = draft.key();
        if str16::trim(key).is_empty() {
            return Err(profile_errors::invalid_item(format!("Every {label} entry needs a name.")).into());
        }
        // TS asks `key in out`, which also finds what every object inherits.
        if out.contains_key(key) || is_inherited_key(key) {
            return Err(profile_errors::invalid_item(format!("{label} \"{key}\" is listed twice.")).into());
        }
        let value = match draft {
            SecretEntryDraft::Keep { keep: true, .. } => current.get(key).ok_or_else(|| {
                profile_errors::invalid_item(format!("{label} \"{key}\" has no current value to keep; enter one."))
            })?,
            SecretEntryDraft::Value { value, .. } => value,
            SecretEntryDraft::Keep { .. } => return Err(profile_errors::invalid_item(format!("{label} \"{key}\" needs a value.")).into()),
        };
        out.insert(key.to_owned(), value.as_str().into());
    }
    json::order_keys(&mut out);
    Ok(Some(Value::Object(out)))
}

fn positive_int(value: &Value) -> rt::Result<Value> {
    match json::int(value).filter(|n| *n > 0) {
        Some(_) => Ok(value.clone()),
        None => Err(profile_errors::invalid_item("Timeout must be a whole number of milliseconds above 0.").into()),
    }
}

/// The entry a draft describes, built from OpenCode's known keys only. `existing` (the entry on disk, for an update) supplies kept secrets and
/// the keys the editor does not show (`enabled`, a remote's `oauth`). Fails with `INVALID_ITEM`.
pub fn mcp_entry_from_draft(draft: &McpServerDraft, existing: Option<&JsonObject>) -> rt::Result<JsonObject> {
    let refuse = |message: &str| Err(profile_errors::invalid_item(message).into());
    if draft.transport == McpTransport::Sse {
        return refuse("OpenCode has no SSE transport for MCP servers; use http (remote) instead.");
    }
    let advanced = draft.advanced.as_ref();
    if let Some(key) = advanced.into_iter().flat_map(JsonObject::keys).find(|key| *key != "timeout") {
        return refuse(&format!("OpenCode has no \"{key}\" setting for MCP servers."));
    }
    let timeout = advanced.and_then(|advanced| advanced.get("timeout")).filter(|timeout| !timeout.is_null()).map(positive_int).transpose()?;
    let entry_type = if draft.transport == McpTransport::Stdio { McpEntryType::Local } else { McpEntryType::Remote };
    let same_type = existing.filter(|existing| mcp_entry_type(existing) == Some(entry_type));
    let current = |key: &str| string_record(same_type.and_then(|existing| existing.get(key)));
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty());
    let mut entry = JsonObject::new();
    entry.insert("type".to_owned(), entry_type.as_str().into());
    if entry_type == McpEntryType::Local {
        let command = str16::trim(draft.command.as_deref().unwrap_or_default());
        if command.is_empty() {
            return refuse("A local (stdio) MCP server needs a command.");
        }
        if filled(&draft.url) {
            return refuse("A local (stdio) MCP server has no URL.");
        }
        if draft.headers.as_ref().is_some_and(|headers| !headers.is_empty()) {
            return refuse("A local (stdio) MCP server has no headers; use environment variables.");
        }
        let args = draft.args.iter().flatten().map(String::as_str);
        entry.insert("command".to_owned(), std::iter::once(command).chain(args).collect());
        if let Some(env) = resolve_secrets("Environment variable", draft.env.as_deref(), &current("environment"))? {
            entry.insert("environment".to_owned(), env);
        }
        if let Some(cwd) = draft.cwd.as_deref().filter(|cwd| !str16::trim(cwd).is_empty()) {
            entry.insert("cwd".to_owned(), cwd.into());
        }
    } else {
        let url = str16::trim(draft.url.as_deref().unwrap_or_default());
        if !Url::parse(url).is_ok_and(|parsed| matches!(parsed.protocol(), "http:" | "https:")) {
            return refuse("A remote (http) MCP server needs an http:// or https:// URL.");
        }
        if filled(&draft.command) {
            return refuse("A remote (http) MCP server has no command.");
        }
        if draft.env.as_ref().is_some_and(|env| !env.is_empty()) {
            return refuse("A remote (http) MCP server has no environment variables; use headers.");
        }
        if filled(&draft.cwd) {
            return refuse("A remote (http) MCP server has no working directory.");
        }
        entry.insert("url".to_owned(), url.into());
        if let Some(headers) = resolve_secrets("Header", draft.headers.as_deref(), &current("headers"))? {
            entry.insert("headers".to_owned(), headers);
        }
        if let Some(oauth) = same_type.and_then(|existing| existing.get("oauth")) {
            entry.insert("oauth".to_owned(), oauth.clone());
        }
    }
    let switch = |key: &str| existing.and_then(|existing| existing.get(key)?.as_bool());
    // `disabled` is the newer spelling of the switch; written back as the key this module owns.
    if let Some(enabled) = switch("disabled").map(|disabled| !disabled).or_else(|| switch("enabled")) {
        entry.insert("enabled".to_owned(), enabled.into());
    }
    if let Some(timeout) = timeout {
        entry.insert("timeout".to_owned(), timeout);
    }
    Ok(entry)
}

/// The entry for a portable server (a copy from another agent): real values, known keys only.
pub fn mcp_entry_from_portable(server: &PortableMcpServer) -> rt::Result<JsonObject> {
    let secrets = |values: &Option<IndexMap<String, String>>| {
        let values = values.as_ref()?;
        Some(values.iter().map(|(key, value)| SecretEntryDraft::Value { key: key.clone(), value: value.clone() }).collect())
    };
    let timeout = server.advanced.as_ref().and_then(|advanced| advanced.get("timeout"));
    let draft = McpServerDraft {
        name: server.name.clone(),
        transport: server.transport,
        command: server.command.clone(),
        args: server.args.clone(),
        cwd: server.cwd.clone(),
        url: server.url.clone(),
        env: secrets(&server.env),
        headers: secrets(&server.headers),
        advanced: timeout.map(|timeout| [("timeout".to_owned(), timeout.clone())].into_iter().collect()),
        ..Default::default()
    };
    mcp_entry_from_draft(&draft, None)
}
