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
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::ProviderListResponse;
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::OpenCodeInventory;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ProviderChild;
use rt::abort::AbortSignal;
use rt::{Env, Result};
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

/// The connected models with their limits, before a server starts (`context_limits.rs`). One retry, as below; fails when they cannot
/// be read.
pub async fn load_models_from_cli(input: LoadModelsFromCliInput) -> Result<ProviderListResponse> {
    todo!()
}

/// The three probes, in order, with one retry apiece on a non-zero exit. Fails only when `models`, the authoritative one, cannot be
/// read.
pub async fn load_inventory_from_cli(input: LoadInventoryFromCliInput) -> Result<OpenCodeInventory> {
    todo!()
}
