//! Port of packages/config/src/box-mcp.ts
//!
//! Which of the agents' own (Global, Agent config) MCP servers run INSIDE a box chat's box ("Run in box"). Everything else a box
//! chat's CLI is configured with runs on the host behind `orq-agent mcp-bridge`.
//!
//! The agents' config files stay the only source of truth for the servers themselves; `<appdir>/daemon/box-mcp.json` holds only
//! Orquester's switch: `{ "version": 1, "agents": { "claude": { "<server>": { "runInBox": true } } } }`. Unknown fields, agents
//! and servers survive a rewrite.
use indexmap::IndexSet;
use rt::json::{self, Value};
use zod::z;

type Map = json::Map<String, Value>;

pub const BOX_MCP_SETTINGS_VERSION: i64 = 1;

zod::schema! {
    pub static BOX_MCP_SERVER_SETTING_SCHEMA = z::object([("runInBox", z::boolean().optional())]).passthrough();

    pub static BOX_MCP_SETTINGS_SCHEMA = z::object([
        ("version", z::number().int().optional()),
        ("agents", z::record_of(z::record_of(z::unknown())).optional()),
    ])
    .passthrough();
}

/// `box-mcp.json`, as found: a rewrite keeps every key it does not know, in place.
pub type BoxMcpSettings = Map;

/// The server names `agent` runs in the box; an unreadable entry runs on the host.
pub fn run_in_box_server_names(settings: &Value, agent: &str) -> IndexSet<String> {
    let Ok(parsed) = BOX_MCP_SETTINGS_SCHEMA.safe_parse(settings) else {
        return IndexSet::new();
    };
    let servers = json::get_object(&parsed, &["agents", agent]).into_iter().flatten();
    let in_box = |value: &Value| BOX_MCP_SERVER_SETTING_SCHEMA.safe_parse(value).is_ok_and(|entry| json::get_bool(&entry, &["runInBox"]) == Some(true));
    servers.filter(|(_, value)| in_box(value)).map(|(name, _)| name.clone()).collect()
}

/// `settings` with one server's switch set (others, and unknown fields, kept).
pub fn with_run_in_box(settings: &Value, agent: &str, server: &str, run_in_box: bool) -> BoxMcpSettings {
    let mut base = match BOX_MCP_SETTINGS_SCHEMA.safe_parse(settings) {
        Ok(Value::Object(base)) => base,
        _ => Map::new(),
    };
    let mut agents = base.get("agents").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut servers = agents.get(agent).and_then(Value::as_object).cloned().unwrap_or_default();
    let mut setting = match BOX_MCP_SERVER_SETTING_SCHEMA.safe_parse(servers.get(server)) {
        Ok(Value::Object(current)) => current,
        _ => Map::new(),
    };
    setting.insert("runInBox".into(), run_in_box.into());
    servers.insert(server.to_owned(), setting.into());
    agents.insert(agent.to_owned(), servers.into());
    base.insert("version".into(), BOX_MCP_SETTINGS_VERSION.into());
    base.insert("agents".into(), agents.into());
    base
}

#[cfg(test)]
#[path = "box_mcp_test.rs"]
mod box_mcp_test;
