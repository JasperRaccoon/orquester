//! Port of apps/daemon/src/boxes/service/mcp-run-in-box.ts
//!
//! "Run in box" for the agents' own MCP servers (Agent config, Global; spec 2026-10-19 §8.4): `box_routes::MCP_RUN_IN_BOX`. The servers are the ones
//! Agent config lists for Claude, Codex and Grok (their config files stay the only source of truth); the switch lives in `box-mcp.json`
//! (`config_pkg::box_mcp`), which the agent host reads at every box chat launch. A server without the switch runs on the host behind
//! `orq-agent mcp-bridge`.
//!
//! GET is a read; PUT is refused while the plugin is off, like the plugin's other writes.
use super::routes::send_box_error;
use fastify::{Fastify, Payload};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentProfileAgentId, BoxErrorCode, BoxMcpRunInBoxEntry, BoxMcpRunInBoxResponse, SetBoxMcpRunInBoxRequest, box_routes};
use orq_config_3::config_pkg::{run_in_box_server_names, with_run_in_box};
use orq_root_4::boxes::service::errors::BoxError;
use rt::console::Logger;
use rt::{LocalBoxFuture, Promise, Result, json, str16};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// The agents whose chats run in boxes (OpenCode has no box support).
const BOX_MCP_AGENTS: &[AgentProfileAgentId] = &[AgentProfileAgentId::Claude, AgentProfileAgentId::Codex, AgentProfileAgentId::Grok];
const MAX_NAME: usize = 256;

/// An item of a [`BoxMcpAgentSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxMcpAgentItem {
    /// The MCP servers are the `mcp` items.
    pub kind: String,
    pub name: String,
}

/// What is read of Agent config's view of one agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxMcpAgentSnapshot {
    pub installed: bool,
    pub items: Vec<BoxMcpAgentItem>,
}

/// What [`register_box_mcp_run_in_box_routes`] uses.
#[derive(Clone)]
pub struct BoxMcpRunInBoxDeps {
    /// `<appdir>/daemon/box-mcp.json` (`box_mcp_settings_path`).
    pub file: String,
    /// Agent config's view of one agent (`AgentProfileService::snapshot`).
    pub snapshot: Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, Result<BoxMcpAgentSnapshot>>>,
    /// Atomic JSON write (the daemon's `write_json_file`): `(file, value)`.
    pub write_json: Rc<dyn Fn(String, Value) -> LocalBoxFuture<'static, Result<()>>>,
    pub enabled: Rc<dyn Fn() -> bool>,
    pub logger: Option<Rc<dyn Logger>>,
}

/// The stored switches; a missing file is none, an unreadable one is none too (every server then runs on the host).
async fn read_settings(deps: &BoxMcpRunInBoxDeps) -> Value {
    match rt::fs::read_file_to_string(&deps.file).await.and_then(|text| json::parse(&text)) {
        Ok(settings) => settings,
        Err(error) => {
            if error.code() != Some("ENOENT")
                && let Some(logger) = &deps.logger
            {
                logger.warn(&format!("box-mcp.json does not read; every MCP server runs on the host {}", error.message()));
            }
            Value::Object(Map::new())
        }
    }
}

fn parse_set_run_in_box(body: &Value) -> Option<SetBoxMcpRunInBoxRequest> {
    let agent = body.get("agent")?.as_str().filter(|agent| BOX_MCP_AGENTS.iter().any(|known| known.as_str() == *agent))?;
    let name = body.get("name")?.as_str()?;
    if str16::trim(name).is_empty() || str16::len(name) > MAX_NAME || name.chars().any(|c| c <= '\u{1f}') {
        return None;
    }
    Some(SetBoxMcpRunInBoxRequest { agent: agent.into(), name: name.into(), run_in_box: body.get("runInBox")?.as_bool()? })
}

async fn servers_response(deps: &BoxMcpRunInBoxDeps) -> Payload {
    let settings = read_settings(deps).await;
    let mut servers = Vec::new();
    for &agent in BOX_MCP_AGENTS {
        let snapshot = match (deps.snapshot)(agent).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                if let Some(logger) = &deps.logger {
                    logger.warn(&format!("Agent config of {agent} does not read {}", error.message()));
                }
                continue;
            }
        };
        if !snapshot.installed {
            continue;
        }
        let on = run_in_box_server_names(&settings, agent.as_str());
        let names: IndexSet<String> = snapshot.items.into_iter().filter(|item| item.kind == "mcp").map(|item| item.name).collect();
        servers.extend(names.into_iter().map(|name| BoxMcpRunInBoxEntry { run_in_box: on.contains(&name), agent: agent.as_str().into(), name }));
    }
    Payload::json(&BoxMcpRunInBoxResponse { servers })
}

/// GET and PUT `box_routes::MCP_RUN_IN_BOX`.
pub fn register_box_mcp_run_in_box_routes(app: &Fastify, deps: BoxMcpRunInBoxDeps) {
    let deps = Rc::new(deps);
    // Writes are serialized: each one reads, changes one switch and writes the whole file.
    let writes = Rc::new(RefCell::new(Promise::resolved(Ok(()))));

    let get_deps = deps.clone();
    app.get(box_routes::MCP_RUN_IN_BOX, move |_, _| {
        let deps = get_deps.clone();
        async move { Ok(servers_response(&deps).await) }
    });

    app.put(box_routes::MCP_RUN_IN_BOX, move |request, reply| {
        let (deps, writes) = (deps.clone(), writes.clone());
        async move {
            if !(deps.enabled)() {
                let error = BoxError::new(409, BoxErrorCode::BoxesDisabled, "Ephemeral AI VMs is turned off in Settings → Plugins.");
                return send_box_error(&reply, &error.into());
            }
            let Some(body) = request.body_value().as_ref().and_then(parse_set_run_in_box) else {
                let message = "Send `{ agent, name, runInBox }` for a Claude, Codex or Grok MCP server.";
                return send_box_error(&reply, &BoxError::new(400, BoxErrorCode::BoxInvalidRequest, message).into());
            };
            let previous: Promise<Result<()>> = writes.borrow().clone();
            let writer = deps.clone();
            let write = rt::spawn(async move {
                _ = previous.await;
                let settings = with_run_in_box(&read_settings(&writer).await, &body.agent, &body.name, body.run_in_box);
                (writer.write_json)(writer.file.clone(), json::to_value(&settings)).await
            });
            writes.replace(write.clone());
            match write.await {
                Ok(()) => Ok(servers_response(&deps).await),
                Err(error) => send_box_error(&reply, &error),
            }
        }
    });
}

#[cfg(test)]
#[path = "mcp_run_in_box_test.rs"]
mod mcp_run_in_box_test;
