//! Port of apps/daemon/src/agent-host/adapters/codex/items.ts
//!
//! Codex adapter: `ThreadItem` → `item.*` classification (spec §4.2).
//!
//! T3 classifies on a **substring heuristic over a de-camel-cased type name** (`apps/server/src/provider/Layers/CodexAdapter.ts:633-663`).
//! This file deliberately does not: it matches the closed set of the generated `ThreadItem`, so an item type a protocol release adds never
//! lands silently in the wrong bucket. What the heuristic had going for it, never failing at run time, is kept by answering `unknown` plus
//! a warning for a type string this build does not know, so an older host still renders a newer CLI.
use super::image_generation::image_generation_failure_detail;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, MCP_APP_RESOURCE_SCHEME, RuntimeItemStatus, bound_session_tool_data, is_session_tools_server_name,
};
use rt::json;
use serde_json::{Map, Value, json};

/// One item of a Codex turn, as the frame or the rollout spelled it: TS only casts it to the generated `ThreadItem`, so a member that is
/// missing or odd costs that member, never the item.
pub type CodexThreadItem = Value;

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
    pub const fn new(item_type: CanonicalItemType) -> Self {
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

/// The item's `type`, or `None` when it has none that is a string.
pub fn codex_item_type(item: &CodexThreadItem) -> Option<&str> {
    item.get("type")?.as_str()
}

/// The item's own `id`: TS's `item.id`, whatever its type. Empty when it carries none.
pub fn codex_item_id(item: &CodexThreadItem) -> &str {
    item.get("id").and_then(Value::as_str).unwrap_or_default()
}

/// `value[key]`, `None` when it is `null` or not there: TS's `!== null` on a member the protocol always sends.
pub(super) fn present<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| !value.is_null())
}

/// `value[key]` when it is a string.
pub(super) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// `{ a: item.a, b: item.b }`: what the item does not carry is left out, as `undefined` is from JSON.
pub(super) fn pick(item: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|key| Some(((*key).to_owned(), item.get(*key)?.clone()))).collect()
}

/// Classify one item. An `agentMessage` whose phase is `commentary` is the running "I'll do X next" narration, not the answer (fixtures
/// README observation 18): it is an `assistant_message` with the phase in `data.phase`, which is where ingestion reads it. `detail` mirrors
/// it (`detail: "commentary"`) and is dropped as a marker only because it equals `data.phase`. The message text is not forwarded: it is built
/// from `item/agentMessage/delta`. Were `item.text` ever forwarded, it would belong in `data.text`, which ingestion always reads as text.
///
/// `session_tools_server`: the name the session registered OUR server under (`orquester`, or an alternate where the thread's config has its
/// own `orquester`); `None` when unknown (history), then the spelling decides.
pub fn classify_item(item: &CodexThreadItem, session_tools_server: Option<&str>) -> ClassifiedItem {
    let owned = |key: &str| text(item, key).map(str::to_owned);
    let status = || text(item, "status").and_then(RuntimeItemStatus::from_name);
    let data = |keys: &[&str]| Some(Value::Object(pick(item, keys)));
    let of = ClassifiedItem::new;

    match codex_item_type(item) {
        Some("userMessage") => of(CanonicalItemType::UserMessage),

        // A hook's injected prompt fragment: provider bookkeeping, never a row.
        Some("hookPrompt") => of(CanonicalItemType::Unknown),

        Some("agentMessage") => {
            ClassifiedItem { detail: owned("phase"), data: data(&["phase", "delivery", "questions"]), ..of(CanonicalItemType::AssistantMessage) }
        }

        Some("functionCallOutput") => {
            ClassifiedItem { title: owned("name"), data: data(&["name", "namespace"]), ..of(CanonicalItemType::DynamicToolCall) }
        }

        Some("plan") => ClassifiedItem { data: data(&["text"]), ..of(CanonicalItemType::Plan) },

        // Observed with EMPTY summary and content on this CLI even with `-c model_reasoning_summary=detailed`: a reasoning row must tolerate
        // having no text ever (fixtures README observation 18).
        Some("reasoning") => of(CanonicalItemType::Reasoning),

        Some("commandExecution") => {
            // The output arrives whole in `aggregatedOutput`, and for a command that never streams (`item/commandExecution/outputDelta`
            // fired in no capture, fixtures README observation 18) it is the only copy: `detail` is cut to a 180-character preview at
            // ingestion. So the completion keeps it, bounded, in `data.item.aggregatedOutput`, where `command_output_text` and the wire
            // slimmer already read Codex's output.
            let output = text(item, "aggregatedOutput");
            let bounded = output.map(bound_command_output);
            let mut data = pick(item, &["command", "cwd", "source", "commandActions", "exitCode", "durationMs"]);
            if let Some((text, _)) = bounded {
                data.insert("item".to_owned(), json!({ "aggregatedOutput": text }));
            }
            ClassifiedItem {
                status: status(),
                title: owned("command"),
                detail: output.map(str::to_owned),
                truncated: bounded.is_some_and(|(_, truncated)| truncated),
                data: Some(Value::Object(data)),
                ..of(CanonicalItemType::CommandExecution)
            }
        }

        Some("fileChange") => ClassifiedItem {
            status: status(),
            title: file_change_title(item.get("changes")),
            data: data(&["changes"]),
            ..of(CanonicalItemType::FileChange)
        },

        Some("mcpToolCall") => {
            let server = text(item, "server").unwrap_or_default();
            let ours = session_tools_server.map_or_else(|| is_session_tools_server_name(server), |name| server == name);
            let mut data = pick(item, &["server", "tool", "arguments", "readOnlyHint", "durationMs"]);
            // A session tool's result carries the reference fields its row renders from (design 2026-10-14 §1.5), and a call whose tool names
            // an MCP App resource (§3) replays its result into the app, so those results are kept; slimming keeps the references and
            // summarises the rest. Other servers' results stay out. An app's result is persisted bounded as a session tool's is (ingestion):
            // no image bytes, base64 blob or oversized string in `events.ndjson`; the model already had it whole.
            if let Some(result) = present(item, "result") {
                if ours {
                    data.insert("result".to_owned(), result.clone());
                } else if names_mcp_app_resource(item) {
                    data.insert("result".to_owned(), bound_session_tool_data(result).into_owned());
                }
            }
            // Provenance where the session knows it: a user's own `orquester` server is never ours.
            if session_tools_server.is_some() {
                data.insert("sessionToolsServer".to_owned(), ours.into());
            }
            ClassifiedItem {
                status: status(),
                title: Some(format!("{server}: {}", text(item, "tool").unwrap_or_default())),
                detail: present(item, "error").and_then(|error| text(error, "message")).map(str::to_owned),
                data: Some(Value::Object(data)),
                ..of(CanonicalItemType::McpToolCall)
            }
        }

        Some("dynamicToolCall") => {
            let tool = text(item, "tool").unwrap_or_default();
            ClassifiedItem {
                status: status(),
                title: Some(text(item, "namespace").map_or_else(|| tool.to_owned(), |namespace| format!("{namespace}: {tool}"))),
                data: data(&["tool", "namespace", "arguments"]),
                ..of(CanonicalItemType::DynamicToolCall)
            }
        }

        Some("collabAgentToolCall") => ClassifiedItem {
            status: collab_status(text(item, "status")),
            title: owned("tool"),
            detail: owned("prompt"),
            data: data(&["tool", "senderThreadId", "receiverThreadIds", "model", "reasoningEffort"]),
            ..of(CanonicalItemType::CollabAgentToolCall)
        },

        // Codex emits `subAgentActivity {agentPath:"/root"}` ABOUT THE ROOT THREAD; registering that as its own child made threads hang
        // "working" forever (§4.5 "Trap"). It is a task signal, never a timeline row.
        Some("subAgentActivity") => ClassifiedItem { data: data(&["kind", "agentThreadId", "agentPath"]), ..of(CanonicalItemType::Unknown) },

        Some("webSearch") => ClassifiedItem { title: owned("query"), data: data(&["query", "action"]), ..of(CanonicalItemType::WebSearch) },

        Some("imageView") => ClassifiedItem { title: owned("path"), data: data(&["path"]), ..of(CanonicalItemType::ImageView) },

        Some("sleep") => ClassifiedItem {
            title: Some(format!("sleep {}ms", item.get("durationMs").map_or_else(|| "undefined".to_owned(), json::string))),
            data: data(&["durationMs"]),
            ..of(CanonicalItemType::Unknown)
        },

        Some("imageGeneration") => {
            // Codex's own image tool (design 2026-11-10 §9.4): an inline image row. The picture (`result`, base64, or `savedPath`) never
            // rides the event: the session stores a completion's image as an attachment and puts its reference on `data.imageRef`
            // (`image_generation.rs`). Classified here alone (a start, history) the row has no image yet.
            let item_status = text(item, "status");
            let failed = item.get("failure") != Some(&Value::Null) || item_status == Some("failed");
            ClassifiedItem {
                status: Some(match item_status {
                    _ if failed => RuntimeItemStatus::Failed,
                    Some("completed") => RuntimeItemStatus::Completed,
                    _ => RuntimeItemStatus::InProgress,
                }),
                title: owned("revisedPrompt"),
                detail: failed.then(|| image_generation_failure_detail(item.get("failure"))),
                ..of(CanonicalItemType::ImageGeneration)
            }
        }

        // Classified and then dropped: the two review types stay in the closed enum, but nothing starts a review here (§4.2, §2).
        Some("enteredReviewMode") => of(CanonicalItemType::ReviewEntered),
        Some("exitedReviewMode") => of(CanonicalItemType::ReviewExited),

        // The ONLY signal that compaction happened: `thread/compacted` never fires on this CLI (fixtures README observation 8).
        Some("contextCompaction") => of(CanonicalItemType::ContextCompaction),

        unknown => ClassifiedItem { unknown_type: Some(unknown.unwrap_or("(no type)").to_owned()), ..of(CanonicalItemType::Unknown) },
    }
}

/// `text` whole when its UTF-8 fits [`COMMAND_OUTPUT_MAX_BYTES`], else its longest head that fits, cut on a character boundary; and whether
/// it was cut.
fn bound_command_output(text: &str) -> (&str, bool) {
    if text.len() <= COMMAND_OUTPUT_MAX_BYTES {
        return (text, false);
    }
    (&text[..text.floor_char_boundary(COMMAND_OUTPUT_MAX_BYTES)], true)
}

fn file_change_title(changes: Option<&Value>) -> Option<String> {
    let changes = changes.and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let Some(first) = changes.first() else { return Some("file change".to_owned()) };
    let path = text(first, "path");
    if changes.len() == 1 {
        return path.map(str::to_owned);
    }
    Some(format!("{} +{} more", path.unwrap_or_default(), changes.len() - 1))
}

/// `interrupted` has no `RuntimeItemStatus` equivalent; it settles as `failed`.
fn collab_status(status: Option<&str>) -> Option<RuntimeItemStatus> {
    match status? {
        "interrupted" => Some(RuntimeItemStatus::Failed),
        status => RuntimeItemStatus::from_name(status),
    }
}

/// Whether an `mcpToolCall`'s tool names an MCP App (`ui://`) resource, in either field Codex reports it.
fn names_mcp_app_resource(item: &CodexThreadItem) -> bool {
    let uri = present(item, "appContext").and_then(|app| present(app, "resourceUri")).or_else(|| item.get("mcpAppResourceUri"));
    uri.and_then(Value::as_str).is_some_and(|uri| uri.starts_with(MCP_APP_RESOURCE_SCHEME))
}

#[cfg(test)]
#[path = "completion_output_test.rs"]
mod completion_output_test;
