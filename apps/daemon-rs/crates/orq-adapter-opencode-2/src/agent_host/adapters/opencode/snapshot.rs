//! Port of apps/daemon/src/agent-host/adapters/opencode/snapshot.ts
//!
//! Agent host: the OpenCode provider snapshot (spec §4.1, §4.6.1–§4.6.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeProvider.ts` (`flattenOpenCodeModels`,
//! `openCodeCapabilitiesForModel`, the auth inference and the command/skill mapping).
//!
//! **Models and auth come from the same call** (§4.1 "one call, not two"): `GET /provider` returns `{all, default, connected}`, login
//! state is `connected.length > 0` (there is no `opencode auth list`) and the slug is `"${provider.id}/${model.id}"`.
//!
//! Two reality corrections from the captures:
//! - **`model.variants` is an object whose values name the effort** the variant maps to, so the "Reasoning" select is built from real
//!   data, and `minimal` exists on newer models and is absent from T3's synthesised list (fixtures README observation 22).
//! - **The catalogue is enormous**: 4.3 MB for `/provider`, 242 KB `/command`, 230 KB `/skill`, which is why §3.2's "refresh on a slow
//!   interval, serialised, never per request" is a hard requirement. `GET /config` and `/config/providers` carry live credentials and
//!   are deliberately never read here.
use super::semver::{MINIMUM_OPENCODE_VERSION, too_old_message};
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClient;
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{
    OpenCodeAgentRow, OpenCodeCommandRow, OpenCodeSkillRow, ProviderListResponse,
};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::SessionCatalog;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderSnapshot, ProviderSnapshotStatus,
    SessionModelSwitch, SlashCommand, WorkspaceSnapshot,
};

/// Registry ids this adapter serves.
const OPENCODE_REF_IDS: &[&str] = &["opencode"];

/// §4.1 says OpenCode reports no context window; on 1.18.5 it reports both halves. Every main-agent `step-finish` carries that call's
/// `tokens.total` (fixtures README observation 23) and `GET /provider` carries `limit.context` per model, so the meter has a numerator
/// and a denominator. No plan-mode toggle.
///
/// - `approval_feedback_to_subagents`: a child session's permission is rejected with the user's own words (the reply's `message`), which
///   reach that child's model.
/// - `wakes_on_background_completion`: a background `task` call's answer wakes the parent: the server writes its reply, and the adapter
///   opens the woken turn (`claimReply`).
pub const OPENCODE_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(true),
    supports_session_fork: None,
    show_plan_mode_toggle: false,
    reports_context_window: true,
    compaction: ProviderCompaction::Native,
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: Some(true),
    wakes_on_background_completion: Some(true),
    background_shells_outlive_session: None,
    goals: None,
};

/// §4.6.3: the host features with no CLI equivalent on this surface.
///
/// `/compact` only. **`/effort` is CLIENT-ONLY** (§4.6.5(a)): the composer owns that row and gates it on the selected model actually
/// exposing a reasoning descriptor. Synthesising it here too would make a second `/effort` in the menu whose literal text is forwarded to
/// a CLI that does not implement it.
fn synthesised_commands() -> Vec<SlashCommand> {
    vec![SlashCommand { name: "compact".into(), description: Some("Compact this conversation's context".into()), input: None }]
}

/// What one server, or the CLI's catalogue commands, listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeInventory {
    pub providers: ProviderListResponse,
    pub agents: Vec<OpenCodeAgentRow>,
    pub commands: Vec<OpenCodeCommandRow>,
    pub skills: Vec<OpenCodeSkillRow>,
}

/// Four reads off one server, **concurrently**: over HTTP the server serialises its own database access, and serialising here instead
/// costs a whole extra round of latency on the one probe the user waits for. (The CLI path, `cli_inventory.rs`, really must be
/// sequential.)
///
/// Each call keeps its own deadline, and each degrades independently: a failed `/command` must not cost the model list.
pub async fn load_open_code_inventory(client: &OpenCodeClient) -> OpenCodeInventory {
    todo!()
}

/// The commands and skills ONE server loaded (`/command`, `/skill`, concurrently, each bounded): a thread's own catalog for the composer
/// (`AgentAdapter.sessionCatalog`), from a profile thread's keyed server, never the global one. `None` when neither read answered.
pub async fn load_open_code_catalog(client: &OpenCodeClient) -> Option<SessionCatalog> {
    todo!()
}

/// `GET /provider` → `"<providerID>/<modelID>" → limit.context`, the context meter's denominator (§7.6).
///
/// Keyed by the same `provider/model` slug a thread's `modelSelection.model` carries. A row with no positive `limit.context` is simply
/// absent: the meter must degrade to a bare count rather than draw a ring against a guess.
pub fn model_context_limits(providers: &ProviderListResponse) -> IndexMap<String, i64> {
    todo!()
}

/// [`unusable_snapshot`]'s input.
#[derive(Clone, Debug, Default)]
pub struct UnusableSnapshotInput<'a> {
    pub installed: bool,
    pub version: Option<&'a str>,
    pub checked_at: &'a str,
    /// By default, what is wrong with the version, or that the CLI is not installed.
    pub message: Option<String>,
    /// `Error` by default when it is installed, else `Unknown`.
    pub status: Option<ProviderSnapshotStatus>,
}

/// The snapshot for a CLI that is present but below the §4.1 minimum, or one that could not be probed at all. **Version gates refuse
/// rather than degrade** (§10): the required version is in the message.
pub fn unusable_snapshot(input: UnusableSnapshotInput<'_>) -> ProviderSnapshot {
    let UnusableSnapshotInput { installed, version, checked_at, message, status } = input;
    ProviderSnapshot {
        id: AgentAdapterId::Opencode,
        ref_ids: OPENCODE_REF_IDS.iter().map(|id| (*id).to_owned()).collect(),
        installed,
        version: version.map(str::to_owned),
        status: status.unwrap_or(if installed { ProviderSnapshotStatus::Error } else { ProviderSnapshotStatus::Unknown }),
        message: Some(message.unwrap_or_else(|| {
            if installed {
                too_old_message(version)
            } else {
                format!("OpenCode is not installed. Orquester requires v{MINIMUM_OPENCODE_VERSION} or newer.")
            }
        })),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: checked_at.to_owned(),
        models: vec![],
        slash_commands: synthesised_commands(),
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: OPENCODE_CAPABILITIES,
    }
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for OpenCode before any probe has run in this host process. Synchronous, no
/// I/O.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)`, seeded at construction before any
/// probe.*
///
/// **`models` is empty by construction.** OpenCode's catalog is `GET /provider` on a running `opencode serve`, entirely dependent on
/// which providers the user has connected: there is nothing honest to bundle. The window is closed by the correlated disk cache and the
/// forced boot probe; this seed exists so the provider is **present** in `GET /providers`, a row that says "not checked yet" rather than
/// a provider the client believes does not exist.
pub fn pending_snapshot(checked_at: &str) -> ProviderSnapshot {
    unusable_snapshot(UnusableSnapshotInput {
        installed: false,
        version: None,
        checked_at,
        message: Some(pending_status_message("OpenCode")),
        // Never `Error`: an unlooked-at provider must not raise the client's "sign in again" toast (`adapters/pending.rs`).
        status: Some(ProviderSnapshotStatus::Unknown),
    })
}

/// [`build_snapshot`]'s input.
#[derive(Clone, Debug)]
pub struct BuildSnapshotInput<'a> {
    pub version: &'a str,
    pub checked_at: &'a str,
    pub inventory: &'a OpenCodeInventory,
    /// `OpenCodeServerHandle.contextMaximums` of the server the inventory was read from: a model's real window, by slug.
    pub context_maximums: Option<&'a IndexMap<String, i64>>,
    /// Left out of the snapshot when absent or empty.
    pub workspace_snapshots: Option<Vec<WorkspaceSnapshot>>,
}

impl<'a> BuildSnapshotInput<'a> {
    /// `{ version, checkedAt, inventory }`.
    pub const fn new(version: &'a str, checked_at: &'a str, inventory: &'a OpenCodeInventory) -> Self {
        Self { version, checked_at, inventory, context_maximums: None, workspace_snapshots: None }
    }
}

/// The snapshot of a probed, usable CLI: `Ready` with at least one connected provider, else `Degraded`.
pub fn build_snapshot(input: BuildSnapshotInput<'_>) -> ProviderSnapshot {
    todo!()
}

/// §4.6.4: a probe that comes back **empty never blanks** a non-empty cached list. Applied to both arrays, for the machine snapshot and
/// every workspace overlay.
pub fn keep_non_empty<T: Clone>(next: &[T], previous: Option<&[T]>) -> Vec<T> {
    todo!()
}

/// At most 16 cwds are retained per provider, oldest evicted (§4.6.4).
pub const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The newest [`MAX_WORKSPACE_SNAPSHOTS`] overlays, oldest first; the others leave `snapshots`. The map's order is the age, so a caller
/// that refreshes a cwd removes its entry with `shift_remove` before it inserts the new one.
pub fn retain_workspace_snapshots(snapshots: &mut IndexMap<String, WorkspaceSnapshot>) -> Vec<WorkspaceSnapshot> {
    todo!()
}
