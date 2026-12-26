//! Port of apps/daemon/src/agent-host/adapters/codex/items.ts
//!
//! Codex adapter: `ThreadItem` → `item.*` classification (spec §4.2).
//!
//! T3 classifies on a **substring heuristic over a de-camel-cased type name** (`apps/server/src/provider/Layers/CodexAdapter.ts:633-663`).
//! This file deliberately does not: the generated bindings give a closed union, so an item type a protocol release adds is a compile error
//! here rather than a row silently landing in the wrong bucket. What the heuristic had going for it, never failing at run time, is kept by
//! answering `unknown` plus a warning for a type string this build does not know, so an older host still renders a newer CLI.
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::ThreadItem;
use orq_api_agent_chat_13::api_pkg::agent_chat::{CanonicalItemType, RuntimeItemStatus};
use serde_json::Value;

/// One item of a Codex turn.
pub type CodexThreadItem = ThreadItem;

/// What [`classify_item`] says of one item.
#[derive(Clone, Debug, PartialEq)]
pub struct ClassifiedItem {
    pub item_type: CanonicalItemType,
    pub status: Option<RuntimeItemStatus>,
    pub title: Option<String>,
    pub detail: Option<String>,
    /// The slimmed provider payload put on `item.*`'s `data`.
    pub data: Option<Value>,
    /// `data` keeps only a head of the item's output: a command's `aggregatedOutput` past [`COMMAND_OUTPUT_MAX_BYTES`]. Rides the item event
    /// as its `truncated` (§5.6), so no reader takes the head for the whole.
    pub truncated: bool,
    /// Set when the type string is not in this build's catalogue (§10).
    pub unknown_type: Option<String>,
}

impl ClassifiedItem {
    /// An item of this type, with nothing else to say of it.
    pub fn new(item_type: CanonicalItemType) -> Self {
        Self { item_type, status: None, title: None, detail: None, data: None, truncated: false, unknown_type: None }
    }
}

/// The most of a command's `aggregatedOutput` a completion stores, in UTF-8 bytes: 64 KiB. The fold holds every retained row's payload whole,
/// in the host's memory and in `state.json`, and a call's completion is at most every other row of a window (its start is one too), so this
/// bounds what stored output can add to a thread at about 275 × 64 KiB (≈ 17 MiB) in the parent's window (500 rows + 50 slack) and about
/// 1 100 × 64 KiB (≈ 69 MiB) across agents (2 000 + 200), the worst case. The wire never carries it: the slimmer cuts the field to its first
/// line. It is about twice the 30 000 characters of a Bash call's output Claude Code hands back by default (`BASH_MAX_OUTPUT_LENGTH`), which
/// a Claude completion stores whole.
const COMMAND_OUTPUT_MAX_BYTES: usize = 64 * 1024;

/// The item's own `id`: TS's `item.id`, whatever its type. Empty when an item this build does not know carries none.
pub fn codex_item_id(item: &CodexThreadItem) -> &str {
    match item {
        ThreadItem::UserMessage(item) => &item.id,
        ThreadItem::HookPrompt(item) => &item.id,
        ThreadItem::AgentMessage(item) => &item.id,
        ThreadItem::FunctionCallOutput(item) => &item.id,
        ThreadItem::Plan(item) => &item.id,
        ThreadItem::Reasoning(item) => &item.id,
        ThreadItem::CommandExecution(item) => &item.id,
        ThreadItem::FileChange(item) => &item.id,
        ThreadItem::McpToolCall(item) => &item.id,
        ThreadItem::DynamicToolCall(item) => &item.id,
        ThreadItem::CollabAgentToolCall(item) => &item.id,
        ThreadItem::SubAgentActivity(item) => &item.id,
        ThreadItem::WebSearch(item) => &item.id,
        ThreadItem::ImageView(item) => &item.id,
        ThreadItem::Sleep(item) => &item.id,
        ThreadItem::ImageGeneration(item) => &item.id,
        ThreadItem::EnteredReviewMode(item) => &item.id,
        ThreadItem::ExitedReviewMode(item) => &item.id,
        ThreadItem::ContextCompaction(item) => &item.id,
        ThreadItem::Unrecognized(item) => item.get("id").and_then(Value::as_str).unwrap_or_default(),
    }
}

/// Classify one item. An `agentMessage` whose phase is `commentary` is the running "I'll do X next" narration, not the answer (fixtures
/// README observation 18): it is an `assistant_message` with the phase in `data.phase`, which is where ingestion reads it. `detail` mirrors
/// it (`detail: "commentary"`) and is dropped as a marker only because it equals `data.phase`. The message text is not forwarded: it is built
/// from `item/agentMessage/delta`. Were `item.text` ever forwarded, it would belong in `data.text`, which ingestion always reads as text.
///
/// `session_tools_server`: the name the session registered OUR server under (`orquester`, or an alternate where the thread's config has its
/// own `orquester`); `None` when unknown (history), then the spelling decides.
pub fn classify_item(item: &CodexThreadItem, session_tools_server: Option<&str>) -> ClassifiedItem {
    todo!()
}
