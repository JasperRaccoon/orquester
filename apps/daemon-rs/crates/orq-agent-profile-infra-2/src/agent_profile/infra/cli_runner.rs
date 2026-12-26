//! Port of apps/daemon/src/agent-profile/infra/cli-runner.ts
//!
//! Running an agent's own CLI (`claude plugin …`, `grok mcp …`, spec §4.1).
//!
//! - argv only, never a shell: names and URLs in `args` come from the client.
//! - An environment built explicitly, NEVER a spread of the daemon's own (it holds `ORQUESTER_*` secrets). The child gets
//!   [`build_agent_cli_env`]: the terminal sessions' PATH, the daemon user's HOME, and a short allowlist; no `CLAUDE_CONFIG_DIR` /
//!   `CODEX_HOME` / `GROK_HOME` / `OPENCODE_CONFIG_DIR`, so the CLI works on the daemon user's own home unless the caller passes one
//!   on purpose.
//! - A deadline: SIGTERM to the child's process group, SIGKILL 2 s later.
//! - stdout and stderr capped at 4 MiB each.
//! - stderr handed back to a client only through [`redact_cli_output`].
use indexmap::IndexMap;
use rt::process::Signal;
use rt::{Env, LocalBoxFuture};
use std::rc::Rc;

/// Per-stream output cap.
const CLI_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Grace between SIGTERM and SIGKILL after a deadline.
const CLI_KILL_GRACE_MS: i64 = 2000;
/// Longest redacted detail an `AGENT_CLI_FAILED` carries (UTF-16 units).
const CLI_ERROR_DETAIL_MAX: usize = 2000;

/// Inherited from the daemon when set: locale, temp dir, and what a CLI needs to reach the network.
const PASSTHROUGH_ENV: &[&str] = &[
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TZ",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "SSH_AUTH_SOCK",
];

/// One run of a CLI. `label` and `redact` are read by [`run_agent_cli_or_throw`] only.
#[derive(Clone, Debug, Default)]
pub struct AgentCliRun {
    /// The CLI, as the registry resolved it (absolute) or a bare name looked up on the session PATH.
    pub bin: String,
    pub args: Vec<String>,
    /// Deadline for the whole run.
    pub timeout_ms: i64,
    pub cwd: Option<String>,
    /// Written to stdin, which is then closed; without it stdin is `/dev/null`.
    pub input: Option<String>,
    /// Added to the built environment last. May deliberately set an agent home (`CODEX_HOME=<homes.codex_home>`); `ORQUESTER_*`
    /// names are refused.
    pub env: Option<IndexMap<String, String>>,
    /// Grace between SIGTERM and SIGKILL after a deadline (default 2 s).
    pub kill_grace_ms: Option<i64>,
    /// Names the command in the error; default: the binary's name and the first two arguments (`claude plugin install`).
    pub label: Option<String>,
    /// How the error's detail is redacted.
    pub redact: Option<RedactCliOutputOptions>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct AgentCliResult {
    /// The exit code; `None` when the child ended on a signal.
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    pub stdout: String,
    pub stderr: String,
    /// The deadline passed and the child was killed.
    pub timed_out: bool,
}

/// TS `typeof runAgentCliOrThrow`: the seam the adapters inject (`run_cli`).
pub type RunAgentCliFn = Rc<dyn Fn(AgentCliRun) -> LocalBoxFuture<'static, rt::Result<AgentCliResult>>>;

/// [`build_agent_cli_env`]'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentCliEnvOptions<'a> {
    pub bin: Option<&'a str>,
    pub extra: Option<&'a IndexMap<String, String>>,
}

/// The child's environment (see the module header); `process_env` defaults to this process's own. `bin`'s own directory is appended to
/// PATH when it is absolute, so a CLI installed under an npm or nvm prefix finds its `node` beside it. Fails with an
/// `AgentProfileError` on an `extra` name that is not an identifier, an `ORQUESTER_*` name, or a value holding NUL.
pub fn build_agent_cli_env(options: AgentCliEnvOptions<'_>, process_env: Option<&Env>) -> rt::Result<Env> {
    todo!()
}

/// Runs the CLI and resolves when it has exited and its output is drained, whatever the exit code. Fails only when it could not be
/// started (a missing binary, a bad cwd, a refused env name).
pub async fn run_agent_cli(run: AgentCliRun) -> rt::Result<AgentCliResult> {
    todo!()
}

/// [`redact_cli_output`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RedactCliOutputOptions {
    /// Home paths collapsed to `~`; defaults to the daemon user's home.
    pub home_dirs: Option<Vec<String>>,
    /// Exact values to mask (a secret the caller knows it passed in).
    pub literals: Vec<String>,
}

/// CLI output made safe to show or log: ANSI stripped; credential shapes (`Authorization:`, `Bearer`, `sk-…`, GitHub and Slack tokens,
/// pairing URLs: the agent host's `redact_stderr`), URL userinfo, and values of keys named like secrets masked; the home directory
/// collapsed to `~`. Does not cap.
pub fn redact_cli_output(text: &str, options: &RedactCliOutputOptions) -> String {
    todo!()
}

/// [`run_agent_cli`], but a start failure, a deadline or a non-zero exit fails with 502 `AGENT_CLI_FAILED` carrying the redacted stderr
/// (stdout when stderr is empty), capped at 2000 characters.
pub async fn run_agent_cli_or_throw(run: AgentCliRun) -> rt::Result<AgentCliResult> {
    todo!()
}
