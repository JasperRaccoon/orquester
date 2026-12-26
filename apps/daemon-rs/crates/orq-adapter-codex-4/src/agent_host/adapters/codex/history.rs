//! Port of apps/daemon/src/agent-host/adapters/codex/history.ts
//!
//! Codex adapter: projecting a resumed thread's native history into runtime events (spec §4.5 "`readThread` must read the provider's native
//! history out-of-band"; §7.3 renders it; E2E finding E6).
//!
//! A resumed thread's timeline is otherwise empty: `thread/resume` hands back `turns: []` by design and the conversation is re-hydrated
//! through `thread/turns/list` (fixtures README obs. 17). That hydration produces `ThreadSnapshot`, which is opaque by contract: only the
//! adapter that made it knows how to read it, so the translation belongs here.
//!
//! **These events describe the past.** They carry the historical `raw.source` so nothing downstream mistakes a replayed row for live
//! traffic: no token usage is claimed (`unavailable`: the provider reports none per turn, and inventing one would double-count the thread),
//! and every turn is already settled.
use super::items::{classify_item, codex_item_type, text};
use super::normalise::RuntimeEventDraft;
use orq_adapters_1::agent_host::adapters::attachment_lines::strip_attachment_path_lines;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::strip_fork_handoff;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, ItemLifecyclePayload, ProviderRefs, RuntimeEventBody, RuntimeEventRaw, RuntimeEventRawSource, RuntimeItemStatus,
    RuntimeTurnState, ThreadSnapshot, TurnCompletedPayload, TurnStartedPayload, TurnTokenUsage, TurnTokenUsageStatus,
};
use rt::str16;
use serde_json::{Value, json};

/// A history turn claims no usage. The provider reports per-turn usage only on the live `thread/tokenUsage/updated` stream, and
/// `turn/completed` carries none at all (fixtures README obs. 6), so `unavailable` is the honest answer, and the alternative (re-reading the
/// thread total) would charge every replayed turn the whole conversation.
fn historical_usage() -> TurnTokenUsage {
    TurnTokenUsage::new(TurnTokenUsageStatus::Unavailable, false)
}

/// Project one `readThread` result into the events §7.3 renders.
///
/// Per turn, in order: `turn.started`, one `item.completed` per message or tool-lifecycle item, then `turn.completed {state:"completed"}`.
/// Turns arrive oldest-first (that is what `readThread` guarantees), so the emitted sequence reads top-to-bottom like the original
/// conversation.
pub fn project_codex_history(snapshot: &ThreadSnapshot) -> Vec<RuntimeEventDraft> {
    let mut events = Vec::new();
    for turn in &snapshot.turns {
        let of_turn = |body: RuntimeEventBody| RuntimeEventDraft {
            turn_id: Some(turn.id.clone()),
            provider_refs: Some(ProviderRefs { provider_turn_id: Some(turn.id.clone()), ..Default::default() }),
            raw: Some(raw(json!({ "turnId": turn.id }))),
            ..RuntimeEventDraft::new(body)
        };

        events.push(of_turn(RuntimeEventBody::TurnStarted(TurnStartedPayload::default())));
        events.extend(turn.items.iter().filter_map(|item| project_item(item, &turn.id)));
        events.push(of_turn(RuntimeEventBody::TurnCompleted(TurnCompletedPayload {
            token_usage: Some(historical_usage()),
            ..TurnCompletedPayload::new(RuntimeTurnState::Completed)
        })));
    }
    events
}

fn raw(payload: Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: RuntimeEventRawSource::Historical, method: Some("thread/turns/list".to_owned()), message_type: None, payload }
}

/// One history item, or `None` for an item that is not part of the transcript.
///
/// Classification is on the typed discriminants ([`classify_item`]), never on a name heuristic: the same closed match the live path uses.
fn project_item(item: &Value, turn_id: &str) -> Option<RuntimeEventDraft> {
    let item_type = codex_item_type(item)?;
    let item_id = text(item, "id")?;
    let completed = |payload: ItemLifecyclePayload| {
        Some(RuntimeEventDraft {
            turn_id: Some(turn_id.to_owned()),
            // What ingestion turns into the activity's `toolUseId`, so a replayed tool row groups and de-duplicates exactly like a live one.
            item_id: Some(item_id.to_owned()),
            provider_refs: Some(ProviderRefs {
                provider_turn_id: Some(turn_id.to_owned()),
                provider_item_id: Some(item_id.to_owned()),
                provider_request_id: None,
            }),
            raw: Some(raw(item.clone())),
            ..RuntimeEventDraft::new(RuntimeEventBody::ItemCompleted(payload))
        })
    };

    let classified = classify_item(item, None);

    // Messages. `detail` IS the message text on an `item.completed`: ingestion treats it as "a snapshot standing in for deltas that never
    // arrived", which is precisely the history case.
    if item_type == "userMessage" {
        let text = user_message_text(item.get("content"))?;
        return completed(ItemLifecyclePayload { detail: Some(text), ..ItemLifecyclePayload::new(CanonicalItemType::UserMessage) });
    }

    if item_type == "agentMessage" {
        let text = str16::trim(text(item, "text")?);
        if text.is_empty() {
            return None;
        }
        return completed(ItemLifecyclePayload {
            detail: Some(text.to_owned()),
            // The phase rides `data`, not `detail`, because on a history row `detail` is the text. Ingestion keeps the phase on replay.
            data: Some(item.get("phase").map_or_else(|| json!({}), |phase| json!({ "phase": phase }))),
            ..ItemLifecyclePayload::new(CanonicalItemType::AssistantMessage)
        });
    }

    // Everything but the tool lifecycle (reasoning, plan, the two review markers, compaction, subagent bookkeeping, hook prompts) is either
    // already represented elsewhere or never a timeline row (§4.2). A resumed transcript shows the conversation, not the provider's internal
    // chatter.
    classified.item_type.tool_lifecycle()?;
    // A history item is finished by construction; an `inProgress` status read back from the rollout would put a spinner on a dead turn.
    let status = match classified.status {
        Some(status @ (RuntimeItemStatus::Declined | RuntimeItemStatus::Failed)) => status,
        _ => RuntimeItemStatus::Completed,
    };
    // Codex's own image is stored only from the live stream (`image_generation.rs`): a projection is synchronous and replays, so a history row
    // says why it has none. A native fork's replay gets its parent row's image instead, by item id (the orchestrator's forked references),
    // which drops this note.
    let detail = if classified.item_type == CanonicalItemType::ImageGeneration && status == RuntimeItemStatus::Completed {
        Some("The image was not imported with the chat's Codex history".to_owned())
    } else {
        classified.detail
    };
    completed(ItemLifecyclePayload {
        status: Some(status),
        title: classified.title,
        detail,
        data: classified.data,
        // A replayed command keeps its output as a live one does, bounded and marked the same way (`items.rs`).
        truncated: classified.truncated.then_some(true),
        ..ItemLifecyclePayload::new(classified.item_type)
    })
}

/// The text of a user message. `content` is an array of `UserInput` arms; only the text ones carry prose, and an attachment-only message has
/// none. The rollout keeps the text the adapter SENT, with any `Attached files:` block it appended (`attachment_lines.rs`): provider input,
/// not the user's own text, so it is stripped here.
fn user_message_text(content: Option<&Value>) -> Option<String> {
    let parts: Vec<&str> = content?
        .as_array()?
        .iter()
        .filter(|entry| text(entry, "type") == Some("text"))
        .filter_map(|entry| text(entry, "text").filter(|text| !text.is_empty()))
        .collect();
    let joined = strip_fork_handoff(str16::trim(&parts.join("\n")));
    let text = strip_attachment_path_lines(&joined);
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
#[path = "history_test.rs"]
mod history_test;
