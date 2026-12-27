//! Port of apps/daemon/src/session-tools/manifest.ts
//!
//! The per-thread manifest of the in-chat `orquester` server (unified MCP design 2026-10-15 §9.4): which chat tools ONE provider session of a
//! thread advertises: every chat tool, but no always-Admin one to a workflow-owned chat (§5.4), the box tools only while a box can be rented
//! (Ephemeral AI VMs §13), the knowledge tools only while the Knowledge Graph plugin is on (its spec, "Agent tools"), the device tools only while
//! devices can be used (devices spec §9), `generate_image` only while GPT Image can make images (GPT Image design 2026-11-10 §10); its
//! instruction block (§10) and the MCP servers it must deny (§12.1). The agent host asks for it at every provider-session start
//! (`daemon_routes_for_host::SESSION_TOOLS_MANIFEST`) and is handed a new one when the daemon pushes one
//! (`agent_host_routes::SESSION_TOOLS_REFRESH`).
//!
//! Pure: the daemon's service (`session_tools_refresh`) reads the thread and the daemon-pointing servers and passes them in.
use super::instructions::{KNOWLEDGE_WORKER_INSTRUCTIONS, KnowledgeGraphNames, OrquesterInstructionsInput, compose_orquester_instructions};
use indexmap::IndexSet;
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifest;
use orq_api_5::api_pkg::{DaemonPointingScope, DaemonPointingServer, ToolsetId};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, Tier};
use rt::path::{is_absolute, relative, resolve};

/// The thread a manifest is for, as the daemon's records say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestThread {
    pub agent_id: AgentAdapterId,
    /// The account home its provider runs in: `"system"` or the managed account id.
    pub home: String,
    /// Every spelling of its project root the daemon knows (the tab's and the canonical one); none when unbound.
    pub project_paths: Vec<String>,
    /// Every spelling of its cwd (the tab's and the canonical one) when it is a directory INSIDE the project: the project-level configs of every
    /// directory from the root down to it are loaded too. Empty otherwise.
    pub cwd_paths: Vec<String>,
    /// Its cwd's real path leaves its project, or its project's real path leaves the workspaces root: what its CLI loads cannot be told, so EVERY
    /// daemon-pointing server of its agent known in any scope or home is denied by name (an unrelated same-named server too; harmless otherwise).
    pub deny_every_known: bool,
    /// Spec §5.4: no Admin tool is advertised to it.
    pub workflow_owned: bool,
    /// boxes: its CLI runs in a project box ([`BOX_CHAT_TOOLS`]).
    pub in_box: bool,
}
impl ManifestThread {
    /// A thread in no project, every flag off.
    pub fn new(agent_id: AgentAdapterId, home: impl Into<String>) -> Self {
        Self { agent_id, home: home.into(), project_paths: vec![], cwd_paths: vec![], deny_every_known: false, workflow_owned: false, in_box: false }
    }
}

/// What [`build_session_tools_manifest`] reads; an availability flag left out in TypeScript is `false`.
#[derive(Clone)]
pub struct ManifestInput {
    pub thread: ManifestThread,
    /// The chat audience of the catalog, in catalog order (`catalog_for(Chat)`).
    pub catalog: Vec<AnyOrquesterTool>,
    /// The daemon-pointing MCP servers the agent-profile service found (empty until known).
    pub daemon_pointing: Vec<DaemonPointingServer>,
    /// boxes: whether temporary boxes can be rented now (the Ephemeral AI VMs plugin is wired).
    pub boxes_available: bool,
    /// Devices: whether the device tools are usable (the plugin is on, agents may use devices, a platform is enabled).
    pub devices_available: bool,
    /// GPT Image: whether `generate_image` is usable (the plugin is on and a Codex account can make images).
    pub images_available: bool,
    /// Machines: whether any of the owner's machines is visible to agents (the `machines` toolset).
    pub machines_available: bool,
    /// Tailnet previews: whether `share_preview` can work (Tailscale on the daemon host serves HTTPS).
    pub tailnet_available: bool,
    /// Secrets management: whether the `secrets` toolset can run commands (the plugin is on).
    pub secrets_available: bool,
    /// Knowledge Graph: the plugin's view of this chat; `None` = the plugin is off.
    pub knowledge: Option<ManifestKnowledge>,
}
impl ManifestInput {
    /// No daemon-pointing server, nothing available, no knowledge.
    pub fn new(thread: ManifestThread, catalog: Vec<AnyOrquesterTool>) -> Self {
        Self {
            thread,
            catalog,
            daemon_pointing: vec![],
            boxes_available: false,
            devices_available: false,
            images_available: false,
            machines_available: false,
            tailnet_available: false,
            secrets_available: false,
            knowledge: None,
        }
    }
}

/// Knowledge Graph plugin: what the manifest needs to know about one chat (`knowledge::visibility` builds it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestKnowledge {
    /// The plugin is enabled on this server and the chat knows a graph: its chat tools are advertised.
    pub enabled: bool,
    /// One of the plugin's worker sessions (`owner.kind === "knowledge-indexer"`): it is advertised the two worker tools and nothing else, with
    /// [`KNOWLEDGE_WORKER_INSTRUCTIONS`] as its block.
    pub worker: bool,
    /// The chat can see something (Global, or a profile ticking a collection that exists): `knowledge_search` and `knowledge_get` are advertised.
    pub searchable: bool,
    /// The names of the collections it sees (the knowledge line; none = no line).
    pub visible_collection_names: Vec<String>,
    /// Set only for a chat that can search in several graphs: each by name with the collections it sees there (the knowledge line then names the
    /// graphs). `None`: one graph, read as it always was.
    pub graphs: Option<Vec<KnowledgeGraphNames>>,
}

/// The two tools only a knowledge worker session is advertised.
pub const KNOWLEDGE_WORKER_TOOLS: &[&str] = &["knowledge_worker_next_task", "knowledge_worker_submit"];
/// The knowledge tools a chat that sees no collection is not advertised: they act on entries it can see (saving and listing collections stay).
pub const KNOWLEDGE_SEARCH_TOOLS: &[&str] =
    &["knowledge_search", "knowledge_get", "knowledge_insights", "knowledge_update", "knowledge_delete", "knowledge_merge"];

/// The `boxes` tools a chat already running in a box is advertised even while no box can be rented.
const BOX_CHAT_TOOLS: &[&str] = &["list_boxes", "box_lend_accounts", "box_return_accounts"];

/// The chat tools a thread advertises, in catalog order: all of them, less the always-Admin ones for a workflow-owned chat, and (boxes) less the
/// `boxes` toolset while no box can be rented, so no chat pays for tools it cannot use, but for [`BOX_CHAT_TOOLS`] in a chat running in a box;
/// (devices) less the `devices` toolset likewise. Knowledge Graph: the `knowledge` toolset only while the plugin is on, without the entry tools
/// ([`KNOWLEDGE_SEARCH_TOOLS`]) for a chat that sees no collection, and never the worker tools; a worker session gets ONLY the worker tools. GPT
/// Image: the `images` toolset only while it can make images. Machines: the `machines` toolset only while one of the owner's machines is visible to
/// agents. Tailnet previews: the `tailnet` toolset only while Tailscale on the daemon host can serve HTTPS. Secrets management: the `secrets`
/// toolset only while the plugin is on.
fn advertised_chat_tools(input: &ManifestInput) -> Vec<String> {
    let names = |keep: &dyn Fn(&AnyOrquesterTool) -> bool| input.catalog.iter().filter(|tool| keep(tool)).map(|tool| tool.name.clone()).collect();
    let knowledge = input.knowledge.as_ref();
    if knowledge.is_some_and(|knowledge| knowledge.worker) {
        return names(&|tool| KNOWLEDGE_WORKER_TOOLS.contains(&tool.name.as_str()));
    }
    let knowledge_tool = |tool: &AnyOrquesterTool| {
        if KNOWLEDGE_WORKER_TOOLS.contains(&tool.name.as_str()) {
            return false;
        }
        if tool.toolset != ToolsetId::Knowledge {
            return true;
        }
        knowledge.is_some_and(|knowledge| knowledge.enabled && (knowledge.searchable || !KNOWLEDGE_SEARCH_TOOLS.contains(&tool.name.as_str())))
    };
    names(&|tool| {
        !(input.thread.workflow_owned && tool.tier.fixed() == Some(&Tier::Admin))
            && (input.boxes_available
                || tool.toolset != ToolsetId::Boxes
                || (input.thread.in_box && BOX_CHAT_TOOLS.contains(&tool.name.as_str())))
            && (input.devices_available || tool.toolset != ToolsetId::Devices)
            && (input.images_available || tool.toolset != ToolsetId::Images)
            && (input.machines_available || tool.toolset != ToolsetId::Machines)
            && (input.tailnet_available || tool.toolset != ToolsetId::Tailnet)
            && (input.secrets_available || tool.toolset != ToolsetId::Secrets)
            && knowledge_tool(tool)
    })
}
/// `dir` is `parent` or a directory inside it (lexically).
pub fn is_within_dir(dir: &str, parent: &str) -> bool {
    if dir.is_empty() || parent.is_empty() {
        return false;
    }
    let rel = relative(&resolve(&[parent]), &resolve(&[dir]));
    rel.is_empty() || (!rel.starts_with("..") && !is_absolute(&rel))
}

/// Whether a project-scope config in `dir` is one this thread's CLI loads: its project root, or a directory on the way from it down to the thread's
/// cwd (Codex loads each `.codex/config.toml` on that path; Claude, OpenCode and Grok search upward from the cwd).
fn loads_project_config_in(thread: &ManifestThread, dir: &str) -> bool {
    thread.project_paths.iter().any(|root| {
        // The project root or an ancestor (Codex's git root may be above it).
        is_within_dir(root, dir) || (is_within_dir(dir, root) && thread.cwd_paths.iter().any(|cwd| is_within_dir(cwd, dir)))
    })
}

/// The servers to deny in this thread: its agent's, in ITS account home (user scope) or its project's configs (project scope: the root's, and every
/// directory's down to its cwd): exactly the ones its CLI will load. Codex refuses a thread whose config names a server it does not have
/// (`mcp_servers.<absent>.enabled = false` → "invalid transport", probed on 0.159.0), so a name from another home is never sent. Sorted, unique.
fn deny_for(thread: &ManifestThread, servers: &[DaemonPointingServer]) -> Vec<String> {
    let mut names: IndexSet<&str> = IndexSet::new();
    for server in servers {
        if server.agent.as_str() != thread.agent_id.as_str() || server.name.is_empty() {
            continue;
        }
        if thread.deny_every_known {
            names.insert(&server.name);
            continue;
        }
        // A user server every home of the agent loads (Grok's inherited ~/.claude.json, `all_homes`) is denied in every home; any other only in
        // its own.
        let in_scope = if server.scope == DaemonPointingScope::Project {
            server.project_path.as_deref().is_some_and(|path| loads_project_config_in(thread, path))
        } else {
            server.all_homes == Some(true) || server.home == thread.home
        };
        // `loaded_by_homes` is display only: a Codex denial of a server its config does not load is harmless (the session sends a disabled stub for
        // it), so trust is never predicted here.
        if in_scope {
            names.insert(&server.name);
        }
    }
    let mut names: Vec<String> = names.into_iter().map(str::to_owned).collect();
    rt::sort::sort(&mut names);
    names
}
/// The manifest of one thread.
pub fn build_session_tools_manifest(input: &ManifestInput) -> SessionToolsManifest {
    let tools = advertised_chat_tools(input);
    let knowledge = input.knowledge.as_ref();
    let has = |name: &str| tools.iter().any(|tool| tool == name);
    let instructions = if knowledge.is_some_and(|knowledge| knowledge.worker) {
        KNOWLEDGE_WORKER_INSTRUCTIONS.to_string()
    } else {
        // The line names knowledge_search: only where it is advertised.
        let named = knowledge.filter(|knowledge| knowledge.enabled && has("knowledge_search"));
        compose_orquester_instructions(&OrquesterInstructionsInput {
            workflow_owned: input.thread.workflow_owned,
            // The boxes line names create_box: only where it is advertised.
            boxes: has("create_box"),
            // The devices line names list_devices: only where it is advertised.
            devices: has("list_devices"),
            // The images line names generate_image: only where it is advertised.
            images: has("generate_image"),
            // The machines line names list_machines: only while a machine is visible to agents.
            machines: has("list_machines"),
            // The secrets line names run_with_secrets: only while the plugin is on.
            secrets: has("run_with_secrets"),
            knowledge_collections: named.map(|knowledge| knowledge.visible_collection_names.clone()).unwrap_or_default(),
            knowledge_graphs: named.and_then(|knowledge| knowledge.graphs.clone()),
        })
    };
    SessionToolsManifest { tools, instructions, deny: deny_for(&input.thread, &input.daemon_pointing), ..SessionToolsManifest::default() }
}

#[cfg(test)]
#[path = "manifest_test.rs"]
mod manifest_test;
