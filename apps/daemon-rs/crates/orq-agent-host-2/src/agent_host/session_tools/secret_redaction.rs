//! Port of apps/daemon/src/agent-host/session-tools/secret-redaction.ts
//!
//! Agent host: keeping session-tool secrets out of everything the host
//! persists (where the value goes: `@orquester/api` `secret-requests.ts`).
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
//! - **streamed text** (assistant and reasoning deltas, tool output, plans) is masked AFTER ingestion joins the chunks into the rows it writes
//!   ([`SessionSecretRedactor::mask_outgoing`]), holding back the tail that could still begin a value until the next chunk, the stream's end or the
//!   thread's flush, so a value split across chunks or flushes is caught.
//!
//! Every path fails closed: an MCP call row or a raw frame that cannot be walked is replaced by `SECRET_REDACTED_TEXT`, never kept.
//!
//! An MCP call is any MCP tool's row: `mcp_tool_call`, and a Grok `use_tool` call of a third-party server (`data.vendorTool: "use_tool"`,
//! `rawOutput.type "MCP"`), which is where an MCP App's call lands. An MCP App's snapshot ([`SessionSecretRedactor::mask_text`]) and its proxied
//! requests' answers ([`SessionSecretRedactor::mask_value`]) are masked too.
//!
//! Thread lineage: a fork's child is LINKED to its parent ([`SessionSecretRedactor::link`]): it never holds the parent's values itself, but
//! its rows are masked with the parent's while the host holds them, so the conversation it carries over (a native fork replays the parent's turns from
//! the provider's own transcript) reads as the parent's masked records do.
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_1::agent_host::services::AppendableDomainEvent;
use orq_agent_host_ingestion_2::agent_host::ingestion::IngestionSecrets;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::OrchestratorSecrets;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, DomainEventBody, RuntimeContentStreamKind, RuntimeEvent, RuntimeEventBody, RuntimeWarningPayload, SECRET_REDACTED_TEXT, ThreadActivityAppendedPayload,
    ThreadActivityItem, ThreadMessageSentPayload, strip_secret_request_values,
};
use rt::{Error, Result, json, str16};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::rc::Rc;

/// A value at least this long, of two or more character classes, is masked everywhere. UTF-16 units.
pub const SECRET_SCRUB_MIN_CHARS: usize = 8;
/// A value at least this long is masked everywhere whatever its characters. UTF-16 units.
pub const SECRET_SCRUB_LONG_CHARS: usize = 16;

/// The by-value policy: is this value safe to mask wherever it occurs in a thread?
pub fn is_distinctive_secret(value: &str) -> bool {
    let length = str16::len(value);
    if length >= SECRET_SCRUB_LONG_CHARS {
        return true;
    }
    if length < SECRET_SCRUB_MIN_CHARS {
        return false;
    }
    let classes: [fn(char) -> bool; 4] =
        [|c| c.is_ascii_lowercase(), |c| c.is_ascii_uppercase(), |c| c.is_ascii_digit(), |c| !c.is_ascii_alphanumeric()];
    classes.into_iter().filter(|class| value.contains(*class)).count() >= 2
}

const MAX_DEPTH: usize = 64;

/// An event's payload fields that say what it is and which row it belongs to: the protocol's own vocabulary and ids. Masking one would lose the row
/// or part it from its call, so a value that occurs in them is left there.
const PROTOCOL_FIELDS: &[&str] = &[
    "agentId",
    "agentKind",
    "class",
    "decision",
    "exitKind",
    "hookId",
    "itemType",
    "outcome",
    "parentAgentId",
    "parentToolUseId",
    "requestType",
    "requestingAgentId",
    "responseMode",
    "state",
    "status",
    "streamKind",
    "taskId",
    "toolUseId",
];

/// `text` with every occurrence of `values` masked, one value after the other; borrowed when none occurs.
fn replace_all<'a>(text: &'a str, values: &[String]) -> Cow<'a, str> {
    let mut out = Cow::Borrowed(text);
    for value in values {
        if out.contains(value.as_str()) {
            out = Cow::Owned(out.replace(value.as_str(), SECRET_REDACTED_TEXT));
        }
    }
    out
}

/// `value` with every occurrence of `values` in its strings masked; borrowed when none occurs. Fails past the depth bound (callers fail closed).
pub fn mask_secret_values<'a>(value: &'a Value, values: &[String]) -> Result<Cow<'a, Value>> {
    if values.is_empty() {
        return Ok(Cow::Borrowed(value));
    }
    Ok(mask(value, values, 0, &[], &too_deep)?.map_or(Cow::Borrowed(value), Cow::Owned))
}

fn too_deep() -> Result<Value> {
    Err(Error::new(""))
}

/// The streams ingestion joins into rows [`SessionSecretRedactor::mask_outgoing`] masks.
const JOINED_STREAMS: &[RuntimeContentStreamKind] = &[
    RuntimeContentStreamKind::AssistantText,
    RuntimeContentStreamKind::ReasoningText,
    RuntimeContentStreamKind::ReasoningSummaryText,
    RuntimeContentStreamKind::PlanText,
    RuntimeContentStreamKind::CommandOutput,
    RuntimeContentStreamKind::FileChangeOutput,
];

/// A chunk whose text is masked once joined. Masked alone, a value that ends in it would hide that a longer value it begins goes on in the next
/// chunk.
fn is_joined_chunk(event: &RuntimeEvent) -> bool {
    matches!(event.body, RuntimeEventBody::TurnProposedDelta(_))
        || event.as_content_delta().is_some_and(|delta| JOINED_STREAMS.contains(&delta.payload.stream_kind))
}

/// `original`, `event` as JSON, with its payload and its raw frame's masked, `None` when it stays as it is; its envelope, [`PROTOCOL_FIELDS`] and a
/// joined chunk's text stay. Fails as [`mask_secret_values`].
fn mask_event(event: &RuntimeEvent, original: &Value, values: &[String]) -> Result<Option<Value>> {
    let mut out: Option<Value> = None;
    for (at, depth, keep) in [("/payload", 1, PROTOCOL_FIELDS), ("/raw/payload", 2, &[])] {
        if depth == 1 && is_joined_chunk(event) {
            continue;
        }
        let Some(entry) = original.pointer(at) else { continue };
        if let Some(next) = mask(entry, values, depth, keep, &too_deep)?
            && let Some(place) = out.get_or_insert_with(|| original.clone()).pointer_mut(at)
        {
            *place = next;
        }
    }
    Ok(out)
}

/// The masked value; `None` when it stays as it is. `keep` names the text fields of `value` itself, not of what it holds, that stay as they are.
/// `past_depth` says what stands for a list or an object past the depth bound.
fn mask(value: &Value, values: &[String], depth: usize, keep: &[&str], past_depth: &dyn Fn() -> Result<Value>) -> Result<Option<Value>> {
    match value {
        Value::String(text) => Ok(match replace_all(text, values) {
            Cow::Borrowed(_) => None,
            Cow::Owned(masked) => Some(Value::String(masked)),
        }),
        Value::Array(_) | Value::Object(_) if depth > MAX_DEPTH => past_depth().map(Some),
        Value::Array(items) => {
            let mut out: Option<Vec<Value>> = None;
            for (index, entry) in items.iter().enumerate() {
                if let Some(next) = mask(entry, values, depth + 1, &[], past_depth)? {
                    out.get_or_insert_with(|| items.clone())[index] = next;
                }
            }
            Ok(out.map(Value::Array))
        }
        Value::Object(fields) => {
            let mut out: Option<Map<String, Value>> = None;
            for (key, entry) in fields {
                if entry.is_string() && keep.contains(&key.as_str()) {
                    continue;
                }
                if let Some(next) = mask(entry, values, depth + 1, &[], past_depth)? {
                    out.get_or_insert_with(|| fields.clone()).insert(key.clone(), next);
                }
            }
            Ok(out.map(Value::Object))
        }
        _ => Ok(None),
    }
}

/// Where `after`, a masked copy of `before`, differs from it: the place as a JSON pointer, and what stands there now.
fn changes(before: &Value, after: &Value, at: &str, out: &mut Vec<(String, Value)>) {
    match (before, after) {
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                changes(a, b, &format!("{at}/{index}"), out);
            }
        }
        (Value::Object(a), Value::Object(b)) if a.len() == b.len() => {
            for (key, a) in a {
                if let Some(b) = b.get(key) {
                    changes(a, b, &format!("{at}/{}", key.replace('~', "~0").replace('/', "~1")), out);
                }
            }
        }
        (a, b) if a != b => out.push((at.to_owned(), b.clone())),
        _ => {}
    }
}

/// `event`, which reads as a runtime event, with each change made that leaves it one. TS keeps whatever string a mask leaves; here a field of a
/// closed vocabulary beside [`PROTOCOL_FIELDS`] (a warning's `reason`) reads only as one of its literals, so a mask that hits one is not made: that
/// literal is the protocol's, not the secret.
fn with_changes(event: &mut Value, changes: Vec<(String, Value)>) {
    for (at, next) in changes {
        let mut attempt = event.clone();
        let Some(place) = attempt.pointer_mut(&at) else { continue };
        *place = next;
        if json::from_ref::<RuntimeEvent>(&attempt).is_ok() {
            *event = attempt;
        }
    }
}

fn is_mcp_call_event(event: &RuntimeEvent) -> bool {
    let Some(item) = event.as_item_lifecycle() else { return false };
    if item.payload.item_type == CanonicalItemType::McpToolCall {
        return true;
    }
    // Grok reaches every MCP tool through `use_tool`; a third-party server's call (an MCP App's included) keeps its vendor kind, not
    // `mcp_tool_call`.
    item.payload
        .data
        .as_ref()
        .is_some_and(|data| json::get_str(data, &["vendorTool"]) == Some("use_tool") || json::get_str(data, &["rawOutput", "type"]) == Some("MCP"))
}

/// One stream's held-back tail, unmasked, and the last row it came in, to release it as.
struct Carry {
    text: String,
    template: AppendableDomainEvent,
}

/// A call's output stream, by its call alone: a call whose output arrives under two stream kinds (a command's output and its file-change output,
/// say) can split one value across them, so the held tail joins whichever chunk of the call comes next, and is released as that chunk's row.
///
/// The key, and the chunk's text.
fn output_key(activity: &ThreadActivityItem) -> Option<(String, &str)> {
    if activity.activity_kind != "tool.output" {
        return None;
    }
    let delta = json::get_str(&activity.payload, &["delta"])?;
    Some((output_key_of(tool_use_id_of(activity)?), delta))
}

fn output_key_of(tool_use_id: &str) -> String {
    format!("o:{tool_use_id}")
}

fn tool_use_id_of(activity: &ThreadActivityItem) -> Option<&str> {
    json::get_str(&activity.payload, &["toolUseId"])
}

/// A plan row's text: the whole plan so far, as each row replaces the one before it.
fn plan_markdown_of(activity: &ThreadActivityItem) -> Option<&str> {
    matches!(activity.activity_kind.as_str(), "turn.proposed.delta" | "turn.proposed.completed")
        .then(|| json::get_str(&activity.payload, &["planMarkdown"]))
        .flatten()
}

/// The row that ENDS a call's output stream: its `tool.completed`, a denial, or any lifecycle row carrying a terminal status. A running call's
/// `tool.updated` / `tool.progress` rows interleave with its output chunks (OpenCode sends one per running frame, Codex a `patchUpdated`, Grok an
/// `item.updated`) and must NOT release the held tail: the next chunk may complete the value.
fn ends_tool_stream(activity: &ThreadActivityItem) -> bool {
    let kind = activity.activity_kind.as_str();
    if kind == "tool.completed" || kind == "tool.denied" {
        return true;
    }
    kind.starts_with("tool.") && matches!(json::get_str(&activity.payload, &["status"]), Some("completed" | "failed" | "declined"))
}

/// Fail closed for an event too deep to walk: its payload's top-level text is masked, every nested value is replaced; nothing unchecked is kept but
/// [`PROTOCOL_FIELDS`].
/// Where the payload's type takes no text in a nested value's place, that value is kept with its strings masked and what lies past the depth bound
/// replaced.
fn closed_event(event: &RuntimeEvent, values: &[String]) -> RuntimeEvent {
    let redacted = || Value::String(SECRET_REDACTED_TEXT.to_owned());
    let mut out = json::to_value(event);
    let payload = json::get_object(&out, &["payload"]).cloned().unwrap_or_default();
    for (key, entry) in payload {
        let next = match &entry {
            Value::String(_) if PROTOCOL_FIELDS.contains(&key.as_str()) => continue,
            Value::String(text) => Value::String(replace_all(text, values).into_owned()),
            Value::Array(_) | Value::Object(_) => redacted(),
            _ => continue,
        };
        let mut attempt = out.clone();
        attempt["payload"][&key] = next;
        if json::from_ref::<RuntimeEvent>(&attempt).is_ok() {
            out = attempt;
            continue;
        }
        // Never fails: what is past the bound is replaced.
        if let Ok(Some(masked)) = mask(&entry, values, 0, &[], &|| Ok(redacted())) {
            let mut inner = vec![];
            changes(&entry, &masked, "", &mut inner);
            let at = format!("/payload/{}", key.replace('~', "~0").replace('/', "~1"));
            with_changes(&mut out, inner.into_iter().map(|(place, next)| (format!("{at}{place}"), next)).collect());
        }
    }
    json::from_value(out).unwrap_or_else(|_| {
        let mut base = event.base.clone();
        base.raw = None;
        RuntimeEvent::new(base, RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message: SECRET_REDACTED_TEXT.to_owned(), ..Default::default() }))
    })
}

/// A message row with this text.
fn with_text(row: &AppendableDomainEvent, message: &ThreadMessageSentPayload, text: String) -> AppendableDomainEvent {
    AppendableDomainEvent { base: row.base.clone(), body: ThreadMessageSentPayload { text, ..message.clone() }.into() }
}

/// An activity row with this text in its payload's `field`.
fn with_payload_text(row: &AppendableDomainEvent, activity: &ThreadActivityItem, field: &str, text: String) -> AppendableDomainEvent {
    let mut activity = activity.clone();
    if let Value::Object(payload) = &mut activity.payload {
        payload.insert(field.to_owned(), Value::String(text));
    }
    AppendableDomainEvent { base: row.base.clone(), body: ThreadActivityAppendedPayload { activity: Rc::new(activity), origin: rt::Origin::new() }.into() }
}

/// The streams of one [`SessionSecretRedactor::mask_outgoing`], and what it writes.
struct Outgoing<'a> {
    values: &'a [String],
    /// The longest value. UTF-16 units.
    longest: usize,
    held: IndexMap<String, Carry>,
    mint_id: &'a dyn Fn() -> String,
    out: Vec<AppendableDomainEvent>,
}
impl Outgoing<'_> {
    /// `text` split at the tail that could still begin a value, what precedes it masked. The tail stays unmasked, as a value in it may be the beginning
    /// of a longer one; it never starts inside a value that is complete.
    fn split<'t>(&self, text: &'t str) -> (String, &'t str) {
        let masked = replace_all(text, self.values);
        // The longest tail first.
        let mut left = str16::len(text);
        for (at, c) in text.char_indices() {
            let (head, tail) = text.split_at(at);
            if left < self.longest && self.values.iter().any(|value| value.len() > tail.len() && value.starts_with(tail)) {
                let kept = replace_all(head, self.values);
                if format!("{kept}{}", replace_all(tail, self.values)) == masked {
                    return (kept.into_owned(), tail);
                }
            }
            left -= c.len_utf16();
        }
        (masked.into_owned(), "")
    }
    /// Join a chunk with its stream's held tail, and hold the next one.
    fn step(&mut self, key: &str, text: &str, template: &AppendableDomainEvent) -> String {
        let joined = format!("{}{text}", self.held.get(key).map_or("", |carry| &carry.text));
        let (kept, tail) = self.split(&joined);
        if tail.is_empty() {
            self.held.shift_remove(key);
        } else {
            self.held.insert(key.to_owned(), Carry { text: tail.to_owned(), template: template.clone() });
        }
        kept
    }
    fn release(&mut self, key: &str) {
        let Some(Carry { text, mut template }) = self.held.shift_remove(key) else { return };
        if text.is_empty() {
            return;
        }
        let text = replace_all(&text, self.values).into_owned();
        template.base.event_id = (self.mint_id)();
        let row = match &template.body {
            DomainEventBody::ThreadMessageSent(message) => {
                AppendableDomainEvent { body: ThreadMessageSentPayload { text, streaming: true, ..message.clone() }.into(), base: template.base }
            }
            DomainEventBody::ThreadActivityAppended(appended) => {
                let activity = ThreadActivityItem { id: (self.mint_id)(), ..(*appended.activity).clone() };
                with_payload_text(&template, &activity, "delta", text)
            }
            _ => return,
        };
        self.out.push(row);
    }
    fn take(&mut self, event: AppendableDomainEvent) {
        match &event.body {
            DomainEventBody::ThreadMessageSent(message) => {
                let key = format!("m:{}", message.message_id);
                if message.streaming {
                    let kept = self.step(&key, &message.text, &event);
                    // A row whose whole text is held back waits for the next; an empty row passes as it was.
                    if !kept.is_empty() || message.text.is_empty() {
                        self.out.push(with_text(&event, message, kept));
                    }
                } else {
                    self.release(&key);
                    let masked = replace_all(&message.text, self.values).into_owned();
                    self.out.push(with_text(&event, message, masked));
                }
                return;
            }
            DomainEventBody::ThreadActivityAppended(appended) => {
                let activity = &appended.activity;
                if activity.activity_kind == "tool.output" && activity.payload.is_null() {
                    // Unexpected shape: pass the row on masked whole rather than skip it. Too deep to check: nothing of it is kept.
                    let row = json::to_value(&event);
                    if let Ok(masked) = mask_secret_values(&row, self.values)
                        && let Ok(masked) = json::from_ref(&masked)
                    {
                        self.out.push(masked);
                    }
                    return;
                }
                if let Some((key, delta)) = output_key(activity) {
                    let kept = self.step(&key, delta, &event);
                    if !kept.is_empty() {
                        self.out.push(with_payload_text(&event, activity, "delta", kept));
                    }
                    return;
                }
                if let Some(markdown) = plan_markdown_of(activity) {
                    let running = activity.activity_kind == "turn.proposed.delta";
                    let text = if running { self.split(markdown).0 } else { replace_all(markdown, self.values).into_owned() };
                    // A plan whose whole text is held back waits for its next row.
                    if !str16::trim(&text).is_empty() {
                        self.out.push(with_payload_text(&event, activity, "planMarkdown", text));
                    }
                    return;
                }
                if let Some(tool_use_id) = tool_use_id_of(activity)
                    && ends_tool_stream(activity)
                {
                    self.release(&output_key_of(tool_use_id));
                }
            }
            _ => {}
        }
        self.out.push(event);
    }
}

/// The secrets the host's threads were handed, and the masking of what each thread persists. One per host, used as `Rc<SessionSecretRedactor>`; as
/// `Rc<dyn IngestionSecrets>` it is ingestion's, as `Rc<dyn OrchestratorSecrets>` the orchestrator's.
#[derive(Default)]
pub struct SessionSecretRedactor {
    by_thread: RefCell<IndexMap<String, IndexSet<String>>>,
    carries: RefCell<IndexMap<String, IndexMap<String, Carry>>>,
    /// A fork's child → its parent ([`Self::link`]).
    parents: RefCell<IndexMap<String, String>>,
}

impl SessionSecretRedactor {
    /// A redactor that holds nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember values handed to `thread_id`. Call BEFORE the provider can see them.
    pub fn remember(&self, thread_id: &str, values: &[String]) {
        let mut by_thread = self.by_thread.borrow_mut();
        for value in values {
            let trimmed = str16::trim(value);
            if trimmed.is_empty() {
                continue;
            }
            let set = by_thread.entry(thread_id.to_owned()).or_default();
            set.insert(value.clone());
            // A pasted value may carry stray spaces the agent will not repeat.
            set.insert(trimmed.to_owned());
        }
    }

    /// Drop what `thread_id` holds (the thread was released or deleted), held-back tails and its link included.
    pub fn forget(&self, thread_id: &str) {
        self.by_thread.borrow_mut().shift_remove(thread_id);
        self.carries.borrow_mut().shift_remove(thread_id);
        self.parents.borrow_mut().shift_remove(thread_id);
    }

    /// `thread_id` is a fork of `parent_thread_id`: its rows are masked with the parent's values (and its ancestors'), read live, never copied into
    /// the child, which holds only what a tool hands it. Call before the child's first event (its history replay).
    pub fn link(&self, thread_id: &str, parent_thread_id: &str) {
        if thread_id != parent_thread_id {
            self.parents.borrow_mut().insert(thread_id.to_owned(), parent_thread_id.to_owned());
        }
    }

    fn values_for(&self, thread_id: &str, every_value: bool) -> Vec<String> {
        let (by_thread, parents) = (self.by_thread.borrow(), self.parents.borrow());
        let mut all: IndexSet<&String> = IndexSet::new();
        let mut seen: IndexSet<&str> = IndexSet::new();
        // The thread's own values, then each ancestor's (a cycle or a long chain stops the walk).
        let mut next = Some(thread_id);
        while let Some(id) = next.filter(|id| !seen.contains(id) && seen.len() < 32) {
            seen.insert(id);
            all.extend(by_thread.get(id).into_iter().flatten());
            next = parents.get(id).map(String::as_str);
        }
        // Longest first, so a value that contains another is masked whole.
        let mut values: Vec<String> = all.into_iter().filter(|value| every_value || is_distinctive_secret(value)).cloned().collect();
        values.sort_by_key(|value| Reverse(str16::len(value)));
        values
    }

    /// Masked, then stripped; `SECRET_REDACTED_TEXT` for what is too deep to walk.
    fn closed_value<'a>(value: &'a Value, values: &[String]) -> Cow<'a, Value> {
        match mask_secret_values(value, values) {
            Ok(Cow::Borrowed(value)) => strip_secret_request_values(value),
            Ok(Cow::Owned(masked)) => {
                let stripped = match strip_secret_request_values(&masked) {
                    Cow::Owned(stripped) => Some(stripped),
                    Cow::Borrowed(_) => None,
                };
                Cow::Owned(stripped.unwrap_or(masked))
            }
            Err(_) => Cow::Owned(Value::String(SECRET_REDACTED_TEXT.to_owned())),
        }
    }

    /// An MCP answer bound for one of the thread's MCP Apps (a proxied tool call or resource read): every value masked, as in an MCP call row, and a
    /// `request_secret` result stripped. Fails closed.
    pub fn mask_value(&self, thread_id: &str, value: Value) -> Value {
        let changed = match Self::closed_value(&value, &self.values_for(thread_id, true)) {
            Cow::Owned(changed) => Some(changed),
            Cow::Borrowed(_) => None,
        };
        changed.unwrap_or(value)
    }

    /// A document the thread stores outside its events (an MCP App's snapshot): its distinctive values masked, as in a raw frame.
    pub fn mask_text(&self, thread_id: &str, text: &str) -> String {
        replace_all(text, &self.values_for(thread_id, false)).into_owned()
    }

    /// A runtime event as ingestion may see it ([`is_joined_chunk`]: [`Self::mask_outgoing`] masks those). The same `Rc` when nothing changed.
    pub fn redact_event(&self, event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent> {
        let mcp_call = is_mcp_call_event(&event);
        let values = self.values_for(&event.thread_id, mcp_call);
        if values.is_empty() && !mcp_call {
            return event;
        }
        let original = json::to_value(&*event);
        // Fail closed: an event that cannot be checked (any event of a thread holding a value, as masking is the only walk that fails, or an MCP row)
        // keeps its identity and top-level text, masked; nothing nested.
        let Ok(masked) = mask_event(&event, &original, &values) else { return Rc::new(closed_event(&event, &values)) };
        let mut changed = None;
        if let Some(masked) = masked {
            changed = Some(if json::from_ref::<RuntimeEvent>(&masked).is_ok() {
                masked
            } else {
                let (mut made, mut kept) = (vec![], original.clone());
                changes(&original, &masked, "", &mut made);
                with_changes(&mut kept, made);
                kept
            });
        }
        if mcp_call {
            let stripped = match strip_secret_request_values(changed.as_ref().unwrap_or(&original)) {
                Cow::Owned(stripped) => Some(stripped),
                Cow::Borrowed(_) => None,
            };
            changed = stripped.or(changed);
        }
        let Some(changed) = changed else { return event };
        Rc::new(json::from_value(changed).unwrap_or_else(|_| closed_event(&event, &values)))
    }

    /// A provider frame as `raw.ndjson` may keep it, borrowed when nothing changed. Fails closed.
    pub fn redact_frame<'a>(&self, thread_id: &str, frame: &'a Value) -> Cow<'a, Value> {
        Self::closed_value(frame, &self.values_for(thread_id, false))
    }

    /// The rows ingestion is about to write, with streamed text masked across chunks: each assistant/reasoning message and each tool's output stream
    /// is joined with the tail held back from its previous chunk, masked, and written up to the longest tail that could still begin a value. A tail
    /// is released when its stream ends (the message's closing row, the tool's next non-output row) or, with `final_`, at the thread's flush.
    /// `mint_id` names a release row. A plan's rows each carry the whole plan so far: a running one is written without that tail, the completed one
    /// whole. A row it cannot handle is passed on masked whole.
    pub fn mask_outgoing(
        &self,
        thread_id: &str,
        events: Vec<AppendableDomainEvent>,
        mint_id: &dyn Fn() -> String,
        final_: bool,
    ) -> Vec<AppendableDomainEvent> {
        let values = self.values_for(thread_id, false);
        let held = self.carries.borrow_mut().shift_remove(thread_id).unwrap_or_default();
        if values.is_empty() && held.is_empty() {
            return events;
        }
        let longest = values.iter().map(|value| str16::len(value)).max().unwrap_or(0);
        let mut outgoing = Outgoing { values: &values, longest, held, mint_id, out: Vec::with_capacity(events.len()) };
        for event in events {
            outgoing.take(event);
        }
        if final_ {
            let keys: Vec<String> = outgoing.held.keys().cloned().collect();
            for key in keys {
                outgoing.release(&key);
            }
        }
        if !outgoing.held.is_empty() {
            self.carries.borrow_mut().insert(thread_id.to_owned(), outgoing.held);
        }
        outgoing.out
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
