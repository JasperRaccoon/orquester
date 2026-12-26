//! Port of apps/daemon/src/knowledge/linking/mykg-config.ts
//!
//! Knowledge Graph linking: the `mykg_config.yaml` the daemon writes for the myKG child (spec "Linking runs"). myKG has no built-in defaults: `mykg.config`
//! reads every constant from the YAML found upward from its cwd and raises on a missing key, so the file is one COMPLETE, self-contained profile. It is the
//! pinned version's shipped `agent-claude-code` profile (myKG 0.4.10 `mykg_config.yaml`, verified key by key against `src/mykg/config.py`, `llm/config.py`,
//! `steps/step_validate_graph.py`, `exporter.py` and `cli.py`) with:
//!
//! - `preprocess.enabled: false`, `preprocess.extensions: []`: entries are Markdown; no MinerU venv is ever built, and the input copy takes `.md` only;
//! - `fetch.enabled: false`: no crawling;
//! - every export that can be switched off is: `networkx_enabled` (it also writes the CDN-loading `knowledge_graph.html`), `obsidian_enabled`,
//!   `neo4j_csv_enabled`, `html_max_nodes: 0`. The Turtle file (`knowledge_graph.ttl`) is written unconditionally by `validate_graph`: no key turns it off;
//! - `orphan_pass.enabled: false`; `report.enabled: false` (no post-run walkthrough);
//! - `pass2.prep_mode: batch_chunks` + `batch_per_file: true`: one entry per extraction call, so an edit or a delete removes exactly that entry's
//!   contribution, and a call's concepts are never credited to another entry (`concat` mode credits a batch to every file in it, which would leak hidden
//!   entries' concepts into visible ones);
//! - smaller chunks and batches ([`MYKG_CHUNK_TOKENS`], [`MYKG_BATCH_TOKENS`]) so a task fits a tool result;
//! - name normalization one concept type per call, each type's list capped (`MYKG_NORMALIZE_MAX_NAMES`; the token trade-off is at that constant);
//! - `pass1/pass2/orphan.max_workers` = [`mykg_max_workers`]: enough calls in flight that the inbox always holds at least `concurrency × 2` waiting tasks
//!   beside the leased ones;
//! - `llm.timeout` 48 h: an inbox task waits through a usage-limit pause rather than failing the step (a run that still times out is re-run; answered tasks
//!   are cached);
//! - `agent.poll_interval_seconds: 1`; `error_gate` off; `llm_log`/`capture_prompts` off; `mcp.enabled: false`.
//!
//! `llm.model` is informational for the agent provider (the worker chat's model answers).
use orq_api_5::api_pkg::KNOWLEDGE_CONCURRENCY_MIN;
use rt::Result;
use rt::json::Value;

/// The myKG version this config (and the prompt overlay) was verified against.
pub const MYKG_CONFIG_VERSION: &str = "0.4.10";
/// The profile name myKG resolves (`profile:`); the only one in the file.
pub const MYKG_PROFILE: &str = "agent-claude-code";
pub const MYKG_CONFIG_FILE: &str = "mykg_config.yaml";
/// `chunking.tiktoken_encoding`: the one encoding myKG loads; the installer prefetches it (`TIKTOKEN_ENCODINGS`).
pub const MYKG_TIKTOKEN_ENCODING: &str = "cl100k_base";
/// Task size. A worker receives each task as an MCP tool result, which Claude Code truncates past `MAX_MCP_OUTPUT_TOKENS` (25k by default; the indexer launch
/// raises it, `CLAUDE_NO_BUILTIN_TOOLS_ENV`). myKG packs whole chunks into a batch up to `batch_token_target`, and a chunk bigger than the target is a batch of
/// its own: with the shipped 25k-token window one long article would be a 25k-token task. Chunks of 8k tokens and 12k-token batches keep every task's input ≤
/// 12k tokens (plus myKG's prompt and, once per chat, the step's instructions). `max_schema_proposals: 12` bounds Pass 1's harmonize call (it sends every
/// sampled proposal in one task).
pub const MYKG_CHUNK_TOKENS: i64 = 8000;
/// See [`MYKG_CHUNK_TOKENS`].
pub const MYKG_BATCH_TOKENS: i64 = 12000;

/// Name normalization (`normalize_names`, myKG 0.4.10 `name_normalizer.py`, `steps/step_normalize.py`) is the one step whose cost grows with the whole
/// knowledge base: every run that changes anything sends the inventory of EVERY extracted name, grouped by concept type, so the model can map surface forms
/// ("Alice", "A. Smith") to one canonical name.
///
/// What myKG lets us control, and why the cheaper-looking options are wrong:
/// - `enabled: false` on small updates (or `max_names_per_type` cut down for them) is NOT an option. Each run rebuilds `raw_extractions.json` from the per-entry
///   shards, which hold the names as extracted (not normalized), and rewrites `name_normalization.json` from this run's answers alone. A run without
///   normalization therefore UNDOES every earlier merge: aliases split back into duplicate concepts until the next full normalization. Quality would oscillate.
/// - Nothing in myKG makes it incremental: no "only new names" mode, no cross-run alias memory.
///
/// So the step always runs on every name, and the plugin makes it cheap through caching instead:
/// - `batch_token_target: 1` puts each concept type in a call of its own (myKG never splits a type; it packs whole types greedily up to the target). An answered
///   task is cached by its prompt, so a type whose names did not change costs nothing; with packed batches, one new name re-sent every type packed beside it, and
///   a type that grew shifted the packing of all the types after it.
/// - myKG's cache key also holds the call's label, `normalize_names batch i/n`, which moves when a type appears or the types reorder; the inbox broker therefore
///   answers a normalization task from an earlier answer to the identical prompt (`inbox.rs` `REUSABLE_STEPS`), label aside.
/// - Per call, the step's instructions reach a worker chat once per chat (the broker's dedup), so more, smaller calls add little beyond each type's own names.
///
/// Net effect: an update re-sends only the name lists of the types it touched (typically the few a new entry adds names to), not the whole inventory; quality is
/// unchanged, every name is still normalized against every other name of its type.
pub const MYKG_NORMALIZE_BATCH_TOKENS: i64 = 1;
/// Keeps one type's call within a tool result (myKG's own cap of 50k names would be a ~300k-token task no chat could read whole): names past the first
/// `MYKG_NORMALIZE_MAX_NAMES` of a type (myKG keeps them sorted, so alphabetically last) are not normalized: only ever a concern for a type with thousands of
/// distinct names.
const MYKG_NORMALIZE_MAX_NAMES: i64 = 6000;

/// Seconds a task waits for its `.done` (myKG `llm.timeout`).
pub const MYKG_TASK_TIMEOUT_SECONDS: i64 = 48 * 60 * 60;

/// myKG's concurrent LLM calls for `concurrency` worker chats: 3 × concurrency, at least 4. myKG reads it when it starts, so a run whose chats need more
/// relaunches its child (`service.rs`).
pub fn mykg_max_workers(concurrency: i64) -> i64 {
    concurrency.max(KNOWLEDGE_CONCURRENCY_MIN).saturating_mul(3).max(4)
}

/// What varies in the config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MykgConfigOptions {
    /// Worker chats at once (`KnowledgeSettings::concurrency`).
    pub concurrency: i64,
    /// Informational only (the worker chats' model); "sonnet" when `None` or blank.
    pub model: Option<String>,
}

/// The config document (a plain object; [`render_mykg_config`] writes it as YAML).
pub fn build_mykg_config(options: &MykgConfigOptions) -> Value {
    todo!()
}

/// The YAML text. Every string is quoted, so a value never changes type on the way through PyYAML.
pub fn render_mykg_config(options: &MykgConfigOptions) -> Result<String> {
    todo!()
}

/// Writes `<mykg_dir>/mykg_config.yaml` atomically (temp + rename). Returns its path.
pub async fn write_mykg_config(mykg_dir: &str, options: &MykgConfigOptions) -> Result<String> {
    todo!()
}
