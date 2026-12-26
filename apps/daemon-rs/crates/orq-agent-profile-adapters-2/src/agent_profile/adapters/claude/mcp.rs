//! Port of apps/daemon/src/agent-profile/adapters/claude/mcp.ts
//!
//! Claude MCP server definitions (`~/.claude.json` `mcpServers.<name>`) to and from the wire's views and drafts.
//!
//! Shape (Claude 2.1.280): `{type?: "stdio" | "http" | "sse" | "streamable-http" | …, command, args, env, url, headers, timeout?, …}`; a
//! missing `type` with a `command` is stdio, `streamable-http` is an alias of `http`. Keys this module does not know (`oauth`,
//! `headersHelper`, …) survive an edit.
//!
//! Secret values (`env`, `headers`) leave here only as keys (`SecretEntryView`) or, for a copy between agents, in a
//! [`PortableMcpServer`] that never reaches a client.
use super::settings::is_inherited_key;
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_api_5::api_pkg::{MCP_TRANSPORTS, McpServerDraft, McpServerView, McpTransport, SecretEntryDraft, SecretEntryView};
use rt::json::{self, Map, Value};
use rt::str16;

/// The fields this module writes; everything else on an existing definition is kept.
const OWNED_FIELDS: [&str; 8] = ["type", "command", "args", "env", "cwd", "url", "headers", "timeout"];

/// The field when it is text.
fn text(def: &Map<String, Value>, field: &str) -> Option<String> {
    def.get(field)?.as_str().map(str::to_owned)
}

/// `def.args.map(String)`.
fn args_of(def: &Map<String, Value>) -> Option<Vec<String>> {
    Some(def.get("args")?.as_array()?.iter().map(json::string).collect())
}

/// `{timeout}` when the definition has a numeric one.
fn advanced_of(def: &Map<String, Value>) -> Option<Map<String, Value>> {
    let timeout = def.get("timeout").filter(|timeout| timeout.is_number())?;
    Some([("timeout".to_owned(), timeout.clone())].into_iter().collect())
}

/// The wire transport of a definition; `None` for a type the editor cannot represent (`ws`, `sdk`, …).
pub fn mcp_transport_of(def: &Map<String, Value>) -> Option<McpTransport> {
    let Some(kind) = def.get("type") else {
        return match () {
            () if text(def, "command").is_some() => Some(McpTransport::Stdio),
            () if text(def, "url").is_some() => Some(McpTransport::Http),
            () => None,
        };
    };
    match kind.as_str()? {
        "stdio" => Some(McpTransport::Stdio),
        "http" | "streamable-http" => Some(McpTransport::Http),
        "sse" => Some(McpTransport::Sse),
        _ => None,
    }
}

/// Assigning text to this key of a JS object does nothing: such an entry is never carried.
const PROTO: &str = "__proto__";

fn string_map(value: Option<&Value>) -> IndexMap<String, String> {
    let entries = json::record(value).into_iter().flatten().filter(|(key, _)| *key != PROTO);
    entries.filter(|(_, v)| matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))).map(|(key, v)| (key.clone(), json::string(v))).collect()
}

fn secret_keys(value: Option<&Value>) -> Option<Vec<SecretEntryView>> {
    Some(json::record(value)?.keys().map(|key| SecretEntryView { key: key.clone(), set: true }).collect())
}

/// The editable view: values of `env` and `headers` replaced by `{set: true}`.
pub fn mcp_view(name: &str, def: &Map<String, Value>) -> McpServerView {
    let url = text(def, "url");
    McpServerView {
        name: name.to_owned(),
        transport: mcp_transport_of(def).unwrap_or(if url.is_some() { McpTransport::Http } else { McpTransport::Stdio }),
        command: text(def, "command"),
        args: args_of(def),
        cwd: text(def, "cwd"),
        env: secret_keys(def.get("env")),
        url,
        headers: secret_keys(def.get("headers")),
        advanced: advanced_of(def),
        run_in_box: None,
    }
}

/// A one-liner for the row: the command line or the URL.
pub fn mcp_target(def: &Map<String, Value>) -> Option<String> {
    let Some(command) = text(def, "command") else { return text(def, "url") };
    let mut line = vec![command];
    line.extend(args_of(def).unwrap_or_default());
    Some(line.join(" "))
}

/// Resolves draft entries against the values on disk: `{key, value}` sets, `{key, keep: true}` keeps the current value (400 when there is
/// none), and a key the draft leaves out is removed. The error never names a value.
fn resolve_secret_entries(
    drafts: Option<&[SecretEntryDraft]>,
    existing: &IndexMap<String, String>,
    field: &str,
) -> rt::Result<IndexMap<String, String>> {
    let mut out = IndexMap::new();
    for entry in drafts.unwrap_or_default() {
        let key = entry.key();
        if key.is_empty() {
            return Err(profile_errors::invalid_item(format!("Every {field} entry needs a key.")).into());
        }
        let value = match entry {
            SecretEntryDraft::Keep { keep: true, .. } => match existing.get(key) {
                Some(saved) => saved,
                // `key in existing` finds what every object inherits: a function, which JSON leaves out.
                None if is_inherited_key(key) => continue,
                None => return Err(profile_errors::invalid_item(format!("{field} \"{key}\" has no saved value to keep; enter one.")).into()),
            },
            SecretEntryDraft::Value { value, .. } => value,
            SecretEntryDraft::Keep { keep: false, .. } => {
                return Err(profile_errors::invalid_item(format!("{field} \"{key}\" needs a value.")).into());
            }
        };
        if key != PROTO {
            out.insert(key.to_owned(), value.clone());
        }
    }
    Ok(out)
}

/// What a draft and a portable server have in common, secrets aside.
struct DefinitionDraft<'a> {
    transport: McpTransport,
    command: Option<&'a str>,
    args: Option<&'a [String]>,
    cwd: Option<&'a str>,
    url: Option<&'a str>,
    advanced: Option<&'a Map<String, Value>>,
}
impl DefinitionDraft<'_> {
    /// The non-secret draft checks: a transport known to Claude, and a command or URL for it.
    fn assert_shape(&self) -> rt::Result<()> {
        let transport = self.transport;
        if !MCP_TRANSPORTS.claude.contains(&transport) {
            return Err(profile_errors::invalid_item(format!("Claude does not support the \"{transport}\" transport.")).into());
        }
        if transport == McpTransport::Stdio {
            if self.command.is_none_or(|command| str16::trim(command).is_empty()) {
                return Err(profile_errors::invalid_item("A stdio server needs a command.").into());
            }
        } else if self.url.is_none_or(|url| !rt::re!(r"^https?:\/\/", "i").test(str16::trim(url))) {
            return Err(profile_errors::invalid_item("An http or sse server needs an http(s) URL.").into());
        }
        Ok(())
    }
}

fn string_record(map: &IndexMap<String, String>) -> Value {
    let mut record = map.iter().map(|(key, value)| (key.clone(), Value::from(value.as_str()))).collect();
    json::order_keys(&mut record);
    Value::Object(record)
}

/// The definition to write for a draft whose secrets are already resolved to real values. `existing` (an edit) keeps its unknown keys
/// and, when the transport did not change, its own `type` spelling (`streamable-http`).
fn build_mcp_definition(
    draft: &DefinitionDraft<'_>,
    env: &IndexMap<String, String>,
    headers: &IndexMap<String, String>,
    existing: Option<&Map<String, Value>>,
) -> rt::Result<Map<String, Value>> {
    draft.assert_shape()?;
    let kept_type = existing.filter(|existing| mcp_transport_of(existing) == Some(draft.transport)).and_then(|existing| text(existing, "type"));
    let mut out = Map::new();
    let mut set = |field: &str, value: Value| {
        out.insert(field.to_owned(), value);
    };
    set("type", kept_type.unwrap_or_else(|| draft.transport.to_string()).into());
    if draft.transport == McpTransport::Stdio {
        set("command", str16::trim(draft.command.unwrap_or_default()).into());
        set("args", draft.args.unwrap_or_default().into());
        set("env", string_record(env));
        if let Some(cwd) = draft.cwd.filter(|cwd| !cwd.is_empty()) {
            set("cwd", cwd.into());
        }
    } else {
        set("url", str16::trim(draft.url.unwrap_or_default()).into());
        if !headers.is_empty() {
            set("headers", string_record(headers));
        }
    }
    let timeout = draft.advanced.and_then(|advanced| advanced.get("timeout"));
    if let Some(timeout) = timeout.filter(|timeout| !timeout.is_null() && timeout.as_str() != Some("")) {
        let ms = rt::num::number_value(timeout);
        if !ms.is_finite() || ms <= 0.0 {
            return Err(profile_errors::invalid_item("Timeout must be a positive number of milliseconds.").into());
        }
        set("timeout", json::number(rt::num::round(ms)));
    }
    let kept = existing.into_iter().flatten().filter(|(key, _)| !OWNED_FIELDS.contains(&key.as_str()));
    out.extend(kept.map(|(key, value)| (key.clone(), value.clone())));
    json::order_keys(&mut out);
    Ok(out)
}

/// The draft's definition, secrets resolved against `existing` (or nothing, for a create). `existing` (an edit) keeps its unknown keys
/// and, when the transport did not change, its own `type` spelling. Fails with an `AgentProfileError` that never names a value.
pub fn definition_from_draft(draft: &McpServerDraft, existing: Option<&Map<String, Value>>) -> rt::Result<Map<String, Value>> {
    let saved = |field: &str| string_map(existing.and_then(|existing| existing.get(field)));
    let stdio = draft.transport == McpTransport::Stdio;
    let env = if stdio { resolve_secret_entries(draft.env.as_deref(), &saved("env"), "env")? } else { IndexMap::new() };
    let headers = if stdio { IndexMap::new() } else { resolve_secret_entries(draft.headers.as_deref(), &saved("headers"), "headers")? };
    let fields = DefinitionDraft {
        transport: draft.transport,
        command: draft.command.as_deref(),
        args: draft.args.as_deref(),
        cwd: draft.cwd.as_deref(),
        url: draft.url.as_deref(),
        advanced: draft.advanced.as_ref(),
    };
    build_mcp_definition(&fields, &env, &headers, existing)
}

/// A definition lifted out for another agent, real secret values included.
pub fn portable_from_definition(name: &str, def: &Map<String, Value>) -> PortableMcpServer {
    let some_of = |field: &str| Some(string_map(def.get(field))).filter(|map| !map.is_empty());
    PortableMcpServer {
        name: name.to_owned(),
        transport: mcp_transport_of(def).unwrap_or(McpTransport::Stdio),
        command: text(def, "command"),
        args: args_of(def),
        cwd: text(def, "cwd"),
        env: some_of("env"),
        url: text(def, "url"),
        headers: some_of("headers"),
        advanced: advanced_of(def),
    }
}

/// A portable server as a Claude definition.
pub fn definition_from_portable(server: &PortableMcpServer) -> rt::Result<Map<String, Value>> {
    let none = IndexMap::new();
    let fields = DefinitionDraft {
        transport: server.transport,
        command: server.command.as_deref(),
        args: server.args.as_deref(),
        cwd: server.cwd.as_deref(),
        url: server.url.as_deref(),
        advanced: server.advanced.as_ref(),
    };
    build_mcp_definition(&fields, server.env.as_ref().unwrap_or(&none), server.headers.as_ref().unwrap_or(&none), None)
}
