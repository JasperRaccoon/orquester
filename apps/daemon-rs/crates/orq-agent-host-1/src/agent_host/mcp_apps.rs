//! Port of apps/daemon/src/agent-host/mcp-apps.ts
//!
//! Agent host: the requests an MCP App makes of its own MCP server (spec 2026-10-14 §3), `POST /threads/:id/mcp-apps/:operation`.
//!
//! The app is resolved from the tool call that produced it (the stored, unslimmed row the client names by its activity id), so it reaches
//! only that call's server, and only once the row's reference names that very server and tool
//! (`mcp_app_reference_of_activity_payload`). Each request runs through the thread's LIVE provider session
//! ([`AdapterMcpApps`](orq_agent_host_boxes_1::agent_host::adapter::AdapterMcpApps)), whose MCP client owns the connection and its
//! credentials: a stopped session is reported, never started, because an app view must not start a provider.
//!
//! What stays the client's: the consent asked before a non-read-only tool call or a chat message (UI behaviour, as an approval card is).
//! What is enforced here regardless of the client: the app's own server, its existence, a tool's `_meta.ui.visibility` (a tool hidden from
//! apps is refused), the body bounds.
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/src/mcpApps/McpAppRequests.ts`.
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterMcpApps, AdapterMcpTool, AgentAdapter, McpAppCallToolInput, McpAppModelContext, McpAppReadResourceInput, McpAppSessionUnavailableError,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{AgentChatCommandError, command_rejected as rejected, invalid_command as invalid};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, MCP_APP_MODEL_CONTEXT_MAX_BYTES, McpAppOperation, McpAppReadResourceResponse, McpAppReference, McpAppToolInfoResponse, ThreadItem,
    mcp_app_reference_of_activity_payload, mcp_app_tool_callable_by_app, normalize_mcp_app_tool_result,
};
use rt::{Error, LocalBoxFuture, Result, str16};
use serde_json::{Map, Value, json};
use std::rc::Rc;

const MAX_ID_LENGTH: usize = 512;
const MAX_NAME_LENGTH: usize = 256;
const MAX_URI_LENGTH: usize = 4096;

/// `item_id` → the stored row, unslimmed (`GET …/items/:itemId`'s read).
pub type ReadItem = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<ThreadItem>>>>;

/// What [`run_mcp_app_request`] runs on.
#[derive(Clone)]
pub struct McpAppRequestDeps {
    pub thread_id: String,
    /// The thread's adapter, or `None` when none is registered for it.
    pub adapter: Option<Rc<dyn AgentAdapter>>,
    pub read_item: ReadItem,
}

/// Whether `value` spells an [`McpAppOperation`]; [`McpAppOperation::from_name`] reads it.
pub fn is_mcp_app_operation(value: &str) -> bool {
    McpAppOperation::from_name(value).is_some()
}

/// A string that is not blank and at most `max` UTF-16 units long, as written.
fn bounded_string(value: Option<&Value>, max: usize) -> Option<&str> {
    value?.as_str().filter(|text| !str16::trim(text).is_empty() && str16::len(text) <= max)
}

/// The app behind a completed row of this thread, or `ITEM_NOT_FOUND`.
async fn resolve_app(deps: &McpAppRequestDeps, item_id: &str) -> Result<McpAppReference> {
    let app = match (deps.read_item)(item_id).await? {
        Some(ThreadItem::Activity(item)) if item.activity_kind == "tool.completed" => mcp_app_reference_of_activity_payload(&item.payload),
        _ => None,
    };
    app.ok_or_else(|| AgentChatCommandError::new(AgentChatErrorCode::ItemNotFound, "No MCP app behind that tool call.").into())
}

/// A provider failure as the message the app is told.
fn provider_failure(error: Error) -> Error {
    if error.is::<AgentChatCommandError>() {
        return error;
    }
    if error.is::<McpAppSessionUnavailableError>() {
        return rejected(error.message()).into();
    }
    let detail = if str16::trim(error.message()).is_empty() { "Request failed." } else { error.message() };
    rejected(format!("The MCP request failed: {detail}")).into()
}

/// Text blocks as written and structured content as JSON, one string; only text is declared.
fn model_context_text(body: &Map<String, Value>) -> Result<String> {
    const NEEDS_CONTENT: &str = "Model context needs content blocks or an object of structured content.";
    let mut texts: Vec<String> = Vec::new();
    if let Some(content) = body.get("content") {
        for block in content.as_array().ok_or_else(|| invalid(NEEDS_CONTENT))? {
            let text = block.as_object().filter(|record| record.get("type").is_some_and(|kind| kind == "text")).and_then(|record| record.get("text")?.as_str());
            texts.push(text.ok_or_else(|| invalid("Only text content blocks can inform the agent."))?.to_owned());
        }
    }
    if let Some(structured) = body.get("structuredContent") {
        if !structured.is_object() {
            return Err(invalid(NEEDS_CONTENT).into());
        }
        texts.push(rt::json::stringify(structured));
    }
    let text = texts.join("\n");
    if text.len() > MCP_APP_MODEL_CONTEXT_MAX_BYTES {
        return Err(invalid("Model context is too large.").into());
    }
    Ok(text)
}

/// The tool `name` of the app's own server, if it has one.
async fn find_tool(apps: &dyn AdapterMcpApps, thread_id: &str, server: &str, name: &str) -> Result<Option<AdapterMcpTool>> {
    let tools = apps.list_tools(thread_id, server).await.map_err(provider_failure)?;
    Ok(tools.into_iter().find(|candidate| candidate.name == name))
}

fn callable_by_app(tool: &AdapterMcpTool) -> bool {
    mcp_app_tool_callable_by_app(tool.meta.as_ref().unwrap_or(&Value::Null))
}

/// Run one request. `body` is the JSON the daemon forwarded: `itemId` plus the operation's own fields (`McpApp…Request`). Fails with an
/// [`AgentChatCommandError`], which the server maps to the §6.2 envelope, or with what `read_item` failed with.
pub async fn run_mcp_app_request(deps: &McpAppRequestDeps, operation: McpAppOperation, body: &Value) -> Result<Value> {
    let named = body.as_object().and_then(|request| Some((request, bounded_string(request.get("itemId"), MAX_ID_LENGTH)?)));
    let (request, item_id) = named.ok_or_else(|| invalid("An MCP app request names its tool call (`itemId`)."))?;
    let app = resolve_app(deps, item_id).await?;
    let apps = deps.adapter.as_ref().and_then(|adapter| adapter.mcp_apps());
    let apps = apps.ok_or_else(|| rejected("This agent cannot run MCP app requests."))?;

    match operation {
        McpAppOperation::ModelContext => {
            let text = model_context_text(request)?;
            if !apps.model_context() {
                return Err(rejected("This agent cannot take context from an MCP app.").into());
            }
            let context = (!str16::trim(&text).is_empty()).then_some(McpAppModelContext { server: app.server, tool: app.tool, text });
            apps.set_model_context(&deps.thread_id, &format!("mcp-app:{item_id}"), context);
            Ok(json!({}))
        }

        McpAppOperation::ToolInfo => {
            let name = bounded_string(request.get("name"), MAX_NAME_LENGTH).ok_or_else(|| invalid("tool-info needs a tool name."))?;
            let tool = find_tool(&*apps, &deps.thread_id, &app.server, name).await?;
            Ok(rt::json::to_value(&McpAppToolInfoResponse {
                callable: tool.as_ref().is_some_and(callable_by_app),
                read_only: tool.as_ref().is_some_and(|tool| tool.read_only),
                title: tool.as_ref().and_then(|tool| tool.title.clone()),
                tool: tool.map(|tool| tool.definition),
                model_context: apps.model_context(),
            }))
        }

        McpAppOperation::CallTool => {
            let name = bounded_string(request.get("name"), MAX_NAME_LENGTH);
            let arguments = request.get("arguments").map_or_else(|| Some(Map::new()), |arguments| arguments.as_object().cloned());
            let (Some(name), Some(arguments)) = (name, arguments) else {
                return Err(invalid("tools/call needs a tool name and object arguments.").into());
            };
            // The spec forbids an app calling a tool hidden from apps; checked here, since a client's own check is only a courtesy to its
            // user.
            let tool = find_tool(&*apps, &deps.thread_id, &app.server, name).await?;
            if !tool.as_ref().is_some_and(callable_by_app) {
                return Err(rejected("This app cannot call that tool.").into());
            }
            let input = McpAppCallToolInput { server: app.server, tool: name.to_owned(), arguments };
            let result = apps.call_tool(&deps.thread_id, input).await.map_err(provider_failure)?;
            Ok(rt::json::to_value(&normalize_mcp_app_tool_result(&rt::json::to_value(&result))))
        }

        McpAppOperation::ReadResource => {
            let uri = bounded_string(request.get("uri"), MAX_URI_LENGTH).ok_or_else(|| invalid("resources/read needs a uri."))?;
            let input = McpAppReadResourceInput { server: app.server, uri: uri.to_owned() };
            let result = apps.read_resource(&deps.thread_id, input).await.map_err(provider_failure)?;
            Ok(rt::json::to_value(&McpAppReadResourceResponse { contents: result.contents }))
        }
    }
}

#[cfg(test)]
#[path = "mcp_apps_test.rs"]
mod mcp_apps_test;
