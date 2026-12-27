//! Port of apps/daemon/src/agent-host/session-tools/definitions.ts
//!
//! The static chat catalog as the in-chat `orquester` server lists it (unified MCP design 2026-10-15 §9.4): every
//! `catalog_for(Chat)` tool serialised ONCE through the MCP SDK's own `tools/list` (a real client over an in-memory transport:
//! exactly what a provider receives, and what the registry test measures the byte budgets on), keyed by name. A thread's provider
//! session advertises the subset its manifest names; a name the catalog no longer serves falls back to the frozen legacy
//! definitions (`legacy_definitions.rs`) an older daemon still runs. No handler ever runs here.
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::client::{Client, ClientOptions};
use mcp_sdk::in_memory::InMemoryTransport;
use mcp_sdk::server::ServerOptions;
use mcp_sdk::server::mcp::{McpServer, ToolConfig};
use mcp_sdk::types::{CallToolResult, Implementation, Tool};
use orq_agent_host_session_tools_1::agent_host::session_tools::legacy_definitions::{LEGACY_SECRET_RESULT_KEYS, LEGACY_SESSION_TOOL_DEFINITIONS};
use orq_api_agent_chat_13::api_pkg::agent_chat::SESSION_TOOLS_SERVER_NAME;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, Audience};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::{LocalBoxFuture, Result, json};
use serde_json::{Map, Value};
use std::rc::Rc;
use zod::ZodRawShape;
use zod::mcp::object_from_shape;

/// Claude Code's per-tool `_meta` key: a tool it never defers behind tool search.
pub const ALWAYS_LOAD_META: &str = "anthropic/alwaysLoad";

/// One tool as the host advertises it, and the result keys it masks.
#[derive(Clone, Debug)]
pub struct AdvertisedTool {
    pub entry: Tool,
    /// Empty: none.
    pub secret_result_keys: Vec<String>,
}

/// The chat input shape (the executor's `audience_shape`: external-only keys stripped).
fn chat_shape(tool: &AnyOrquesterTool) -> ZodRawShape {
    tool.input.iter().filter(|(key, _)| !tool.external_only_input.contains(key)).map(|(key, schema)| (key.clone(), schema.clone())).collect()
}

/// The chat description (the executor's `audience_description`).
fn chat_description(tool: &AnyOrquesterTool) -> String {
    match json::non_empty(tool.chat_note.as_deref()) {
        Some(note) => format!("{} {note}", tool.description),
        None => tool.description.clone(),
    }
}

/// `tools/list` of `tools` through a real client, in order, without the bytes that tell a model nothing. Fails on a tool the SDK
/// refuses.
pub async fn serialize_chat_tools(tools: &[AnyOrquesterTool]) -> Result<Vec<Tool>> {
    let server = McpServer::new(Implementation::new(SESSION_TOOLS_SERVER_NAME, "catalog"), ServerOptions::default());
    for tool in tools {
        let shape = chat_shape(tool);
        let input_schema = if shape.is_empty() { zod::z::object(shape).strict() } else { object_from_shape(&shape) };
        let config = ToolConfig {
            title: Some(tool.title.clone()),
            description: Some(chat_description(tool)),
            input_schema: Some(input_schema),
            annotations: Some(tool.annotations.into()),
            _meta: tool.always_load.then(|| Map::from_iter([(ALWAYS_LOAD_META.to_owned(), Value::Bool(true))])),
            ..ToolConfig::default()
        };
        server.register_tool(&tool.name, config, |_, _| async { Ok(CallToolResult::default()) })?;
    }
    let (server_side, client_side) = InMemoryTransport::create_linked_pair();
    let client = Client::new(Implementation::new("orquester-host", "catalog"), ClientOptions::default());
    let (serving, connecting) = (server.clone(), client.clone());
    let both: [LocalBoxFuture<'static, Result<()>>; 2] =
        [Box::pin(async move { serving.connect(server_side).await }), Box::pin(async move { connecting.connect(client_side).await })];
    rt::promise::all(both).await?;
    let listed = client.list_tools(None).await;
    client.close().await?;
    server.close().await?;
    Ok(listed?.tools.into_iter().map(compact_tool_entry).collect())
}

/// A `tools/list` entry without the bytes that tell a model nothing: the SDK's `execution` (`taskSupport: "forbidden"` is the absent
/// default) and, in the input schema, `$schema`, `additionalProperties: false` / `{}`, `minLength: 1` and a `maxLength` of 1024 or more
/// (a cap no sensible argument reaches). Validation is untouched: the daemon's strict parse of the raw arguments (`mcp_server.rs`) still
/// refuses unknown keys and empty strings.
fn compact_tool_entry(entry: Tool) -> Tool {
    Tool { input_schema: compact_schema(&entry.input_schema, false), execution: None, ..entry }
}

/// `names`: `value` is a `properties` map, whose keys are field names, not schema keywords.
fn compact_schema(value: &Value, names: bool) -> Value {
    let map = match value {
        Value::Array(items) => return items.iter().map(|item| compact_schema(item, false)).collect(),
        Value::Object(map) => map,
        other => return other.clone(),
    };
    let mut out = Map::new();
    for (key, child) in map {
        if !names {
            let noise = match key.as_str() {
                "$schema" => true,
                "additionalProperties" => *child == Value::Bool(false) || child.as_object().is_some_and(Map::is_empty),
                "minLength" => child.as_f64() == Some(1.0),
                "maxLength" => child.as_f64().is_some_and(|max| max >= 1024.0),
                _ => false,
            };
            if noise {
                continue;
            }
        }
        out.insert(key.clone(), compact_schema(child, !names && key == "properties"));
    }
    Value::Object(out)
}

/// Every tool the host can advertise: the catalog's chat tools, then the legacy names it lacks.
#[derive(Clone, Debug)]
pub struct ChatToolDefinitions {
    pub by_name: IndexMap<String, AdvertisedTool>,
    /// The catalog's chat tools, in catalog order (the fallback set reads it).
    pub catalog_names: Vec<String>,
    /// The frozen legacy names, in their old order.
    pub legacy_names: Vec<String>,
}

/// Build the definitions from `tools` (`None`: the static catalog's chat tools). `rt::spawn` of it is a host's `definitions` option.
pub async fn build_chat_tool_definitions(tools: Option<Rc<[AnyOrquesterTool]>>) -> Result<Rc<ChatToolDefinitions>> {
    let tools = tools.unwrap_or_else(|| catalog_for(Audience::Chat));
    let entries = serialize_chat_tools(&tools).await?;
    let mut by_name = IndexMap::new();
    for (tool, entry) in tools.iter().zip(entries) {
        by_name.insert(tool.name.clone(), AdvertisedTool { entry, secret_result_keys: tool.secret_result_keys.clone() });
    }
    for entry in LEGACY_SESSION_TOOL_DEFINITIONS.iter() {
        by_name.entry(entry.name.clone()).or_insert_with(|| AdvertisedTool {
            entry: entry.clone(),
            secret_result_keys: LEGACY_SECRET_RESULT_KEYS.get(&entry.name).cloned().unwrap_or_default(),
        });
    }
    Ok(Rc::new(ChatToolDefinitions {
        by_name,
        catalog_names: tools.iter().map(|tool| tool.name.clone()).collect(),
        legacy_names: LEGACY_SESSION_TOOL_DEFINITIONS.iter().map(|entry| entry.name.clone()).collect(),
    }))
}

/// Every name the host may ever advertise: the names of `tools` (`None`: the static catalog's chat tools), then the legacy ones.
pub fn known_session_tool_names(tools: Option<&[AnyOrquesterTool]>) -> Rc<IndexSet<String>> {
    let catalog;
    let tools = match tools {
        Some(tools) => tools,
        None => {
            catalog = catalog_for(Audience::Chat);
            &catalog
        }
    };
    let legacy = LEGACY_SESSION_TOOL_DEFINITIONS.iter().map(|entry| &entry.name);
    Rc::new(tools.iter().map(|tool| &tool.name).chain(legacy).cloned().collect())
}
