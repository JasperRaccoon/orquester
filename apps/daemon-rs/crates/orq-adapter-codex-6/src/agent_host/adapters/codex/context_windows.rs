//! Port of apps/daemon/src/agent-host/adapters/codex/context-windows.ts
//!
//! Codex adapter: how much context each model can be given.
//!
//! `model/list` says nothing about context windows; the CLI's own catalogue does, and `codex debug models` prints it (no session, no request).
//! A thread may ask for a window with `config.model_context_window`, which the CLI holds to the model's `max_context_window`; of that raw
//! window it hands out `effective_context_window_percent`, the figure `thread/tokenUsage` reports and the one users see. Limits here are always
//! the effective figure.
use indexmap::IndexMap;
use orq_adapter_codex_5::agent_host::adapters::codex::session::CodexAutoCompact;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderModel;
use rt::abort::AbortSignal;
use rt::{Env, Result};

/// One model's windows. Any positive number the catalogue prints is taken, a fraction included.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CodexContextWindow {
    /// The model's default raw window.
    pub default_raw: f64,
    /// The largest raw window the CLI accepts for it.
    pub max_raw: f64,
    /// How much of a raw window the CLI hands out, in percent.
    pub effective_percent: f64,
}

/// Windows by model slug.
pub type CodexContextWindows = IndexMap<String, CodexContextWindow>;

/// The CLI's own figure for every model so far; used when the catalogue could not be read.
const DEFAULT_EFFECTIVE_PERCENT: f64 = 95.0;
/// The catalogue carries each model's base instructions: hundreds of kilobytes.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `codex debug models`' JSON as windows by model slug. Rows without a window are left out. Fails on text that is not JSON.
pub fn parse_codex_context_windows(stdout: &str) -> Result<CodexContextWindows> {
    todo!()
}

/// [`read_codex_context_windows`]'s input.
#[derive(Clone)]
pub struct ReadCodexContextWindowsInput {
    pub bin: String,
    pub env: Env,
    pub cwd: String,
    pub signal: Option<AbortSignal>,
}

/// Run `codex debug models`. Fails when it fails or the CLI has no such command.
pub async fn read_codex_context_windows(input: ReadCodexContextWindowsInput) -> Result<CodexContextWindows> {
    todo!()
}

/// `models` with what each one's autocompact limit can be, where the catalogue knows the model.
pub fn with_codex_auto_compact(models: &[ProviderModel], windows: &CodexContextWindows) -> Vec<ProviderModel> {
    todo!()
}

/// The thread config that gives a model `tokens` of effective context. The CLI compacts at 90% of the raw window; saying so keeps a
/// `model_auto_compact_token_limit` in the user's `config.toml` from compacting earlier than the limit chosen here.
pub fn codex_auto_compact_config(tokens: i64, window: Option<&CodexContextWindow>) -> CodexAutoCompact {
    todo!()
}
