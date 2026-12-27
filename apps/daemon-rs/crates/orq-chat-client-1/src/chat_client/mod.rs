//! Port of apps/daemon/src/chat-client/index.ts
//!
//! Shared `DaemonApi` helpers for workflows and MCP, preserving the daemon route gates.
use fastify::Fastify;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_github_1::boxes::broker::broker::TokenBrokerSession;
use orq_boxes_temporary_1::boxes::temporary::tools::TemporaryBoxTools;
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_html_preview_1::gpt_image::tool_port::GptImageToolPort;
use orq_mcp_6::mcp::daemon_api::{
    ChatUploads, DesktopActionPort, InjectDaemonApi, InjectDaemonApiOptions, LivePath, MachineWakeToolPort, SecretRunsToolPort,
};
use orq_root_3::broadcaster::Broadcaster;
use std::rc::Rc;

pub use orq_agent_chat_2::agent_chat::activity_ladder::resolve_chat_activity;
pub use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
pub use orq_mcp_3::mcp::agents::{AgentView, find_agent, load_agents, resolve_model_selection, validate_account_id};
pub use orq_mcp_4::mcp::reads::{list_sessions, read_thread, send_command};
pub use orq_mcp_4::mcp::views::assistant_text_for_turn;
pub use orq_mcp_5::mcp::wait::{TurnBaseline, turn_baseline};
pub use orq_mcp_6::mcp::daemon_api::DaemonApi;

// The argument and result types of the functions above (object literals and inferred types in TS).
pub use orq_agent_chat_2::agent_chat::activity_ladder::{ChatActivityResolution, ChatActivityRung};
pub use orq_mcp_3::mcp::agents::{LoadAgentsOptions, ModelSelectionInput, ResolvedSelection};
pub use orq_mcp_4::mcp::reads::{SendCommandName, SendCommandOptions};

/// [`create_internal_daemon_api`]'s options.
#[derive(Clone)]
pub struct InternalDaemonApiOptions {
    /// Bind to the ALWAYS-ON unix-socket app (`auth_required: false`, mode `local`). Never the HTTP app: it is hot-reloadable (a daemon
    /// config change rebuilds it), so a reference to it goes stale, and it requires a bearer this client does not carry.
    pub app: Fastify,
    pub broadcaster: Rc<Broadcaster>,
    /// For attachment uploads and visual pages; `None` answers `HOST_UNAVAILABLE`, as the MCP does.
    pub agent_chat: Option<Rc<dyn ChatUploads>>,
    /// Getters for a long-lived client: `PUT /api/config/daemon` moves both in place.
    pub fs_root: LivePath,
    pub workspaces_dir: LivePath,
    /// The appdir: `show_image` reads the calling chat's attachments and the temp directories under it.
    pub base_dir: Option<String>,
    /// boxes: the temporary-box backend behind the box MCP tools' `DaemonApi` operations.
    pub boxes: Option<Rc<TemporaryBoxTools>>,
    /// boxes: which paths live in a box project, for the file reads (absent: all host).
    pub box_registry: Option<Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>>,
    /// boxes: every session, as the token broker reads them (`DaemonApi::boxes_of_chat`).
    pub box_sessions: Option<Rc<dyn Fn() -> Vec<TokenBrokerSession>>>,
    /// Devices: the device service behind the device MCP tools (`None` while the plugin is off).
    pub devices: Option<Rc<dyn Fn() -> Option<Rc<dyn DeviceToolsPort>>>>,
    /// GPT Image: the image service behind generate_image (it refuses while the plugin is off).
    pub gpt_image: Option<Rc<dyn Fn() -> Option<Rc<dyn GptImageToolPort>>>>,
    /// Desktops: the desktop manager behind desktop_action (abortable, unlike its route).
    pub desktops: Option<Rc<dyn Fn() -> Rc<dyn DesktopActionPort>>>,
    /// Machines: wake_machine's wake of an Ask-first machine after its card.
    pub machines: Option<Rc<dyn Fn() -> Option<Rc<dyn MachineWakeToolPort>>>>,
    /// Secrets: run_with_secrets' runs (`None` while the plugin is off).
    pub secret_runs: Option<Rc<dyn Fn() -> Option<Rc<dyn SecretRunsToolPort>>>>,
}

impl InternalDaemonApiOptions {
    /// TS's required fields; no agent chat, nothing optional. Set the rest with `..`.
    pub fn new(app: &Fastify, broadcaster: Rc<Broadcaster>, fs_root: impl Into<LivePath>, workspaces_dir: impl Into<LivePath>) -> Self {
        Self {
            app: app.clone(),
            broadcaster,
            agent_chat: None,
            fs_root: fs_root.into(),
            workspaces_dir: workspaces_dir.into(),
            base_dir: None,
            boxes: None,
            box_registry: None,
            box_sessions: None,
            devices: None,
            gpt_image: None,
            desktops: None,
            machines: None,
            secret_runs: None,
        }
    }
}

/// The daemon's own client of itself: an [`InjectDaemonApi`] that sends NO authorization header. It must be bound to the always-on
/// unix-socket app: the HTTP app is hot-reloadable and goes stale, and would answer every call 401 without a bearer anyway. The unix app
/// is built after the services, so the engine receives this late (`workflows.attach_api(api)`).
pub fn create_internal_daemon_api(opts: InternalDaemonApiOptions) -> Rc<InjectDaemonApi> {
    InjectDaemonApi::new(InjectDaemonApiOptions {
        app: opts.app,
        authorization: None,
        agent_chat: opts.agent_chat,
        broadcaster: opts.broadcaster,
        fs_root: opts.fs_root,
        workspaces_dir: opts.workspaces_dir,
        base_dir: opts.base_dir,
        boxes: opts.boxes,
        box_registry: opts.box_registry,
        box_sessions: opts.box_sessions,
        devices: opts.devices,
        gpt_image: opts.gpt_image,
        desktops: opts.desktops,
        machines: opts.machines,
        secret_runs: opts.secret_runs,
    })
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod mod_test;
