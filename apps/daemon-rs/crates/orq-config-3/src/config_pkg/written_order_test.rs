//! A record's keys are written as the TypeScript daemon writes them: its literal's order, a key it sets later behind all others (also behind
//! the ones this build does not know), a read record as it was read. Not in the TypeScript tests.
use super::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

#[track_caller]
fn keys<T: Serialize>(record: &T, expected: &str) {
    let written = serde_json::to_value(record).unwrap();
    let keys: Vec<&str> = written.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.join(" "), expected);
}
fn read<T: DeserializeOwned>(value: rt::json::Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_new_record_has_the_order_of_its_literal() {
    let session = SessionRecord { cols: Some(80), rows: Some(24), account_id: Some("a".into()), ..read(json!({ "id": "s", "title": "t", "order": 0, "projectPath": "/p", "refId": "claude", "kind": "agent-chat", "cwd": "/p", "createdAt": "at" })) };
    keys(&session, "id title order projectPath refId kind cwd createdAt cols rows accountId");
    keys(&SavedPromptRecord::default(), "id title description body tags projectPath pinned createdAt updatedAt lastUsedAt useCount");
    keys(&RepoIdentityRecord { label: Some("l".into()), ..Default::default() }, "repoKey updatedAt label");
}

#[test]
fn a_key_set_later_goes_behind_the_unknown_ones() {
    let mut command: StoredSecretAllowedCommand = read(json!({ "id": "c", "command": "x", "machineId": null, "createdAt": "at", "newer": 1 }));
    command.last_used_at = Some("at".into());
    keys(&command, "id command machineId createdAt newer lastUsedAt");

    let mut handoff: ForkHandoffRecord = read(json!({ "version": 1, "parentThreadId": "p", "deliveredTurnId": "t", "transcript": "x", "createdAt": "at", "newer": 1 }));
    keys(&handoff, "version parentThreadId deliveredTurnId transcript createdAt newer");
    handoff.delivered_turn_id = None;
    handoff.note_keys();
    handoff.delivered_turn_id = Some("u".into());
    keys(&handoff, "version parentThreadId transcript createdAt newer deliveredTurnId");

    let mut chat: SessionChatRecord = read(json!({ "threadId": "s", "accountId": "a", "home": "account", "lastSeq": 3, "scheduledPrompts": [] }));
    chat.usage_limit = Some(ChatUsageLimitRecord::default());
    keys(&chat, "threadId accountId home lastSeq scheduledPrompts usageLimit");
}

#[test]
fn a_read_record_keeps_the_order_it_was_read_in() {
    let account: Account = read(json!({ "createdAt": "at", "id": "a", "label": "l", "provider": "github", "login": "u", "gitName": "", "gitEmail": "", "publicKey": "", "keyPath": "" }));
    keys(&account, "createdAt id label provider login gitName gitEmail publicKey keyPath");
    let recent: RecentProject = read(json!({ "path": "/p", "name": "n", "workspace": "w", "lastInteractedAt": "at", "interactionCount": 1 }));
    keys(&recent, "path name workspace lastInteractedAt interactionCount");
}
