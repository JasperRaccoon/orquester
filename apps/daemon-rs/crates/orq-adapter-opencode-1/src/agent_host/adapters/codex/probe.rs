//! Port of apps/daemon/src/agent-host/adapters/codex/probe.ts
//!
//! Codex adapter: the provider snapshot probe (spec §4.1, §4.5 Codex "Probe", §4.6.2, §4.6.3).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexProvider.ts:325-487, 674-687`.
//!
//! One short-lived `codex app-server` serves models, auth, skills and usage. **Probes never authenticate and never open a real
//! session** (§4.1): the whole sequence is `initialize` and read-only reads; `10-…` in the fixtures proves it costs no tokens and
//! starts no turn.
//!
//! `account/rateLimits/read` is an *enrichment*: a timeout or a failure degrades to "no usage this probe" rather than costing the
//! account and the model list.
use super::capabilities::{CODEX_ADAPTER_CAPABILITIES, CODEX_REF_IDS};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::CodexProtocol;
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexPeer;
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, ProviderAuth, ProviderAuthStatus, ProviderSnapshot, ProviderSnapshotStatus, Skill, SlashCommand,
};
use rt::Result;
use serde_json::Value;
use std::rc::Rc;
use std::sync::LazyLock;

/// Codex advertises exactly **two** slash commands and has no custom-prompt catalogue: `~/.codex/prompts/*.md` is never enumerated by
/// any RPC, and `command.list` has no Codex equivalent (§4.6.2).
///
/// `/compact` is the host-synthesised entry of §4.6.3 (compaction is a host route), `/feedback` is Codex's own. `/effort` is NOT here:
/// it is client-only.
///
/// *T3: `apps/server/src/provider/Layers/CodexProvider.ts:680-687`: the whole Codex command catalog is these two hard-coded rows.*
pub static CODEX_SLASH_COMMANDS: LazyLock<Vec<SlashCommand>> = LazyLock::new(|| {
    [("compact", "Summarise the conversation to free context"), ("feedback", "Send feedback about Codex to OpenAI")]
        .map(|(name, description)| SlashCommand { name: name.into(), description: Some(description.into()), input: None })
        .into()
});

/// The menu's empty state: Orquester treats Codex's missing command catalog as a **known gap** and says so, rather than letting an
/// empty list read as a failed probe (§4.6.2 "differs"). Carried on the snapshot as `command_catalog_note`, which the composer renders.
const CODEX_COMMAND_CATALOG_NOTE: &str = "Codex reports no commands";

/// The oldest `codex` this adapter speaks to. Below it the session is refused with the required version in the message rather than
/// started and allowed to fail on the first unrecognised frame (§3.2, §10).
///
/// The bindings are generated from 0.154.0, and `thread/turns/list` / `thread/revert` (the only rollback path that works on a paginated
/// thread) were added after T3's pin, so anything that predates them cannot roll back.
pub const MINIMUM_CODEX_VERSION: &str = "0.154.0";

/// What [`probe_codex`] reads from.
#[derive(Clone)]
pub struct CodexProbeInput {
    pub peer: Rc<CodexPeer>,
    /// The `initialize` response, already obtained by the handshake.
    pub initialize: CodexProtocol::InitializeResponse,
    /// Scopes the per-cwd skills overlay (§4.6.4).
    pub cwd: Option<String>,
    pub now_iso: String,
    /// `(message, detail)`; the detail is the failed read's error message.
    pub on_warning: Option<Rc<dyn Fn(&str, Option<&Value>)>>,
}

/// Parse the version out of `initialize`'s `userAgent`, the ONLY source (§4.5).
pub fn codex_version_from_user_agent(user_agent: &str) -> Option<String> {
    todo!()
}

/// Compare two dotted versions: whether `version` is at least `minimum`. An unreadable version is **unsupported** wherever a window
/// exists (§10 "a CLI whose version cannot be read is treated as unsupported").
pub fn meets_minimum_version(version: Option<&str>, minimum: &str) -> bool {
    todo!()
}

/// Run the whole probe against an already-handshaken peer.
///
/// Every read is individually bounded and individually recoverable: a failed one shrinks the snapshot, it never fails it (§3.1
/// "Provider snapshots refresh on a slow interval"). It fails only on rate limits it cannot turn into windows.
pub async fn probe_codex(input: CodexProbeInput) -> Result<ProviderSnapshot> {
    todo!()
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for Codex before any probe has run in this host process. No I/O.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)`, seeded at construction before any
/// probe.*
///
/// **`models` is empty, and that is not a gap in this layer.** Codex's catalog exists only behind `model/list` on a running
/// `codex app-server`; there is no manifest to bundle, and a made-up slug would name a model the installed CLI may not serve. What
/// closes Codex's window is the correlated disk cache and the forced boot probe. The command catalog is static, so it is seeded.
pub fn pending_codex_snapshot(now_iso: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        // Never `Error`: an unlooked-at provider must not raise the client's "sign in again" toast (`adapters/pending.rs`).
        status: ProviderSnapshotStatus::Unknown,
        message: Some(pending_status_message("Codex")),
        slash_commands: CODEX_SLASH_COMMANDS.clone(),
        command_catalog_note: Some(CODEX_COMMAND_CATALOG_NOTE.into()),
        ..uninstalled_codex_snapshot(now_iso, None)
    }
}

/// The snapshot for a host where `codex` is not on PATH at all.
pub fn uninstalled_codex_snapshot(now_iso: &str, message: Option<&str>) -> ProviderSnapshot {
    ProviderSnapshot {
        id: AgentAdapterId::Codex,
        ref_ids: CODEX_REF_IDS.iter().map(|id| (*id).to_owned()).collect(),
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Error,
        message: message.map(str::to_owned),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: now_iso.to_owned(),
        models: vec![],
        slash_commands: vec![],
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: CODEX_ADAPTER_CAPABILITIES,
    }
}

/// A `skills/list` answer as [`Skill`]s, deduplicated by name: the entry for `cwd` when there is one (else every entry). Shared by the
/// probe and a profile session's own catalog.
pub fn skills_from_list(response: &CodexProtocol::v2::SkillsListResponse, cwd: Option<&str>) -> Vec<Skill> {
    todo!()
}
