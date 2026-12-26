//! Port of apps/daemon/src/agent-host/adapters/opencode/cli-inventory.ts
//!
//! The OpenCode **CLI fallback inventory** (spec §4.5 OpenCode, "Catalogue fallbacks"). Ported from T3 Code (MIT):
//! `apps/server/src/provider/opencodeRuntime.ts`.
//!
//! The HTTP path needs a project directory, because that is what a server is started for. The host's background snapshot loop has none,
//! so without this the OpenCode card shows no models and unknown auth until a thread opens. This is the machine-level answer: three CLI
//! probes, no server, no port, no session.
//!
//! **Sequential, not concurrent**: every OpenCode CLI command opens the same shared SQLite database, and running them together fails with
//! `database is locked`. A non-zero exit gets one retry after a second, for the same reason.
//!
//! Only `models` is authoritative: agents and skills enrich a snapshot and may each degrade to `[]`. The live path still prefers the SDK
//! `GET /skill`, because the Bun-compiled binary truncates non-TTY stdout at one 64 KB pipe buffer for some commands.
use super::util::delay;
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{
    OpenCodeAgentMode, OpenCodeAgentRow, OpenCodeModelRow, OpenCodeProviderRow, OpenCodeSkillRow, ProviderListResponse,
};
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::OpenCodeInventory;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, ProviderChild, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::abort::AbortSignal;
use rt::json::{self, Value};
use rt::{Env, Error, Regex, Result, re, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `models --verbose` moves the whole catalogue; this host answered ~4.3 MB.
const MODELS_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// `debug skill` inlines every skill body. T3 uses the same 8 MiB ceiling.
const SKILLS_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
const AGENTS_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// One CLI probe. Longer than an HTTP call: it is a cold Bun start.
const CLI_PROBE_TIMEOUT_MS: i64 = 30_000;
/// The same read in front of a server start, where a chat is waiting for it.
const PRESTART_MODELS_TIMEOUT_MS: i64 = 10_000;
/// The SQLite-lock retry pause.
const CLI_RETRY_DELAY_MS: i64 = 1_000;

/// Runs `opencode <args>`: here, or in the project's box. `Err` is what TS's `spawn` throws; it counts as a failed run.
pub type OpenCodeCliSpawn = Rc<dyn Fn(&[String]) -> Result<Rc<ProviderChild>>>;

/// [`load_models_from_cli`]'s input.
#[derive(Clone)]
pub struct LoadModelsFromCliInput {
    pub spawn: OpenCodeCliSpawn,
    pub signal: Option<AbortSignal>,
}

/// [`load_inventory_from_cli`]'s input.
#[derive(Clone, Default)]
pub struct LoadInventoryFromCliInput {
    pub bin: String,
    /// Any directory; a machine-level probe uses one with no project config.
    pub cwd: String,
    pub env: Env,
    pub logger: Option<Rc<dyn AdapterLogger>>,
    pub signal: Option<AbortSignal>,
}

struct CliCommandResult {
    stdout: String,
    code: i64,
    /// Set when the command never produced an exit status we could read.
    failure: Option<String>,
}

impl CliCommandResult {
    fn failed(&self) -> bool {
        self.code != 0
    }
    /// `failure`, else its exit status in words.
    fn problem(&self) -> String {
        self.failure.clone().unwrap_or_else(|| format!("exited with code {}", self.code))
    }
}

struct RunOpenCodeCliInput<'a> {
    args: [&'a str; 2],
    /// Runs `opencode <args>`: here, or in the project's box.
    spawn: &'a OpenCodeCliSpawn,
    max_output_bytes: usize,
    timeout_ms: i64,
    signal: Option<&'a AbortSignal>,
}

/// What stdout gave so far.
#[derive(Default)]
struct Output {
    text: RefCell<String>,
    bytes: Cell<usize>,
    truncated: Cell<bool>,
}

/// Run one `opencode …`, bounded in time and in bytes. Never fails.
async fn run_open_code_cli(input: RunOpenCodeCliInput<'_>) -> CliCommandResult {
    let RunOpenCodeCliInput { args, spawn, max_output_bytes, timeout_ms, signal } = input;
    let child = match spawn(&args.map(str::to_owned)) {
        Ok(child) => child,
        Err(error) => return CliCommandResult { stdout: String::new(), code: -1, failure: Some(error.message().into()) },
    };

    let output = Rc::new(Output::default());
    let read = output.clone();
    child.stdout.on_text(move |chunk| {
        if read.truncated.get() {
            return;
        }
        read.bytes.set(read.bytes.get() + chunk.len());
        if read.bytes.get() > max_output_bytes {
            read.truncated.set(true);
            return;
        }
        read.text.borrow_mut().push_str(chunk);
    });
    // stderr is drained but not retained: a probe's diagnostics are not a thread's business, and leaving the pipe unread can block
    // the child.
    child.stderr.resume();

    let (exited, wedged) = (child.exited.clone(), child.clone());
    let options = DeadlineOptions::new(format!("opencode {}", args.join(" ")), timeout_ms)
        .on_timeout(move || wedged.kill().detach())
        .signal(signal.cloned());
    let (code, failure) = match with_deadline(async { Ok(exited.await) }, options).await {
        Ok(ChildExitReason::Exit { code }) => (code, None),
        Ok(ChildExitReason::Signal { .. }) => (-1, Some("killed by a signal".into())),
        Ok(ChildExitReason::SpawnError { .. }) => (-1, Some("failed to spawn".into())),
        Err(error) => {
            child.kill().await;
            (-1, Some(error.message().into()))
        }
    };
    let stdout = output.text.borrow().clone();
    CliCommandResult { stdout, code, failure }
}

// Parsers: verified against the real 1.18.5 output

/// A bare `provider/model` header line.
fn slug_line_re() -> &'static Regex {
    re!(r"^(\S+\/\S+)\s*$")
}
/// `build (primary)`: name, then the mode in parentheses.
fn agent_header_re() -> &'static Regex {
    re!(r"^(.+?)\s+\((\S+)\)\s*$")
}

/// Agents OpenCode always hides, which `agent list` does not flag. Kept in sync with the OpenCode repo's own agent definitions.
const KNOWN_HIDDEN_AGENTS: [&str; 3] = ["compaction", "summary", "title"];

/// Is this a `provider/model` header rather than a line of the JSON body?
///
/// Three facts about the real 1.18.5 output make this exact, and T3's single `startsWith("{")` guard does not cover the second:
///
/// 1. a header is **never indented**: every body line of the pretty-printed JSON is, except its opening `{` and closing `}`;
/// 2. a header never starts with a JSON punctuation character, which is what stops a compact value line such as `"vendor/model-x",` (no
///    interior whitespace, contains a `/`) from matching and flushing the model away half-read;
/// 3. a header has no interior whitespace, which [`slug_line_re`] already checks.
///
/// Keeping it line-local rather than brace-tracked is deliberate: an unterminated body then costs one model, not every model after it.
fn is_slug_line(line: &str) -> bool {
    let Some(first) = line.chars().next() else { return false };
    if str16::is_whitespace(first) || matches!(first, '{' | '}' | '"' | '[' | ']') {
        return false;
    }
    slug_line_re().test(line)
}

/// `opencode models --verbose` prints a `provider/model` slug line followed by that model's pretty-printed JSON body.
///
/// The `{`-guard is load-bearing, and T3 learned it the hard way: a body line with no interior whitespace and a `/` in one of its values
/// (an OpenRouter model whose `id` is `vendor/model`) also matches [`slug_line_re`], which would flush an empty body and silently drop
/// the model.
fn parse_models_cli_output(stdout: &str) -> ProviderListResponse {
    let mut providers: IndexMap<String, OpenCodeProviderRow> = IndexMap::new();
    let mut current: Option<(&str, Vec<&str>)> = None;
    for line in stdout.split('\n') {
        if is_slug_line(line) {
            flush_model(&mut providers, current.take());
            current = Some((str16::trim(line), vec![]));
        } else if let Some((_, body)) = &mut current {
            body.push(line);
        }
    }
    flush_model(&mut providers, current);

    // A provider only appears in this output when it is usable, so the CLI's catalogue IS the connected list, which is what §4.5
    // infers login from.
    let connected = providers.keys().cloned().collect();
    ProviderListResponse { all: providers.into_values().collect(), connected, default: None }
}

/// Adds the model of a slug and the body lines under it.
fn flush_model(providers: &mut IndexMap<String, OpenCodeProviderRow>, model: Option<(&str, Vec<&str>)>) {
    let Some((slug, body)) = model else { return };
    let text = body.join("\n");
    let text = str16::trim(&text);
    if text.is_empty() {
        return;
    }
    // An unparseable body drops that one model, never the catalogue.
    let Ok(model) = json::parse(text) else { return };
    let Some((provider_id, model_id)) = slug.split_once('/').filter(|(provider_id, _)| !provider_id.is_empty()) else { return };
    let provider = providers.entry(provider_id.to_owned()).or_insert_with(|| OpenCodeProviderRow {
        id: provider_id.to_owned(),
        name: Some(provider_id.to_owned()),
        models: Some(IndexMap::new()),
    });
    // `null` has no `id` to read; anything else that is no object spreads to a row without fields.
    if model.is_null() {
        return;
    }
    // Serde reads a list as a struct's fields in order: only an object has them.
    let mut row: OpenCodeModelRow = if model.is_object() { json::from_value(model).unwrap_or_default() } else { OpenCodeModelRow::default() };
    row.id.get_or_insert_with(|| model_id.to_owned());
    provider.models.get_or_insert_default().insert(model_id.to_owned(), Some(row));
}

/// `opencode agent list`: a `name (mode)` header, then its permission JSON, which is skipped.
fn parse_agent_list_cli_output(stdout: &str) -> Vec<OpenCodeAgentRow> {
    let header = |line: &str| {
        if str16::trim_start(line).starts_with('{') {
            return None;
        }
        let found = agent_header_re().exec(line)?;
        let name = str16::trim(found.str(1));
        Some(OpenCodeAgentRow {
            name: name.to_owned(),
            mode: Some(OpenCodeAgentMode::from_name(found.str(2))),
            hidden: Some(KNOWN_HIDDEN_AGENTS.contains(&name)),
            description: None,
        })
    };
    stdout.split('\n').filter_map(header).collect()
}

/// Scan a possibly-truncated JSON array for its **complete** top-level objects.
///
/// `opencode debug skill` inlines every skill's whole body, and the Bun-compiled binary truncates its stdout when it is a pipe rather
/// than a TTY: measured at 218 171 bytes through a pipe against 265 625 to a file, for the identical command. A plain `JSON.parse` of
/// that loses **all** 24 skills. This recovers the ones that arrived whole.
fn salvage_json_objects(text: &str) -> Vec<Value> {
    let mut out = vec![];
    let mut depth = 0i64;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escaped = false;
    // Every character looked for is ASCII, so bytes will do.
    for (index, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = in_string,
            b'"' => in_string = !in_string,
            _ if in_string => {}
            b'{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0
                    && let Some(from) = start.take()
                {
                    // A malformed object costs that object, never the scan.
                    out.extend(json::parse(&text[from..=index]));
                } else if depth < 0 {
                    // Unbalanced: give up rather than guess.
                    return out;
                }
            }
            _ => {}
        }
    }
    out
}

/// `opencode debug skill`: one JSON array of `{name, description, location}`.
fn parse_skills_cli_output(stdout: &str) -> Vec<OpenCodeSkillRow> {
    let text = str16::trim(stdout);
    if text.is_empty() {
        return vec![];
    }
    let entries = match json::parse(text) {
        Ok(Value::Array(entries)) => entries,
        Ok(_) => return vec![],
        // Truncated mid-array: recover every object that arrived whole.
        Err(_) => salvage_json_objects(text),
    };
    let field = |entry: &Value, name: &str| json::get_str(entry, &[name]).map(str::to_owned);
    entries
        .iter()
        // `content` is deliberately dropped: it inlines every skill body and is megabytes of text this snapshot never renders.
        .filter_map(|entry| Some(OpenCodeSkillRow { name: Some(field(entry, "name")?), description: field(entry, "description"), location: field(entry, "location") }))
        .collect()
}

// The probe

/// The connected models with their limits, before a server starts (`context_limits.rs`). One retry, as below; fails when they cannot
/// be read.
pub async fn load_models_from_cli(input: LoadModelsFromCliInput) -> Result<ProviderListResponse> {
    let LoadModelsFromCliInput { spawn, signal } = input;
    let signal = signal.as_ref();
    let run = || {
        run_open_code_cli(RunOpenCodeCliInput {
            args: ["models", "--verbose"],
            spawn: &spawn,
            max_output_bytes: MODELS_MAX_OUTPUT_BYTES,
            timeout_ms: PRESTART_MODELS_TIMEOUT_MS,
            signal,
        })
    };
    let mut models = run().await;
    if models.failed() {
        delay(CLI_RETRY_DELAY_MS, signal).await;
        models = run().await;
    }
    if models.failed() {
        return Err(Error::new(format!("OpenCode `models --verbose` {}.", models.problem())));
    }
    Ok(parse_models_cli_output(&models.stdout))
}

/// The three probes, in order, with one retry apiece on a non-zero exit. Fails only when `models`, the authoritative one, cannot be
/// read.
pub async fn load_inventory_from_cli(input: LoadInventoryFromCliInput) -> Result<OpenCodeInventory> {
    let LoadInventoryFromCliInput { bin, cwd, env, logger, signal } = input;
    let spawn: OpenCodeCliSpawn = Rc::new(move |args| {
        spawn_provider_child(SpawnProviderChildOptions {
            command: bin.clone(),
            args: args.to_vec(),
            env: env.clone(),
            cwd: cwd.clone(),
            kill_grace_ms: None,
        })
    });
    probe_inventory(spawn, logger, signal).await
}

/// [`load_inventory_from_cli`], whatever runs the CLI: the tests give a fake one, where TS mocks `child_process.spawn`.
async fn probe_inventory(spawn: OpenCodeCliSpawn, logger: Option<Rc<dyn AdapterLogger>>, signal: Option<AbortSignal>) -> Result<OpenCodeInventory> {
    let signal = signal.as_ref();
    let run = |args, max_output_bytes| {
        run_open_code_cli(RunOpenCodeCliInput { args, spawn: &spawn, max_output_bytes, timeout_ms: CLI_PROBE_TIMEOUT_MS, signal })
    };
    let run_models = || run(["models", "--verbose"], MODELS_MAX_OUTPUT_BYTES);
    let run_agents = || run(["agent", "list"], AGENTS_MAX_OUTPUT_BYTES);
    let run_skills = || run(["debug", "skill"], SKILLS_MAX_OUTPUT_BYTES);

    // One at a time: concurrent runs hit the same SQLite file (§4.5).
    let mut models = run_models().await;
    let mut agents = run_agents().await;
    let mut skills = run_skills().await;

    if models.failed() || agents.failed() || skills.failed() {
        // A `database is locked` is transient; one retry, still sequential.
        delay(CLI_RETRY_DELAY_MS, signal).await;
        if models.failed() {
            models = run_models().await;
        }
        if agents.failed() {
            agents = run_agents().await;
        }
        if skills.failed() {
            skills = run_skills().await;
        }
    }

    if models.failed() {
        return Err(Error::new(format!("OpenCode `models --verbose` {}; the machine-level catalogue is unavailable.", models.problem())));
    }

    let providers = parse_models_cli_output(&models.stdout);
    if (agents.failed() || skills.failed())
        && let Some(logger) = &logger
    {
        logger.warn("opencode CLI inventory degraded", Some(json!({ "agents": agents.code, "skills": skills.code }).into()));
    }
    Ok(OpenCodeInventory {
        providers,
        agents: if agents.failed() { vec![] } else { parse_agent_list_cli_output(&agents.stdout) },
        commands: vec![],
        skills: if skills.failed() { vec![] } else { parse_skills_cli_output(&skills.stdout) },
    })
}

#[cfg(test)]
#[path = "cli_inventory_test.rs"]
mod cli_inventory_test;
