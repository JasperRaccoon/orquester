//! Port of apps/daemon/src/mcp/catalog/index.ts
//!
//! The Orquester tool catalog (unified MCP design 2026-10-15 §3.1, §4): every tool defined once, in
//! catalog order. The external `/mcp` server is generated from `catalog_for(External)`, the in-chat
//! `orquester` server from `catalog_for(Chat)`; the executor (`mcp/executor.rs`) is the only caller
//! of a tool's `run`.
//!
//! The agent host uses this module too: everything reachable from it must be pure (types, zod,
//! contracts, the `DaemonApi`-only tool helpers).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, Audience};
use orq_mcp_tools_1::mcp::tools::{agent_profile::agent_profile_family, boxes::boxes_family};
use orq_mcp_tools_2::mcp::tools::{
    desktops::desktops_family, saved_prompts::saved_prompts_family, secret_files::secret_files_family, step_report::step_report_family,
};
use orq_mcp_tools_3::mcp::tools::{output::output_family, search::search_family, sessions::sessions_family, watch::watch_family};
use orq_mcp_tools_4::mcp::tools::{
    catalog::catalog_family, devices::devices_family, files::files_family, git::git_family, images::images_family,
    machines::machines_family, notify::notify_family, requests::requests_family, secret_runs::secret_runs_family,
    secrets::secrets_family, tailnet::tailnet_family, todos::todos_family, usage::usage_family, visuals::visuals_family,
    workflows::workflows_family,
};
use orq_mcp_tools_5::mcp::tools::messages::messages_family;
use orq_mcp_tools_6::mcp::tools::{knowledge::knowledge_family, lineage::lineage_family};

/// Build the ordered catalog; panics on a bad or duplicate name (TS throws while the module loads:
/// a mistake in the static families, never in input).
fn build_catalog(families: &[Rc<[AnyOrquesterTool]>]) -> Rc<[AnyOrquesterTool]> {
    // `^[a-z][a-z0-9_]{0,47}$` (spec §4.3).
    let name_pattern = rt::re!(r"^[a-z][a-z0-9_]{0,47}$");
    let mut seen = HashSet::new();
    let mut tools = Vec::new();
    for tool in families.iter().flat_map(|family| family.iter()) {
        if !name_pattern.test(&tool.name) {
            panic!("catalog: bad tool name {}", rt::json::quote(&tool.name));
        }
        if !seen.insert(tool.name.as_str()) {
            panic!("catalog: duplicate tool name {}", tool.name);
        }
        tools.push(tool.clone());
    }
    tools.into()
}

fn served_to(audience: Audience) -> Rc<[AnyOrquesterTool]> {
    CATALOG.with(|tools| tools.iter().filter(|tool| tool.audiences.contains(&audience)).cloned().collect())
}

thread_local! {
    static CATALOG: Rc<[AnyOrquesterTool]> = build_catalog(&[
        catalog_family(),
        sessions_family(),
        lineage_family(),
        search_family(),
        messages_family(),
        output_family(),
        requests_family(),
        watch_family(),
        usage_family(),
        notify_family(),
        files_family(),
        git_family(),
        todos_family(),
        saved_prompts_family(),
        workflows_family(),
        agent_profile_family(),
        desktops_family(),
        visuals_family(),
        secrets_family(),
        secret_files_family(),
        secret_runs_family(),
        // boxes: chat-only, advertised while a box can be rented.
        boxes_family(),
        // Knowledge Graph: chat-only, advertised while the plugin is on.
        knowledge_family(),
        // Devices: chat-only, advertised while the plugin is on and a platform is enabled.
        devices_family(),
        // GPT Image: chat-only, advertised while the plugin is on and a Codex account can make images.
        images_family(),
        // Machines: chat-only, advertised while one of the owner's machines is visible to agents.
        machines_family(),
        // Workflow steps: chat-only, every chat (it refuses any chat that is not a reporting step).
        step_report_family(),
        // Tailnet previews: chat-only, advertised while Tailscale on the daemon host can serve HTTPS.
        tailnet_family(),
    ]);
    static EXTERNAL: Rc<[AnyOrquesterTool]> = served_to(Audience::External);
    static CHAT: Rc<[AnyOrquesterTool]> = served_to(Audience::Chat);
    static BY_NAME: HashMap<String, AnyOrquesterTool> =
        CATALOG.with(|tools| tools.iter().map(|tool| (tool.name.clone(), tool.clone())).collect());
}

/// `CATALOG`: every tool, in catalog order: the external surface's families first, in the order the
/// external server has always listed them, then the newer families. Every call returns the same tools.
pub fn catalog() -> Rc<[AnyOrquesterTool]> {
    CATALOG.with(Rc::clone)
}

/// The tools one audience is served, in catalog order. Every call returns the same tools.
pub fn catalog_for(audience: Audience) -> Rc<[AnyOrquesterTool]> {
    match audience {
        Audience::External => EXTERNAL.with(Rc::clone),
        Audience::Chat => CHAT.with(Rc::clone),
    }
}

/// A tool by name; for `audience`, only when served to it.
pub fn tool_by_name(name: &str, audience: Option<Audience>) -> Option<AnyOrquesterTool> {
    let tool = BY_NAME.with(|tools| tools.get(name).cloned())?;
    audience.is_none_or(|audience| tool.audiences.contains(&audience)).then_some(tool)
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
