//! Port of apps/daemon/src/agent-host/adapters/grok/probe.ts
//!
//! Grok adapter: the provider snapshot probe. Ported from T3 Code (MIT):
//! `apps/server/src/provider/Layers/GrokProvider.ts` and `apps/server/src/provider/Drivers/GrokSkills.ts`.
//!
//! Three steps, **none of which authenticate and none of which open a real session**:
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
use super::acp::connection::{AcpClientInfo, AcpConnection, AcpConnectionOptions, AcpHandshakeInput};
use super::launch::{
    GROK_EFFORT_OPTION_ID, GROK_EXTRA_ENV, GrokAutoCompactRange, VALIDATED_GROK_VERSION, grok_auto_compact_range, parse_grok_version,
};
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::InitializeResponse;
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::model_state_of;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr, strip_ansi};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ModelCapabilities, ProviderAuth, ProviderAuthStatus, ProviderModel, ProviderModelAutoCompact, ProviderOptionChoice, ProviderOptionDescriptor,
    ProviderSnapshotStatus, SelectProviderOptionDescriptor, Skill, SkillScope, SlashCommand, SlashCommandInput,
};
use rt::stream::Readable;
use rt::time::set_timeout;
use rt::{Env, Result, intl, json, num, sort, str16};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// Provider commands the host removes from the catalog.
pub const FILTERED_SLASH_COMMANDS: [&str; 2] = [
    // Permission mode is a host chip; a provider-side change desynchronises it, and `/always-approve off` is additionally a no-op on this CLI.
    "always-approve",
    // Its ACP handler completes in 15 ms with no output at all, so the user would type it and see nothing happen.
    "context",
];

/// Synthesised by the host on every provider that can serve it.
pub static COMPACT_SLASH_COMMAND: LazyLock<SlashCommand> = LazyLock::new(|| SlashCommand {
    name: "compact".to_owned(),
    description: Some("Summarize the conversation and reduce context usage".to_owned()),
    input: None,
    origin: rt::Origin::new(),
});

/// The bundled fallback catalog for the pending snapshot, so a never-probed Grok row is still launchable: the catalogue the newest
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

/// Which catalogues a run could not read ("typed probe errors so a failure never caches an empty catalogue"). A caller MUST keep its
/// previous non-empty list for every entry named here: one timed-out `grok inspect --json` otherwise blanks the Settings card and the
/// composer skill menu until a later refresh happens to succeed.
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
    /// Only its `warn` is called.
    pub logger: Option<Rc<dyn AdapterLogger>>,
}

struct CommandOutput {
    code: Option<i64>,
    stdout: String,
    stderr: String,
    timed_out: bool,
    failed: bool,
}

impl CommandOutput {
    /// The command ran to a zero exit in time.
    fn clean(&self) -> bool {
        !self.failed && !self.timed_out && self.code == Some(0)
    }
}

/// A stream's text. A chunk that arrives once `cap` UTF-16 units are kept is dropped.
fn collect(stream: &Readable, cap: usize) -> Rc<RefCell<String>> {
    let kept: Rc<RefCell<String>> = Rc::default();
    let (into, length) = (kept.clone(), Cell::new(0));
    stream.set_encoding_utf8().on_data(move |chunk| {
        if length.get() < cap {
            let text = rt::stream::text(chunk);
            length.set(length.get() + str16::len(&text));
            into.borrow_mut().push_str(&text);
        }
    });
    kept
}

/// Run a short-lived child and collect its output under a deadline.
async fn run_command(command: &str, args: &[&str], env: &Env, cwd: &str, timeout_ms: i64) -> Result<CommandOutput> {
    let child = spawn_provider_child(SpawnProviderChildOptions {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: env.clone(),
        cwd: cwd.to_owned(),
        kill_grace_ms: None,
    })?;
    let stdout = collect(&child.stdout, 1_000_000);
    let stderr = collect(&child.stderr, 100_000);

    let timed_out = Rc::new(Cell::new(false));
    let (expired, killed) = (timed_out.clone(), child.clone());
    let timer = set_timeout(timeout_ms, move || {
        expired.set(true);
        killed.kill().detach();
    });
    let reason = child.exited.clone().await;
    timer.clear();

    Ok(CommandOutput {
        code: reason.code(),
        stdout: stdout.take(),
        stderr: stderr.take(),
        timed_out: timed_out.get(),
        failed: matches!(reason, ChildExitReason::SpawnError { .. }),
    })
}

// `grok models`

/// What `grok models` printed.
#[derive(Default)]
struct GrokModelsOutput {
    /// `None` when the CLI printed neither login line, which must NOT read as "not logged in": the command exits 0 regardless.
    authenticated: Option<bool>,
    models: Vec<ProviderModel>,
}

/// CLI output observed during fixture recording (README observation 35; an older CLI whose default was `grok-4.6`):
///
/// ```text
/// You are logged in with grok.com.
///
/// Default model: grok-4.6
///
/// Available models:
///   * grok-4.6 (default)
///   - grok-4.5
/// ```
fn parse_grok_models_output(output: &str) -> GrokModelsOutput {
    let authenticated = if rt::re!(r"you are logged in", "i").test(output) {
        Some(true)
    } else {
        rt::re!(r"not authenticated|not logged in", "i").test(output).then_some(false)
    };

    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    for line in rt::re!(r"\r?\n").split(output) {
        // Whitespace after the bullet is required, so a `--flag` in help text is not read as a model slug.
        let Some(found) = rt::re!(r"^\s*[*-]\s+(\S+)(.*)$").exec(line) else { continue };
        let slug = str16::trim(found.str(1));
        if slug.is_empty() || models.contains_key(slug) {
            continue;
        }
        let model = ProviderModel {
            slug: slug.to_owned(),
            name: display_name_from_slug(slug),
            // `(default)` is matched in the trailing remainder only, never inside the slug.
            is_default: rt::re!(r"\(default\)", "i").test(found.str(2)).then_some(true),
            ..Default::default()
        };
        models.insert(slug.to_owned(), model);
    }
    GrokModelsOutput { authenticated, models: models.into_values().collect() }
}

fn display_name_from_slug(slug: &str) -> String {
    slug.split(['-', '_']).map(|part| if part.to_lowercase() == "grok" { "Grok" } else { part }).collect::<Vec<_>>().join(" ")
}

// `initialize._meta`

/// `typeof record[key] === "string" ? record[key].trim() : ""`.
fn trimmed<'a>(record: &'a Map<String, Value>, key: &str) -> &'a str {
    record.get(key).and_then(Value::as_str).map_or("", str16::trim)
}

fn non_blank(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// `_meta.modelState` → the model catalog, with its effort descriptor.
pub fn models_from_initialize(initialize: &InitializeResponse) -> Vec<ProviderModel> {
    let Some(state) = json::record(model_state_of(initialize.meta.as_ref())) else { return Vec::new() };
    let Some(available) = state.get("availableModels").and_then(Value::as_array) else { return Vec::new() };
    let current_model_id = state.get("currentModelId").and_then(Value::as_str);

    let mut models: IndexMap<String, ProviderModel> = IndexMap::new();
    for model in available.iter().filter_map(Value::as_object) {
        let slug = trimmed(model, "modelId");
        if slug.is_empty() || models.contains_key(slug) {
            continue;
        }
        let meta = json::record(model.get("_meta"));
        // `_meta.totalContextTokens`, the window the meter divides by (`context_window_from_model_state`).
        let context = meta.and_then(|meta| meta.get("totalContextTokens")?.as_f64()).filter(|context| context.is_finite() && *context > 0.0);
        let context_window = context.map(num::round_i64);
        let row = ProviderModel {
            slug: slug.to_owned(),
            name: non_blank(trimmed(model, "name")).unwrap_or_else(|| slug.to_owned()),
            is_default: (Some(slug) == current_model_id).then_some(true),
            context_window,
            auto_compact: context_window.map(|window| {
                let GrokAutoCompactRange { max_tokens, default_tokens } = grok_auto_compact_range(window);
                ProviderModelAutoCompact { key: slug.to_owned(), max_tokens: Some(max_tokens), default_tokens: Some(default_tokens), origin: rt::Origin::new() }
            }),
            capabilities: meta.and_then(effort_descriptors).map(|descriptor| ModelCapabilities { option_descriptors: Some(vec![descriptor]), origin: rt::Origin::new() }),
            ..Default::default()
        };
        models.insert(slug.to_owned(), row);
    }
    models.into_values().collect()
}

/// `_meta.reasoningEfforts[]` → the `reasoningEffort` select descriptor. Both `default` and `isDefault` spellings are accepted; 1.0.34 uses
/// `default`.
fn effort_descriptors(meta: &Map<String, Value>) -> Option<ProviderOptionDescriptor> {
    const TRUE: Option<&Value> = Some(&Value::Bool(true));
    if meta.get("supportsReasoningEffort") == Some(&Value::Bool(false)) {
        return None;
    }
    let mut options: Vec<ProviderOptionChoice> = Vec::new();
    for effort in meta.get("reasoningEfforts")?.as_array()?.iter().filter_map(Value::as_object) {
        let value = trimmed(effort, "value");
        let id = if value.is_empty() { trimmed(effort, "id") } else { value };
        if id.is_empty() || options.iter().any(|option| option.id == id) {
            continue;
        }
        options.push(ProviderOptionChoice {
            id: id.to_owned(),
            label: non_blank(trimmed(effort, "label")).unwrap_or_else(|| id.to_owned()),
            description: non_blank(trimmed(effort, "description")),
            is_default: (effort.get("default") == TRUE || effort.get("isDefault") == TRUE).then_some(true),
            origin: rt::Origin::new(),
        });
    }
    if options.is_empty() {
        return None;
    }
    let current = trimmed(meta, "reasoningEffort");
    let current_value = options.iter().any(|option| option.id == current).then(|| current.to_owned());
    let (id, label) = (GROK_EFFORT_OPTION_ID.to_owned(), "Reasoning".to_owned());
    Some(SelectProviderOptionDescriptor { id, label, options, current_value, ..Default::default() }.into())
}

/// `_meta.availableCommands` → the machine-level catalog, filtered.
fn slash_commands_from_initialize(initialize: &InitializeResponse) -> Vec<SlashCommand> {
    let entries = json::record(initialize.meta.as_ref()).and_then(|meta| meta.get("availableCommands")?.as_array());
    let mut by_name = IndexMap::from([(COMPACT_SLASH_COMMAND.name.clone(), COMPACT_SLASH_COMMAND.clone())]);
    for command in entries.into_iter().flatten().filter_map(Value::as_object) {
        let name = trimmed(command, "name");
        if name.is_empty() || FILTERED_SLASH_COMMANDS.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let hint = command.get("input").and_then(|input| json::get_str(input, &["hint"]));
        let entry = SlashCommand {
            name: name.to_owned(),
            description: non_blank(trimmed(command, "description")),
            input: hint.map(|hint| SlashCommandInput { hint: hint.to_owned(), origin: rt::Origin::new() }),
            origin: rt::Origin::new(),
        };
        by_name.insert(name.to_owned(), entry);
    }
    by_name.into_values().collect()
}

// `grok inspect --json`

/// `grok inspect --json`'s skills; `None` when the report cannot be read. Skips a row with no `name` or no `source.path`: without a filesystem
/// path a skill has no source badge and nothing to open. `userInvocable: false` rows are **kept but marked disabled**, so a picker filtering
/// on `enabled` hides them while other surfaces can still see that they exist.
pub fn parse_grok_inspect_skills(stdout: &str) -> Option<Vec<Skill>> {
    let parsed = json::parse(stdout).ok()?;
    let entries = json::get_array(&parsed, &["skills"])?;
    let mut by_name: IndexMap<String, Skill> = IndexMap::new();
    for record in entries.iter().filter_map(Value::as_object) {
        let name = trimmed(record, "name");
        let source = json::record(record.get("source"));
        let path = source.map_or("", |source| trimmed(source, "path"));
        if name.is_empty() || path.is_empty() {
            continue;
        }
        let hidden = record.get("userInvocable") == Some(&Value::Bool(false));
        let skill = Skill {
            name: name.to_owned(),
            path: path.to_owned(),
            // A MISSING `userInvocable` means enabled. `compatibilityStatus` is Grok's own vendor-compat verdict and disables the row too.
            enabled: !hidden && record.get("compatibilityStatus").and_then(Value::as_str) != Some("disabled"),
            user_invocable: hidden.then_some(false),
            scope: source.and_then(|source| json::non_empty(Some(trimmed(source, "type")))).map(SkillScope::from),
            description: non_blank(trimmed(record, "description")),
            origin: rt::Origin::ordered(&["name", "path", "enabled", "userInvocable", "scope", "description"]),
            ..Default::default()
        };
        by_name.insert(name.to_owned(), skill);
    }
    let mut skills: Vec<Skill> = by_name.into_values().collect();
    sort::sort_by(&mut skills, |left, right| intl::locale_compare(&left.name, &right.name));
    Some(skills)
}

// The probe

/// The probe. `Err` only for what Node's `spawn` throws at; every failure of the CLI is in the answer.
pub async fn probe_grok(deps: ProbeDeps) -> Result<ProbeResult> {
    let not_installed = ProbeResult {
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Error,
        message: Some("Grok CLI (`grok`) is not installed or not on PATH.".to_owned()),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        models: Vec::new(),
        slash_commands: vec![COMPACT_SLASH_COMMAND.clone()],
        skills: Vec::new(),
        // A binary that is genuinely absent has no catalogue to keep; that is a fact about the host, not a failed read.
        unavailable: ProbeUnavailable::default(),
    };
    let Some(command) = &deps.command else { return Ok(not_installed) };

    let mut env = deps.env.clone();
    env.extend(GROK_EXTRA_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));

    // 1. version: the one fatal step.
    let version_out = run_command(command, &["--version"], &env, &deps.cwd, AGENT_HOST_DEADLINES.probe_ms).await?;
    if version_out.failed {
        return Ok(not_installed);
    }
    // A failed read: keep whatever the card already showed.
    let all_unavailable = ProbeUnavailable { models: true, skills: true, slash_commands: true };
    if version_out.timed_out {
        return Ok(ProbeResult {
            installed: true,
            message: Some("Grok CLI is installed but timed out while running `grok --version`.".to_owned()),
            unavailable: all_unavailable,
            ..not_installed
        });
    }
    let version = parse_grok_version(&format!("{}\n{}", version_out.stdout, version_out.stderr));
    if version_out.code != Some(0) {
        return Ok(ProbeResult {
            installed: true,
            version,
            message: Some("Grok CLI is installed but failed to run.".to_owned()),
            unavailable: all_unavailable,
            ..not_installed
        });
    }

    // 2. models + login state. Only a CLEAN exit is parsed: a failed invocation prints help or error text that must not be read as model slugs or
    //    as a login verdict.
    let models_out = run_command(command, &["models"], &env, &deps.cwd, AGENT_HOST_DEADLINES.auth_probe_ms).await?;
    let cli = if models_out.clean() { parse_grok_models_output(&models_out.stdout) } else { GrokModelsOutput::default() };

    // 3. the initialize-only ACP probe.
    let mut acp_models = Vec::new();
    let mut acp_commands = None;
    match probe_initialize(command, &env, &deps).await {
        Ok(initialize) => {
            acp_models = models_from_initialize(&initialize);
            acp_commands = Some(slash_commands_from_initialize(&initialize));
        }
        Err(error) => {
            if let Some(logger) = &deps.logger {
                logger.warn("grok: ACP initialize probe failed", Some(json!({ "error": error.message() }).into()));
            }
        }
    }
    let acp_failed = acp_commands.is_none();

    let probed_skills = probe_skills(command, &env, &deps.cwd, deps.logger.as_deref()).await?;

    let auth = match cli.authenticated {
        Some(true) => ProviderAuth {
            r#type: Some("cached_token".to_owned()),
            label: Some("Grok account".to_owned()),
            ..ProviderAuth::new(ProviderAuthStatus::Authenticated)
        },
        Some(false) => ProviderAuth::new(ProviderAuthStatus::Unauthenticated),
        None => ProviderAuth::new(ProviderAuthStatus::Unknown),
    };

    let models = if acp_models.is_empty() { cli.models } else { acp_models };
    let unavailable = ProbeUnavailable { models: models.is_empty(), skills: probed_skills.is_none(), slash_commands: acp_commands.is_none() };

    let (status, message) = if cli.authenticated == Some(false) {
        (ProviderSnapshotStatus::Error, Some("Grok CLI is installed but not logged in. Run `grok login`.".to_owned()))
    } else if acp_failed {
        // A failed metadata probe degrades the model picker; it does not make chats fail.
        let message = "Grok CLI is installed but ACP initialize failed. Model options may be incomplete.";
        (ProviderSnapshotStatus::Degraded, Some(message.to_owned()))
    } else {
        let other = version.as_deref().filter(|version| *version != VALIDATED_GROK_VERSION);
        let message =
            other.map(|version| format!("Grok {version} differs from the version this adapter was validated against ({VALIDATED_GROK_VERSION})."));
        (ProviderSnapshotStatus::Ready, message)
    };

    Ok(ProbeResult {
        installed: true,
        version,
        status,
        message,
        auth,
        models,
        slash_commands: acp_commands.unwrap_or_else(|| vec![COMPACT_SLASH_COMMAND.clone()]),
        skills: probed_skills.unwrap_or_default(),
        unavailable,
    })
}

async fn probe_initialize(command: &str, env: &Env, deps: &ProbeDeps) -> Result<InitializeResponse> {
    // No runtime mode: the probe inherits whatever the CLI config says and never expresses a permission posture of its own.
    let args = vec!["agent".to_owned(), "stdio".to_owned()];
    let logger = deps.logger.clone();
    let connection = AcpConnection::spawn(AcpConnectionOptions {
        handshake_timeout_ms: Some(8_000),
        on_warning: Some(Rc::new(move |message, detail| {
            if let Some(logger) = &logger {
                logger.warn(message, detail.cloned().map(Into::into));
            }
        })),
        ..AcpConnectionOptions::new(command, args, env.clone(), deps.cwd.clone(), deps.client_info.clone())
    })?;
    // `skip_authenticate` is the whole point: the probe must never be able to open a browser login.
    let initialize = connection.handshake(AcpHandshakeInput { skip_authenticate: true, ..Default::default() }).await;
    connection.stop().await;
    initialize
}

/// Per-cwd when a cwd is given: only SKILLS are re-scoped for Grok. `None` means **the catalogue could not be read**, which is a
/// different thing from "this directory has no skills"; the caller keeps whatever it had, and why is logged here. `Err` as [`probe_grok`]'s.
pub async fn probe_skills(command: &str, env: &Env, cwd: &str, logger: Option<&dyn AdapterLogger>) -> Result<Option<Vec<Skill>>> {
    let output = run_command(command, &["inspect", "--json"], env, cwd, AGENT_HOST_DEADLINES.probe_ms).await?;
    let skills = if output.clean() { parse_grok_inspect_skills(&output.stdout) } else { None };
    if let (None, Some(logger)) = (&skills, logger) {
        let how = if output.failed {
            "could not be started".to_owned()
        } else if output.timed_out {
            "timed out".to_owned()
        } else {
            grok_inspect_exit(output.code)
        };
        logger.warn(SKILLS_UNREADABLE_MESSAGE, Some(json!({ "error": grok_inspect_failure("", &how, &output.stderr) }).into()));
    }
    Ok(skills)
}

/// The log line of a skill list that could not be read; its detail says why.
pub const SKILLS_UNREADABLE_MESSAGE: &str = "grok: could not list the skills";

/// How a `grok inspect --json` that gave nothing to read ended.
pub(super) fn grok_inspect_exit(code: Option<i64>) -> String {
    match code {
        Some(0) => "printed no report that reads".to_owned(),
        Some(code) => format!("exited with code {code}"),
        None => "was stopped by a signal".to_owned(),
    }
}

/// Why a `grok inspect --json` gave nothing to read: how it ended, with the last lines of its stderr, redacted. `place`: " in the box", or
/// nothing for this machine.
pub(super) fn grok_inspect_failure(place: &str, how: &str, stderr: &str) -> String {
    let stderr = redact_stderr(&strip_ansi(stderr), RedactOptions::default());
    let lines: Vec<&str> = str16::trim(&stderr).split('\n').collect();
    let tail = lines[lines.len().saturating_sub(3)..].join("\n");
    let tail = if tail.is_empty() { tail } else { format!(": {tail}") };
    format!("grok inspect --json{place} {how}{tail}")
}

#[cfg(test)]
#[path = "probe_test.rs"]
mod probe_test;
