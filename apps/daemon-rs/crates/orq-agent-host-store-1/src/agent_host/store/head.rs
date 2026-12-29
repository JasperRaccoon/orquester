//! Port of apps/daemon/src/agent-host/store/head.ts
//!
//! The head arms of the fold, kept as a standalone projection.
//!
//! `meta.json` exists so boot never replays from zero, which means the store has to be able to advance the head on its own, once every 50
//! events, WITHOUT carrying the whole timeline in memory beside the fold.
//!
//! **These are the same arms as `apply_domain_event` in `@orquester/api`, and they are kept in step by hand.** The fold stays authoritative:
//! `ThreadStore::save_head` overwrites whatever this tracked, which is also how `continueAfterRestart` survives. It has no domain
//! event, so it only ever reaches disk through an explicit `save_head`, and this projection carries the field forward untouched.
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    DomainEvent, DomainEventBody, ThreadHead, ThreadSessionState, ThreadSessionStatus, profile_id_of,
};
use std::sync::LazyLock;

/// The keys of a head as this projection opens one: a profile before the times, unlike the fold's.
static CREATED_HEAD: LazyLock<rt::Origin> = LazyLock::new(|| {
    rt::Origin::ordered(&[
        "id", "projectPath", "cwd", "title", "adapter", "refId", "accountId", "home", "modelSelection", "runtimeMode", "session",
        "turnCount", "seq", "profileId", "boxId", "createdAt", "updatedAt",
    ])
});

/// Advance the head by one event, stamping `seq` and `updated_at` even when the event changes no other head fields. `None` until a thread is
/// created.
pub fn apply_event_to_head(head: Option<ThreadHead>, event: &DomainEvent) -> Option<ThreadHead> {
    let mut next = project_head(head, event)?;
    next.seq = event.seq;
    next.updated_at = event.occurred_at.clone();
    Some(next)
}

fn project_head(head: Option<ThreadHead>, event: &DomainEvent) -> Option<ThreadHead> {
    match &event.body {
        DomainEventBody::ThreadCreated(payload) => Some(ThreadHead {
            id: event.thread_id.clone(),
            project_path: payload.project_path.clone(),
            cwd: payload.cwd.clone(),
            title: payload.title.clone(),
            adapter: payload.adapter,
            ref_id: payload.ref_id.clone(),
            account_id: payload.account_id.clone(),
            home: payload.home,
            model_selection: payload.model_selection.clone(),
            runtime_mode: payload.runtime_mode,
            session: ThreadSessionState::new(ThreadSessionStatus::Idle),
            turn_count: 0,
            seq: event.seq,
            continue_after_restart: None,
            crash_resumed_turn: None,
            pending_wake: None,
            background_work_live: false,
            auto_continues: None,
            resume_goal_after_restart: false,
            goal_held_for_handover: false,
            lineage: None,
            fork_strategy: None,
            // Agent Profiles, mirrored from the shared fold: absent = Global.
            profile_id: profile_id_of(payload.profile_id.as_deref()).flatten().map(str::to_owned),
            box_id: payload.box_id.clone().filter(|id| !id.is_empty()),
            created_at: event.occurred_at.clone(),
            updated_at: event.occurred_at.clone(),
            origin: CREATED_HEAD.clone(),
        }),
        DomainEventBody::ThreadMetaUpdated(payload) => {
            let mut next = head?;
            if let Some(title) = &payload.title {
                next.title.clone_from(title);
            }
            if let Some(model_selection) = &payload.model_selection {
                next.model_selection = model_selection.clone();
            }
            // The account switch, mirrored from the shared fold.
            if let Some(account_id) = &payload.account_id {
                next.account_id.clone_from(account_id);
            }
            if let Some(home) = payload.home {
                next.home = home;
            }
            // The Agent Profiles switch: a profile, or `""`, back to Global.
            if let Some(profile_id) = profile_id_of(payload.profile_id.as_deref()) {
                if next.profile_id.is_none() && profile_id.is_some() {
                    next.origin = next.origin.then("profileId");
                }
                next.profile_id = profile_id.map(str::to_owned);
            }
            Some(next)
        }
        DomainEventBody::ThreadRuntimeModeSet(payload) => Some(ThreadHead { runtime_mode: payload.runtime_mode, ..head? }),
        DomainEventBody::ThreadSessionSet(payload) => {
            let mut next = head?;
            // Mirror of the shared fold: the resume cursor and provider thread id carry forward unless the event names new ones, so a settle
            // never strips what the start recorded.
            let previous = std::mem::replace(&mut next.session, payload.session.clone());
            next.session.carry_forward(&previous);
            Some(next)
        }
        DomainEventBody::ThreadTurnDiffCompleted(payload) => {
            let mut next = head?;
            next.turn_count = next.turn_count.max(payload.turn_count);
            Some(next)
        }
        DomainEventBody::ThreadReverted(payload) => Some(ThreadHead { turn_count: payload.turn_count, ..head? }),
        _ => head,
    }
}

#[cfg(test)]
mod tests {
    use super::apply_event_to_head;
    use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadHead;
    use rt::json::{Value, stringify};
    use serde_json::json;

    fn project(events: &[(&str, Value)]) -> ThreadHead {
        events
            .iter()
            .zip(1..)
            .fold(None, |head, ((kind, payload), seq)| {
                let event = json!({
                    "eventId": "e", "threadId": "t", "occurredAt": "at", "commandId": null, "causationEventId": null, "metadata": {},
                    "type": kind, "payload": payload, "seq": seq,
                });
                apply_event_to_head(head, &serde_json::from_value(event).unwrap())
            })
            .unwrap()
    }
    fn created(profile: Value) -> (&'static str, Value) {
        let mut payload = json!({
            "projectPath": "/p", "cwd": "/p", "title": "T", "adapter": "claude", "refId": "claude", "accountId": "", "home": "system",
            "modelSelection": { "model": "m" }, "runtimeMode": "auto",
        });
        payload["profileId"] = profile;
        ("thread.created", payload)
    }

    /// No TS counterpart: `meta.json` is what TS's literals and spreads write.
    #[test]
    fn a_head_is_written_in_the_key_order_of_its_literals() {
        const START: &str = r#"{"id":"t","projectPath":"/p","cwd":"/p","title":"T","adapter":"claude","refId":"claude","accountId":"","home":"system","modelSelection":{"model":"m"},"runtimeMode":"auto","session":"#;
        let head = project(&[
            created(json!("prof")),
            ("thread.session-set", json!({ "session": { "status": "running", "activeTurnId": "a", "resumeCursor": 1, "providerThreadId": "p" } })),
            ("thread.session-set", json!({ "session": { "status": "error", "activeTurnId": null, "lastError": "e" } })),
        ]);
        let session = r#"{"status":"error","activeTurnId":null,"lastError":"e","resumeCursor":1,"providerThreadId":"p"}"#;
        assert_eq!(stringify(&head), format!(r#"{START}{session},"turnCount":0,"seq":3,"profileId":"prof","createdAt":"at","updatedAt":"at"}}"#));

        let head = project(&[created(json!("")), ("thread.meta-updated", json!({ "profileId": "later" }))]);
        let session = r#"{"status":"idle","activeTurnId":null}"#;
        assert_eq!(stringify(&head), format!(r#"{START}{session},"turnCount":0,"seq":2,"createdAt":"at","updatedAt":"at","profileId":"later"}}"#));
    }
}
