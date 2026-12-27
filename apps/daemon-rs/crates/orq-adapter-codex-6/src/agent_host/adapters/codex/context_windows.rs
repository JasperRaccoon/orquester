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
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderModel, ProviderModelAutoCompact};
use rt::abort::AbortSignal;
use rt::{Env, Error, Result, json};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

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

fn positive(value: Option<&Value>) -> Option<f64> {
    value.and_then(json::num).filter(|value| value.is_finite() && *value > 0.0)
}

/// `codex debug models`' JSON as windows by model slug. Rows without a window are left out. Fails on text that is not JSON.
pub fn parse_codex_context_windows(stdout: &str) -> Result<CodexContextWindows> {
    let mut out = CodexContextWindows::new();
    let parsed = json::parse(stdout)?;
    for row in json::get_array(&parsed, &["models"]).into_iter().flatten() {
        let window = positive(row.get("context_window"));
        let Some(max_raw) = positive(row.get("max_context_window")).or(window) else { continue };
        let Some(slug) = json::get_str(row, &["slug"]) else { continue };
        out.insert(
            slug.to_owned(),
            CodexContextWindow {
                default_raw: window.unwrap_or(max_raw),
                max_raw,
                effective_percent: positive(row.get("effective_context_window_percent"))
                    .filter(|percent| *percent <= 100.0)
                    .unwrap_or(DEFAULT_EFFECTIVE_PERCENT),
            },
        );
    }
    Ok(out)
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
    let child = spawn_provider_child(SpawnProviderChildOptions {
        command: input.bin,
        args: vec!["debug".to_owned(), "models".to_owned()],
        env: input.env,
        cwd: input.cwd,
        kill_grace_ms: None,
    })?;
    // The bytes seen, and the ones kept: a chunk that would pass the cap is left out.
    let output = Rc::new(RefCell::new((0_usize, Vec::<u8>::new())));
    let sink = output.clone();
    child.stdout.on_data(move |chunk| {
        let (bytes, kept) = &mut *sink.borrow_mut();
        *bytes += chunk.len();
        if *bytes <= MAX_OUTPUT_BYTES {
            kept.extend_from_slice(chunk);
        }
    });
    child.stderr.resume();
    let exited = child.exited.clone();
    let deadline = DeadlineOptions::new("codex debug models", AGENT_HOST_DEADLINES.probe_ms).signal(input.signal);
    let ended = with_deadline(async move { Ok(exited.await) }, deadline).await;
    child.kill().await;
    match ended? {
        ChildExitReason::Exit { code: 0 } => {}
        ChildExitReason::Exit { code } => return Err(Error::new(format!("codex debug models ended with code {code}"))),
        reason => return Err(Error::new(format!("codex debug models ended with {}", reason.kind()))),
    }
    let (_, stdout) = output.take();
    parse_codex_context_windows(&String::from_utf8_lossy(&stdout))
}

/// `models` with what each one's autocompact limit can be, where the catalogue knows the model.
pub fn with_codex_auto_compact(models: &[ProviderModel], windows: &CodexContextWindows) -> Vec<ProviderModel> {
    let offered = models.iter().map(|model| {
        let Some(window) = windows.get(&model.slug) else { return model.clone() };
        let effective = |raw: f64| Some((raw * window.effective_percent / 100.0).floor() as i64);
        ProviderModel {
            auto_compact: Some(ProviderModelAutoCompact {
                key: model.slug.clone(),
                max_tokens: effective(window.max_raw),
                default_tokens: effective(window.default_raw),
                origin: rt::Origin::new(),
            }),
            ..model.clone()
        }
    });
    offered.collect()
}

/// The thread config that gives a model `tokens` of effective context. The CLI compacts at 90% of the raw window; saying so keeps a
/// `model_auto_compact_token_limit` in the user's `config.toml` from compacting earlier than the limit chosen here.
pub fn codex_auto_compact_config(tokens: i64, window: Option<&CodexContextWindow>) -> CodexAutoCompact {
    let percent = window.map_or(DEFAULT_EFFECTIVE_PERCENT, |window| window.effective_percent);
    let raw = (tokens as f64 * 100.0 / percent).ceil();
    CodexAutoCompact { model_context_window: raw as i64, model_auto_compact_token_limit: (raw * 0.9).floor() as i64 }
}

#[cfg(test)]
#[path = "context_windows_test.rs"]
mod context_windows_test;
