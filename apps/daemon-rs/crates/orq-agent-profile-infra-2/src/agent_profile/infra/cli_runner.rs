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
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr, strip_ansi};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_root_3::workflows::git_remote::remote_url::redact_url_userinfo;
use orq_root_5::tmux::session_path;
use rt::process::{self, SIGKILL, SIGTERM, Signal, SpawnOptions, Stdio};
use rt::promise::Deferred;
use rt::time::{Timer, set_timeout};
use rt::{Env, LocalBoxFuture, json, num, path, str16};
use std::cell::{Cell, RefCell};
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
    let own;
    let process_env = match process_env {
        Some(env) => env,
        None => {
            own = rt::env::all();
            &own
        }
    };
    let set = |name: &str| process_env.get(name).filter(|value| !value.is_empty()).cloned();
    let home = set("HOME").unwrap_or_else(rt::os::homedir);
    let delimiter = path::DELIMITER.to_string();
    let mut path_dirs: Vec<String> = session_path().split(&delimiter).filter(|dir| !dir.is_empty()).map(str::to_owned).collect();
    if let Some(bin) = options.bin.filter(|bin| path::is_absolute(bin)) {
        let own_dir = path::dirname(bin);
        if !path_dirs.contains(&own_dir) {
            path_dirs.push(own_dir);
        }
    }
    let mut env = Env::new();
    for (name, value) in
        [("PATH", path_dirs.join(&delimiter)), ("HOME", home), ("LANG", "C.UTF-8".to_owned()), ("TERM", "dumb".to_owned()), ("NO_COLOR", "1".to_owned())]
    {
        env.insert(name.to_owned(), value);
    }
    for name in PASSTHROUGH_ENV {
        if let Some(value) = set(name) {
            env.insert((*name).to_owned(), value);
        }
    }
    if let Some(user) = current_user(process_env) {
        env.insert("USER".to_owned(), user.clone());
        env.insert("LOGNAME".to_owned(), user);
    }
    for (name, value) in options.extra.into_iter().flatten() {
        if !rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(name) || name.starts_with("ORQUESTER_") {
            return Err(profile_errors::invalid(format!("{} cannot be passed to an agent CLI.", json::quote(name))).into());
        }
        if value.contains('\0') {
            return Err(profile_errors::invalid(format!("The environment variable {name} holds a value that cannot be passed to a process.")).into());
        }
        env.insert(name.clone(), value.clone());
    }
    Ok(env)
}

fn current_user(process_env: &Env) -> Option<String> {
    match rt::os::user_info() {
        Ok(user) => Some(user.username),
        Err(_) => process_env.get("USER").or_else(|| process_env.get("LOGNAME")).cloned(),
    }
}

/// Collects one stream up to `max` bytes, then keeps draining (so the child never blocks) and marks the cut.
struct CappedOutput {
    max: usize,
    bytes: Vec<u8>,
    truncated: bool,
}
impl CappedOutput {
    fn new(max: usize) -> Self {
        Self { max, bytes: Vec::new(), truncated: false }
    }
    fn push(&mut self, chunk: &[u8]) {
        let kept = chunk.len().min(self.max.saturating_sub(self.bytes.len()));
        self.truncated |= kept < chunk.len();
        self.bytes.extend_from_slice(chunk.get(..kept).unwrap_or_default());
    }
    fn text(&self) -> String {
        let text = rt::buffer::to_utf8(&self.bytes);
        if self.truncated { format!("{text}\n[output truncated at {} bytes]", self.max) } else { text }
    }
}

/// Runs the CLI and resolves when it has exited and its output is drained, whatever the exit code. Fails only when it could not be
/// started (a missing binary, a bad cwd, a refused env name).
pub async fn run_agent_cli(run: AgentCliRun) -> rt::Result<AgentCliResult> {
    let env = build_agent_cli_env(AgentCliEnvOptions { bin: Some(&run.bin), extra: run.env.as_ref() }, None)?;
    let grace_ms = run.kill_grace_ms.unwrap_or(CLI_KILL_GRACE_MS);
    let stdin = if run.input.is_none() { Stdio::Ignore } else { Stdio::Pipe };
    let options = SpawnOptions {
        cwd: run.cwd,
        env: Some(env),
        // Its own process group, so a deadline also reaches the helpers it spawned.
        detached: true,
        stdio: [stdin, Stdio::Pipe, Stdio::Pipe].into(),
        ..SpawnOptions::default()
    };
    let child = process::spawn(&run.bin, &run.args, options)?;
    let stdout = Rc::new(RefCell::new(CappedOutput::new(CLI_OUTPUT_MAX_BYTES)));
    let stderr = Rc::new(RefCell::new(CappedOutput::new(CLI_OUTPUT_MAX_BYTES)));
    let timed_out = Rc::new(Cell::new(false));
    let settled = Deferred::<rt::Result<AgentCliResult>>::new();
    let kill_timer: Rc<RefCell<Option<Timer>>> = Rc::default();

    let signal_group = {
        let child = child.clone();
        move |signal: Signal| {
            let Some(pid) = child.pid else { return };
            if process::kill(-pid, signal).is_err() {
                child.kill(signal);
            }
        }
    };
    let deadline = {
        let (timed_out, kill_timer) = (timed_out.clone(), kill_timer.clone());
        set_timeout(run.timeout_ms, move || {
            timed_out.set(true);
            signal_group(SIGTERM);
            let timer = set_timeout(grace_ms, move || signal_group(SIGKILL));
            kill_timer.replace(Some(timer));
        })
    };
    let finish = move || {
        deadline.clear();
        if let Some(timer) = kill_timer.take() {
            timer.clear();
        }
    };

    for (stream, output) in [(&child.stdout, &stdout), (&child.stderr, &stderr)] {
        if let Some(stream) = stream {
            let output = output.clone();
            stream.on_data(move |chunk| output.borrow_mut().push(chunk));
        }
    }
    {
        let (settled, finish) = (settled.clone(), finish.clone());
        child.once_error(move |error| {
            if settled.is_settled() {
                return;
            }
            finish();
            settled.reject(error.clone());
        });
    }
    {
        let (streams, timed_out) = ([child.stdout.clone(), child.stderr.clone()], timed_out.clone());
        child.once_exit(move |_, _| {
            if timed_out.get() {
                // A helper that escaped the group could hold the pipes open forever; the CLI itself is gone.
                for stream in streams.iter().flatten() {
                    stream.destroy();
                }
            }
        });
    }
    {
        let settled = settled.clone();
        child.once_close(move |code, signal| {
            if settled.is_settled() {
                return;
            }
            finish();
            let (stdout, stderr) = (stdout.borrow().text(), stderr.borrow().text());
            settled.resolve(Ok(AgentCliResult { code, signal, stdout, stderr, timed_out: timed_out.get() }));
        });
    }

    if let (Some(stdin), Some(input)) = (&child.stdin, run.input) {
        // A child that exits without reading its input must not crash the daemon with EPIPE.
        stdin.on_error(|_| {});
        stdin.end_with(input);
    }
    settled.promise().await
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
    let own;
    let home_dirs = match &options.home_dirs {
        Some(dirs) => dirs.as_slice(),
        None => {
            own = [rt::os::homedir()];
            &own
        }
    };
    let redacted = redact_stderr(&strip_ansi(text), RedactOptions { home_dirs, literals: &options.literals });
    // `API_KEY=…`, `"client_secret": "…"`, `password: …`: a value named like a secret.
    let named_secret = rt::re!(
        r#"\b([A-Za-z0-9_-]*(?:token|secret|password|passwd|api[_-]?key|access[_-]?key|private[_-]?key)[A-Za-z0-9_-]*)("?\s*[:=]\s*"?)([^\s"',;]+)"#,
        "gi"
    );
    named_secret.replace_with(&redact_url_userinfo(&redacted), |found| format!("{}{}[redacted]", found.str(1), found.str(2)))
}

fn cap_detail(text: &str) -> String {
    let trimmed = str16::trim(text);
    if str16::len(trimmed) > CLI_ERROR_DETAIL_MAX { format!("{}…", str16::slice(trimmed, 0, CLI_ERROR_DETAIL_MAX as i64 - 1)) } else { trimmed.to_owned() }
}

/// [`run_agent_cli`], but a start failure, a deadline or a non-zero exit fails with 502 `AGENT_CLI_FAILED` carrying the redacted stderr
/// (stdout when stderr is empty), capped at 2000 characters.
pub async fn run_agent_cli_or_throw(mut run: AgentCliRun) -> rt::Result<AgentCliResult> {
    let label = run.label.take().unwrap_or_else(|| {
        let words: Vec<String> = std::iter::once(path::basename(&run.bin)).chain(run.args.iter().take(2).cloned()).collect();
        words.join(" ")
    });
    let redact = run.redact.take().unwrap_or_default();
    let timeout_ms = run.timeout_ms;
    let result = match run_agent_cli(run).await {
        Ok(result) => result,
        Err(error) => return Err(profile_errors::cli_failed(&label, &cap_detail(&redact_cli_output(error.message(), &redact))).into()),
    };
    if !result.timed_out && result.code == Some(0) {
        return Ok(result);
    }
    let status = match result.code {
        _ if result.timed_out => format!("timed out after {} s", num::to_string(num::round(timeout_ms as f64 / 100.0) / 10.0)),
        None => format!("killed by {}", result.signal.map_or("a signal", Signal::name)),
        Some(code) => format!("exit code {code}"),
    };
    let output = redact_cli_output(if str16::trim(&result.stderr).is_empty() { &result.stdout } else { &result.stderr }, &redact);
    let detail = if str16::trim(&output).is_empty() { status } else { format!("{status}: {output}") };
    Err(profile_errors::cli_failed(&label, &cap_detail(&detail)).into())
}

#[cfg(test)]
#[path = "cli_runner_test.rs"]
mod cli_runner_test;
