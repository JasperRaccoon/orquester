//! Port of apps/daemon/src/agent-host/session-tools/mention-hint.test.ts
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{BuildThreadMessageInput, ThreadMessageOrigin, build_thread_message};

/// a user turn that refers to another chat gets the hint; ordinary words for a chat or session do not
#[test]
fn a_reference_to_another_chat_gets_the_hint_and_ordinary_words_do_not() {
    for text in [
        "In another session I'm porting one of my Unity games, and that session said this:",
        "the other chat already fixed the auth bug, continue from there",
        "what did that thread decide about the schema?",
        "en otra sesión estaba portando el juego, mira lo que dijo",
    ] {
        assert_eq!(session_mention_hint(text), Some(SESSION_MENTION_HINT), "{text}");
    }
    for text in ["Shorten the session cookie TTL to 15 minutes", "Fix the chat composer's send button", "Add a chart of p50 latency"] {
        assert_eq!(session_mention_hint(text), None, "{text}");
    }
}

/// a message another chat sent already names its chat: no hint, whatever it says
#[test]
fn a_message_another_chat_sent_gets_no_hint() {
    let relayed = build_thread_message(BuildThreadMessageInput {
        from_session_id: Some("sess-2040"),
        from_project: Some("acme/game"),
        ..BuildThreadMessageInput::new(ThreadMessageOrigin::Sent, "Port", "In another session I found three gaps.")
    });
    assert_eq!(session_mention_hint(&relayed), None);
}
