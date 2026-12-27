//! Port of apps/daemon/src/agent-host/adapters/grok/launch.ts
//!
//! Grok adapter: launch configuration (spec §3.2, §4.4, §4.5 Grok, §10). Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/GrokAcpSupport.ts`.
//!
//! Everything that decides *how the child is started*: argv per runtime mode, the extra environment, the minimum-version gate, the model /
//! reasoning-effort payload for `session/set_model`, and the one piece of on-disk configuration the host owns.
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeMode};
use rt::fs::{MkdirOptions, WriteFileOptions};
use rt::{fs, json, num, path, str16};
use std::cmp::Ordering;

/// Argv per runtime mode. **The flag position moves**: `--permission-mode` is a *global* option and must precede the `agent` subcommand,
/// while `--always-approve` is an option *of* `agent` and must follow it. It is `grok agent stdio`, never `grok --acp`.
///
/// **Reality check** (fixtures `09*.ndjson`, observation 6): measured against a file write with `support_permission = true`, `default` asks,
/// `auto` does not, `agent --always-approve` does not, and `acceptEdits` **still asks**: the flag is a no-op for the ACP edit gate. The argv
/// is what the CLI documents and a later release may honour; the *behaviour* the mode promises is delivered by [`auto_approves_edits`],
/// which makes the adapter answer edit approvals itself.
pub fn grok_spawn_args(mode: RuntimeMode) -> &'static [&'static str] {
    match mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Other(_) => &["--permission-mode", "default", "agent", "stdio"],
        RuntimeMode::AutoAcceptEdits => &["--permission-mode", "acceptEdits", "agent", "stdio"],
        RuntimeMode::Auto => &["--permission-mode", "auto", "agent", "stdio"],
        // `--always-approve` belongs to `agent`, so it goes AFTER it.
        RuntimeMode::FullAccess => &["agent", "--always-approve", "stdio"],
    }
}

/// True where the adapter must answer an edit-flavoured approval itself, because the CLI flag that should have done it is a no-op (see
/// [`grok_spawn_args`]). `full-access` is covered here too as belt and braces: a mode the user selected must not depend on
/// `--always-approve` holding.
pub fn auto_approves_edits(mode: RuntimeMode) -> bool {
    matches!(mode, RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto | RuntimeMode::FullAccess)
}

/// True where EVERY approval is answered by the adapter without a card (§4.3).
pub fn auto_approves_everything(mode: RuntimeMode) -> bool {
    mode == RuntimeMode::FullAccess
}

/// True where the user was promised approval cards the CLI must raise: the modes whose argv lets it ask. Under `auto` and `full-access` the
/// CLI resolves its own interactions by design (observation 6), so a self-resolved interaction there is what was asked for, not the missing
/// `support_permission` it signals under a supervised mode (observation 5).
pub fn expects_approval_cards(mode: RuntimeMode) -> bool {
    matches!(mode, RuntimeMode::ApprovalRequired | RuntimeMode::AutoAcceptEdits)
}

/// Extra environment for the child, on top of `support/env.rs`'s base.
///
/// - `GROK_OAUTH2_REFERRER` is T3's marker.
/// - `GROK_ASK_USER_QUESTION=1` turns on the `ask_user_question` tool. It is off by default and **in every capture without this variable the
///   model never called the tool** (observation 16), so the §7.5 question card would never appear on Grok. Opt-in per spawn, not a setting.
/// - `GROK_HOME` is NOT set here: `support/env.rs` binds the managed account home, and strips `XAI_API_KEY`, so a thread can never silently
///   bill an identity the user did not select (§3.1).
pub const GROK_EXTRA_ENV: [(&str, &str); 2] = [("GROK_OAUTH2_REFERRER", "orquester"), ("GROK_ASK_USER_QUESTION", "1")];

/// Where the CLI compacts, as a percentage of the model's window (Settings → Agent chat). Measured on 1.0.77: the variable is honoured, while
/// `[session] auto_compact_threshold_percent` in a `GROK_CONFIG_PATH` overlay is dropped like every other table the overlay does not keep.
pub const GROK_AUTO_COMPACT_ENV: &str = "GROK_AUTO_COMPACT_THRESHOLD_PERCENT";
/// The CLI's own threshold (its config reference).
const GROK_DEFAULT_AUTO_COMPACT_PERCENT: i64 = 85;
/// Kept short of the whole window, so there is room left for the compaction itself.
const GROK_MAX_AUTO_COMPACT_PERCENT: i64 = 95;

/// `tokens` of a `context_window` as the CLI's whole percentage.
pub fn grok_auto_compact_percent(tokens: i64, context_window: i64) -> i64 {
    let percent = num::round(tokens as f64 * 100.0 / context_window as f64);
    num::min(GROK_MAX_AUTO_COMPACT_PERCENT as f64, num::max(1.0, percent)) as i64
}

/// [`grok_auto_compact_range`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrokAutoCompactRange {
    pub max_tokens: i64,
    pub default_tokens: i64,
}

/// What Settings offers for a model of this window.
pub fn grok_auto_compact_range(context_window: i64) -> GrokAutoCompactRange {
    let share = |percent: i64| (context_window as f64 * percent as f64 / 100.0).floor() as i64;
    GrokAutoCompactRange { max_tokens: share(GROK_MAX_AUTO_COMPACT_PERCENT), default_tokens: share(GROK_DEFAULT_AUTO_COMPACT_PERCENT) }
}

/// The lowest CLI this adapter will start a session against (§3.2, §10). A CLI below it is **refused with the required version in the
/// message** rather than started and allowed to fail on the first unrecognised frame. 1.0.3 is the oldest build seen speaking this protocol.
const MINIMUM_GROK_VERSION: &str = "1.0.3";
/// The version the fixtures, and therefore the normaliser, were built against.
pub const VALIDATED_GROK_VERSION: &str = "1.0.34";

/// `grok 1.0.34 (3736acbc8658) [stable]` → `1.0.34`.
pub fn parse_grok_version(output: &str) -> Option<String> {
    Some(rt::re!(r"(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)").exec(output)?.str(1).to_owned())
}

/// Numeric-segment compare; a non-numeric suffix is ignored.
fn compare_versions(a: &str, b: &str) -> Ordering {
    let parts = |version: &str| -> Vec<f64> { rt::re!(r"[.+-]").split(version).into_iter().map(|part| num::parse_int(part, 10)).collect() };
    let (left, right) = (parts(a), parts(b));
    let at = |parts: &[f64], index: usize| parts.get(index).copied().filter(|part| part.is_finite()).unwrap_or(0.0);
    (0..left.len().max(right.len())).map(|index| at(&left, index).total_cmp(&at(&right, index))).find(|order| order.is_ne()).unwrap_or(Ordering::Equal)
}

/// Whether a session may start against this CLI. An unreadable version passes: it is read from the handshake itself, so `None` means the
/// handshake told us nothing, a protocol surprise rather than an old binary.
pub fn meets_minimum_grok_version(version: Option<&str>) -> bool {
    version.is_none_or(|version| compare_versions(version, MINIMUM_GROK_VERSION).is_ge())
}

/// The refusal of a CLI below the minimum, naming the version it needs.
pub fn version_gate_message(version: Option<&str>) -> String {
    format!(
        "Grok {} is too old for chat. Update to {MINIMUM_GROK_VERSION} or newer (`npm install -g @xai-official/grok`).",
        version.unwrap_or("(unknown version)")
    )
}

// Model + reasoning effort (§4.5 "Model switching uses the unstable `session/set_model` RPC")

/// The product slug. It means "keep the session's current model" and is **never sent over the wire**: `13-errors-and-rpcs.ndjson` shows it
/// coming back as a hard `-32602 "unknown model id"`, exactly like a typo.
const GROK_PRODUCT_SLUG: &str = "grok-build";

/// The descriptor id Grok's model options use. Carried as ACP `_meta`, not as a config option (§4.1).
pub const GROK_EFFORT_OPTION_ID: &str = "reasoningEffort";

/// `session/set_model`'s `_meta`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokModelRequestMeta {
    pub reasoning_effort: String,
}

/// What [`resolve_grok_model_update`] asks the CLI for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokModelRequest {
    pub model_id: String,
    /// Omitted entirely when there is no valid preference.
    pub meta: Option<GrokModelRequestMeta>,
}

/// What the CLI's session runs on now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokModelState {
    pub current_model_id: Option<String>,
    pub current_reasoning_effort: Option<String>,
}

/// The `session/set_model` decision table, or `None` when **nothing must be sent**. Four rules, all load-bearing:
/// - the product slug (`grok-build`) is never sent;
/// - the call is skipped entirely when neither the model nor the effort changed, which is what stops a same-model reselection from touching
///   the CLI-advertised default;
/// - an **invalid** effort is dropped rather than forwarded, so a stale client value cannot make the RPC fail; and
/// - an **absent** preference is never sent as an explicit clear: `_meta` is omitted, not sent empty.
pub fn resolve_grok_model_update(selection: Option<&ModelSelection>, state: &GrokModelState) -> Option<GrokModelRequest> {
    let requested = selection.map(|selection| str16::trim(&selection.model)).filter(|model| !model.is_empty() && *model != GROK_PRODUCT_SLUG);
    let current = state.current_model_id.as_deref();

    let provided = has_reasoning_effort_preference(selection);
    let effort = grok_reasoning_effort(selection);

    let model_changed = requested.is_some() && requested != current;
    // An explicitly sent INVALID effort still counts as a change, and then goes out as a bare `{modelId}`: the invalid value is dropped rather
    // than echoed.
    let effort_changed = provided && effort != state.current_reasoning_effort.as_deref();

    let target = requested.or(current).filter(|_| model_changed || effort_changed)?;
    let meta = effort.filter(|_| provided).map(|effort| GrokModelRequestMeta { reasoning_effort: effort.to_owned() });
    Some(GrokModelRequest { model_id: target.to_owned(), meta })
}

/// Whether the selection names a reasoning effort at all, valid or not.
fn has_reasoning_effort_preference(selection: Option<&ModelSelection>) -> bool {
    selection.and_then(|selection| selection.options.as_ref()).is_some_and(|options| options.iter().any(|entry| entry.id == GROK_EFFORT_OPTION_ID))
}

/// The validated `reasoningEffort` of a selection. T3's validation: `GrokAcpSupport.ts:101-122`.
fn grok_reasoning_effort(selection: Option<&ModelSelection>) -> Option<&str> {
    let option = selection?.options.as_ref()?.iter().find(|entry| entry.id == GROK_EFFORT_OPTION_ID)?;
    let value = str16::trim(option.value.as_str()?);
    rt::re!(r"^[a-z0-9][a-z0-9._-]{0,31}$", "i").test(value).then_some(value)
}

// The one piece of on-disk configuration the host owns

/// One key of [`GROK_MANAGED_CONFIG`].
struct ManagedKey {
    section: &'static str,
    key: &'static str,
    value: &'static str,
}

/// The config the adapter needs the CLI to see, as an **overlay it owns outright**, never a key written into a file somebody else's process
/// owns (an account home's `config.toml` is a symlink to the user's global one on this host, R4 #4).
///
/// - `[features] support_permission = true` (observation 5): with the stock configuration a file write under `--permission-mode default`
///   produces **no `session/request_permission` at all**; the agent resolves the interaction itself and the approvals surface of §4.3
///   silently never fires while the UI claims the thread is supervised.
/// - `[cli] auto_update = false`: the stock home ships `true` and the binary replaced itself *mid-capture* (observation 26). `grok inspect
///   --json` reports the overlay as `sections: features` only, so the CLI appears to honour `[cli]` at user scope alone. It is emitted
///   anyway because it costs nothing; the adapter's real defence is reading `agentVersion` on every handshake.
///
/// **Deliberately NOT here: `[ui] permission_mode`.** An overlay keeps only `models`, `features`, a narrowed `toolset` and
/// `shell_environment_policy` and drops every other table (1.0.34, 2026-09-22), so the line would pin nothing; an unsupported value risks
/// the CLI rejecting the whole overlay. The mode rides argv instead ([`grok_spawn_args`]), the tier the CLI documents as overriding config.
/// **UNMEASURED: that argv beats a user-level `always-approve`.**
const GROK_MANAGED_CONFIG: [ManagedKey; 2] = [
    ManagedKey { section: "features", key: "support_permission", value: "true" },
    ManagedKey { section: "cli", key: "auto_update", value: "false" },
];

/// The env var the CLI reads an additional config layer from.
pub const GROK_CONFIG_PATH_ENV: &str = "GROK_CONFIG_PATH";

/// boxes (spec 2026-10-19 §7): the box's Grok gets its login from `orq-agent token grok`, never a credential file. The command is written as
/// `[auth] auth_provider_command` into the overlay, as the spec prescribes, and ALSO set as this variable, because grok 1.0.46 keeps only
/// `[features]` of a `GROK_CONFIG_PATH` overlay (measured 2026-10-20); its own config reference documents the variable as the same setting.
/// The command runs through `sh -c` / `cmd /C`.
pub const GROK_AUTH_PROVIDER_COMMAND_ENV: &str = "GROK_AUTH_PROVIDER_COMMAND";

/// A TOML literal string (single quotes): a Windows path's backslashes survive it.
fn toml_literal(value: &str) -> String {
    if !value.contains('\'') && !value.contains('\n') {
        return format!("'{value}'");
    }
    json::quote(value)
}

/// [`render_grok_overlay_config`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrokOverlayOptions<'a> {
    /// A box launch only: adds the `[auth]` table.
    pub auth_provider_command: Option<&'a str>,
}

/// The overlay's contents. Fully host-owned, so it is rendered, not patched.
pub fn render_grok_overlay_config(options: GrokOverlayOptions<'_>) -> String {
    let mut by_section: IndexMap<&str, Vec<String>> = IndexMap::new();
    for ManagedKey { section, key, value } in &GROK_MANAGED_CONFIG {
        by_section.entry(section).or_default().push(format!("{key} = {value}"));
    }
    if let Some(command) = options.auth_provider_command {
        by_section.insert("auth", vec![format!("auth_provider_command = {}", toml_literal(command))]);
    }
    let mut blocks = vec![
        "# Written by Orquester for one agent-chat thread. Not the user's config:".to_owned(),
        "# it reaches the CLI through GROK_CONFIG_PATH as an overlay layer.".to_owned(),
        String::new(),
    ];
    for (section, lines) in by_section {
        blocks.push(format!("[{section}]"));
        blocks.extend(lines);
        blocks.push(String::new());
    }
    blocks.join("\n")
}

/// What to tell the user when the overlay could not be written. Returned rather than thrown: a missing setting degrades the approvals
/// surface, it does not stop the session.
pub fn grok_config_advisory() -> &'static str {
    "Grok will approve tool calls itself unless `[features] support_permission = true` reaches it; approval cards are disabled for this session."
}

/// Write the overlay into a host-owned directory (`<dir>/orquester-grok.toml`) and return its path, or `None` when it could not be written.
///
/// **Refuses to follow a symlink**: a path inside an account home turned out to be a link into the user's global config, and the guard makes
/// that class of mistake impossible even though the directory is now the host's own.
pub async fn write_grok_overlay_config(dir: &str) -> Option<String> {
    let path = path::join(&[dir, "orquester-grok.toml"]);
    fs::mkdir(dir, MkdirOptions::RECURSIVE.mode(0o700)).await.ok()?;
    match fs::lstat(&path).await {
        // Never write through a link: the target belongs to somebody else.
        Ok(existing) if existing.is_symbolic_link() || !existing.is_file() => return None,
        Err(error) if error.code() != Some("ENOENT") => return None,
        _ => {}
    }
    let text = render_grok_overlay_config(GrokOverlayOptions::default());
    fs::write_file_with(&path, text, WriteFileOptions::new().mode(0o600)).await.ok()?;
    Some(path)
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod launch_test;
