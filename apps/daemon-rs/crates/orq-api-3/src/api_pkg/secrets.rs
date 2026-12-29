//! Port of packages/api/src/secrets.ts
//!
//! Secrets: the named secrets of the built-in "Secrets management" plugin (the plugin id stays `secret-files`: it also keeps
//! each repo's secret files in sync, `secret_files`).
//!
//! A secret is a value the owner types once, global or for one project (a project secret follows its repo to every clone with
//! the same `repoKey`). Agents never read a value: they ask Orquester to run a command with it (`run_with_secrets`), on the
//! Orquester host or on one of the owner's paired machines, and get the output back with every value masked as
//! `«secret:NAME»`. A command the owner allowed for every secret it names runs without asking; any other one waits for the
//! owner's approval card, whose "Always allow" adds it to each secret's allowed commands.
//!
//! Nothing here ever carries a VALUE: names, scopes, allowed commands, runs and masked output only.
use indexmap::IndexMap;
use rt::uri::encode_uri_component;
use rt::{str16, string_enum};
use serde::{Deserialize, Serialize};

pub use orq_config_3::config_pkg::secrets::{
    SECRET_ALLOWED_COMMANDS_MAX, SECRET_COMMAND_MAX_CHARS, SECRET_MAX_VALUE_BYTES, SECRET_NAME_PATTERN, SECRETS_MAX,
};

// Limits (enforced by the daemon; the UI mirrors them)

/// Secrets one run may receive.
pub const SECRET_RUN_MAX_SECRETS: usize = 20;

/// Plain (non-secret) environment variables one run may set.
pub const SECRET_RUN_MAX_ENV: usize = 50;

/// UTF-8 bytes of one plain environment value.
pub const SECRET_RUN_MAX_ENV_VALUE_BYTES: usize = 16 * 1024;

/// A run's time limit, in minutes: the default and the largest allowed.
pub const SECRET_RUN_DEFAULT_TIMEOUT_MINUTES: i64 = 120;

pub const SECRET_RUN_MAX_TIMEOUT_MINUTES: i64 = 24 * 60;

/// Runs one chat may have running at once.
pub const SECRET_RUNS_MAX_RUNNING_PER_CHAT: usize = 4;

/// The output tail a run keeps (stdout and stderr interleaved), in bytes.
pub const SECRET_RUN_OUTPUT_TAIL_BYTES: usize = 64 * 1024;

/// Longest `waitMs` a run read may wait for the run to end.
pub const SECRET_RUN_MAX_WAIT_MS: i64 = 10 * 60 * 1000;

/// Values shorter than this are not masked in output (they would mask noise): the panel warns.
pub const SECRET_MIN_MASKED_LENGTH: usize = 4;

/// Plain environment variables a run may not set: each makes a shell, a loader or an interpreter run code the allowed command does
/// not name, so an allowed command could be turned into another. `PATH` too: it decides which program a command name runs.
pub const SECRET_RUN_BLOCKED_ENV: &[&str] = &[
    "PATH", "IFS", "ENV", "BASH_ENV", "BASHOPTS", "SHELLOPTS", "PROMPT_COMMAND", "PS4", "CDPATH", "GLOBIGNORE", "LD_PRELOAD",
    "LD_LIBRARY_PATH", "LD_AUDIT", "PYTHONSTARTUP", "PYTHONPATH", "PYTHONHOME", "PYTHONINSPECT", "PERL5OPT", "PERL5LIB",
    "PERLLIB", "RUBYOPT", "RUBYLIB", "NODE_OPTIONS", "NODE_PATH", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS",
    "GRADLE_OPTS", "MAVEN_OPTS", "ZDOTDIR", "HOME", "SHELL", "GIT_CONFIG_PARAMETERS", "GIT_SSH", "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
];

/// Why `name` cannot be a run's plain environment variable, or `None` when it can.
pub fn secret_run_env_name_problem(name: &str) -> Option<String> {
    if !rt::re!(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$").test(name) {
        return Some(format!("{} is not an environment variable name.", str16::slice(name, 0, 60)));
    }
    let upper = name.to_uppercase();
    if SECRET_RUN_BLOCKED_ENV.contains(&upper.as_str())
        || upper.starts_with("DYLD_")
        || upper.starts_with("LD_")
        || upper.starts_with("BASH_FUNC_")
    {
        return Some(format!("{name} can change which code runs, so a run may not set it."));
    }
    None
}

/// Why `name` is not a secret name, or `None` when it is one.
pub fn secret_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("Enter a name.");
    }
    if !SECRET_NAME_PATTERN.test(name) {
        return Some("Use capital letters, digits and _, starting with a letter or _ (an environment variable name).");
    }
    None
}

// Allowed commands

/// One command line with `\r\n` and `\r` read as `\n`, as both sides of a match compare it.
pub fn normalize_secret_command(command: &str) -> String {
    rt::re!(r"\r\n?", "g").replace(command, "\n")
}

/// Whether `command` is what the allowed `pattern` allows: the same text exactly, or — where the pattern has `*` — any text in its
/// place (`*` matches anything, other commands after a `;` included, which the panel says). Line endings are normalized on both
/// sides; nothing else is.
pub fn secret_command_matches(pattern: &str, command: &str) -> bool {
    let want = normalize_secret_command(pattern);
    let got = normalize_secret_command(command);
    // The leftmost place of each middle part is enough: a `Regex` would try every other one, too slow with several `*`.
    let mut parts = want.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(last) = parts.next_back() else { return want == got };
    let Some(mut rest) = got.strip_prefix(first).and_then(|rest| rest.strip_suffix(last)) else { return false };
    for part in parts {
        let Some((_, after)) = rest.split_once(part) else { return false };
        rest = after;
    }
    true
}

/// Why `command` cannot be an allowed command, or `None`.
pub fn secret_command_problem(command: &str) -> Option<String> {
    if str16::trim(command).is_empty() {
        return Some("Enter a command.".into());
    }
    if str16::len(command) > SECRET_COMMAND_MAX_CHARS {
        return Some(format!("A command is at most {SECRET_COMMAND_MAX_CHARS} characters."));
    }
    if rt::re!(r"^[\s*]*$").test(command) {
        return Some("A command that is only * would allow anything; name the command.".into());
    }
    None
}

// Records

/// Where a run goes: `None` (JSON `null`) is the Orquester host; else a machine id from Settings → Machines.
pub type SecretRunTarget = Option<String>;

string_enum! {
    /// `Card`: added by "Always allow" on an approval card; `User`: added in the Secrets panel.
    #[derive(Default)]
    pub enum SecretAllowedCommandSource { #[default] User = "user", Card = "card" }
}

/// One command that may run without a card. The agent tools only cast the daemon's answers, so an odd field that decides nothing
/// reads as its default; an entry whose command, machine, directory, variables or project folder cannot be read allows nothing (a
/// [`SecretSummary`] leaves it out).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAllowedCommand {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    /// The command line; `*` matches any text (unless `exact`).
    pub command: String,
    /// Where it may run: null = the Orquester host.
    #[serde(deserialize_with = "rt::serde_ext::required_nullable")]
    pub machine_id: Option<String>,
    /// The machine's name now, when it is known.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
    /// The directory it runs in, as the run names it (`*` as in `command`); null = the target's default.
    #[serde(deserialize_with = "rt::serde_ext::required_nullable")]
    pub cwd: Option<String>,
    /// The plain (non-secret) variables a run of it may set; any other one needs a card.
    pub env_names: Vec<String>,
    /// Remembered from a card: `command` and `cwd` are literal text (a `*` in them is a `*`). Only ever `true`.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    /// Only from this project folder: remembered in a clone whose secret is the repo's (another folder's). Absent: from any
    /// project the secret applies to.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub source: SecretAllowedCommandSource,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

/// A secret as every client sees it: never its value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretSummary {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// `null` = global; else the project it belongs to (spelled as `ProjectSummary.path`).
    #[serde(deserialize_with = "rt::serde_ext::required_nullable")]
    pub project_path: Option<String>,
    /// The repo it follows to every clone; null for a global secret or a folder without an origin.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub repo_key: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
    /// The value is shorter than [`SECRET_MIN_MASKED_LENGTH`]: output cannot mask it.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub short: Option<bool>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub allowed: Vec<SecretAllowedCommand>,
}

// Routes

/// TS `secretsRoutes`. Every change is the owner's only.
pub mod secrets_routes {
    /// GET `?projectPath=` → `SecretsListResponse`: that project's secrets (and its repo's) plus the global ones; without
    /// `projectPath` the global ones only. POST `CreateSecretRequest` → `SecretResponse`.
    pub const LIST: &str = "/api/secrets";
    /// PUT `UpdateSecretRequest` → `SecretResponse`; DELETE → 204.
    pub const SECRET: &str = "/api/secrets/:id";
    /// POST `AddSecretAllowedCommandRequest` → `SecretResponse`.
    pub const ALLOWED: &str = "/api/secrets/:id/allowed";
    /// PUT `UpdateSecretAllowedCommandRequest` → `SecretResponse`; DELETE → `SecretResponse`.
    pub const ALLOWED_ENTRY: &str = "/api/secrets/:id/allowed/:entryId";
}

/// The path of `secrets_routes::SECRET` for one secret.
pub fn secret_path(id: &str) -> String {
    format!("/api/secrets/{}", encode_uri_component(id))
}

/// The path of `secrets_routes::ALLOWED` for one secret.
pub fn secret_allowed_path(id: &str) -> String {
    format!("{}/allowed", secret_path(id))
}

/// The path of `secrets_routes::ALLOWED_ENTRY` for one allowed command.
pub fn secret_allowed_entry_path(id: &str, entry_id: &str) -> String {
    format!("{}/{}", secret_allowed_path(id), encode_uri_component(entry_id))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretsListResponse {
    #[serde(deserialize_with = "rt::serde_ext::lenient_vec")]
    pub secrets: Vec<SecretSummary>,
    /// The listed project's repo identity, when it has one (a project secret then follows it).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub project_repo_key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretResponse {
    pub secret: SecretSummary,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSecretRequest {
    pub name: String,
    pub value: String,
    /// `null` (or absent) = global.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<Option<String>>,
}

/// Either field, or both. The value is replaced whole; it is never read back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSecretRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddSecretAllowedCommandRequest {
    pub command: String,
    /// null (or absent) = the Orquester host.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<Option<String>>,
    /// null (or absent) = the target's default directory.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Plain variables a run may set (absent: none).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_names: Option<Vec<String>>,
}

/// Any field, or several. An edit is the owner's own: the entry's `*` then matches again.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSecretAllowedCommandRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<Option<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_names: Option<Vec<String>>,
}

/// What a run asks for, as an allowed command is compared with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRunShape {
    pub command: String,
    pub machine_id: Option<String>,
    /// As the run names it; null = the target's default.
    pub cwd: Option<String>,
    pub env_names: Vec<String>,
    /// The project the run is for (stored spelling), or null.
    pub project_path: Option<String>,
}

/// Whether one allowed command lets `run` go without a card: the same machine; the command (and the directory) matching,
/// literally for an `exact` entry, else with `*`; every plain variable among its `env_names`; and, for an entry pinned to a
/// project folder, that folder. `via_repo`: the secret belongs to another folder of the same repo (it reaches this one through
/// its `repoKey`, which the project's own git config decides): then only an entry pinned to this folder allows it.
pub fn secret_allowed_command_allows(entry: &SecretAllowedCommand, run: &SecretRunShape, via_repo: bool) -> bool {
    if entry.machine_id != run.machine_id {
        return false;
    }
    let matches = |pattern: &str, text: &str| {
        if entry.exact == Some(true) {
            normalize_secret_command(pattern) == normalize_secret_command(text)
        } else {
            secret_command_matches(pattern, text)
        }
    };
    if !matches(&entry.command, &run.command) {
        return false;
    }
    let cwd_allowed = match (&entry.cwd, &run.cwd) {
        (None, None) => true,
        (Some(allowed), Some(cwd)) => matches(allowed, cwd),
        _ => false,
    };
    if !cwd_allowed {
        return false;
    }
    if !run.env_names.iter().all(|name| entry.env_names.contains(name)) {
        return false;
    }
    if entry.project_path.is_some() {
        return entry.project_path == run.project_path;
    }
    !via_repo
}

/// Why `names` cannot be an allowed command's plain variables, or `None`.
pub fn secret_env_names_problem<S: AsRef<str>>(names: &[S]) -> Option<String> {
    if names.len() > SECRET_RUN_MAX_ENV {
        return Some(format!("At most {SECRET_RUN_MAX_ENV} variables."));
    }
    names.iter().find_map(|name| secret_run_env_name_problem(name.as_ref()))
}

// Runs (started, read and cancelled by agent chats through the catalog tools; no route reaches them)

string_enum! {
    /// - `running`
    /// - `succeeded` / `failed` — exited 0 / with another code or a signal
    /// - `cancelled` — stopped by `cancel` (or its chat closed)
    /// - `timed_out` — stopped at its time limit
    /// - `lost` — it could not be followed to its end (the machine's link failed, Orquester restarted)
    pub enum SecretRunStatus {
        Running = "running",
        Succeeded = "succeeded",
        Failed = "failed",
        Cancelled = "cancelled",
        TimedOut = "timed_out",
        Lost = "lost",
    }
}

pub const SECRET_RUN_STATUSES: &[SecretRunStatus] = SecretRunStatus::ALL;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretRunSummary {
    pub run_id: String,
    /// The chat that started it; null for another caller.
    pub thread_id: Option<String>,
    /// The names of the secrets it received.
    pub secrets: Vec<String>,
    pub command: String,
    pub machine_id: Option<String>,
    /// "Orquester host" or the machine's name.
    pub machine_name: String,
    /// The directory it runs in, as the target spells it; null: the target's default.
    pub cwd: Option<String>,
    pub status: SecretRunStatus,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// The time limit it is stopped at.
    pub deadline_at: String,
    /// The output tail (stdout and stderr interleaved) with every value masked as `«secret:NAME»`.
    pub output: String,
    /// Output bytes produced in all (the tail keeps the last [`SECRET_RUN_OUTPUT_TAIL_BYTES`]).
    #[serde(with = "rt::serde_ext::int")]
    pub output_bytes: i64,
    /// Why it ended `lost`, or could not start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Set when the owner chose "Always allow": whether the command was kept for every secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remembered: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSecretRunRequest {
    /// The secret names (each the caller's project's, or global).
    pub secrets: Vec<String>,
    pub command: String,
    /// null (or absent): the Orquester host.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<Option<String>>,
    /// On the host: inside the caller's project (default: its root). On a machine: an absolute path (default: the home directory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Plain environment variables (not secrets); see [`secret_run_env_name_problem`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub timeout_minutes: Option<i64>,
}

string_enum! {
    /// Refusal codes (`{ code, message }` bodies). A message never quotes a value.
    pub enum SecretsErrorCode {
        /// 409 — the plugin is off
        SecretsDisabled = "SECRETS_DISABLED",
        /// 503 — secrets.json could not be read; changes are refused
        SecretsUnavailable = "SECRETS_UNAVAILABLE",
        /// 400
        InvalidRequest = "INVALID_REQUEST",
        /// 404
        SecretNotFound = "SECRET_NOT_FOUND",
        /// 409 — that name is taken in that scope
        SecretExists = "SECRET_EXISTS",
        /// 409 — over SECRETS_MAX or SECRET_ALLOWED_COMMANDS_MAX
        SecretsFull = "SECRETS_FULL",
        /// 403 — only the owner changes secrets and their allowed commands
        OwnerOnly = "OWNER_ONLY",
        /// 403 — the command is not allowed for every secret it names
        CommandNotAllowed = "COMMAND_NOT_ALLOWED",
        /// 404
        MachineNotFound = "MACHINE_NOT_FOUND",
        /// 409 — not paired, not connected, or Commands is off
        MachineUnavailable = "MACHINE_UNAVAILABLE",
        /// 404
        RunNotFound = "RUN_NOT_FOUND",
        /// 409
        RunLimit = "RUN_LIMIT",
        /// 502 — the command could not be started
        RunFailed = "RUN_FAILED",
        /// 500
        SecretsError = "SECRETS_ERROR",
    }
}

// Events

/// The `/events` channel a change of any secret (or its allowed commands) goes out on.
pub const SECRETS_CHANNEL: &str = "secrets";

/// Payload: [`SecretsChangedPayload`]. Clients refetch their list.
pub const SECRETS_CHANGED: &str = "secrets.changed";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretsChangedPayload {
    /// The secret that changed or was deleted.
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted: Option<bool>,
}

#[cfg(test)]
#[path = "secrets_test.rs"]
mod secrets_test;
