//! Port of apps/daemon/src/agent-host/adapters/grok/probe.ts
//!
//! Grok adapter: the provider snapshot probe (spec §4.1, §4.6.2, §4.6.4). Ported from T3 Code (MIT):
//! `apps/server/src/provider/Layers/GrokProvider.ts` and `apps/server/src/provider/Drivers/GrokSkills.ts`.
//!
//! Three steps, **none of which authenticate and none of which open a real session** (§4.1, §6.3):
//!
//! 1. `grok --version` (4 s): the only step whose failure is fatal.
//! 2. `grok models` (10 s): its text carries BOTH the model list and the login sentence, and it exits 0 either way, so the text is the only
//!    signal. A failure here is not fatal; it yields `auth: unknown`.
//! 3. an **`initialize`-only ACP probe** (8 s) that deliberately sends no `authenticate` and no `session/new`, so it cannot open a browser
//!    login or boot the workspace's MCP servers. Its failure is a **warning**, never an error: Grok is still usable, only the model metadata
//!    is thinner.
//!
//! Skills come from `grok inspect --json`, which beats a filesystem scan because it honours Grok's own ignore lists and reaches plugin skills
//! three levels deep under `installed-plugins/`.
use super::acp::connection::AcpClientInfo;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::InitializeResponse;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderAuth, ProviderModel, ProviderSnapshotStatus, Skill, SlashCommand};
use rt::{Env, Result};
use std::rc::Rc;
use std::sync::LazyLock;

/// Provider commands the host removes from the catalog (§4.6.2).
const FILTERED_SLASH_COMMANDS: [&str; 2] = [
    // Permission mode is a host chip; a provider-side change desynchronises it, and `/always-approve off` is additionally a no-op on this CLI.
    "always-approve",
    // Its ACP handler completes in 15 ms with no output at all, so the user would type it and see nothing happen.
    "context",
];

/// Synthesised by the host on every provider that can serve it (§4.6.3).
pub static COMPACT_SLASH_COMMAND: LazyLock<SlashCommand> = LazyLock::new(|| SlashCommand {
    name: "compact".to_owned(),
    description: Some("Summarize the conversation and reduce context usage".to_owned()),
    input: None,
});

/// The bundled fallback catalog for the §3.2 pending snapshot, so a never-probed Grok row is still launchable: the catalogue the newest
/// captured CLI advertised in its `initialize` (grok 1.0.34 on 2026-09-25, fixtures 15-23; `pending_test.rs` holds the two equal), default
/// included. An older CLI knew only `grok-4.6` (then the default) and `grok-4.5`; a chat launched on this seed there asks for `grok-4.7`,
/// which the CLI refuses: the session warns once and remembers the refusal, and the CLI keeps its own default. The first probe replaces this
/// list wholesale.
pub static FALLBACK_GROK_MODELS: LazyLock<Vec<ProviderModel>> = LazyLock::new(|| {
    let model = |slug: &str, name: &str, is_default: Option<bool>| ProviderModel { slug: slug.to_owned(), name: name.to_owned(), is_default, ..Default::default() };
    vec![
        model("grok-4.7", "Grok 4.7", Some(true)),
        model("grok-4.7-build-fast", "Grok 4.7 Fast", None),
        model("grok-4.6", "Grok 4.6", None),
        model("grok-4.5", "Grok 4.5", None),
    ]
});

/// Which catalogues a run could not read (§4.5: "typed probe errors so a failure never caches an empty catalogue"). A caller MUST keep its
/// previous non-empty list for every entry named here: one timed-out `grok inspect --json` otherwise blanks the Settings card and the
/// composer skill menu until a later refresh happens to succeed (R4 #5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeUnavailable {
    pub models: bool,
    pub skills: bool,
    pub slash_commands: bool,
}

/// [`probe_grok`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeResult {
    pub installed: bool,
    pub version: Option<String>,
    pub status: ProviderSnapshotStatus,
    pub message: Option<String>,
    pub auth: ProviderAuth,
    pub models: Vec<ProviderModel>,
    pub slash_commands: Vec<SlashCommand>,
    pub skills: Vec<Skill>,
    pub unavailable: ProbeUnavailable,
}

/// [`probe_grok`]'s input.
#[derive(Clone)]
pub struct ProbeDeps {
    /// Absolute path of the resolved `grok` binary, or `None` when not installed.
    pub command: Option<String>,
    pub env: Env,
    pub cwd: String,
    pub client_info: AcpClientInfo,
    pub home_dirs: Vec<String>,
    /// Only its `warn` is called.
    pub logger: Option<Rc<dyn AdapterLogger>>,
}

/// `_meta.modelState` → the model catalog, with its effort descriptor.
pub fn models_from_initialize(initialize: &InitializeResponse) -> Vec<ProviderModel> {
    todo!()
}

/// `grok inspect --json`'s skills; `None` when the report cannot be read. Skips a row with no `name` or no `source.path`: without a filesystem
/// path a skill has no source badge and nothing to open. `userInvocable: false` rows are **kept but marked disabled**, so a picker filtering
/// on `enabled` hides them while other surfaces can still see that they exist.
pub fn parse_grok_inspect_skills(stdout: &str) -> Option<Vec<Skill>> {
    todo!()
}

/// The probe. `Err` only for what Node's `spawn` throws at; every failure of the CLI is in the answer.
pub async fn probe_grok(deps: ProbeDeps) -> Result<ProbeResult> {
    todo!()
}

/// Per-cwd when a cwd is given: only SKILLS are re-scoped for Grok (§4.6.4). `None` means **the catalogue could not be read**, which is a
/// different thing from "this directory has no skills"; the caller keeps whatever it had. `Err` as [`probe_grok`]'s.
pub async fn probe_skills(command: &str, env: &Env, cwd: &str) -> Result<Option<Vec<Skill>>> {
    todo!()
}
