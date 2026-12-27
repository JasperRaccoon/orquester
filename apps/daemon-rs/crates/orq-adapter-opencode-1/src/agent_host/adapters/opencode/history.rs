//! Port of apps/daemon/src/agent-host/adapters/opencode/history.ts
//!
//! Agent host: replaying an OpenCode conversation that this host never saw (E6, `AgentAdapter.projectHistory`).
//!
//! A thread adopted from a `ses_…` the daemon did not drive has no `events.ndjson` behind it: the transcript lives only in OpenCode's
//! own store. `GET /session/:id/message` is that store, and `readThread` already reads it, so this turns that snapshot into the same
//! `RuntimeEvent`s a live turn produces, and the timeline folds history and live traffic through one path.
//!
//! **Pure and synchronous.** No HTTP, no clock, no ids beyond the ones the caller supplies.
//!
//! Three things it deliberately does NOT do:
//! - **No usage.** Every replayed turn carries `tokenUsage {usageStatus: "unavailable"}`. The `step-finish` parts do hold token counts,
//!   but attributing them to a turn needs the live ownership bookkeeping of `state.rs`; a number made up here would put a wrong cost in
//!   the UI.
//! - **No requests.** An approval answered days ago is not actionable, and replaying `request.opened` would re-open a card nothing can
//!   resolve.
//! - **No deltas.** History is complete text; it arrives as finished `item.completed` rows rather than a stream of `content.delta`.
use super::normalize::to_tool_lifecycle_item_type;
use indexmap::{IndexMap, IndexSet};
use orq_adapters_1::agent_host::adapters::attachment_lines::strip_attachment_path_lines;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::strip_fork_handoff;
use orq_agent_host_orchestration_1::agent_host::orchestration::pending_wake::is_host_restart_prompt;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ItemLifecyclePayload, ProviderRefs, RuntimeEvent, RuntimeEventBase, RuntimeEventBody, RuntimeEventRaw,
    RuntimeEventRawSource, RuntimeItemStatus, RuntimeTurnState, ThreadSnapshot, TurnCompletedPayload, TurnStartedPayload, TurnTokenUsage,
    TurnTokenUsageStatus,
};
use rt::date::Date;
use rt::json::get_str;
use serde_json::{Map, Value};
use std::rc::Rc;

/// What a replay takes from its caller.
#[derive(Clone)]
pub struct ProjectHistoryContext {
    pub event_id: Rc<dyn Fn() -> String>,
    /// Fallback stamp for an item whose own `time` the provider did not record.
    pub now_iso: Rc<dyn Fn() -> String>,
}

/// The `raw.source` every replayed event carries, so a consumer can tell a reconstructed row from one this host actually observed. The
/// shared [`RuntimeEventRawSource::Historical`] (§4.2): the host tests that literal to decide what must not raise attention, fire a push
/// or move a live turn, so a second spelling would silently make every replayed row look live.
const OPENCODE_HISTORY_SOURCE: RuntimeEventRawSource = RuntimeEventRawSource::Historical;

fn is_message_info(value: &&Value) -> bool {
    get_str(value, &["id"]).is_some() && matches!(role_of(value), Some("user" | "assistant"))
}

fn role_of(info: &Value) -> Option<&str> {
    get_str(info, &["role"])
}

fn is_part(value: &&Value) -> bool {
    get_str(value, &["type"]).is_some() && get_str(value, &["messageID"]).is_some()
}

fn iso_from_epoch_ms(value: Option<&Value>) -> Option<String> {
    Date::new(value?.as_f64()?).to_json()
}

/// The best timestamp a message carries: when it completed, else when created.
fn message_time(info: &Value) -> Option<String> {
    let time = info.get("time")?;
    iso_from_epoch_ms(time.get("completed")).or_else(|| iso_from_epoch_ms(time.get("created")))
}

fn part_time(part: &Value) -> Option<String> {
    let of = |holder: &Value| Some(holder.get("time")?.as_object()?.clone());
    let time = of(part).or_else(|| of(part.get("state")?))?;
    iso_from_epoch_ms(time.get("end")).or_else(|| iso_from_epoch_ms(time.get("start")))
}

/// [`ThreadSnapshot`] → the events a live turn would have produced.
///
/// `items` is opaque by contract (§4.1), so this is the only place that knows the snapshot's OpenCode shape: `[userInfo?, assistantInfo,
/// ...parts]`, which is what `readThread` packs.
pub fn project_open_code_history(snapshot: &ThreadSnapshot, ctx: &ProjectHistoryContext) -> Vec<RuntimeEvent> {
    let mut events = vec![];
    let mut seen_turn_ids = IndexSet::new();

    for turn in &snapshot.turns {
        if turn.id.is_empty() || !seen_turn_ids.insert(turn.id.as_str()) {
            continue;
        }

        let infos: Vec<&Value> = turn.items.iter().filter(is_message_info).collect();
        let parts: Vec<&Value> = turn.items.iter().filter(is_part).collect();
        // A turn with nothing in it is not worth a pair of markers.
        if infos.is_empty() && parts.is_empty() {
            continue;
        }

        let assistant = infos.iter().copied().find(|info| role_of(info) == Some("assistant"));
        let model = assistant.and_then(model_slug_of);
        let started_at = infos.first().and_then(|info| message_time(info)).unwrap_or_else(|| (ctx.now_iso)());

        let base = |item_id: Option<&str>, created_at: Option<String>, payload: Option<&Value>| RuntimeEventBase {
            event_id: (ctx.event_id)(),
            thread_id: snapshot.thread_id.clone(),
            created_at: created_at.unwrap_or_else(|| started_at.clone()),
            turn_id: Some(turn.id.clone()),
            item_id: item_id.map(str::to_owned),
            provider_refs: Some(ProviderRefs { provider_turn_id: Some(turn.id.clone()), ..Default::default() }),
            raw: Some(RuntimeEventRaw {
                source: OPENCODE_HISTORY_SOURCE,
                method: None,
                message_type: None,
                payload: payload.cloned().unwrap_or_default(),
            }),
            ..Default::default()
        };

        events.push(RuntimeEvent::new(
            base(None, None, assistant.or(infos.first().copied())),
            RuntimeEventBody::TurnStarted(TurnStartedPayload { model, effort: None }),
        ));

        let role_by_id: IndexMap<&str, Option<&str>> = infos.iter().filter_map(|info| Some((get_str(info, &["id"])?, role_of(info)))).collect();
        for part in parts {
            let role = get_str(part, &["messageID"]).and_then(|id| role_by_id.get(id).copied().flatten());
            if let Some((item_id, payload)) = project_part(part, role) {
                events.push(RuntimeEvent::new(base(item_id, part_time(part), Some(part)), RuntimeEventBody::ItemCompleted(payload)));
            }
        }

        events.push(RuntimeEvent::new(
            base(None, assistant.and_then(message_time), assistant),
            RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
                // Replayed turns produce no usable per-turn usage: see the module header.
                token_usage: Some(TurnTokenUsage {
                    origin: rt::Origin::ordered(&["usageStatus"]),
                    ..TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, false)
                }),
                // History is, by definition, over. `Interrupted` would be a guess and would colour a settled row red for no reason.
                ..TurnCompletedPayload::new(RuntimeTurnState::Completed)
            }),
        ));
    }

    events
}

fn model_slug_of(info: &Value) -> Option<String> {
    let slug = |holder: &Value| Some(format!("{}/{}", get_str(holder, &["providerID"])?, get_str(holder, &["modelID"])?));
    slug(info).or_else(|| slug(info.get("model")?))
}

/// One part → at most one `item.completed`: its item id and its payload. Bookkeeping parts produce none.
fn project_part<'a>(part: &'a Value, role: Option<&str>) -> Option<(Option<&'a str>, ItemLifecyclePayload)> {
    let row = |item_type: CanonicalItemType, title: &str, detail: String| ItemLifecyclePayload {
        status: Some(RuntimeItemStatus::Completed),
        title: Some(title.to_owned()),
        detail: Some(detail),
        ..ItemLifecyclePayload::new(item_type)
    };
    let id = get_str(part, &["id"]);
    match get_str(part, &["type"])? {
        "text" => {
            let text = get_str(part, &["text"]).filter(|text| !text.is_empty())?;
            if role != Some("user") {
                // The agent's text was never the adapter's and stays as it is.
                return Some((id, row(CanonicalItemType::AssistantMessage, "Assistant message", text.to_owned())));
            }
            // A user message's SYNTHETIC text is the server's own, never typed by the user: in 1.18.32 the answer a background `task`
            // call prompts its session with (fixtures README observation 27). Live, no user text part is ever a row; replayed, it is none
            // either, and a prompt made only of such parts replays no "You" row at all.
            if part.get("synthetic") == Some(&Value::Bool(true)) {
                return None;
            }
            // The host's own prompt after a restart (the continuation, a missed wake): live, no message row either.
            if is_host_restart_prompt(text) {
                return None;
            }
            // OpenCode stores a prompt as the adapter SENT it, with any `Attached files:` block it appended (`attachment_lines.rs`):
            // provider input, not the user's own text.
            let shown = strip_attachment_path_lines(&strip_fork_handoff(text)).to_owned();
            Some((id, row(CanonicalItemType::UserMessage, "You", shown)))
        }
        "reasoning" => {
            let text = get_str(part, &["text"]).filter(|text| !text.is_empty())?;
            Some((id, row(CanonicalItemType::Reasoning, "Reasoning", text.to_owned())))
        }
        "tool" => {
            let tool = get_str(part, &["tool"]).unwrap_or_default();
            let call_id = get_str(part, &["callID"]);
            let state = part.get("state");
            let of_state = |key: &str| state?.get(key);
            let item_type = CanonicalItemType::from(to_tool_lifecycle_item_type(tool));
            let failed = of_state("status").and_then(Value::as_str) == Some("error");
            let detail = of_state(if failed { "error" } else { "output" }).and_then(Value::as_str).filter(|detail| !detail.is_empty());
            let input = of_state("input");
            let command = input.and_then(|input| input.get("command")).filter(|command| command.is_string());

            let mut data = Map::new();
            let mut set = |key: &str, value: Option<Value>| data.extend(value.map(|value| (key.to_owned(), value)));
            set("tool", Some(tool.into()));
            // The stable handle across a call's lifecycle (§5.1).
            set("toolUseId", call_id.map(Value::from));
            set("state", state.cloned());
            set("command", command.cloned());
            if item_type == CanonicalItemType::FileChange {
                set("input", input.cloned());
            }

            Some((
                call_id,
                ItemLifecyclePayload {
                    status: Some(if failed { RuntimeItemStatus::Failed } else { RuntimeItemStatus::Completed }),
                    title: Some(of_state("title").and_then(Value::as_str).unwrap_or(tool).to_owned()),
                    detail: detail.map(str::to_owned),
                    data: Some(data.into()),
                    ..ItemLifecyclePayload::new(item_type)
                },
            ))
        }
        // `step-start` / `step-finish` / `snapshot` are the provider's own bookkeeping: they were never timeline rows live either.
        _ => None,
    }
}
