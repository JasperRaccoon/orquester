//! Port of packages/api/src/agent-tools.ts
//!
//! Agent tools: the in-chat Orquester tools' tiers, toolsets and grants (unified MCP design 2026-10-15 §6, §7.6).
//!
//! One catalog serves external MCP clients and in-chat agents. Every chat tool is advertised to every chat (a workflow-owned chat
//! gets no always-Admin tool, §5.4); there is no per-agent or per-chat switch. [`TOOLSETS`] only GROUP the tools (a label, and the
//! `orquester/toolset` `_meta` tag external clients see). Admin calls and project boundaries raise approval cards; the daemon
//! persists the grants a card makes in `agent-tools.json` (config's `parse_agent_tools_file`, `find_grant`).
//!
//! Routes (both transports, bearer on HTTP): [`agent_tools_routes`] and `agent_chat_routes::agent_tools(session_id)`. Bus: channel
//! [`AGENT_TOOLS_CHANNEL`], event [`AGENT_TOOLS_CHANGED_EVENT`].

use indexmap::IndexMap;
use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::{AgentAdapterId, RuntimeMode};
use orq_api_agent_chat_10::api_pkg::agent_chat::tool_approvals::{ApprovalFamily, ToolApprovalGrantScope};
use orq_config_1::config_pkg::agent_tools::AGENT_TOOL_GRANT_SCOPES;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

// Tiers and toolsets (§6, §9.1)

rt::string_enum! {
    /// A tool's tier for chat callers (external callers are full trust).
    pub enum ToolTier {
        /// Changes nothing.
        Read = "read",
        /// Changes Orquester state the user can see and undo, or stops work.
        Act = "act",
        /// Persistent, or runs code outside the agent's sandbox; always raises a card.
        Admin = "admin",
    }
}

rt::string_enum! {
    /// The groups chat tools are filed under (a label and the `orquester/toolset` tag; never a switch).
    pub enum ToolsetId {
        Core = "core",
        Reads = "reads",
        Notes = "notes",
        ChatExtras = "chat-extras",
        FilesGit = "files-git",
        WorkflowAuthoring = "workflow-authoring",
        AgentProfileEditing = "agent-profile-editing",
        Desktops = "desktops",
        SecretFiles = "secret-files",
        /// Temporary boxes for agent chats (Ephemeral AI VMs spec §13).
        Boxes = "boxes",
        /// Knowledge Graph plugin: the shared knowledge base.
        Knowledge = "knowledge",
        /// Device simulators plugin: iOS simulators and Android emulators (devices spec §9).
        Devices = "devices",
        /// GPT Image plugin: generate and edit images on a ChatGPT plan (GPT Image design 2026-11-10 §6).
        Images = "images",
        /// The owner's tailnet and paired machines (tailnet machines spec 2026-11-22 §4.1.8).
        Machines = "machines",
        /// Secrets management: commands run with the owner's saved secrets, which agents never read.
        Secrets = "secrets",
        /// Tailnet previews: share a dev-server port on the daemon host's tailnet (tailnet machines spec §4.7.4).
        Tailnet = "tailnet",
    }
}
/// Every [`ToolsetId`].
pub const TOOLSET_IDS: &[ToolsetId] = ToolsetId::ALL;

/// One tool of a toolset with its tier badge: the HIGHEST tier the tool reaches for a chat caller (`control_desktop` is Admin for
/// `open`/`launch_app` and Act otherwise → `admin`; `create_workflow` is Read with `dryRun` → `admin`). The catalog's own tiers
/// (daemon `mcp/catalog`) must agree (its wire catalog tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ToolsetToolSpec {
    pub name: &'static str,
    pub tier: ToolTier,
}

/// A group of chat tools: a label only, every toolset is on in every chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ToolsetSpec {
    pub id: ToolsetId,
    pub label: &'static str,
    pub tools: &'static [ToolsetToolSpec],
}

const fn read(name: &'static str) -> ToolsetToolSpec {
    ToolsetToolSpec { name, tier: ToolTier::Read }
}
const fn act(name: &'static str) -> ToolsetToolSpec {
    ToolsetToolSpec { name, tier: ToolTier::Act }
}
const fn admin(name: &'static str) -> ToolsetToolSpec {
    ToolsetToolSpec { name, tier: ToolTier::Admin }
}

/// Every toolset, with its tools in catalog order (spec §9.1), advertised to every chat (the `boxes` ones while boxes can be rented,
/// the `knowledge` ones while the Knowledge Graph plugin is on, the `devices` ones while a device platform is on, the `images` one
/// while GPT Image can make images, the `tailnet` ones while Tailscale on the daemon host can serve HTTPS).
pub static TOOLSETS: &[ToolsetSpec] = &[
    ToolsetSpec {
        id: ToolsetId::Core,
        label: "Chats & delegation",
        tools: &[
            read("list_projects"),
            read("list_agents"),
            read("list_sessions"),
            read("get_session"),
            read("read_transcript"),
            read("search_sessions"),
            act("create_session"),
            act("send_message"),
            read("wait_for_session"),
            act("control_session"),
            act("fork_session"),
            act("merge_back_session"),
            read("get_usage"),
            read("html_preview"),
            act("html_render"),
            act("show_image"),
            act("request_secret")
        ],
    },
    ToolsetSpec {
        id: ToolsetId::Reads,
        label: "Workflows, agent config & prompts (read)",
        tools: &[read("list_workflows"), read("get_workflow"), read("get_workflow_runs"), read("list_workflow_gates"), read("get_agent_profile"), read("list_saved_prompts")],
    },
    ToolsetSpec {
        id: ToolsetId::Notes,
        label: "Todos & saved-prompt editing",
        tools: &[read("list_todos"), act("update_todos"), admin("update_saved_prompts")],
    },
    ToolsetSpec {
        id: ToolsetId::ChatExtras,
        label: "More chat control",
        tools: &[
            act("update_session"),
            act("respond_to_request"),
            read("get_turn_diff"),
            read("read_tool_output"),
            read("list_conversations"),
            act("notify_user"),
            act("report_step_result")
        ],
    },
    ToolsetSpec {
        id: ToolsetId::FilesGit,
        label: "Files & git (read)",
        tools: &[read("read_file"), read("get_git_state")],
    },
    ToolsetSpec {
        id: ToolsetId::WorkflowAuthoring,
        label: "Workflow authoring (changes need your approval)",
        tools: &[
            read("list_workflow_block_types"),
            admin("create_workflow"),
            admin("update_workflow"),
            admin("delete_workflow"),
            read("preview_expression"),
            admin("run_workflow"),
            act("cancel_workflow_run"),
            act("decide_workflow_gate"),
            read("list_workflow_secrets"),
            admin("set_workflow_secret")
        ],
    },
    ToolsetSpec {
        id: ToolsetId::AgentProfileEditing,
        label: "Agent-config changes (need your approval)",
        tools: &[admin("edit_agent_profile")],
    },
    ToolsetSpec {
        id: ToolsetId::Desktops,
        label: "Desktops (opening needs your approval)",
        // `desktop_action` (desktop agents spec 2026-11-10 §2.5): Read for screenshots, waits and reading the clipboard.
        tools: &[read("get_desktops"), admin("control_desktop"), act("desktop_action")],
    },
    ToolsetSpec {
        id: ToolsetId::SecretFiles,
        label: "Secret files (pushing needs your approval)",
        tools: &[read("secret_files_status"), admin("push_secret_files")],
    },
    // boxes: advertised only while the Ephemeral AI VMs plugin can rent a box (`session_tools::manifest`);
    // the two lending tools also to a chat running in a box. `create_box` and `box_lend_accounts` are
    // Act: their cards are `spend` cards, raised in every permission mode.
    ToolsetSpec {
        id: ToolsetId::Boxes,
        label: "Temporary boxes (renting needs your approval)",
        tools: &[
            act("create_box"),
            read("list_boxes"),
            act("box_exec"),
            read("box_exec_output"),
            act("box_upload"),
            act("box_download"),
            act("box_forward_port"),
            act("destroy_box"),
            act("box_lend_accounts"),
            act("box_return_accounts")
        ],
    },
    // Knowledge Graph: advertised only while the plugin is on (`session_tools::manifest`); search,
    // get, insights, update, delete and merge only to a chat that sees a collection; the two worker
    // tools only to the plugin's own indexing sessions, which get nothing else. Saving, editing,
    // deleting and merging raise no card.
    ToolsetSpec {
        id: ToolsetId::Knowledge,
        label: "Knowledge base",
        tools: &[
            read("knowledge_search"),
            read("knowledge_get"),
            act("knowledge_save"),
            act("knowledge_update"),
            act("knowledge_delete"),
            act("knowledge_merge"),
            read("knowledge_collections"),
            read("knowledge_insights"),
            act("knowledge_worker_next_task"),
            act("knowledge_worker_submit")
        ],
    },
    // Devices: advertised only while the Device simulators plugin is on, agents may use devices and a
    // platform is enabled (`session_tools::manifest`). `open_device` raises a `spend` card only when
    // it must rent a Mac host the owner did not pre-approve; read-only `device_action` kinds are Read.
    ToolsetSpec {
        id: ToolsetId::Devices,
        label: "Devices",
        tools: &[read("list_devices"), act("open_device"), act("device_action"), act("device_install"), act("device_forward_port"), act("close_device")],
    },
    // GPT Image: advertised only while the plugin is on and a Codex account can make images
    // (`session_tools::manifest`). No card: it cannot cost money.
    ToolsetSpec {
        id: ToolsetId::Images,
        label: "Images",
        tools: &[act("generate_image")],
    },
    // Machines: advertised only while at least one of the owner's machines is visible to agents
    // (`session_tools::manifest`); Hidden machines never appear in it. `wake_machine` is Act: an
    // Ask-first machine raises a `spend` card (every permission mode), a Free-use one none.
    ToolsetSpec {
        id: ToolsetId::Machines,
        label: "Your machines",
        tools: &[read("list_machines"), act("wake_machine")],
    },
    // Secrets management: advertised only while the plugin is on (`session_tools::manifest`). A
    // command every named secret allows runs without a card; any other is an Admin card (never a grant).
    ToolsetSpec {
        id: ToolsetId::Secrets,
        label: "Secrets (commands you have not allowed need your approval)",
        tools: &[read("list_secrets"), admin("run_with_secrets"), read("get_secret_run"), act("cancel_secret_run")],
    },
    // Tailnet previews: advertised only while Tailscale on the daemon host can serve HTTPS
    // (`session_tools::manifest`). No card: only tailnet members reach a share, and it ends with the chat.
    ToolsetSpec {
        id: ToolsetId::Tailnet,
        label: "Tailnet previews",
        tools: &[act("share_preview"), act("unshare_preview")],
    },
];

// Grants (§7.6)

pub type GrantScope = ToolApprovalGrantScope;

rt::string_enum! {
    /// The families a grant can ever be made for.
    pub enum GrantFamily {
        Workflows = "workflows",
        Desktops = "desktops",
        SavedPrompts = "saved-prompts",
        CrossProject = "cross-project",
    }
}

/// Per card family, the grant scopes a `full-access` caller may be offered (spec §7.6): config's `AGENT_TOOL_GRANT_SCOPES`, typed. A
/// family absent here is never grantable. The per-call rules on top (full-access only, never for workflow-owned callers, never
/// across projects for Admin, never for workflow-referenced prompt edits) are [`grant_options_for`]'s (cards) and `find_grant`'s
/// (config, honouring).
pub static GRANT_TABLE: LazyLock<IndexMap<ApprovalFamily, Vec<GrantScope>>> = LazyLock::new(|| {
    let typed = |(family, scopes): &(&str, &[_])| {
        let scopes: &[orq_config_1::config_pkg::agent_tools::AgentToolGrantScope] = scopes;
        Some((ApprovalFamily::from_name(family)?, scopes.iter().filter_map(|scope| GrantScope::from_name(scope.as_str())).collect()))
    };
    AGENT_TOOL_GRANT_SCOPES.iter().filter_map(typed).collect()
});

/// What [`grant_options_for`] decides on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantOptionsInput {
    pub family: ApprovalFamily,
    /// The caller's permission mode when the card opens.
    pub caller_runtime_mode: RuntimeMode,
    pub workflow_owned: bool,
    /// Admin: the call reaches a project other than the caller's own (any member of a workflow's project union, a temp project in a
    /// workspace, a prompt or desktop of another project).
    pub cross_project: bool,
    /// A `workflows` card raised by editing a saved prompt a workflow references. TS's absent is `false`.
    pub workflow_referenced_prompt: bool,
}

/// The `grantOptions` a card offers (spec §7.6, MUST 8): empty unless every rule allows one.
pub fn grant_options_for(input: &GrantOptionsInput) -> Vec<GrantScope> {
    if input.caller_runtime_mode != RuntimeMode::FullAccess || input.workflow_owned {
        return Vec::new();
    }
    if input.workflow_referenced_prompt {
        return Vec::new();
    }
    if input.family != ApprovalFamily::CrossProject && input.cross_project {
        return Vec::new();
    }
    GRANT_TABLE.get(&input.family).cloned().unwrap_or_default()
}

/// A grant as the wire shows it (`agent-tools.json`'s record; spec §7.6 "Records").
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentToolGrant {
    pub id: String,
    /// A [`GrantFamily`]; a newer build's family reads as a plain string and is never honoured here.
    pub family: String,
    /// A [`GrantScope`], or a newer build's spelling.
    pub scope: String,
    /// The caller's project when the grant was made.
    pub project_path: String,
    /// Chat grants: the chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// `cross-project` grants: the one other-workspace project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_project_path: Option<String>,
    /// `workflows` chat grants: the workflows created or approved in that chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_ids: Option<Vec<String>>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

// Settings and the chat's Tools chip: wire

/// `GET /api/agent-tools`: Settings › Agent tools. Older daemons also sent `revision`, `enabled` and `toolsets` (the removed toolset
/// switches); clients ignore them.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentToolsResponse {
    /// Every grant, newest first.
    pub grants: Vec<AgentToolGrant>,
}

/// `GET agent_chat_routes::agent_tools(session_id)`: the chat's Tools chip (older daemons also sent toolset fields; ignored).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAgentToolsResponse {
    pub thread_id: String,
    pub agent: AgentAdapterId,
    /// Workflow-owned chats get no Admin tools and no cards (spec §5.4).
    pub workflow_owned: bool,
    /// This chat's grants and its project's project grants.
    pub grants: Vec<AgentToolGrant>,
}

/// `DELETE /api/agent-tools/grants?threadId=` (Revoke all, or all of one chat) → this.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RevokeAgentToolGrantsResponse {
    pub revoked: i64,
}

rt::string_enum! {
    /// The routes' own refusals (besides `INVALID_ARGUMENT`, `THREAD_NOT_FOUND`).
    pub enum AgentToolsErrorCode {
        GrantNotFound = "GRANT_NOT_FOUND",
        /// 403: a grant revocation from an agent or external principal; only a person changes these.
        PermissionDenied = "PERMISSION_DENIED",
        /// 503: `agent-tools.json` is unreadable or corrupt and could not be moved aside; the store is read-only for this run.
        AgentToolsUnavailable = "AGENT_TOOLS_UNAVAILABLE",
    }
}

/// TS `agentToolsRoutes`: the daemon-owned agent-tools routes (both transports).
pub mod agent_tools_routes {
    /// `GET` → `AgentToolsResponse`.
    pub const SETTINGS: &str = "/api/agent-tools";
    /// `DELETE` (optional `?threadId=`) → `RevokeAgentToolGrantsResponse`.
    pub const GRANTS: &str = "/api/agent-tools/grants";
    /// `DELETE` one grant → 204; 404 `GRANT_NOT_FOUND`.
    pub fn grant(grant_id: &str) -> String {
        format!("{GRANTS}/{}", rt::uri::encode_uri_component(grant_id))
    }
}

/// The `/events` channel agent-tools changes are broadcast on.
pub const AGENT_TOOLS_CHANNEL: &str = "agent-tools";
pub const AGENT_TOOLS_CHANGED_EVENT: &str = "agentTools.changed";

/// `agentTools.changed`: coarse; the client re-reads. `thread_id` when only one chat's grants changed (its Tools chip re-reads);
/// absent for a project-grant change or a revoke-all. (Older daemons also sent a `revision`.)
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentToolsChangedPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[cfg(test)]
#[path = "agent_tools_test.rs"]
mod agent_tools_test;
