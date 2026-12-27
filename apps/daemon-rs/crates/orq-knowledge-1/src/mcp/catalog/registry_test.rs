//! Port of apps/daemon/src/mcp/catalog/registry.test.ts
//!
//! MCP tool metadata and context budgets, measured at the interfaces the clients consume. It is in this crate, whose dependencies do not reach the MCP server, only
//! because the plan assigns it here.
use fastify::{Fastify, Inject};
use orq_agent_host_session_tools_2::agent_host::session_tools::definitions::serialize_chat_tools;
use orq_api_5::api_pkg::ToolsetId;
use orq_boxes_service_2::session_tools::instructions::{KNOWLEDGE_WORKER_INSTRUCTIONS, OrquesterInstructionsInput, compose_orquester_instructions};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::json::{self, Value};
use rt::re;
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Names of tools there no longer are: keys clients might still try.
const REMOVED: &str = "
    interrupt_session stop_session close_session revert_session compact_session get_session_lineage
    resolve_merge_back implement_plan answer_question dismiss_question resolve_approval get_cost list_files
    create_todo update_todo delete_todo toggle_todo_item validate_workflow list_workflow_runs get_workflow_run
    list_agent_profiles get_agent_profile_item create_agent_profile_item update_agent_profile_item
    set_agent_profile_item_enabled delete_agent_profile_item copy_agent_profile_item trust_agent_profile_hook
    get_agent_instructions write_agent_instructions import_agent_profile_items list_marketplace_plugins
    desktops_list desktop_host_status desktop_open desktop_launch_app desktop_windows desktop_window_action
    desktop_app_log desktop_stop_app desktop_close
    thread_list thread_read thread_create agent_catalog thread_send thread_wait thread_interrupt
    thread_fork thread_merge_back delegate_task task_status task_wait task_cancel";

/// The known tool names `text` says that are not among the `allowed` ones, rather than arbitrary prose words.
fn strays<'t>(text: &'t str, allowed: &HashSet<&str>, known: &HashSet<&str>) -> Vec<&'t str> {
    let tokens = re!(r"\b[a-z][a-z0-9]*(?:_[a-z0-9]+)+\b", "g").match_strs(text);
    tokens.into_iter().filter(|name| known.contains(name) && !allowed.contains(name)).collect()
}

/// Schema descriptions at the JSON Schema boundary, including nested fields and union arms.
fn descriptions(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(items) => items.iter().flat_map(descriptions).collect(),
        Value::Object(schema) => {
            schema.get("description").and_then(Value::as_str).into_iter().chain(schema.values().flat_map(descriptions)).collect()
        }
        _ => Vec::new(),
    }
}

/// Supported clients need self-contained schemas, including nested object and array fields.
fn schema_refs(value: &Value, path: &str) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().enumerate().flat_map(|(index, item)| schema_refs(item, &format!("{path}[{index}]"))).collect(),
        Value::Object(schema) => schema
            .iter()
            .flat_map(|(key, child)| match key.as_str() {
                "$ref" => vec![format!("{} → {child}", if path.is_empty() { "(root)" } else { path })],
                _ => schema_refs(child, &format!("{path}.{key}")),
            })
            .collect(),
        _ => Vec::new(),
    }
}

struct External {
    tools: Vec<Value>,
    instructions: String,
    version: String,
}

/// What an external client is answered at `/mcp`.
async fn external_catalog() -> External {
    let app = Fastify::default();
    register_mcp(&app, McpDeps::new(|_| FakeDaemonApi::new()));
    let request = async |method: &str, params: Value| -> Value {
        let payload = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let response = app.inject(Inject::post("/mcp").header("accept", "application/json, text/event-stream").json(&payload)).await.unwrap();
        assert_eq!(response.status_code, 200, "{}", response.body());
        response.json().unwrap()["result"].clone()
    };
    let client = json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "catalogue-contract", "version": "1" } });
    let initialized = request("initialize", client).await;
    let listed = request("tools/list", json!({})).await;
    app.close().await.unwrap();
    External {
        tools: listed["tools"].as_array().unwrap().clone(),
        instructions: initialized["instructions"].as_str().unwrap().to_owned(),
        version: initialized["serverInfo"]["version"].as_str().unwrap().to_owned(),
    }
}

/// The most bytes a tool may weigh: the family-specific trim targets belong to the same advertised-tool boundary as the catalog ceilings.
fn tool_target(name: &str) -> usize {
    match name {
        "html_preview" => 1_700,
        "html_render" => 3_000,
        "request_secret" => 1_500,
        "create_session" => 2_900,
        "send_message" => 2_300,
        "wait_for_session" => 1_200,
        "fork_session" => 1_900,
        "merge_back_session" => 1_100,
        "create_workflow" | "update_workflow" | "edit_agent_profile" => 6_500,
        _ => 3_000,
    }
}

fn chat_annotations(name: &str) -> Option<Value> {
    let (read_only, idempotent, open_world) = match name {
        "html_preview" => (true, true, true),
        "html_render" => (true, false, true),
        "request_secret" => (false, false, false),
        _ => return None,
    };
    Some(json!({ "readOnlyHint": read_only, "destructiveHint": false, "idempotentHint": idempotent, "openWorldHint": open_world }))
}

fn name_of(tool: &Value) -> &str {
    tool["name"].as_str().unwrap()
}

/// The bytes of these rows as a JSON array.
fn total(rows: &[&Value]) -> usize {
    json::stringify(&json!(rows)).len()
}

/// The bytes these rows add to a longer array.
fn added(rows: &[&Value]) -> usize {
    rows.iter().map(|row| total(&[row]) - 1).sum()
}

/// tools/list and instructions preserve audience names, MCP annotations and context byte budgets
#[rt::test]
async fn the_catalog_preserves_names_annotations_and_byte_budgets() {
    let external = external_catalog().await;
    let catalog = catalog_for(Audience::Chat);
    let chat: Vec<Value> = serialize_chat_tools(&catalog).await.unwrap().iter().map(|tool| serde_json::to_value(tool).unwrap()).collect();
    let chat_names: HashSet<&str> = chat.iter().map(name_of).collect();
    let known: HashSet<&str> = chat_names.iter().copied().chain(REMOVED.split_whitespace()).collect();
    let none: [&str; 0] = [];
    assert_eq!(external.version, "3.0.0");
    assert!(external.instructions.len() <= 2_048);
    assert_eq!(strays(&external.instructions, &external.tools.iter().map(name_of).collect(), &known), none);
    for workflow_owned in [false, true] {
        for knowledge_collections in [Vec::new(), vec!["SEO".to_owned(), "Ads".to_owned()]] {
            let input = OrquesterInstructionsInput { workflow_owned, knowledge_collections, images: true, machines: true, ..Default::default() };
            assert_eq!(strays(&compose_orquester_instructions(&input), &chat_names, &known), none);
        }
    }
    assert_eq!(strays(KNOWLEDGE_WORKER_INSTRUCTIONS, &chat_names, &known), none);
    for (audience, rows) in [("external", &external.tools), ("chat", &chat)] {
        let allowed: HashSet<&str> = rows.iter().map(name_of).collect();
        for row in rows {
            let name = name_of(row);
            assert_eq!(schema_refs(&row["inputSchema"], ""), none, "{audience} {name}: unsupported schema references");
            let bytes = json::stringify(row).len();
            assert!(bytes <= tool_target(name), "{audience} {name}: {bytes} bytes");
            let description = row["description"].as_str().unwrap_or_default();
            let most = if ["html_render", "html_preview"].contains(&name) { 2_000 } else { 1_000 };
            assert!(description.len() <= most, "{audience} {name}: description");
            assert_eq!(strays(description, &allowed, &known), none, "{audience} {name}");
            for text in descriptions(&row["inputSchema"]) {
                assert_eq!(strays(text, &allowed, &known), none, "{audience} {name}");
                assert!(text.len() <= 160, "{audience} {name}: field description");
            }
            if let ("chat", Some(annotations)) = (audience, chat_annotations(name)) {
                assert_eq!(row["annotations"], annotations, "{name}");
            }
        }
    }
    let external_bytes = total(&external.tools.iter().collect::<Vec<_>>());
    assert!(external_bytes <= 81_920, "external tools/list: {external_bytes} bytes");

    let groups: HashMap<&str, ToolsetId> = catalog.iter().map(|tool| (tool.name.as_str(), tool.toolset)).collect();
    let group = |toolset| chat.iter().filter(|tool| groups[name_of(tool)] == toolset).collect::<Vec<_>>();
    let worker_rows: Vec<&Value> = group(ToolsetId::Knowledge).into_iter().filter(|tool| name_of(tool).starts_with("knowledge_worker_")).collect();
    // report_step_result (workflow outcomes, spec 2026-11-10 §5.2): every chat gets it, on its own allowance.
    let is_report = |tool: &Value| name_of(tool) == "report_step_result";
    let report_rows: Vec<&Value> = chat.iter().filter(|tool| is_report(tool)).collect();
    // Advertised only while their plugin or feature is there (GPT Image can make images, a machine is visible to agents, Tailscale can serve HTTPS (tailnet machines
    // spec 2026-11-22 §4.1, §4.7.4), Secrets management is on), so outside the base budget, each on its own allowance.
    let own_allowance = [
        ToolsetId::Boxes,
        ToolsetId::Knowledge,
        ToolsetId::Devices,
        ToolsetId::Images,
        ToolsetId::Machines,
        ToolsetId::Tailnet,
        ToolsetId::Secrets,
    ];
    let base_rows: Vec<&Value> = chat.iter().filter(|tool| !own_allowance.contains(&groups[name_of(tool)]) && !is_report(tool)).collect();
    // 56 KiB, plus 4 KiB for the workflow gate and step-report tools (spec 2026-11-10 §8) and 3 KiB for desktop_action (desktop agents spec 2026-11-10 §2.5),
    // which every chat sees.
    assert!(total(&base_rows) <= 64_512, "chat tools/list: {} bytes", total(&base_rows));
    assert!(total(&worker_rows) <= 1_280, "worker tools/list: {} bytes", total(&worker_rows));
    for (toolset, most) in [
        (ToolsetId::Boxes, 7_937),
        (ToolsetId::Images, 2_560),
        (ToolsetId::Machines, 1_536),
        (ToolsetId::Tailnet, 1_536),
        (ToolsetId::Secrets, 4_608),
    ] {
        let bytes = added(&group(toolset));
        assert!(bytes <= most, "{toolset} tools: {bytes} bytes");
    }
    assert_eq!(report_rows.len(), 1);
    assert!(added(&report_rows) <= 768, "report_step_result: {} bytes", added(&report_rows));
}
