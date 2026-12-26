//! Port of apps/daemon/src/agent-host/session-tools/secret-redaction.ts
//!
//! Agent host: keeping session-tool secrets out of everything the host persists (design `2026-10-14-agent-visuals-and-session-tools-design.md` §5
//! "Secrets"; where the value goes: `@orquester/api` `secret-requests.ts`).
//!
//! A tool whose definition names `secret_result_keys` (`request_secret`) hands the agent a value it must use and the thread must never keep. The
//! value reaches the provider through this host, and comes back through it: the provider records the result in its conversation and reports the
//! call, and an agent may repeat the value later (a command line, a message, streamed output). So before any of a thread's events reaches the store
//! (and so `events.ndjson`, the item and tool-output reads, the SQLite index and search, the external `/mcp` transcript, every client stream) and
//! before any of its frames reaches `raw.ndjson`:
//!
//! - **by shape**: `strip_secret_request_values` drops the value from any `request_secret` result in an MCP call row or a raw frame; no memory
//!   needed, so it holds across a host restart too;
//! - **by value**: the values handed to the thread in this host process are held in memory (until the thread is released or the host exits) and
//!   masked wherever they occur exactly. The policy ([`is_distinctive_secret`]): any value is masked inside MCP call rows (they are about the
//!   secret); only a DISTINCTIVE value (at least [`SECRET_SCRUB_MIN_CHARS`] characters of two or more character classes, or
//!   [`SECRET_SCRUB_LONG_CHARS`] of any) is masked elsewhere: in other runtime events, in raw frames, and in streamed text. A short or plain-word
//!   value ("password1" is distinctive, "password" is not) would shred the transcript wherever the word appears; such values rely on the shape
//!   strip alone. Masking replaces exact occurrences only, so nothing a user wrote is touched unless it holds the exact value;
//! - **streamed text** (assistant and reasoning deltas, tool output) is masked AFTER ingestion joins the chunks into the rows it writes
//!   ([`SessionSecretRedactor::mask_outgoing`]), holding back the tail that could still begin a value until the next chunk, the stream's end or the
//!   thread's flush, so a value split across chunks or flushes is caught.
//!
//! Every path fails closed: an MCP call row or a raw frame that cannot be walked is replaced by `SECRET_REDACTED_TEXT`, never kept.
//!
//! An MCP call is any MCP tool's row: `mcp_tool_call`, and a Grok `use_tool` call of a third-party server (`data.vendorTool: "use_tool"`,
//! `rawOutput.type "MCP"`), which is where an MCP App's call lands. An MCP App's snapshot ([`SessionSecretRedactor::mask_text`]) and its proxied
//! requests' answers ([`SessionSecretRedactor::mask_value`]) are masked too.
//!
//! Thread lineage (spec §6): a fork's child is LINKED to its parent ([`SessionSecretRedactor::link`]): it never holds the parent's values itself, but
//! its rows are masked with the parent's while the host holds them, so the conversation it carries over (a native fork replays the parent's turns from
//! the provider's own transcript) reads as the parent's masked records do.
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_agent_host_ingestion_2::agent_host::ingestion::IngestionSecrets;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::OrchestratorSecrets;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::Result;
use serde_json::Value;
use std::borrow::Cow;
use std::rc::Rc;

/// A value at least this long, of two or more character classes, is masked everywhere. UTF-16 units.
pub const SECRET_SCRUB_MIN_CHARS: usize = 8;
/// A value at least this long is masked everywhere whatever its characters. UTF-16 units.
pub const SECRET_SCRUB_LONG_CHARS: usize = 16;

/// The by-value policy: is this value safe to mask wherever it occurs in a thread?
pub fn is_distinctive_secret(_value: &str) -> bool {
    todo!()
}

/// `value` with every occurrence of `values` in its strings masked; borrowed when none occurs. Fails past the depth bound (callers fail closed).
pub fn mask_secret_values<'a>(_value: &'a Value, _values: &[String]) -> Result<Cow<'a, Value>> {
    todo!()
}

/// The secrets the host's threads were handed, and the masking of what each thread persists. One per host, used as `Rc<SessionSecretRedactor>`; as
/// `Rc<dyn IngestionSecrets>` it is ingestion's, as `Rc<dyn OrchestratorSecrets>` the orchestrator's.
#[derive(Default)]
pub struct SessionSecretRedactor {}

impl SessionSecretRedactor {
    /// A redactor that holds nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember values handed to `thread_id`. Call BEFORE the provider can see them.
    pub fn remember(&self, _thread_id: &str, _values: &[String]) {
        todo!()
    }

    /// Drop what `thread_id` holds (the thread was released or deleted), held-back tails and its link included.
    pub fn forget(&self, _thread_id: &str) {
        todo!()
    }

    /// `thread_id` is a fork of `parent_thread_id`: its rows are masked with the parent's values (and its ancestors'), read live, never copied into
    /// the child, which holds only what a tool hands it. Call before the child's first event (its history replay).
    pub fn link(&self, _thread_id: &str, _parent_thread_id: &str) {
        todo!()
    }

    /// An MCP answer bound for one of the thread's MCP Apps (a proxied tool call or resource read): every value masked, as in an MCP call row, and a
    /// `request_secret` result stripped. Fails closed.
    pub fn mask_value(&self, _thread_id: &str, _value: Value) -> Value {
        todo!()
    }

    /// A document the thread stores outside its events (an MCP App's snapshot): its distinctive values masked, as in a raw frame.
    pub fn mask_text(&self, _thread_id: &str, _text: &str) -> String {
        todo!()
    }

    /// A runtime event as ingestion may see it. The same `Rc` when nothing changed.
    pub fn redact_event(&self, _event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent> {
        todo!()
    }

    /// A provider frame as `raw.ndjson` may keep it, borrowed when nothing changed. Fails closed.
    pub fn redact_frame<'a>(&self, _thread_id: &str, _frame: &'a Value) -> Cow<'a, Value> {
        todo!()
    }

    /// The rows ingestion is about to write, with streamed text masked across chunks: each assistant/reasoning message and each tool's output stream
    /// is joined with the tail held back from its previous chunk, masked, and written up to the longest tail that could still begin a value. A tail
    /// is released when its stream ends (the message's closing row, the tool's next non-output row) or, with `final_`, at the thread's flush.
    /// `mint_id` names a release row. A row it cannot handle is passed on masked whole.
    pub fn mask_outgoing(
        &self,
        _thread_id: &str,
        _events: Vec<AppendableDomainEvent>,
        _mint_id: &dyn Fn() -> String,
        _final_: bool,
    ) -> Vec<AppendableDomainEvent> {
        todo!()
    }
}

impl IngestionSecrets for SessionSecretRedactor {
    fn redact_event(&self, event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent> {
        SessionSecretRedactor::redact_event(self, event)
    }
    fn mask_outgoing(&self, thread_id: &str, events: Vec<AppendableDomainEvent>, mint_id: &dyn Fn() -> String, final_: bool) -> Vec<AppendableDomainEvent> {
        SessionSecretRedactor::mask_outgoing(self, thread_id, events, mint_id, final_)
    }
    fn forget(&self, thread_id: &str) {
        SessionSecretRedactor::forget(self, thread_id);
    }
}

impl OrchestratorSecrets for SessionSecretRedactor {
    fn link(&self, thread_id: &str, parent_thread_id: &str) {
        SessionSecretRedactor::link(self, thread_id, parent_thread_id);
    }
    fn mask_value(&self, thread_id: &str, value: Value) -> Value {
        SessionSecretRedactor::mask_value(self, thread_id, value)
    }
}
