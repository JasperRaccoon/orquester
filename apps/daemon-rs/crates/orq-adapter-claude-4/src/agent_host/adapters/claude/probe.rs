//! Port of apps/daemon/src/agent-host/adapters/claude/probe.ts
//!
//! Claude adapter: the capability probe and the provider snapshot (spec §4.1, §4.5 "Probe", §4.6.2, §3.2 "snapshots refresh on a slow
//! interval").
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeProvider.ts:172-401` (the never-yielding prompt generator, the probe
//! options and the command dedupe).
//!
//! **The probe never authenticates and never opens a real session.** The prompt never yields, so the CLI finishes its local initialisation IPC
//! and never starts an API request; the adapter then reads `initialization_result()` and aborts the child. Usage has its own deadline so a
//! slow optional call cannot discard the initialisation that already succeeded.
use super::deps::{ClaudeQueryFactory, ClaudeSpawnFn};
use claude_sdk::{OnStderr, Prompt, Query, QueryParams};
use indexmap::IndexMap;
use indexmap::map::Entry;
use orq_adapter_claude_1::agent_host::adapters::claude::skills::{DiscoverClaudeSkillsInput, discover_claude_skills};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::{ClaudeScopedLimitNames, UsageResponseToLimitsInput, usage_response_to_limits};
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{BuildClaudeProbeOptionsInput, build_claude_probe_options};
use orq_adapter_claude_2::agent_host::adapters::claude::models::{
    FALLBACK_CLAUDE_MODELS, MINIMUM_CLAUDE_CLI_VERSION, meets_minimum_claude_version, parse_claude_version, to_provider_models,
};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, SpawnProviderChildOptions};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AdapterGoalCommand, AdapterGoalSupport, AgentAdapterId, GoalAction, ProviderAuth, ProviderAuthStatus, ProviderCompaction,
    ProviderSnapshot, ProviderSnapshotStatus, ProviderVersionAdvisory, ProviderVersionAdvisoryStatus, SessionModelSwitch, SlashCommand,
    SlashCommandInput, WorkspaceSnapshot,
};
use rt::abort::AbortController;
use rt::json::{self, Value};
use rt::{Env, Error, Result, str16};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// Bedrock initialises far slower than first-party auth (T3's 25 s budget).
const CLAUDE_PROBE_TIMEOUT_MS: i64 = 25_000;
/// The usage call took 8.9 s in the capture, even with the behaviour scan on.
const CLAUDE_USAGE_PROBE_TIMEOUT_MS: i64 = 20_000;
/// `binaryPath\0configDir\0cwd` for this long (§4.5).
pub const CLAUDE_PROBE_CACHE_MS: i64 = 5 * 60_000;

/// The registry ids this one adapter serves (§4.1 `refIds`).
pub const CLAUDE_REF_IDS: [&str; 1] = ["claude"];

/// §4.1. Claude switches model in session and compacts with a slash command.
///
/// - `supports_background_tasks`: `query.background_tasks(tool_use_id?)`, "the control-request equivalent of pressing Ctrl+B in the terminal"
///   (SDK 0.3.278 `sdk.d.ts`).
/// - `supports_task_stop`: `query.stop_task(task_id)`, the `stop_task` control: one task (a workflow run, a subagent, a shell) stopped while
///   the rest keep running.
/// - `approval_feedback_to_subagents`: a subagent's approval is denied with the user's own words (`can_use_tool`'s deny `message`), so a
///   message over it reaches the Task tool's agent.
/// - `wakes_on_background_completion`: a background agent or shell that ends while no turn runs wakes the parent: the CLI streams its reply and
///   the adapter opens a synthetic turn for it.
/// - `goals`: the CLI parses `/goal` itself, so it is forwarded verbatim. Its goal is a Stop hook that re-runs only at a turn end: "continue"
///   nudges an idle goal on, and "clear" is `/goal clear`. There is no pause, and the CLI never starts a turn on its own (goals §4.5, §6.1.7).
pub const CLAUDE_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(true),
    supports_session_fork: None,
    show_plan_mode_toggle: true,
    reports_context_window: true,
    compaction: ProviderCompaction::SlashCommand { command: Cow::Borrowed("/compact") },
    supports_background_tasks: Some(true),
    supports_task_stop: Some(true),
    approval_feedback_to_subagents: Some(true),
    wakes_on_background_completion: Some(true),
    background_shells_outlive_session: None,
    goals: Some(AdapterGoalSupport {
        command: AdapterGoalCommand::Provider,
        actions: Cow::Borrowed(&[GoalAction::Continue, GoalAction::Clear]),
        continues_across_turns: false,
    }),
    origin: rt::Origin::new(),
};

/// What [`probe_claude_capabilities`] read from the CLI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeProbeResult {
    pub email: Option<String>,
    pub organization: Option<String>,
    pub subscription_type: Option<String>,
    pub api_provider: Option<String>,
    pub slash_commands: Vec<SlashCommand>,
    /// The SDK's `ModelInfo[]`, for `to_provider_models`.
    pub models: Value,
    /// The usage response, for `usage_response_to_limits`; `None` when the call failed or gave nothing.
    pub usage: Option<Value>,
}

/// A string, trimmed, that is not empty.
fn non_empty(value: Option<&Value>) -> Option<String> {
    json::non_empty(value?.as_str().map(str16::trim)).map(str::to_owned)
}

/// Case-insensitive dedupe, first wins, with a missing description or hint filled in from the loser.
fn dedupe_slash_commands(commands: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut by_name: IndexMap<String, SlashCommand> = IndexMap::new();
    for command in commands {
        let name = str16::trim(&command.name);
        if name.is_empty() {
            continue;
        }
        match by_name.entry(name.to_lowercase()) {
            Entry::Vacant(entry) => {
                entry.insert(SlashCommand { name: name.to_owned(), ..command.clone() });
            }
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                existing.description = existing.description.take().or_else(|| command.description.clone());
                existing.input = existing.input.take().or_else(|| command.input.clone());
            }
        }
    }
    by_name.into_values().collect()
}

/// The initialisation's `commands` (`None` when it has none) as the `/` menu's rows, deduped without regard to case. An entry with no name is
/// left out; anything that is not an array gives none.
pub fn parse_initialization_commands(commands: Option<&Value>) -> Vec<SlashCommand> {
    let mut parsed = Vec::new();
    for entry in commands.and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = non_empty(entry.get("name")) else { continue };
        parsed.push(SlashCommand {
            name,
            description: non_empty(entry.get("description")),
            input: non_empty(entry.get("argumentHint")).map(|hint| SlashCommandInput { hint, origin: rt::Origin::new() }),
            origin: rt::Origin::new(),
        });
    }
    dedupe_slash_commands(&parsed)
}

/// §4.6.3: `/compact` is a host route with no CLI equivalent on this surface, so it is synthesised for every provider that can serve it. It is
/// deduped behind the CLI's own rows, so a CLI that ever advertises its own `/compact` wins.
pub fn with_synthesised_commands(commands: &[SlashCommand]) -> Vec<SlashCommand> {
    let mut all = commands.to_vec();
    all.push(SlashCommand {
        name: "compact".into(),
        description: Some("Compact this conversation's context.".into()),
        input: Some(SlashCommandInput { hint: "[instructions]".into(), origin: rt::Origin::new() }),
        origin: rt::Origin::new(),
    });
    dedupe_slash_commands(&all)
}

/// [`probe_claude_capabilities`]'s argument.
#[derive(Clone)]
pub struct ProbeClaudeCapabilitiesInput {
    /// `deps.query`.
    pub query: ClaudeQueryFactory,
    pub executable_path: String,
    pub env: Env,
    pub cwd: Option<String>,
    pub on_stderr: Option<OnStderr>,
}

/// Open a never-yielding query and read everything the CLI can answer locally. `None` when the probe itself failed. The child is aborted and
/// the query closed before this resolves.
pub async fn probe_claude_capabilities(input: ProbeClaudeCapabilitiesInput) -> Option<ClaudeProbeResult> {
    let abort = AbortController::new();
    let options = build_claude_probe_options(BuildClaudeProbeOptionsInput {
        executable_path: input.executable_path,
        env: input.env,
        cwd: input.cwd,
        abort_controller: abort.clone(),
        stderr: input.on_stderr,
    });
    // A prompt that never yields: this is what stops any prompt reaching the API.
    let session = (input.query)(QueryParams { prompt: Prompt::never(), options });
    let result = match &session {
        Ok(session) => read_capabilities(&**session, &abort).await.ok(),
        Err(_) => None,
    };
    if !abort.signal().aborted() {
        abort.abort();
    }
    // The abort above is what ends the child; a close that races it is fine.
    if let Ok(session) = session {
        session.close();
    }
    result
}

async fn read_capabilities(q: &dyn Query, abort: &AbortController) -> Result<ClaudeProbeResult> {
    let expired = abort.clone();
    let deadline =
        DeadlineOptions::new("claude/probe/initializationResult", CLAUDE_PROBE_TIMEOUT_MS).on_timeout(move || expired.abort());
    let init = with_deadline(q.initialization_result(), deadline).await?;
    if init.is_null() {
        return Err(Error::type_error("Cannot read properties of undefined (reading 'account')"));
    }
    let account = |key: &str| non_empty(json::get(&init, &["account", key]));

    // `initialization_result()` already carries the model list; `supported_models()` is the fallback for a CLI that does not put it there.
    let models = match init.get("models") {
        Some(Value::Array(models)) if !models.is_empty() => Value::Array(models.clone()),
        _ => with_deadline(q.supported_models(), DeadlineOptions::new("claude/probe/supportedModels", AGENT_HOST_DEADLINES.probe_ms))
            .await
            .unwrap_or_else(|_| Value::Array(vec![])),
    };

    // `skip_behaviors` skips the scan of local transcripts that dominated the 8.9 s the capture measured; the plan rate limits are all this
    // needs.
    let usage = with_deadline(q.usage_experimental(true), DeadlineOptions::new("claude/probe/usage", CLAUDE_USAGE_PROBE_TIMEOUT_MS)).await;

    Ok(ClaudeProbeResult {
        email: account("email"),
        organization: account("organization"),
        subscription_type: account("subscriptionType"),
        api_provider: account("apiProvider"),
        slash_commands: parse_initialization_commands(init.get("commands")),
        models,
        usage: usage.ok().filter(|usage| !usage.is_null()),
    })
}

/// [`probe_claude_version`]'s argument.
#[derive(Clone)]
pub struct ProbeClaudeVersionInput {
    /// `deps.spawn`.
    pub spawn: ClaudeSpawnFn,
    pub executable_path: String,
    pub env: Env,
    pub cwd: String,
}

/// `claude --version`, through the same explicit-env spawn every child uses. `None` when it fails, times out or prints no version; `Err` only
/// for what `spawn` itself throws.
pub async fn probe_claude_version(input: ProbeClaudeVersionInput) -> Result<Option<String>> {
    let child = (input.spawn)(SpawnProviderChildOptions {
        command: input.executable_path,
        args: vec!["--version".into()],
        env: input.env,
        cwd: input.cwd,
        kill_grace_ms: None,
    })?;
    let out = Rc::new(RefCell::new(String::new()));
    let printed = out.clone();
    child.stdout.on_text(move |chunk| printed.borrow_mut().push_str(chunk));
    let exited = child.exited.clone();
    let deadline = DeadlineOptions::new("claude/probe/version", AGENT_HOST_DEADLINES.probe_ms).on_timeout(move || child.kill().detach());
    let Ok(ChildExitReason::Exit { code: 0 }) = with_deadline(async move { Ok(exited.await) }, deadline).await else {
        return Ok(None);
    };
    Ok(parse_claude_version(&out.borrow()))
}

/// [`build_claude_snapshot`]'s argument.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildClaudeSnapshotInput {
    pub checked_at: String,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub probe: Option<ClaudeProbeResult>,
    pub cwd: Option<String>,
    pub config_dir: Option<String>,
    /// Workspace overlays already collected for other cwds (§4.6.4).
    pub workspace_snapshots: Option<Vec<WorkspaceSnapshot>>,
}

/// What [`build_claude_snapshot`] builds.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltClaudeSnapshot {
    pub snapshot: ProviderSnapshot,
    pub scoped_limit_names: ClaudeScopedLimitNames,
}

fn ref_ids() -> Vec<String> {
    CLAUDE_REF_IDS.map(str::to_owned).to_vec()
}

/// §7.7: **`unknown` is not `unauthenticated`.**
///
/// T3's Claude driver emits `auth: {status: "unknown"}` on *every* failure and ambiguity path (disabled, version probe failed, timed out,
/// capabilities missing, no credentials found, still pending) and `"authenticated"` only when the initialization result positively yields
/// credentials (`ClaudeProvider.ts:452,478,496,520,552,582-587,617,632`). `unauthenticated` is reserved for drivers that can *prove* it from a
/// credential file or an explicit not-logged-in answer: Codex's `account/read` with `requiresOpenaiAuth` (`CodexProvider.ts:553`) and Grok's
/// `models` output saying it is logged out (`GrokProvider.ts:491`).
///
/// The Claude SDK's init result is NOT such a proof. `claude` initialises fine under an API-key/Bedrock environment, and under a first-party
/// login whose account block the CLI simply does not return; reading that silence as a verdict is what made the client toast "claude needs
/// signing in again" at a host whose managed accounts were all valid. `agent-chat/provider-auth-overlay.ts` repairs the same claim arriving
/// from an older host; the probe does not manufacture it.
fn build_claude_auth(probe: Option<&ClaudeProbeResult>) -> ProviderAuth {
    let Some(probe) = probe else {
        return ProviderAuth::new(ProviderAuthStatus::Unknown);
    };
    if probe.email.is_none() && probe.subscription_type.is_none() {
        // Ambiguous, never a verdict: the init succeeded but told us nothing about the account.
        return ProviderAuth { r#type: probe.api_provider.clone(), ..ProviderAuth::new(ProviderAuthStatus::Unknown) };
    }
    ProviderAuth {
        status: ProviderAuthStatus::Authenticated,
        r#type: probe.api_provider.clone(),
        label: probe.subscription_type.clone(),
        email: probe.email.clone(),
        origin: rt::Origin::new(),
    }
}

/// Assemble the §4.1 snapshot from one probe. `Err`: a usage response on which `usage_response_to_limits` throws.
pub fn build_claude_snapshot(input: BuildClaudeSnapshotInput) -> Result<BuiltClaudeSnapshot> {
    let BuildClaudeSnapshotInput { checked_at, binary_path, version, probe, workspace_snapshots, .. } = input;
    let installed = binary_path.is_some();
    let version_ok = meets_minimum_claude_version(version.as_deref());
    let usage = match probe.as_ref().and_then(|probe| probe.usage.as_ref()) {
        Some(response) => Some(usage_response_to_limits(UsageResponseToLimitsInput { response: Some(response), checked_at: &checked_at })?),
        None => None,
    };

    let mut models = probe.as_ref().map(|probe| to_provider_models(&probe.models)).unwrap_or_default();
    if models.is_empty() {
        models = FALLBACK_CLAUDE_MODELS.clone();
    }
    let (status, message) = if !installed {
        (ProviderSnapshotStatus::Error, Some("The claude CLI is not installed. Install it from Settings → Agents.".to_owned()))
    } else if !version_ok {
        let version = version.as_deref().unwrap_or("(unknown)");
        let message = format!("Claude CLI {version} is below the {MINIMUM_CLAUDE_CLI_VERSION} Orquester chat requires.");
        (ProviderSnapshotStatus::Degraded, Some(message))
    } else if probe.is_none() {
        let message = "Could not read the Claude CLI's capabilities. Chat will still try to start a session.";
        (ProviderSnapshotStatus::Degraded, Some(message.to_owned()))
    } else {
        (ProviderSnapshotStatus::Ready, None)
    };
    let (usage_limits, scoped_limit_names) = match usage {
        Some(usage) => (Some(usage.limits), usage.names),
        None => (None, ClaudeScopedLimitNames::default()),
    };

    let snapshot = ProviderSnapshot {
        id: AgentAdapterId::Claude,
        ref_ids: ref_ids(),
        installed,
        version: version.clone(),
        status,
        message: message.clone(),
        auth: build_claude_auth(probe.as_ref()),
        checked_at: checked_at.clone(),
        models,
        slash_commands: with_synthesised_commands(probe.as_ref().map_or(&[], |probe| &probe.slash_commands)),
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: workspace_snapshots.filter(|snapshots| !snapshots.is_empty()),
        usage_limits,
        version_advisory: Some(ProviderVersionAdvisory {
            status: match &version {
                None => ProviderVersionAdvisoryStatus::Unknown,
                Some(_) if version_ok => ProviderVersionAdvisoryStatus::Current,
                Some(_) => ProviderVersionAdvisoryStatus::BehindLatest,
            },
            current_version: version,
            latest_version: None,
            update_command: Some("npm install -g @anthropic-ai/claude-code".into()),
            can_update: true,
            checked_at: Some(checked_at),
            message: message.filter(|_| !version_ok),
            origin: rt::Origin::new(),
        }),
        capabilities: CLAUDE_CAPABILITIES,
        origin: rt::Origin::new(),
    };
    Ok(BuiltClaudeSnapshot { snapshot, scoped_limit_names })
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for Claude before any probe has run in this host process. Synchronous, no I/O.
///
/// *T3: `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640` (`makePendingClaudeProvider`): `installed: false`, no version,
/// `auth: {status: "unknown"}`, the "has not been checked in this session yet" message, and the full bundled model catalog so the provider is
/// launchable from the first millisecond.*
///
/// `status` is `Unknown` rather than T3's `"warning"` (no such member here), and deliberately **not** `Error`, which would make the client
/// raise the "sign in again" toast for a provider nobody has looked at yet.
pub fn pending_claude_snapshot(checked_at: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        id: AgentAdapterId::Claude,
        ref_ids: ref_ids(),
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Unknown,
        message: Some(pending_status_message("Claude")),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: checked_at.to_owned(),
        // The bundled catalog, exactly as T3 seeds `BUNDLED_CLAUDE_MODEL_CATALOG`: a pending snapshot with no model is still unlaunchable.
        models: FALLBACK_CLAUDE_MODELS.clone(),
        // `/compact` is a host route with no CLI equivalent (§4.6.3), so it exists whether or not the CLI has been asked anything.
        slash_commands: with_synthesised_commands(&[]),
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: CLAUDE_CAPABILITIES,
        origin: rt::Origin::new(),
    }
}

/// [`build_claude_workspace_snapshot`]'s argument.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildClaudeWorkspaceSnapshotInput {
    pub cwd: String,
    pub config_dir: String,
    /// The `CLAUDE_CODE_PLUGIN_CACHE_DIR` the CLI sees, when set.
    pub plugin_cache_dir: Option<String>,
    pub checked_at: String,
    /// The machine-level command list this overlay carries forward.
    pub slash_commands: Option<Vec<SlashCommand>>,
}

/// The per-cwd overlay of §4.6.4. Only **skills** are re-scoped for Claude: its command list is machine-level, already merged by the CLI.
///
/// The machine list is nevertheless **copied into the overlay**, exactly as T3's `ClaudeDriver.snapshotForCwd` returns
/// `{...machineSnapshot, skills}` and as the Codex and Grok adapters do here. The client resolves the catalog as
/// `workspaceSnapshot?.slashCommands ?? provider?.slashCommands`, and `??` does not fall back on an **empty array**: an overlay that hard-coded
/// `[]` left a Claude tab with no provider commands at all from its first turn onward, `/compact` included.
pub async fn build_claude_workspace_snapshot(input: BuildClaudeWorkspaceSnapshotInput) -> WorkspaceSnapshot {
    let skills = discover_claude_skills(DiscoverClaudeSkillsInput {
        config_dir: input.config_dir,
        cwd: Some(input.cwd.clone()),
        plugin_cache_dir: input.plugin_cache_dir,
        plugin_dirs: None,
    })
    .await;
    WorkspaceSnapshot { cwd: input.cwd, checked_at: input.checked_at, slash_commands: input.slash_commands.unwrap_or_default(), skills, origin: rt::Origin::new() }
}

/// At most 16 cwds are retained per provider, oldest evicted (§4.6.4).
pub const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

fn keep_non_empty<T: Clone>(next: Vec<T>, previous: &[T]) -> Vec<T> {
    if next.is_empty() { previous.to_vec() } else { next }
}

/// `existing` with `next` last in place of its cwd's row, the oldest past [`MAX_WORKSPACE_SNAPSHOTS`] evicted. A probe that comes back empty
/// never blanks a non-empty cached list, `slash_commands` and `skills` each on their own.
pub fn merge_workspace_snapshot(existing: &[WorkspaceSnapshot], next: WorkspaceSnapshot) -> Vec<WorkspaceSnapshot> {
    let merged = match existing.iter().find(|entry| entry.cwd == next.cwd) {
        None => next,
        // A probe that comes back empty never blanks a non-empty cached list, and the rule is applied **per array**, independently for
        // `slash_commands` and `skills`, so a transient failure on one cannot discard the other.
        Some(previous) => WorkspaceSnapshot {
            slash_commands: keep_non_empty(next.slash_commands, &previous.slash_commands),
            skills: keep_non_empty(next.skills, &previous.skills),
            cwd: next.cwd,
            checked_at: next.checked_at,
            origin: next.origin,
        },
    };
    let mut all: Vec<_> = existing.iter().filter(|entry| entry.cwd != merged.cwd).cloned().collect();
    all.push(merged);
    all.split_off(all.len().saturating_sub(MAX_WORKSPACE_SNAPSHOTS))
}
